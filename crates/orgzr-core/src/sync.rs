//! On-demand snapshot sync between two devices.
//!
//! Every shared table gets a per-column clock in `_orgzr_clock`, maintained by triggers
//! the core generates at open (plugs write plain SQL and never see it). A sync exchanges
//! full snapshots of the chosen plugs; each side merges the other's snapshot with the same
//! strategy and, because decisions are symmetric, both end up with the same data.
//!
//! "Changed since the last sync with that peer" is not judged by timestamps (phone clocks
//! drift) but by a local sequence number on each clock, compared with the marks stored in
//! `_orgzr_peers`, and by the clock's origin: a value merged from a peer is never reported
//! back to that peer as a change.

use std::collections::{BTreeMap, HashMap};

use orgzr_kit::rusqlite::types::Value;
use orgzr_kit::rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use orgzr_kit::{Id, Manifest, SyncCompat, SyncPolicy, Version, now_ms};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

/// Sync bookkeeping, created with the other core tables.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS _orgzr_clock (
    tbl    TEXT NOT NULL,
    row_id TEXT NOT NULL,
    col    TEXT NOT NULL,
    ts     INTEGER NOT NULL,   -- row updated_at when the value was written
    device TEXT NOT NULL,      -- device that wrote the value
    seq    INTEGER NOT NULL,   -- local write order, for 'changed since last sync'
    origin TEXT,               -- peer the value was merged from; NULL for local writes
    PRIMARY KEY (tbl, row_id, col)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _orgzr_clock_seq ON _orgzr_clock (seq);
CREATE TABLE IF NOT EXISTS _orgzr_peers (
    device_id  TEXT NOT NULL,
    plug       TEXT NOT NULL,
    local_seq  INTEGER NOT NULL,   -- our seq in the last snapshot the peer merged
    remote_seq INTEGER NOT NULL,   -- the peer's seq in the last snapshot we merged
    synced_at  INTEGER NOT NULL,
    PRIMARY KEY (device_id, plug)
);
";

/// Columns handled by the row itself, not by per-column clocks.
const ROW_COLUMNS: [&str; 3] = ["id", "updated_at", "device_id"];
const DELETED: &str = "deleted";
const TRIGGER_PREFIX: &str = "_orgzr_clock_";
const NEXT_SEQ: &str = "(SELECT COALESCE(MAX(seq), 0) + 1 FROM _orgzr_clock)";
/// Snapshot format version, bumped on incompatible changes to [`Snapshot`].
pub const FORMAT: u32 = 1;

// --- Public types ---

/// How conflicts are resolved for one plug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "device", rename_all = "snake_case")]
pub enum Strategy {
    /// Keep the changes of both devices. A column changed on both sides takes the most
    /// recent value. An edit beats a deletion.
    Merge,
    /// Like `Merge`, but a column changed on both sides takes this device's value.
    Prefer(Id),
    /// The other device becomes an exact copy of this one (deletions included).
    Mirror(Id),
}

/// A value of a column, as exchanged between devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SqlValue {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

/// Who wrote a column value, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    pub ts: i64,
    pub device: Id,
    pub seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Id>,
}

impl Clock {
    /// Same write, whatever the local bookkeeping (seq, origin) says.
    fn same_write(&self, other: &Clock) -> bool {
        self.ts == other.ts && self.device == other.device
    }

    /// Total order for "most recent": timestamp, then device id as a tiebreak.
    fn newer_than(&self, other: &Clock) -> bool {
        (self.ts, self.device) > (other.ts, other.device)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowData {
    pub id: Id,
    pub values: Vec<SqlValue>,
    pub clocks: Vec<Clock>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableData {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<RowData>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlugData {
    pub id: String,
    pub version: Version,
    pub tables: Vec<TableData>,
}

/// What a device believes about one peer and one plug (see `_orgzr_peers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMarks {
    pub local_seq: i64,
    pub remote_seq: i64,
}

/// Everything a device sends: the shared tables of the chosen plugs, with their clocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub format: u32,
    pub device_id: Id,
    /// Sender's sequence number at export time.
    pub seq: i64,
    /// Set in a reply: `seq` of the receiver's snapshot that the sender merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack: Option<i64>,
    /// Strategies the sender used or proposes, by plug.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub strategies: BTreeMap<String, Strategy>,
    /// Sender's marks, by peer then plug. The receiver combines them with its own so
    /// both sides decide from the same marks even if an earlier exchange was lost.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub marks: BTreeMap<Id, BTreeMap<String, PeerMarks>>,
    pub plugs: Vec<PlugData>,
}

impl Snapshot {
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| CoreError::Snapshot(e.to_string()))
    }

