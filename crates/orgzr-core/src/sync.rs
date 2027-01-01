//! Snapshot merge between devices.
//!
//! Every shared table gets a per-column clock in `_orgzr_clock`, maintained by triggers
//! the core generates at open (plugs write plain SQL and never see it). A device receives a
//! full snapshot of the chosen plugs and merges it: each column takes the most recent write,
//! and an edit beats a deletion. A value taken against a more recent write is written again,
//! newer than both, so that every device that receives it ends up with it.
//!
//! "Changed since the last reception" (what `Prefer` and the conflict count need) is not
//! judged by timestamps (phone clocks drift) but by a local sequence number on each clock,
//! compared with the marks stored in `_orgzr_peers`, and by the clock's origin: a value
//! merged from a peer is never reported back to that peer as a change.

use std::collections::{BTreeMap, HashMap, HashSet};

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
    seq    INTEGER NOT NULL,   -- local write order, for 'changed since last reception'
    origin TEXT,               -- peer the value was merged from; NULL for local writes
    PRIMARY KEY (tbl, row_id, col)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _orgzr_clock_seq ON _orgzr_clock (seq);
CREATE TABLE IF NOT EXISTS _orgzr_peers (
    device_id  TEXT NOT NULL,
    plug       TEXT NOT NULL,
    local_seq  INTEGER NOT NULL,   -- unused, written as -1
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
pub const FORMAT: u32 = 2;
/// Latest clock accepted from a peer: near the limit of an integer, the next local edit would
/// break the database.
const MAX_TS: i64 = 1 << 53;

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
#[derive(Debug, Clone, PartialEq, PartialOrd, Serialize, Deserialize)]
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
    /// The peer's seq in the last snapshot of it that was merged.
    pub remote_seq: i64,
}

/// Everything a device sends: the shared tables of the chosen plugs, with their clocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub format: u32,
    pub device_id: Id,
    /// Sender's sequence number at export time.
    pub seq: i64,
    /// Strategies the sender used or proposes, by plug.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub strategies: BTreeMap<String, Strategy>,
    /// Sender's marks, by peer then plug: what it has received from the others.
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
                "unsupported format {} (expected {FORMAT}): update orgzr on both devices, \
                 then export the file again",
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
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlugReport {
    pub plug: String,
    /// Why the plug was not merged, if it was not.
    pub skipped: Option<String>,
    pub inserted: usize,
    /// Column values taken from the peer.
    pub updated: usize,
    /// Columns changed on both sides since the last reception.
    pub conflicts: usize,
    /// Rows deleted on one side but edited on the other, kept alive.
    pub resurrected: usize,
    /// Rows deleted because the peer is mirrored and does not have them.
    pub removed: usize,
    /// The rows the merge changed for the user, one entry each.
    pub changes: Vec<RowChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowChange {
    pub table: String,
    pub id: Id,
    pub change: Change,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Updated,
    Removed,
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
        strategies: BTreeMap::new(),
        marks: all_marks(conn)?,
        plugs: out,
    })
}

// --- Merge ---

fn all_marks(conn: &Connection) -> Result<BTreeMap<Id, BTreeMap<String, PeerMarks>>> {
    let mut stmt = conn.prepare("SELECT device_id, plug, remote_seq FROM _orgzr_peers")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, Id>(0)?,
            row.get::<_, String>(1)?,
            PeerMarks {
                remote_seq: row.get(2)?,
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

/// When a snapshot of `peer` was last merged, in milliseconds.
pub(crate) fn received_at(conn: &Connection, peer: Id) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MAX(synced_at) FROM _orgzr_peers WHERE device_id = ?1",
        [peer],
        |row| row.get(0),
    )?)
}

/// What each side already had of the other at its last reception, for one plug; -1 when it
/// never received (everything counts as changed).
struct Marks {
    /// Our seq the peer has.
    ours: i64,
    /// The peer's seq we have.
    theirs: i64,
}

fn marks_of(conn: &Connection, me: Id, remote: &Snapshot, plug: &str) -> Result<Marks> {
    let theirs: Option<i64> = conn
        .query_row(
            "SELECT remote_seq FROM _orgzr_peers WHERE device_id = ?1 AND plug = ?2",
            params![remote.device_id, plug],
            |row| row.get(0),
        )
        .optional()?;
    let ours = remote.marks.get(&me).and_then(|m| m.get(plug));
    Ok(Marks {
        ours: ours.map_or(-1, |m| m.remote_seq),
        theirs: theirs.unwrap_or(-1),
    })
}

