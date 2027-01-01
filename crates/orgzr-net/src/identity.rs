use std::io::Write;
use std::path::{Path, PathBuf};

use iroh::SecretKey;

use crate::NetError;

/// Ed25519 key pair of this device; the public key is its iroh endpoint id.
pub struct Identity {
    secret: SecretKey,
}

impl Identity {
    pub fn generate() -> Identity {
        Identity {
            secret: SecretKey::generate(),
        }
    }

    /// Reads the key file, or creates it (32 raw bytes, mode 0600) if missing.
    pub fn load_or_create(path: &Path) -> Result<Identity, NetError> {
        let key_error = |reason: String| NetError::KeyFile {
            path: path.to_path_buf(),
            reason,
        };
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::create(path),
            Err(e) => return Err(key_error(e.to_string())),
        };
        let secret: [u8; 32] = bytes
            .try_into()
            .map_err(|_| key_error("expected 32 bytes".into()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path)?.permissions().mode();
            if mode & 0o077 != 0 {
                return Err(key_error(format!(
                    "permissions {:o} are too open, expected 600",
                    mode & 0o777
                )));
            }
        }
        Ok(Identity {
            secret: SecretKey::from_bytes(&secret),
        })
    }

    fn create(path: &Path) -> Result<Identity, NetError> {
        let id = Identity::generate();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)?.write_all(&id.secret.to_bytes())?;
        Ok(id)
    }

    pub fn public_key(&self) -> [u8; 32] {
        *self.secret.public().as_bytes()
    }

    pub(crate) fn secret(&self) -> SecretKey {
        self.secret.clone()
    }
}

/// `<db>.key`, next to the database (same rule as `orgzr_core::lock_path`).
pub fn key_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".key");
    PathBuf::from(name)
}