    pub fn from_json(json: &str) -> Result<Self> {
        let snapshot: Self =
            serde_json::from_str(json).map_err(|e| CoreError::Snapshot(e.to_string()))?;
        if snapshot.format != FORMAT {
            return Err(CoreError::Snapshot(format!(
                "unsupported format {} (expected {FORMAT})",
                snapshot.format
            )));
        }
        Ok(snapshot)
    }
}

/// What to merge and how.
#[derive(Debug, Clone, Default)]
pub struct MergeOptions {
    /// Plugs to merge and their strategy; plugs not listed are left alone.
    pub strategies: BTreeMap<String, Strategy>,
    /// `seq` of our own snapshot that the peer merged (or will merge) in this sync.
    /// `None` when the peer has not received our data: our mark is left unchanged.
    pub acked_seq: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlugReport {
    pub plug: String,
    /// Why the plug was not merged, if it was not.
    pub skipped: Option<String>,
    pub inserted: usize,
    /// Column values taken from the peer.
    pub updated: usize,
    /// Columns changed on both sides since the last sync.
    pub conflicts: usize,
    /// Rows deleted on one side but edited on the other, kept alive.
    pub resurrected: usize,
    /// Rows deleted because the peer is mirrored and does not have them.
    pub removed: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    pub plugs: Vec<PlugReport>,
}

// --- Clock maintenance ---

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Data columns of a table: every column but the row-level ones, `deleted` included.
fn data_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
    let columns = stmt
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(columns
        .into_iter()
        .filter(|c| !ROW_COLUMNS.contains(&c.as_str()))
        .collect())
}

fn shared_tables<'a>(manifest: &'a Manifest) -> impl Iterator<Item = &'static str> + 'a {
    manifest
        .tables
        .iter()
        .filter(|t| t.sync == SyncPolicy::Shared)
        .map(|t| t.name)
}

