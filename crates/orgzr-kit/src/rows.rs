//! Helpers shared by plugs for rows that follow the sync column convention.
//!
//! `table` arguments are interpolated into SQL: pass only table names from code
//! constants, never user input.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Id, now_ms};

/// Why an ID given by a user could not be resolved.
#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error("'{0}' is not an ID (give at least its last 4 characters)")]
    Invalid(String),
    #[error("nothing matches '{0}'")]
    NotFound(String),
    #[error("'{0}' matches several items: give more characters")]
    Ambiguous(String),
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
}

/// Finds a live row from its full ID or the end of it (see [`Id::short`]).
pub fn resolve_id(conn: &Connection, table: &str, input: &str) -> Result<Id, LookupError> {
    let needle = input.trim().to_lowercase();
    if let Ok(id) = needle.parse::<Id>() {
        let live: Option<i64> = conn
            .query_row(
                &format!("SELECT 1 FROM {table} WHERE id = ?1 AND deleted = 0"),
                [id],
                |row| row.get(0),
            )
            .optional()?;
        return live
            .map(|_| id)
            .ok_or_else(|| LookupError::NotFound(input.to_string()));
    }
    // Hex only, so no LIKE wildcard can get in.
    if needle.len() < 4 || !needle.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(LookupError::Invalid(input.to_string()));
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM {table} WHERE deleted = 0 AND replace(id, '-', '') LIKE '%' || ?1"
    ))?;
    let matches: Vec<Id> = stmt
        .query_map([&needle], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    match matches.as_slice() {
        [id] => Ok(*id),
        [] => Err(LookupError::NotFound(input.to_string())),
        _ => Err(LookupError::Ambiguous(input.to_string())),
    }
}

/// Soft-deletes a row, recording the change (monotonic `updated_at`).
pub fn tombstone(conn: &Connection, table: &str, id: Id, device: Id) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "UPDATE {table} SET deleted = 1, updated_at = MAX(?2, updated_at + 1), device_id = ?3
             WHERE id = ?1"
        ),
        params![id, now_ms(), device],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE t (id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL,
                             device_id TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0)",
        )
        .unwrap();
        conn
    }

    fn insert(conn: &Connection) -> Id {
        let id = Id::new();
        conn.execute(
            "INSERT INTO t (id, updated_at, device_id) VALUES (?1, 0, 'd')",
            [id],
        )
        .unwrap();
        id
    }

    #[test]
    fn resolves_full_id_and_suffix() {
        let conn = db();
        let id = insert(&conn);
        assert_eq!(resolve_id(&conn, "t", &id.to_string()).unwrap(), id);
        assert_eq!(resolve_id(&conn, "t", &id.short()).unwrap(), id);
        assert_eq!(
            resolve_id(&conn, "t", &id.short().to_uppercase()).unwrap(),
            id
        );
    }

    #[test]
    fn rejects_invalid_unknown_and_deleted() {
        let conn = db();
        let id = insert(&conn);
        assert!(matches!(
            resolve_id(&conn, "t", "zz"),
            Err(LookupError::Invalid(_))
        ));
        assert!(matches!(
            resolve_id(&conn, "t", "abc"),
            Err(LookupError::Invalid(_))
        ));
        assert!(matches!(
            resolve_id(&conn, "t", "%_%_"),
            Err(LookupError::Invalid(_))
        ));
        tombstone(&conn, "t", id, Id::new()).unwrap();
        assert!(matches!(
            resolve_id(&conn, "t", &id.to_string()),
            Err(LookupError::NotFound(_))
        ));
        assert!(matches!(
            resolve_id(&conn, "t", &id.short()),
            Err(LookupError::NotFound(_))
        ));
    }

    #[test]
    fn short_suffix_shared_by_several_rows_is_ambiguous() {
        let conn = db();
        // Two IDs with the same ending.
        let a: Id = "01a21f43-95ac-724f-8812-36f41a74abcd".parse().unwrap();
        let b: Id = "01a21f43-95ac-724f-8812-36f41a75abcd".parse().unwrap();
        for id in [a, b] {
            conn.execute(
                "INSERT INTO t (id, updated_at, device_id) VALUES (?1, 0, 'd')",
                [id],
            )
            .unwrap();
        }
        assert!(matches!(
            resolve_id(&conn, "t", "abcd"),
            Err(LookupError::Ambiguous(_))
        ));
        assert_eq!(resolve_id(&conn, "t", "4abcd").unwrap(), a);
    }

    #[test]
    fn tombstone_moves_clock_forward() {
        let conn = db();
        let id = insert(&conn);
        conn.execute("UPDATE t SET updated_at = 9999999999999", [])
            .unwrap();
        tombstone(&conn, "t", id, Id::new()).unwrap();
        let (deleted, updated_at): (bool, i64) = conn
            .query_row("SELECT deleted, updated_at FROM t", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert!(deleted);
        assert_eq!(updated_at, 10_000_000_000_000);
    }
}
