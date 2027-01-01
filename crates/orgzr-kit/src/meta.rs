use std::time::{SystemTime, UNIX_EPOCH};

use crate::Id;

/// Columns every plug table must have, so rows can be synced between devices.
///
/// Expected definition in migrations:
/// ```sql
/// id         TEXT PRIMARY KEY NOT NULL,
/// updated_at INTEGER NOT NULL,          -- unix time, milliseconds
/// device_id  TEXT NOT NULL,             -- device that made the last change
/// deleted    INTEGER NOT NULL DEFAULT 0 -- soft delete (tombstone)
/// ```
pub const META_COLUMNS: [&str; 4] = ["id", "updated_at", "device_id", "deleted"];

/// Sync metadata carried by every row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowMeta {
    pub id: Id,
    pub updated_at: i64,
    pub device_id: Id,
    pub deleted: bool,
}

impl RowMeta {
    /// Metadata for a row created now on `device_id`.
    pub fn new(device_id: Id) -> Self {
        Self {
            id: Id::new(),
            updated_at: now_ms(),
            device_id,
            deleted: false,
        }
    }

    /// Records a change made now on `device_id`.
    ///
    /// `updated_at` always moves forward, even if the clock went back or two changes
    /// land in the same millisecond, so the latest edit wins during sync.
    pub fn touch(&mut self, device_id: Id) {
        self.updated_at = now_ms().max(self.updated_at + 1);
        self.device_id = device_id;
    }

    /// Marks the row as deleted (tombstone), recording the change.
    pub fn mark_deleted(&mut self, device_id: Id) {
        self.deleted = true;
        self.touch(device_id);
    }
}

/// Current unix time in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_row_is_alive_and_owned_by_device() {
        let device = Id::new();
        let meta = RowMeta::new(device);
        assert_eq!(meta.device_id, device);
        assert!(!meta.deleted);
        assert!(meta.updated_at > 0);
    }

    #[test]
    fn touch_always_moves_forward() {
        let device = Id::new();
        let mut meta = RowMeta::new(device);
        meta.updated_at = now_ms() + 60_000; // clock went back since last change
        let before = meta.updated_at;
        meta.touch(device);
        assert!(meta.updated_at > before);
    }

    #[test]
    fn mark_deleted_records_the_change() {
        let mut meta = RowMeta::new(Id::new());
        let other_device = Id::new();
        meta.mark_deleted(other_device);
        assert!(meta.deleted);
        assert_eq!(meta.device_id, other_device);
    }
}