/// Drops every clock trigger. Done before migrations: a trigger naming a column would
/// make `ALTER TABLE ... DROP COLUMN` fail.
pub(crate) fn drop_triggers(conn: &Connection) -> Result<()> {
    let mut stmt =
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND name LIKE ?1")?;
    let names = stmt
        .query_map([format!("{TRIGGER_PREFIX}%")], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for name in names {
        conn.execute_batch(&format!("DROP TRIGGER {}", quote(&name)))?;
    }
    Ok(())
}

/// (Re)creates the clock triggers of every shared table and gives a clock to every column
/// value that has none yet (rows from before sync existed, columns added by a migration).
pub(crate) fn install(conn: &mut Connection, plugs: &[&Manifest]) -> Result<()> {
    let tx = conn.transaction()?;
    drop_triggers(&tx)?;
    for manifest in plugs {
        for table in shared_tables(manifest) {
            let columns = data_columns(&tx, table)?;
            if columns.is_empty() {
                continue;
            }
            let (t, tl) = (quote(table), literal(table));
            let upsert = "INSERT OR REPLACE INTO _orgzr_clock \
                          (tbl, row_id, col, ts, device, seq, origin)";

            let names = columns
                .iter()
                .map(|c| format!("SELECT {} AS col", literal(c)))
                .collect::<Vec<_>>()
                .join(" UNION ALL ");
            let on_insert = format!(
                "CREATE TRIGGER {} AFTER INSERT ON {t} BEGIN
                     {upsert} SELECT {tl}, NEW.id, c.col, NEW.updated_at, NEW.device_id,
                         {NEXT_SEQ}, NULL FROM ({names}) AS c;
                 END;",
                quote(&format!("{TRIGGER_PREFIX}{table}_insert"))
            );

            let per_column = columns
                .iter()
                .map(|c| {
                    format!(
                        "{upsert} SELECT {tl}, NEW.id, {}, NEW.updated_at, NEW.device_id,
                             {NEXT_SEQ}, NULL WHERE OLD.{q} IS NOT NEW.{q};",
                        literal(c),
                        q = quote(c)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let on_update = format!(
                "CREATE TRIGGER {} AFTER UPDATE ON {t} BEGIN
                     {per_column}
                 END;",
                quote(&format!("{TRIGGER_PREFIX}{table}_update"))
            );
            tx.execute_batch(&on_insert)?;
            tx.execute_batch(&on_update)?;

            for column in &columns {
                tx.execute(
                    &format!(
                        "INSERT OR IGNORE INTO _orgzr_clock (tbl, row_id, col, ts, device, seq)
                         SELECT ?1, id, ?2, updated_at, device_id, 0 FROM {t}"
                    ),
                    params![table, column],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

fn current_seq(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM _orgzr_clock",
        [],
        |row| row.get(0),
    )?)
}

// --- Export ---

fn to_sql_value(value: Value) -> Result<SqlValue> {
    Ok(match value {
        Value::Null => SqlValue::Null,
        Value::Integer(i) => SqlValue::Int(i),
        Value::Real(f) => SqlValue::Real(f),
        Value::Text(s) => SqlValue::Text(s),
        Value::Blob(_) => return Err(CoreError::Snapshot("blob columns are not synced".into())),
    })
}

fn from_sql_value(value: &SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Int(i) => Value::Integer(*i),
        SqlValue::Real(f) => Value::Real(*f),
        SqlValue::Text(s) => Value::Text(s.clone()),
    }
}

/// Clocks of a table, by row then column.
fn load_clocks(conn: &Connection, table: &str) -> Result<HashMap<Id, HashMap<String, Clock>>> {
    let mut stmt = conn
        .prepare("SELECT row_id, col, ts, device, seq, origin FROM _orgzr_clock WHERE tbl = ?1")?;
    let mut clocks: HashMap<Id, HashMap<String, Clock>> = HashMap::new();
    let rows = stmt.query_map([table], |row| {
        Ok((
            row.get::<_, Id>(0)?,
            row.get::<_, String>(1)?,
            Clock {
                ts: row.get(2)?,
                device: row.get(3)?,
                seq: row.get(4)?,
                origin: row.get(5)?,
            },
        ))
    })?;
    for row in rows {
        let (id, col, clock) = row?;
        clocks.entry(id).or_default().insert(col, clock);
    }
    Ok(clocks)
}

/// A table's rows with their clocks. A missing clock (should not happen once installed)
/// falls back to the row's own metadata, as never synced.
fn load_table(conn: &Connection, table: &str, columns: &[String]) -> Result<Vec<RowData>> {
    let mut clocks = load_clocks(conn, table)?;
    let select = columns
        .iter()
        .map(|c| quote(c))
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT id, updated_at, device_id, {select} FROM {} ORDER BY id",
        quote(table)
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let id: Id = row.get(0)?;
        let fallback = Clock {
            ts: row.get(1)?,
            device: row.get(2)?,
            seq: 0,
            origin: None,
        };
        let mut row_clocks = clocks.remove(&id).unwrap_or_default();
        let mut values = Vec::with_capacity(columns.len());
        let mut col_clocks = Vec::with_capacity(columns.len());
        for (i, column) in columns.iter().enumerate() {
            values.push(to_sql_value(row.get::<_, Value>(i + 3)?)?);
            col_clocks.push(row_clocks.remove(column).unwrap_or(fallback));
        }
        out.push(RowData {
            id,
            values,
            clocks: col_clocks,
        });
    }
    Ok(out)
}

pub(crate) fn export(
    conn: &Connection,
    device_id: Id,
    plugs: &[&Manifest],
    selected: &[&str],
) -> Result<Snapshot> {
    let mut out = Vec::new();
    for manifest in plugs {
        if !selected.is_empty() && !selected.contains(&manifest.id) {
            continue;
        }
        let mut tables = Vec::new();
        for table in shared_tables(manifest) {
            let columns = data_columns(conn, table)?;
            let rows = load_table(conn, table, &columns)?;
            tables.push(TableData {
                name: table.to_string(),
                columns,
                rows,
            });
        }
        out.push(PlugData {
            id: manifest.id.to_string(),
            version: manifest.version,
            tables,
        });
    }
    Ok(Snapshot {
        format: FORMAT,
        device_id,
        seq: current_seq(conn)?,
        ack: None,
        strategies: BTreeMap::new(),
        marks: all_marks(conn)?,
        plugs: out,
    })
}

// --- Merge ---

/// Marks used to judge "changed since the last sync" for one peer and one plug; -1
/// when never synced (everything counts as changed).
struct Marks {
    /// Our seq the peer is known to have.
    local: i64,
    /// The peer's seq we are known to have.
    remote: i64,
}

fn all_marks(conn: &Connection) -> Result<BTreeMap<Id, BTreeMap<String, PeerMarks>>> {
    let mut stmt =
        conn.prepare("SELECT device_id, plug, local_seq, remote_seq FROM _orgzr_peers")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, Id>(0)?,
            row.get::<_, String>(1)?,
            PeerMarks {
                local_seq: row.get(2)?,
                remote_seq: row.get(3)?,
            },
        ))
    })?;
    let mut marks: BTreeMap<Id, BTreeMap<String, PeerMarks>> = BTreeMap::new();
    for row in rows {
        let (peer, plug, m) = row?;
        marks.entry(peer).or_default().insert(plug, m);
    }
    Ok(marks)
}

/// Marks both sides agree on: for each mark, the lower of our belief and the peer's.
/// The peer computes the same pair from the mirror image, so decisions stay symmetric
/// even when a reply was lost or an import went one way only. Being conservative only
/// turns some one-sided changes into conflicts, resolved identically on both sides.
fn agreed_marks(conn: &Connection, me: Id, remote: &Snapshot, plug: &str) -> Result<Marks> {
    let ours: Option<PeerMarks> = conn
        .query_row(
            "SELECT local_seq, remote_seq FROM _orgzr_peers WHERE device_id = ?1 AND plug = ?2",
            params![remote.device_id, plug],
            |row| {
                Ok(PeerMarks {
                    local_seq: row.get(0)?,
                    remote_seq: row.get(1)?,
                })
            },
        )
        .optional()?;
    let theirs = remote.marks.get(&me).and_then(|m| m.get(plug)).copied();
    Ok(match (ours, theirs) {
        (Some(ours), Some(theirs)) => Marks {
            local: ours.local_seq.min(theirs.remote_seq),
            remote: ours.remote_seq.min(theirs.local_seq),
        },
        _ => Marks {
            local: -1,
            remote: -1,
        },
    })
}

/// Context of one merge, shared by every table.
struct Merger<'a> {
    me: Id,
    peer: Id,
    marks: &'a Marks,
    strategy: Strategy,
}