/// One side's value of a column.
#[derive(Clone, Copy)]
struct Written<'a> {
    value: &'a SqlValue,
    clock: &'a Clock,
}

impl<'a> Written<'a> {
    /// Total order for "most recent": timestamp, then device id, then the value. The value
    /// decides when a device with a slow clock stamps its next edit one past what it received,
    /// which is also the stamp of a value a merge writes again.
    fn stamp(self) -> (i64, Id, &'a SqlValue) {
        (self.clock.ts, self.clock.device, self.value)
    }

    fn newer_than(self, other: Written) -> bool {
        self.stamp() > other.stamp()
    }

    /// Same write, whatever the local bookkeeping (seq, origin) says.
    fn same_write(self, other: Written) -> bool {
        self.stamp() == other.stamp()
    }
}

/// A column of a row that both sides have.
struct Cell<'a> {
    column: &'a str,
    local: Written<'a>,
    remote: Written<'a>,
}

impl Cell<'_> {
    fn of(&self, side: Side) -> Written<'_> {
        match side {
            Side::Local => self.local,
            Side::Remote => self.remote,
        }
    }

    /// Whether `side` holds a more recent write than the other one.
    fn newer_on(&self, side: Side) -> bool {
        let other = match side {
            Side::Local => self.remote,
            Side::Remote => self.local,
        };
        self.of(side).newer_than(other)
    }
}

/// A value to store here, with the clock it gets.
struct Write<'a> {
    column: &'a str,
    value: &'a SqlValue,
    clock: Clock,
}

/// Context of one merge, shared by every table.
struct Merger {
    me: Id,
    peer: Id,
    marks: Marks,
    strategy: Strategy,
}

/// Which side a column takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Local,
    Remote,
}

impl Merger {
    fn side_of(&self, device: Id) -> Side {
        if device == self.me {
            Side::Local
        } else {
            Side::Remote
        }
    }

    fn mirrored(&self) -> Option<Side> {
        match self.strategy {
            Strategy::Mirror(device) => Some(self.side_of(device)),
            _ => None,
        }
    }

    fn changed_on_both_sides(&self, cell: &Cell) -> bool {
        let (local, remote) = (cell.local.clock, cell.remote.clock);
        local.seq > self.marks.ours
            && local.origin != Some(self.peer)
            && remote.seq > self.marks.theirs
            && remote.origin != Some(self.me)
    }

    /// The side one column takes: the newest write, unless the strategy says otherwise.
    fn pick(&self, cell: &Cell, conflicts: &mut usize) -> Side {
        if cell.local.same_write(cell.remote) {
            return Side::Local;
        }
        if let Some(mirrored) = self.mirrored() {
            return mirrored;
        }
        if self.changed_on_both_sides(cell) {
            *conflicts += 1;
            if let Strategy::Prefer(device) = self.strategy {
                return self.side_of(device);
            }
        }
        if cell.newer_on(Side::Remote) {
            Side::Remote
        } else {
            Side::Local
        }
    }

    /// An edit beats a deletion (not when mirroring): if the side taken for `deleted` deletes
    /// the row while the other one wrote another column more recently, takes the other one.
    /// True if it did.
    fn keep_edited_row(&self, cells: &[Cell], picks: &mut [Side]) -> bool {
        let Some(d) = cells.iter().position(|c| c.column == DELETED) else {
            return false;
        };
        let deleted = |side| *cells[d].of(side).value == SqlValue::Int(1);
        if self.mirrored().is_some() || deleted(Side::Local) == deleted(Side::Remote) {
            return false;
        }
        let (deleter, editor) = if deleted(Side::Local) {
            (Side::Local, Side::Remote)
        } else {
            (Side::Remote, Side::Local)
        };
        let edited = cells
            .iter()
            .enumerate()
            .any(|(k, cell)| k != d && cell.newer_on(editor));
        let keep = picks[d] == deleter && edited;
        if keep {
            picks[d] = editor;
        }
        keep
    }

    /// What taking `side` for `cell` stores here, if anything.
    fn write<'a>(&self, cell: &Cell<'a>, side: Side) -> Option<Write<'a>> {
        let (chosen, other) = match side {
            Side::Local => (cell.local, cell.remote),
            Side::Remote => (cell.remote, cell.local),
        };
        if chosen.same_write(other) {
            return None;
        }
        // Taken against a more recent write: written again, newer than both. A mirror copies
        // the clocks of its reference instead.
        let outdates = self.mirrored().is_none() && other.newer_than(chosen);
        if !outdates && side == Side::Local {
            return None;
        }
        let clock = if outdates {
            Clock {
                ts: other.clock.ts + 1,
                origin: None,
                ..*chosen.clock
            }
        } else {
            Clock {
                origin: Some(self.peer),
                ..*chosen.clock
            }
        };
        Some(Write {
            column: cell.column,
            value: chosen.value,
            clock,
        })
    }
}

