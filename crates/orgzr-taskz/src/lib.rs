//! Taskz plug: household to-dos.

use orgzr_kit::rows::{self, LookupError, tombstone};
use orgzr_kit::rusqlite::{OptionalExtension, params};
use orgzr_kit::{Id, Manifest, Migration, Plug, PlugCtx, SyncPolicy, TableSpec, Version, now_ms};

const V1: &str = "
CREATE TABLE task (
    id         TEXT PRIMARY KEY NOT NULL,
    updated_at INTEGER NOT NULL,
    device_id  TEXT NOT NULL,
    deleted    INTEGER NOT NULL DEFAULT 0,
    title      TEXT NOT NULL,
    notes      TEXT,
    due        TEXT,    -- calendar date, 'YYYY-MM-DD'
    done       INTEGER NOT NULL DEFAULT 0,
    done_at    INTEGER  -- unix milliseconds
);
";

/// Marker type carrying the plug manifest.
pub struct TaskzPlug;

impl Plug for TaskzPlug {
    const MANIFEST: Manifest = Manifest {
        id: "taskz",
        version: Version::new(1, 0, 0),
        migrations: &[Migration {
            version: 1,
            introduced_in: Version::new(1, 0, 0),
            sql: V1,
        }],
        tables: &[TableSpec {
            name: "task",
            sync: SyncPolicy::Shared,
        }],
    };
}

#[derive(Debug, thiserror::Error)]
pub enum TaskzError {
    #[error("task {0} not found")]
    TaskNotFound(String),
    #[error(transparent)]
    Lookup(#[from] LookupError),
    #[error("{0}")]
    InvalidInput(String),
    #[error("database error: {0}")]
    Db(#[from] orgzr_kit::rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, TaskzError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: Id,
    pub title: String,
    pub notes: Option<String>,
    /// Calendar date, `YYYY-MM-DD`.
    pub due: Option<String>,
    pub done: bool,
    /// Unix milliseconds.
    pub done_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewTask {
    pub title: String,
    pub notes: Option<String>,
    /// `YYYY-MM-DD`.
    pub due: Option<String>,
}

impl NewTask {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Default::default()
        }
    }
}

/// Changes to a task. For `notes` and `due`, `Some(None)` clears the field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub notes: Option<Option<String>>,
    pub due: Option<Option<String>>,
}

/// Access to the tasks of this device's database.
pub struct Taskz<'a> {
    ctx: PlugCtx<'a>,
}

impl<'a> Taskz<'a> {
    pub fn new(ctx: PlugCtx<'a>) -> Self {
        Self { ctx }
    }

    pub fn add(&mut self, task: NewTask) -> Result<Task> {
        let title = clean_title(&task.title)?;
        let notes = clean_text(task.notes.as_deref());
        let due = task.due.as_deref().map(parse_date).transpose()?;
        let id = Id::new();
        self.ctx.conn().execute(
            "INSERT INTO task (id, updated_at, device_id, title, notes, due)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, now_ms(), self.ctx.device_id(), title, notes, due],
        )?;
        self.get(id)
    }

    pub fn get(&self, id: Id) -> Result<Task> {
        self.ctx
            .conn()
            .query_row(
                &format!("SELECT {COLUMNS} FROM task WHERE id = ?1 AND deleted = 0"),
                [id],
                read_task,
            )
            .optional()?
            .ok_or_else(|| TaskzError::TaskNotFound(id.short()))
    }