/// Which side a column takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Local,
    Remote,
}

impl Merger<'_> {
    fn local_changed(&self, clock: &Clock) -> bool {
        clock.seq > self.marks.local && clock.origin != Some(self.peer)
    }

    fn remote_changed(&self, clock: &Clock) -> bool {
        clock.seq > self.marks.remote && clock.origin != Some(self.me)
    }

    fn side_of(&self, device: Id) -> Side {
        if device == self.me {
            Side::Local
        } else {
            Side::Remote
        }
    }

    /// Picks a side for one column whose clocks differ. Symmetric by construction: the
    /// peer, merging our snapshot, sees the mirror image of these inputs and agrees.
    fn pick(&self, local: &Clock, remote: &Clock, conflicts: &mut usize) -> Side {
        let newest = || {
            if remote.newer_than(local) {
                Side::Remote
            } else {
                Side::Local
            }
        };
        match (self.local_changed(local), self.remote_changed(remote)) {
            (true, true) => {
                *conflicts += 1;
                match self.strategy {
                    Strategy::Merge => newest(),
                    Strategy::Prefer(device) => self.side_of(device),
                    Strategy::Mirror(_) => unreachable!("mirror is handled before"),
                }
            }
            (true, false) => Side::Local,
            (false, true) => Side::Remote,
            // Neither changed since our last sync, yet they differ: one side got the
            // value from a third device. The most recent write wins.
            (false, false) => newest(),
        }
    }
}

fn table_columns<'a>(local: &'a [String], remote: &'a TableData) -> Vec<(usize, &'a String)> {
    // Columns both sides know, with their index in the remote rows. Names come from the
    // local schema: remote names never reach SQL.
    local
        .iter()
        .filter_map(|c| remote.columns.iter().position(|r| r == c).map(|i| (i, c)))
        .collect()
}

fn write_clock(
    tx: &Transaction,
    table: &str,
    row: Id,
    col: &str,
    clock: &Clock,
    origin: Id,
) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT OR REPLACE INTO _orgzr_clock (tbl, row_id, col, ts, device, seq, origin)
             VALUES (?1, ?2, ?3, ?4, ?5, {NEXT_SEQ}, ?6)"
        ),
        params![table, row, col, clock.ts, clock.device, origin],
    )?;
    Ok(())
}

