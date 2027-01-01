use rusqlite::{Connection, Transaction};

use crate::{Id, RowMeta};

/// What the core hands to a plug: database access and the identity of this device.
///
/// Holds the connection mutably so plugs can open transactions.
#[derive(Debug)]
pub struct PlugCtx<'a> {
    conn: &'a mut Connection,
    device_id: Id,
}

impl<'a> PlugCtx<'a> {
    pub fn new(conn: &'a mut Connection, device_id: Id) -> Self {
        Self { conn, device_id }
    }

    pub fn conn(&self) -> &Connection {
        self.conn
    }

    /// Starts a transaction; dropping it without `commit()` rolls back.
    pub fn transaction(&mut self) -> rusqlite::Result<Transaction<'_>> {
        self.conn.transaction()
    }

    pub fn device_id(&self) -> Id {
        self.device_id
    }

    /// Metadata for a row created now on this device.
    pub fn new_meta(&self) -> RowMeta {
        RowMeta::new(self.device_id)
    }
}
