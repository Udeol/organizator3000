//! AC-1..AC-6: identity key file and core storage of the device name and trusted peers.

mod common;

use std::os::unix::fs::PermissionsExt;

use orgzr_core::kit::Id;
use orgzr_core::{Core, TrustedPeer};
use orgzr_net::{Identity, NetError, key_path};

fn peer(id: Id, name: &str, key: u8) -> TrustedPeer {
    TrustedPeer {
        device_id: id,
        name: name.to_string(),
        public_key: [key; 32],
        paired_at: 1_700_000_000_000,
    }
}

fn key_error(result: Result<Identity, NetError>) -> (String, std::path::PathBuf) {
    match common::err_of(result) {
        NetError::KeyFile { path, reason } => (reason, path),
        other => panic!("expected KeyFile, got {other:?}"),
    }
}

#[test]
fn ac_1_key_file_created_32_bytes_mode_0600_and_stable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device.key");
    let first = Identity::load_or_create(&path).unwrap_or_else(|e| panic!("create: {e:?}"));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len(), 32);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let second = Identity::load_or_create(&path).unwrap_or_else(|e| panic!("reload: {e:?}"));
    assert_eq!(first.public_key(), second.public_key());
    assert_ne!(first.public_key(), [0u8; 32]);
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "file must not change");
}

#[test]
fn ac_1_key_path_is_next_to_the_database() {
    let path = key_path(std::path::Path::new("/some/dir/orgzr.db"));
    assert_eq!(path, std::path::PathBuf::from("/some/dir/orgzr.db.key"));
}

#[test]
fn ac_2_wrong_size_key_file_is_an_error_and_untouched() {
    for size in [0usize, 31, 33, 64] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");
        let content = vec![7u8; size];
        std::fs::write(&path, &content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (_, err_path) = key_error(Identity::load_or_create(&path));
        assert_eq!(err_path, path);
        assert_eq!(std::fs::read(&path).unwrap(), content, "size {size}");
    }
}

#[test]
fn ac_3_key_file_open_to_group_or_others_is_refused() {
    for mode in [0o644u32, 0o640, 0o604, 0o660] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");
        std::fs::write(&path, [9u8; 32]).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let (reason, _) = key_error(Identity::load_or_create(&path));
        assert!(
            reason.to_lowercase().contains("permission"),
            "mode {mode:o}: reason was {reason:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), vec![9u8; 32]);
        let after = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(after & 0o777, mode, "permissions must not be changed");
    }
}

#[test]
fn ac_4_device_name_is_trimmed_and_validated() {
    let mut core = Core::open_in_memory().unwrap();
    assert_eq!(core.device_name().unwrap(), None);
    core.set_device_name("  Kitchen phone ").unwrap();
    assert_eq!(
        core.device_name().unwrap().as_deref(),
        Some("Kitchen phone")
    );

    let bad = [
        String::new(),
        "   ".to_string(),
        "a".repeat(64),
        "é".repeat(32), // 64 bytes
        "bad\nname".to_string(),
        "tab\tname".to_string(),
        "nul\0name".to_string(),
    ];
    for name in bad {
        let err = core.set_device_name(&name).unwrap_err();
        assert!(
            format!("{err:?}").contains("InvalidName"),
            "{name:?} gave {err:?}"
        );
        assert_eq!(
            core.device_name().unwrap().as_deref(),
            Some("Kitchen phone"),
            "name changed after rejecting {name:?}"
        );
    }
}

#[test]
fn ac_4_device_name_accepts_63_bytes_and_1_byte() {
    let mut core = Core::open_in_memory().unwrap();
    core.set_device_name(&"a".repeat(63)).unwrap();
    assert_eq!(core.device_name().unwrap().unwrap().len(), 63);
    core.set_device_name("x").unwrap();
    assert_eq!(core.device_name().unwrap().as_deref(), Some("x"));
}

#[test]
fn ac_5_trust_peer_replaces_same_device_id_and_remove_peer_reports() {
    let mut core = Core::open_in_memory().unwrap();
    let id = Id::new();
    let other = Id::new();
    core.trust_peer(&peer(id, "Old name", 1)).unwrap();
    core.trust_peer(&peer(other, "Other", 3)).unwrap();
    let replacement = peer(id, "New name", 2);
    core.trust_peer(&replacement).unwrap();

    let peers = core.trusted_peers().unwrap();
    assert_eq!(peers.len(), 2);
    let same: Vec<_> = peers.iter().filter(|p| p.device_id == id).collect();
    assert_eq!(same.len(), 1);
    assert_eq!(*same[0], replacement);

    assert!(core.remove_peer(id).unwrap());
    assert!(!core.remove_peer(id).unwrap());
    let left = core.trusted_peers().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].device_id, other);
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        for _ in chunk.len()..3 {
            out.push('=');
        }
    }
    out
}

#[test]
fn ac_6_snapshot_and_database_do_not_leak_keys_or_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    let key_file = key_path(&db);
    let identity = Identity::load_or_create(&key_file).unwrap();
    let private = std::fs::read(&key_file).unwrap();
    assert_eq!(private.len(), 32);

    let peer_key = [0xABu8; 32];
    let name = "Secret kitchen name";
    {
        let mut core = Core::open(&db).unwrap();
        core.set_device_name(name).unwrap();
        core.trust_peer(&peer(Id::new(), "Bob", 0xAB)).unwrap();
        core.shopz()
            .add(orgzr_core::shopz::NewItem::new("milk", None))
            .unwrap();
        let json = core.export(&[]).unwrap().to_json().unwrap();
        assert!(json.contains("milk"), "snapshot should carry shared data");
        assert!(!json.contains(name));
        assert!(!json.contains(&"ab".repeat(32)));
        assert!(!json.contains(&"AB".repeat(32)));
        let decimal = vec!["171"; 32].join(",");
        assert!(!json.contains(&decimal));
        assert!(!json.contains(&base64(&peer_key)));
        assert!(!json.contains("Bob"));
    }
    let mut db_bytes = std::fs::read(&db).unwrap();
    let wal = dir.path().join("a.db-wal");
    if wal.exists() {
        db_bytes.extend(std::fs::read(wal).unwrap());
    }
    let contains = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    assert!(
        contains(&db_bytes, &peer_key),
        "sanity: the trusted peer's public key is stored in the database"
    );
    assert!(
        !contains(&db_bytes, &private),
        "the private key must never be in the database"
    );
    let _ = identity;
}
