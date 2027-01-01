#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("database error: {0}")]
    Db(#[from] orgzr_kit::rusqlite::Error),

    #[error("invalid device name: {0}")]
    InvalidName(String),

    #[error("invalid manifest for plug '{plug}': {reason}")]
    InvalidManifest { plug: &'static str, reason: String },

    #[error("migration {version} of plug '{plug}' failed: {source}")]
    Migration {
        plug: &'static str,
        version: u32,
        source: orgzr_kit::rusqlite::Error,
    },

    #[error("migration {version} of plug '{plug}' contains transaction control (BEGIN/COMMIT/...)")]
    TransactionControlInMigration { plug: &'static str, version: u32 },

    #[error("migration {version} of plug '{plug}' breaks a foreign key in table '{table}'")]
    ForeignKeyViolation {
        plug: &'static str,
        version: u32,
        table: String,
    },

    #[error(
        "database was migrated by plug '{plug}' {db_version} but this app has {app_version}: \
         update the app"
    )]
    DatabaseTooNew {
        plug: &'static str,
        /// `None` for a database migrated before plug versions were recorded.
        db_version: VersionLabel,
        app_version: orgzr_kit::Version,
    },

    #[error("migration {version} of plug '{plug}' is not allowed: {reason}: {statement}")]
    ForbiddenStatement {
        plug: &'static str,
        version: u32,
        reason: &'static str,
        statement: String,
    },

    #[error("table '{table}' of plug '{plug}' is missing sync column '{column}'")]
    MissingMetaColumn {
        plug: &'static str,
        table: &'static str,
        column: &'static str,
    },

    #[error(transparent)]
    Mealz(#[from] orgzr_mealz::MealzError),

    #[error(transparent)]
    Shopz(#[from] orgzr_shopz::ShopzError),

    #[error(transparent)]
    Taskz(#[from] orgzr_taskz::TaskzError),

    #[error("orgzr is already open (lock held on {}): close it first", lock.display())]
    AlreadyOpen { lock: std::path::PathBuf },

    #[error("cannot use lock file {}: {source}", lock.display())]
    Lock {
        lock: std::path::PathBuf,
        source: std::io::Error,
    },

    #[error(
        "plug '{plug}' needs a migration but the database is read-only (the app is open): \
         close the app and retry"
    )]
    ReadOnlyNeedsMigration { plug: &'static str },

    #[error("cannot find a data directory for the database")]
    NoDataDir,

    #[error("cannot create data directory {}: {source}", dir.display())]
    DataDir {
        dir: std::path::PathBuf,
        source: std::io::Error,
    },

    #[error("invalid sync snapshot: {0}")]
    Snapshot(String),

    #[error("the database is open read-only (the app is running): close the app to sync")]
    ReadOnly,

    #[error("stored device id is invalid: {0}")]
    InvalidDeviceId(String),
}

pub type Result<T> = std::result::Result<T, CoreError>;

/// Displays an optional version ("unknown version" when absent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionLabel(pub Option<orgzr_kit::Version>);

impl std::fmt::Display for VersionLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(v) => v.fmt(f),
            None => f.write_str("an unknown version"),
        }
    }
}