    /// Open tasks first (earliest due date first, undated last, then in order added),
    /// then done tasks (most recently done first).
    pub fn list(&self) -> Result<Vec<Task>> {
        let conn = self.ctx.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM task WHERE deleted = 0
             ORDER BY done,
                      CASE WHEN done = 0 THEN due IS NULL END,
                      CASE WHEN done = 0 THEN due END,
                      CASE WHEN done = 1 THEN done_at END DESC,
                      id"
        ))?;
        let tasks = stmt
            .query_map([], read_task)?
            .collect::<std::result::Result<_, _>>()?;
        Ok(tasks)
    }

    pub fn update(&mut self, id: Id, patch: TaskPatch) -> Result<Task> {
        self.get(id)?;
        let title = patch.title.as_deref().map(clean_title).transpose()?;
        let notes = patch.notes.map(|n| clean_text(n.as_deref()));
        let due = patch
            .due
            .map(|d| d.as_deref().map(parse_date).transpose())
            .transpose()?;
        if title.is_none() && notes.is_none() && due.is_none() {
            return self.get(id);
        }
        // ?N IS NULL picks "leave as is"; the flag columns pick "set (maybe to NULL)".
        self.ctx.conn().execute(
            "UPDATE task SET
                 title = COALESCE(?2, title),
                 notes = CASE WHEN ?3 THEN ?4 ELSE notes END,
                 due = CASE WHEN ?5 THEN ?6 ELSE due END,
                 updated_at = MAX(?7, updated_at + 1),
                 device_id = ?8
             WHERE id = ?1",
            params![
                id,
                title,
                notes.is_some(),
                notes.flatten(),
                due.is_some(),
                due.flatten(),
                now_ms(),
                self.ctx.device_id()
            ],
        )?;
        self.get(id)
    }

    /// Marks a task done (recording when) or open again. No-op if already in that state.
    pub fn set_done(&mut self, id: Id, done: bool) -> Result<Task> {
        self.get(id)?;
        let now = now_ms();
        self.ctx.conn().execute(
            "UPDATE task SET done = ?2,
                 done_at = CASE WHEN ?2 THEN ?3 ELSE NULL END,
                 updated_at = MAX(?3, updated_at + 1), device_id = ?4
             WHERE id = ?1 AND done != ?2",
            params![id, done, now, self.ctx.device_id()],
        )?;
        self.get(id)
    }

    pub fn remove(&mut self, id: Id) -> Result<Task> {
        let task = self.get(id)?;
        tombstone(self.ctx.conn(), "task", id, self.ctx.device_id())?;
        Ok(task)
    }

    /// Removes every done task; returns how many.
    pub fn clear_done(&mut self) -> Result<usize> {
        let device = self.ctx.device_id();
        let tx = self.ctx.transaction()?;
        let ids: Vec<Id> = {
            let mut stmt = tx.prepare("SELECT id FROM task WHERE deleted = 0 AND done = 1")?;
            stmt.query_map([], |row| row.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        for id in &ids {
            tombstone(&tx, "task", *id, device)?;
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// Finds a live task from the end of its ID or the full ID.
    pub fn resolve(&self, id_or_suffix: &str) -> Result<Id> {
        Ok(rows::resolve_id(self.ctx.conn(), "task", id_or_suffix)?)
    }
}

const COLUMNS: &str = "id, title, notes, due, done, done_at";

fn read_task(row: &orgzr_kit::rusqlite::Row) -> orgzr_kit::rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        notes: row.get(2)?,
        due: row.get(3)?,
        done: row.get(4)?,
        done_at: row.get(5)?,
    })
}

fn clean_title(title: &str) -> Result<String> {
    let title = title.trim();
    if title.is_empty() {
        return Err(TaskzError::InvalidInput("title cannot be empty".into()));
    }
    Ok(title.to_string())
}

fn clean_text(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)
}