fn merge_table(
    tx: &Transaction,
    m: &Merger,
    table: &str,
    remote: &TableData,
    report: &mut PlugReport,
) -> Result<()> {
    let local_columns = data_columns(tx, table)?;
    // With different minor versions, only the common columns are exchanged.
    let columns = table_columns(&local_columns, remote);
    let local_rows: HashMap<Id, RowData> = load_table(tx, table, &local_columns)?
        .into_iter()
        .map(|r| (r.id, r))
        .collect();
    let local_index: HashMap<&str, usize> = local_columns
        .iter()
        .enumerate()
        .map(|(i, c)| (c.as_str(), i))
        .collect();
    let deleted_col = columns.iter().position(|(_, c)| c.as_str() == DELETED);
    let mirror_of = match m.strategy {
        Strategy::Mirror(device) => Some(m.side_of(device)),
        _ => None,
    };
    if mirror_of == Some(Side::Local) {
        // We are the reference: the peer copies us, we take nothing.
        return Ok(());
    }

    for remote_row in &remote.rows {
        if remote_row.values.len() != remote.columns.len()
            || remote_row.clocks.len() != remote.columns.len()
        {
            return Err(CoreError::Snapshot(format!(
                "row {} of '{table}' has the wrong number of values",
                remote_row.id
            )));
        }
        let Some(local_row) = local_rows.get(&remote_row.id) else {
            // New row: insert it with the peer's clocks.
            let names: Vec<String> = columns.iter().map(|(_, c)| quote(c)).collect();
            let latest = columns
                .iter()
                .map(|(ri, _)| remote_row.clocks[*ri])
                .max_by_key(|c| (c.ts, c.device))
                .ok_or_else(|| CoreError::Snapshot(format!("table '{table}' has no columns")))?;
            let placeholders = (0..names.len() + 3)
                .map(|i| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let mut values = vec![
                Value::Text(remote_row.id.to_string()),
                Value::Integer(latest.ts),
                Value::Text(latest.device.to_string()),
            ];
            values.extend(
                columns
                    .iter()
                    .map(|(ri, _)| from_sql_value(&remote_row.values[*ri])),
            );
            tx.execute(
                &format!(
                    "INSERT INTO {} (id, updated_at, device_id, {}) VALUES ({placeholders})",
                    quote(table),
                    names.join(", ")
                ),
                params_from_iter(values),
            )?;
            for (ri, col) in &columns {
                write_clock(
                    tx,
                    table,
                    remote_row.id,
                    col,
                    &remote_row.clocks[*ri],
                    m.peer,
                )?;
            }
            report.inserted += 1;
            continue;
        };

        // Existing row: choose a side per column.
        let mut take_remote: Vec<usize> = Vec::new(); // positions in `columns`
        let mut row_conflicts = 0;
        let mut picks: Vec<Side> = Vec::with_capacity(columns.len());
        for (ri, col) in &columns {
            let local = &local_row.clocks[local_index[col.as_str()]];
            let remote_clock = &remote_row.clocks[*ri];
            let side = if local.same_write(remote_clock) {
                Side::Local
            } else if let Some(side) = mirror_of {
                side
            } else {
                m.pick(local, remote_clock, &mut row_conflicts)
            };
            picks.push(side);
        }

        // An edit beats a deletion (not when mirroring): if the winning `deleted` value
        // deletes the row while the other side edited another column, keep it alive.
        if let (None, Some(d)) = (mirror_of, deleted_col) {
            let (ri, _) = columns[d];
            let local_deleted = local_row.values[local_index[DELETED]] == SqlValue::Int(1);
            let remote_deleted = remote_row.values[ri] == SqlValue::Int(1);
            if local_deleted != remote_deleted {
                let edited = |side: Side| {
                    columns.iter().enumerate().any(|(k, (rk, col))| {
                        k != d
                            && match side {
                                Side::Local => {
                                    m.local_changed(&local_row.clocks[local_index[col.as_str()]])
                                }
                                Side::Remote => m.remote_changed(&remote_row.clocks[*rk]),
                            }
                    })
                };
                let deleter = if local_deleted {
                    Side::Local
                } else {
                    Side::Remote
                };
                let editor = if local_deleted {
                    Side::Remote
                } else {
                    Side::Local
                };
                if picks[d] == deleter && edited(editor) {
                    picks[d] = editor;
                    report.resurrected += 1;
                }
            }
        }

        for (k, side) in picks.iter().enumerate() {
            let (ri, col) = columns[k];
            let local = &local_row.clocks[local_index[col.as_str()]];
            if *side == Side::Remote && !local.same_write(&remote_row.clocks[ri]) {
                take_remote.push(k);
            }
        }
        report.conflicts += row_conflicts;
        if take_remote.is_empty() {
            continue;
        }

        let latest = take_remote
            .iter()
            .map(|k| remote_row.clocks[columns[*k].0])
            .max_by_key(|c| (c.ts, c.device))
            .expect("not empty");
        let sets = take_remote
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{} = ?{}", quote(columns[*k].1), i + 4))
            .collect::<Vec<_>>()
            .join(", ");
        let mut values = vec![
            Value::Text(remote_row.id.to_string()),
            Value::Integer(latest.ts),
            Value::Text(latest.device.to_string()),
        ];
        values.extend(
            take_remote
                .iter()
                .map(|k| from_sql_value(&remote_row.values[columns[*k].0])),
        );
        // updated_at never goes back, so later local edits stay newer than merged values.
        tx.execute(
            &format!(
                "UPDATE {} SET {sets},
                     device_id = CASE WHEN ?2 > updated_at THEN ?3 ELSE device_id END,
                     updated_at = MAX(updated_at, ?2)
                 WHERE id = ?1",
                quote(table)
            ),
            params_from_iter(values),
        )?;
        for k in &take_remote {
            let (ri, col) = columns[*k];
            write_clock(
                tx,
                table,
                remote_row.id,
                col,
                &remote_row.clocks[ri],
                m.peer,
            )?;
        }
        report.updated += take_remote.len();
    }

    // Mirroring the peer: rows it does not have are deleted here.
    if mirror_of == Some(Side::Remote) && local_index.contains_key(DELETED) {
        let remote_ids: std::collections::HashSet<Id> = remote.rows.iter().map(|r| r.id).collect();
        for (id, row) in &local_rows {
            let alive = row.values[local_index[DELETED]] != SqlValue::Int(1);
            if alive && !remote_ids.contains(id) {
                orgzr_kit::rows::tombstone(tx, table, *id, m.me)?;
                report.removed += 1;
            }
        }
    }
    Ok(())
}

pub(crate) fn merge(
    conn: &mut Connection,
    me: Id,
    plugs: &[&Manifest],
    remote: &Snapshot,
    options: &MergeOptions,
) -> Result<MergeReport> {
    if remote.device_id == me {
        return Err(CoreError::Snapshot(
            "this snapshot comes from this device".into(),
        ));
    }
    let tx = conn.transaction_with_behavior(orgzr_kit::rusqlite::TransactionBehavior::Immediate)?;
    let mut report = MergeReport::default();

    for (plug_id, strategy) in &options.strategies {
        let mut plug_report = PlugReport {
            plug: plug_id.clone(),
            ..Default::default()
        };
        let local = plugs.iter().find(|m| m.id == plug_id);
        let theirs = remote.plugs.iter().find(|p| &p.id == plug_id);
        match (local, theirs) {
            (None, _) => plug_report.skipped = Some("unknown plug on this device".into()),
            (_, None) => plug_report.skipped = Some("not in the peer's snapshot".into()),
            (Some(manifest), Some(theirs)) => {
                if manifest.version.sync_compat(&theirs.version) == SyncCompat::None {
                    plug_report.skipped = Some(format!(
                        "incompatible versions: {} here, {} on the peer",
                        manifest.version, theirs.version
                    ));
                } else if matches!(strategy, Strategy::Prefer(d) | Strategy::Mirror(d)
                    if *d != me && *d != remote.device_id)
                {
                    plug_report.skipped =
                        Some("strategy names a device that is not part of this sync".into());
                } else {
                    let marks = agreed_marks(&tx, me, remote, plug_id)?;
                    let merger = Merger {
                        me,
                        peer: remote.device_id,
                        marks: &marks,
                        strategy: *strategy,
                    };
                    for table in shared_tables(manifest) {
                        if let Some(data) = theirs.tables.iter().find(|t| t.name == table) {
                            merge_table(&tx, &merger, table, data, &mut plug_report)?;
                        }
                    }
                    // Marks move only for plugs actually exchanged.
                    tx.execute(
                        "INSERT INTO _orgzr_peers (device_id, plug, local_seq, remote_seq, synced_at)
                         VALUES (?1, ?2, COALESCE(?3, -1), ?4, ?5)
                         ON CONFLICT (device_id, plug) DO UPDATE SET
                             local_seq = COALESCE(?3, local_seq),
                             remote_seq = ?4,
                             synced_at = ?5",
                        params![remote.device_id, plug_id, options.acked_seq, remote.seq, now_ms()],
                    )?;
                }
            }
        }
        report.plugs.push(plug_report);
    }

    tx.commit()?;
    Ok(report)
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
