//! Shared contract between the orgzr core and its plugs.
//!
//! Plugs depend on this crate (not on `orgzr-core`) to declare their manifest and to get
//! the types they share with the core: IDs, versions, sync metadata and the plug context.

mod context;
mod id;
mod meta;
mod plug;
pub mod rows;
mod version;

pub use context::PlugCtx;
pub use id::Id;
pub use meta::{META_COLUMNS, RowMeta, now_ms};
pub use plug::{Manifest, Migration, Plug, SyncPolicy, TableSpec};
pub use version::{SyncCompat, Version};

/// Re-exported so plugs and the core always use the same SQLite bindings.
pub use rusqlite;