/// Validates a `YYYY-MM-DD` calendar date and returns it normalized.
pub fn parse_date(s: &str) -> Result<String> {
    let invalid = || TaskzError::InvalidInput(format!("'{s}' is not a date (YYYY-MM-DD)"));
    let s = s.trim();
    let parts: Vec<&str> = s.split('-').collect();
    let [y, m, d] = parts.as_slice() else {
        return Err(invalid());
    };
    if y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return Err(invalid());
    }
    let digits = |p: &str| {
        p.parse::<u32>()
            .ok()
            .filter(|_| p.bytes().all(|b| b.is_ascii_digit()))
    };
    let (Some(year), Some(month), Some(day)) = (digits(y), digits(m), digits(d)) else {
        return Err(invalid());
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(invalid()),
    };
    if day == 0 || day > days_in_month {
        return Err(invalid());
    }
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use orgzr_kit::rusqlite::Connection;

    fn db() -> (Connection, Id) {
        let conn = Connection::open_in_memory().unwrap();
        for migration in TaskzPlug::MANIFEST.migrations {
            conn.execute_batch(migration.sql).unwrap();
        }
        (conn, Id::new())
    }

    fn task(title: &str, due: Option<&str>) -> NewTask {
        NewTask {
            due: due.map(String::from),
            ..NewTask::new(title)
        }
    }

    #[test]
    fn dates_are_validated() {
        assert_eq!(parse_date(" 2026-02-28 ").unwrap(), "2026-02-28");
        assert_eq!(parse_date("2028-02-29").unwrap(), "2028-02-29");
        for bad in [
            "2026-02-29",
            "1900-02-29",
            "2026-13-01",
            "2026-04-31",
            "2026-00-10",
            "2026-1-01",
            "26-01-01",
            "2026/01/01",
            "2026-01-+1",
            "tomorrow",
            "",
        ] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn add_cleans_and_validates() {
        let (mut conn, device) = db();
        let mut tasks = Taskz::new(PlugCtx::new(&mut conn, device));
        let t = tasks
            .add(NewTask {
                notes: Some("  ".into()),
                ..task("  Call the plumber ", Some("2026-12-01"))
            })
            .unwrap();
        assert_eq!(t.title, "Call the plumber");
        assert_eq!(t.notes, None);
        assert_eq!(t.due.as_deref(), Some("2026-12-01"));
        assert!(!t.done);
        assert!(matches!(
            tasks.add(task(" ", None)),
            Err(TaskzError::InvalidInput(_))
        ));
        assert!(matches!(
            tasks.add(task("x", Some("2026-02-30"))),
            Err(TaskzError::InvalidInput(_))
        ));
        assert_eq!(tasks.list().unwrap().len(), 1);
    }

    #[test]
    fn list_orders_by_due_then_done_last() {
        let (mut conn, device) = db();
        let mut tasks = Taskz::new(PlugCtx::new(&mut conn, device));
        tasks.add(task("undated", None)).unwrap();
        tasks.add(task("later", Some("2027-01-10"))).unwrap();
        let first_done = tasks.add(task("done first", None)).unwrap();
        tasks.add(task("sooner", Some("2026-12-24"))).unwrap();
        let second_done = tasks.add(task("done second", Some("2026-01-01"))).unwrap();
        tasks.set_done(first_done.id, true).unwrap();
        // done_at has millisecond resolution: make the order unambiguous.
        std::thread::sleep(std::time::Duration::from_millis(5));
        tasks.set_done(second_done.id, true).unwrap();

        let titles: Vec<String> = tasks.list().unwrap().into_iter().map(|t| t.title).collect();
        assert_eq!(
            titles,
            ["sooner", "later", "undated", "done second", "done first"]
        );
    }

    #[test]
    fn done_and_undo_record_time() {
        let (mut conn, device) = db();
        let mut tasks = Taskz::new(PlugCtx::new(&mut conn, device));
        let t = tasks.add(task("a", None)).unwrap();
        let done = tasks.set_done(t.id, true).unwrap();
        assert!(done.done);
        assert!(done.done_at.unwrap() > 0);
        // Already done: unchanged, same done_at.
        assert_eq!(tasks.set_done(t.id, true).unwrap(), done);
        let open = tasks.set_done(t.id, false).unwrap();
        assert!(!open.done);
        assert_eq!(open.done_at, None);
    }

    #[test]
    fn update_sets_keeps_and_clears_fields() {
        let (mut conn, device) = db();
        let mut tasks = Taskz::new(PlugCtx::new(&mut conn, device));
        let t = tasks
            .add(NewTask {
                notes: Some("ask for a quote".into()),
                ..task("Plumber", Some("2026-12-01"))
            })
            .unwrap();

        let renamed = tasks
            .update(
                t.id,
                TaskPatch {
                    title: Some("Call the plumber".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(renamed.title, "Call the plumber");
        assert_eq!(renamed.notes, t.notes);
        assert_eq!(renamed.due, t.due);

        let cleared = tasks
            .update(
                t.id,
                TaskPatch {
                    notes: Some(None),
                    due: Some(Some("2026-12-05".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(cleared.notes, None);
        assert_eq!(cleared.due.as_deref(), Some("2026-12-05"));

        let undated = tasks
            .update(
                t.id,
                TaskPatch {
                    due: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(undated.due, None);
        assert_eq!(undated.title, "Call the plumber");

        assert!(matches!(
            tasks.update(
                t.id,
                TaskPatch {
                    due: Some(Some("soon".into())),
                    ..Default::default()
                }
            ),
            Err(TaskzError::InvalidInput(_))
        ));
    }

    #[test]
    fn remove_and_clear_done_leave_tombstones() {
        let (mut conn, device) = db();
        {
            let mut tasks = Taskz::new(PlugCtx::new(&mut conn, device));
            let a = tasks.add(task("a", None)).unwrap();
            let b = tasks.add(task("b", None)).unwrap();
            tasks.add(task("c", None)).unwrap();
            tasks.remove(a.id).unwrap();
            assert!(matches!(tasks.get(a.id), Err(TaskzError::TaskNotFound(_))));
            tasks.set_done(b.id, true).unwrap();
            assert_eq!(tasks.clear_done().unwrap(), 1);
            assert_eq!(tasks.list().unwrap().len(), 1);
            assert!(tasks.resolve(&b.id.short()).is_err());
        }
        let tombstones: i64 = conn
            .query_row("SELECT COUNT(*) FROM task WHERE deleted = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(tombstones, 2);
    }
}
