use std::fmt;

/// Semantic version of a plug.
///
/// Bump rules (they drive sync compatibility):
/// - patch: no schema change;
/// - minor: additive schema changes only (new tables, new nullable or defaulted columns);
/// - major: anything else.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

/// How two devices running different versions of the same plug can sync it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncCompat {
    /// Same schema: sync everything.
    Full,
    /// Same major, different minor: sync only the columns both sides know.
    CommonColumns,
    /// Different major: do not sync this plug.
    None,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Sync compatibility between this version and the version on another device.
    pub fn sync_compat(&self, other: &Version) -> SyncCompat {
        if self.major != other.major {
            SyncCompat::None
        } else if self.minor != other.minor {
            SyncCompat::CommonColumns
        } else {
            SyncCompat::Full
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_difference_is_full_sync() {
        let a = Version::new(1, 1, 3);
        let b = Version::new(1, 1, 4);
        assert_eq!(a.sync_compat(&b), SyncCompat::Full);
    }

    #[test]
    fn minor_difference_syncs_common_columns() {
        let a = Version::new(1, 1, 3);
        let b = Version::new(1, 2, 0);
        assert_eq!(a.sync_compat(&b), SyncCompat::CommonColumns);
        assert_eq!(b.sync_compat(&a), SyncCompat::CommonColumns);
    }

    #[test]
    fn major_difference_does_not_sync() {
        let a = Version::new(1, 1, 3);
        let b = Version::new(2, 0, 0);
        assert_eq!(a.sync_compat(&b), SyncCompat::None);
    }

    #[test]
    fn display() {
        assert_eq!(Version::new(1, 2, 3).to_string(), "1.2.3");
    }
}