/// Columns both sides know, with their index in the local and the remote rows. Names come
/// from the local schema: remote names never reach SQL.
fn common_columns<'a>(local: &'a [String], remote: &TableData) -> Vec<(usize, usize, &'a str)> {
    local
        .iter()
        .enumerate()
        .filter_map(|(li, c)| {
            let ri = remote.columns.iter().position(|r| r == c)?;
            Some((li, ri, c.as_str()))
        })
        .collect()
}

fn write_clock(tx: &Transaction, table: &str, row: Id, col: &str, clock: &Clock) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT OR REPLACE INTO _orgzr_clock (tbl, row_id, col, ts, device, seq, origin)
             VALUES (?1, ?2, ?3, ?4, ?5, {NEXT_SEQ}, ?6)"
        ),
        params![table, row, col, clock.ts, clock.device, clock.origin],
    )?;
    Ok(())
}

/// The most recent of some clocks: what the row itself is stamped with.
fn latest(clocks: impl Iterator<Item = Clock>) -> Option<Clock> {
    clocks.max_by_key(|c| (c.ts, c.device))
}

/// Inserts a row we do not have, with the peer's clocks. Returns its change for the user:
/// none if it arrives already deleted.
fn insert_row(
    tx: &Transaction,
    m: &Merger,
    table: &str,
    columns: &[(usize, usize, &str)],
    row: &RowData,
) -> Result<Option<Change>> {
    let stamp = latest(columns.iter().map(|(_, ri, _)| row.clocks[*ri]))
        .ok_or_else(|| CoreError::Snapshot(format!("table '{table}' has no columns")))?;
    let names: Vec<String> = columns.iter().map(|(_, _, c)| quote(c)).collect();
    let placeholders = (0..names.len() + 3)
        .map(|i| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let mut values = vec![
        Value::Text(row.id.to_string()),
        Value::Integer(stamp.ts),
        Value::Text(stamp.device.to_string()),
    ];
    values.extend(
        columns
            .iter()
            .map(|(_, ri, _)| from_sql_value(&row.values[*ri])),
    );
    tx.execute(
        &format!(
            "INSERT INTO {} (id, updated_at, device_id, {}) VALUES ({placeholders})",
            quote(table),
            names.join(", ")
        ),
        params_from_iter(values),
    )?;
    for (_, ri, col) in columns {
        let clock = Clock {
            origin: Some(m.peer),
            ..row.clocks[*ri]
        };
        write_clock(tx, table, row.id, col, &clock)?;
    }
    let deleted = columns
        .iter()
        .any(|(_, ri, col)| *col == DELETED && row.values[*ri] == SqlValue::Int(1));
    Ok((!deleted).then_some(Change::Added))
}

/// Stores the values taken for a row, then their clocks (over the ones the triggers wrote).
fn store(tx: &Transaction, table: &str, id: Id, writes: &[Write]) -> Result<()> {
    let Some(stamp) = latest(writes.iter().map(|w| w.clock)) else {
        return Ok(());
    };
    let sets = writes
        .iter()
        .enumerate()
        .map(|(i, w)| format!("{} = ?{}", quote(w.column), i + 4))
        .collect::<Vec<_>>()
        .join(", ");
    let mut values = vec![
        Value::Text(id.to_string()),
        Value::Integer(stamp.ts),
        Value::Text(stamp.device.to_string()),
    ];
    values.extend(writes.iter().map(|w| from_sql_value(w.value)));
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
    for w in writes {
        write_clock(tx, table, id, w.column, &w.clock)?;
    }
    Ok(())
}

/// What storing `writes` changes for the user of a row we had.
fn change_of(cells: &[Cell], writes: &[Write]) -> Option<Change> {
    let after = |cell: &Cell| {
        let written = writes.iter().find(|w| w.column == cell.column);
        written.map_or(cell.local.value, |w| w.value).clone()
    };
    let deleted = cells.iter().find(|c| c.column == DELETED);
    let was_alive = deleted.is_none_or(|c| *c.local.value != SqlValue::Int(1));
    let is_alive = deleted.is_none_or(|c| after(c) != SqlValue::Int(1));
    match (was_alive, is_alive) {
        (false, true) => Some(Change::Added),
        (true, false) => Some(Change::Removed),
        (true, true) if cells.iter().any(|c| after(c) != *c.local.value) => Some(Change::Updated),
        _ => None,
    }
}

/// Merges a row that both sides have.
fn merge_row(
    tx: &Transaction,
    m: &Merger,
    table: &str,
    id: Id,
    cells: &[Cell],
    report: &mut PlugReport,
) -> Result<Option<Change>> {
    let mut picks: Vec<Side> = cells
        .iter()
        .map(|cell| m.pick(cell, &mut report.conflicts))
        .collect();
    if m.keep_edited_row(cells, &mut picks) {
        report.resurrected += 1;
    }
    let mut writes = Vec::new();
    for (cell, side) in cells.iter().zip(picks) {
        let write = m.write(cell, side);
        report.updated += usize::from(write.is_some() && side == Side::Remote);
        writes.extend(write);
    }
    store(tx, table, id, &writes)?;
    Ok(change_of(cells, &writes))
}

fn check_shape(table: &str, columns: usize, row: &RowData) -> Result<()> {
    if row.values.len() != columns || row.clocks.len() != columns {
        return Err(CoreError::Snapshot(format!(
            "row {} of '{table}' has the wrong number of values",
            row.id
        )));
    }
    if row.clocks.iter().any(|c| !(0..=MAX_TS).contains(&c.ts)) {
        return Err(CoreError::Snapshot(format!(
            "row {} of '{table}' has a clock out of range",
            row.id
        )));
    }
    Ok(())
}

/// Mirroring the peer: rows it does not have are deleted here.
fn remove_missing(
    tx: &Transaction,
    me: Id,
    table: &str,
    local_rows: &BTreeMap<Id, RowData>,
    deleted: usize,
    remote: &TableData,
    report: &mut PlugReport,
) -> Result<()> {
    let remote_ids: HashSet<Id> = remote.rows.iter().map(|r| r.id).collect();
    for (id, row) in local_rows {
        if row.values[deleted] != SqlValue::Int(1) && !remote_ids.contains(id) {
            orgzr_kit::rows::tombstone(tx, table, *id, me)?;
            report.removed += 1;
            report.changes.push(RowChange {
                table: table.to_string(),
                id: *id,
                change: Change::Removed,
            });
        }
    }
    Ok(())
}

fn merge_table(
    tx: &Transaction,
    m: &Merger,
    table: &str,
    remote: &TableData,
    report: &mut PlugReport,
) -> Result<()> {
    if m.mirrored() == Some(Side::Local) {
        // We are the reference: the peer copies us, we take nothing.
        return Ok(());
    }
    let local_columns = data_columns(tx, table)?;
    // With different minor versions, only the common columns are exchanged.
    let columns = common_columns(&local_columns, remote);
    let local_rows: BTreeMap<Id, RowData> = load_table(tx, table, &local_columns)?
        .into_iter()
        .map(|r| (r.id, r))
        .collect();

    for row in &remote.rows {
        check_shape(table, remote.columns.len(), row)?;
        let change = match local_rows.get(&row.id) {
            None => {
                report.inserted += 1;
                insert_row(tx, m, table, &columns, row)?
            }
            Some(local) => {
                let cells: Vec<Cell> = columns
                    .iter()
                    .map(|&(li, ri, column)| Cell {
                        column,
                        local: Written {
                            value: &local.values[li],
                            clock: &local.clocks[li],
                        },
                        remote: Written {
                            value: &row.values[ri],
                            clock: &row.clocks[ri],
                        },
                    })
                    .collect();
                merge_row(tx, m, table, row.id, &cells, report)?
            }
        };
        report.changes.extend(change.map(|change| RowChange {
            table: table.to_string(),
            id: row.id,
            change,
        }));
    }

    let deleted = local_columns.iter().position(|c| c == DELETED);
    if let (Some(Side::Remote), Some(deleted)) = (m.mirrored(), deleted) {
        remove_missing(tx, m.me, table, &local_rows, deleted, remote, report)?;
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
                    let merger = Merger {
                        me,
                        peer: remote.device_id,
                        marks: marks_of(&tx, me, remote, plug_id)?,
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
                         VALUES (?1, ?2, -1, ?3, ?4)
                         ON CONFLICT (device_id, plug) DO UPDATE SET
                             remote_seq = ?3,
                             synced_at = ?4",
                        params![remote.device_id, plug_id, remote.seq, now_ms()],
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
