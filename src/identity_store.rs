//! Where this installation's device identity lives
//!
//! jamuru has no account registration. The first time the app or the CLI
//! connects, it generates an Ed25519 key pair (see
//! [`crate::network::DeviceIdentity`]), stores the secret key in the config
//! directory, and reuses it from then on: the app and the CLI on one machine
//! are the same device, as they share `config.toml`.
//!
//! The identity lives in `device_identity.json`, deliberately separate from
//! `config.toml`: copying a settings file between machines must not clone a
//! device identifier.

use std::fs;
use std::path::{Path, PathBuf};

use data_encoding::BASE64;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::config::config_dir;
use crate::network::DeviceIdentity;

/// File name inside the config directory.
const IDENTITY_FILE_NAME: &str = "device_identity.json";

/// Schema version of [`StoredIdentity`], so a future key format can be told
/// apart from this one instead of being misread.
const IDENTITY_VERSION: u32 = 1;

/// On-disk form of a device identity.
#[derive(Debug, Serialize, Deserialize)]
struct StoredIdentity {
    version: u32,
    /// Base64-encoded 32-byte Ed25519 secret key.
    secret_key: String,
}

/// What went wrong reading the stored identity.
enum ReadError {
    /// The file could not be read at all (permissions, a failing disk, ...).
    /// The file may well hold a good key, so it must not be replaced.
    Io(String),
    /// The file was read but is not an identity this version understands.
    Unusable(String),
}

/// Loads the identity stored at `path`, generating and writing a new one if
/// there is none, or if the one there cannot be understood (damaged, or
/// written in an unsupported format version).
///
/// Separate from [`load_installation_identity`] so it can be unit-tested
/// against a temporary directory.
///
/// A corrupt or unsupported file is replaced rather than treated as a fatal
/// error: the alternative is an app that refuses to start, and the identity
/// is not a credential the user can restore by hand. A file that merely
/// cannot be *read* is different - the key inside may be fine, and replacing
/// it would silently turn this machine into another device - so that is an
/// error and the file is left alone.
pub fn load_or_create_at(path: &Path) -> Result<DeviceIdentity, String> {
    match read_identity(path) {
        Ok(Some(identity)) => return Ok(identity),
        Ok(None) => {}
        Err(ReadError::Io(e)) => {
            return Err(format!(
                "Could not read the device identity {:?}: {}",
                path, e
            ));
        }
        Err(ReadError::Unusable(e)) => warn!(
            "Discarding unusable device identity at {:?} and generating a new one: {}",
            path, e
        ),
    }

    let identity = DeviceIdentity::generate();
    write_identity(path, &identity)?;
    // Not the identifier itself: it is internal and this line
    // ends up in a log file users send to others.
    info!("Generated a new device identity");
    Ok(identity)
}

/// `Ok(None)` means "no identity stored yet".
fn read_identity(path: &Path) -> Result<Option<DeviceIdentity>, ReadError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // Not valid UTF-8 means the content is damaged, not that reading failed.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Err(ReadError::Unusable(format!("not text: {}", e)))
        }
        Err(e) => return Err(ReadError::Io(e.to_string())),
    };
    let unusable = ReadError::Unusable;
    let stored: StoredIdentity =
        serde_json::from_str(&content).map_err(|e| unusable(format!("parse failed: {}", e)))?;

    if stored.version != IDENTITY_VERSION {
        return Err(unusable(format!("unsupported version {}", stored.version)));
    }

    let bytes = BASE64
        .decode(stored.secret_key.as_bytes())
        .map_err(|e| unusable(format!("secret_key is not base64: {}", e)))?;
    let secret: [u8; 32] = bytes
        .try_into()
        .map_err(|_| unusable("secret_key is not 32 bytes".to_string()))?;

    Ok(Some(DeviceIdentity::from_secret_bytes(&secret)))
}

fn write_identity(path: &Path, identity: &DeviceIdentity) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create {:?}: {}", parent, e))?;
    }

    let stored = StoredIdentity {
        version: IDENTITY_VERSION,
        secret_key: BASE64.encode(&identity.secret_bytes()),
    };
    let json = serde_json::to_string_pretty(&stored)
        .map_err(|e| format!("Failed to serialize device identity: {}", e))?;

    // Written whole to a file only the owner can open, then moved into place: the key is never
    // readable by others, and the app and the CLI starting together never read half a file.
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    write_owner_only(&temp, json.as_bytes())
        .map_err(|e| format!("Failed to write {:?}: {}", temp, e))?;
    fs::rename(&temp, path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        format!("Failed to move {:?} to {:?}: {}", temp, path, e)
    })
}

/// Creates `path` readable and writable by the owner only (0600) and writes
/// `contents`. Windows has no equivalent mode bits - NTFS ACLs already limit
/// the app data directory to the user.
#[cfg(unix)]
fn write_owner_only(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(contents)
}

#[cfg(not(unix))]
fn write_owner_only(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    fs::write(path, contents)
}

fn identity_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join(IDENTITY_FILE_NAME))
}

/// This installation's identity: the stored one, or one generated and stored
/// now.
///
/// If the config directory can't be determined or written to, falls back to an
/// in-memory identity: an identifier that changes between launches is better
/// than refusing to connect.
pub fn load_installation_identity() -> DeviceIdentity {
    match identity_path() {
        Some(path) => load_or_create_at(&path).unwrap_or_else(|e| {
            warn!(
                "Could not persist a device identity ({}); using a temporary one for this session",
                e
            );
            DeviceIdentity::generate()
        }),
        None => {
            warn!("Could not determine the config directory; using a temporary device identity");
            DeviceIdentity::generate()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_first_launch_generates_and_persists_an_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);

        let identity = load_or_create_at(&path).unwrap();
        assert!(path.exists(), "the identity file should have been written");
        assert_eq!(identity.device_id().len(), crate::network::DEVICE_ID_LEN);
    }

    #[test]
    fn test_later_launches_reuse_the_same_device_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);

        let first = load_or_create_at(&path).unwrap();
        let second = load_or_create_at(&path).unwrap();
        let third = load_or_create_at(&path).unwrap();

        assert_eq!(first.device_id(), second.device_id());
        assert_eq!(first.device_id(), third.device_id());
        assert_eq!(first.secret_bytes(), second.secret_bytes());
    }

    #[test]
    fn test_separate_installations_get_separate_device_ids() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();

        let a = load_or_create_at(&dir_a.path().join(IDENTITY_FILE_NAME)).unwrap();
        let b = load_or_create_at(&dir_b.path().join(IDENTITY_FILE_NAME)).unwrap();

        assert_ne!(a.device_id(), b.device_id());
    }

    #[test]
    fn test_missing_parent_directory_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(IDENTITY_FILE_NAME);

        let first = load_or_create_at(&path).unwrap();
        assert!(path.exists());
        assert_eq!(
            load_or_create_at(&path).unwrap().device_id(),
            first.device_id()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_identity_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        load_or_create_at(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600, got {:o}", mode);
    }

    /// The key is written to a temporary file and moved into place, so a
    /// reader never sees half of it; nothing is left behind.
    #[test]
    fn test_writing_an_identity_leaves_only_the_identity_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        load_or_create_at(&path).unwrap();
        fs::write(&path, "corrupt").unwrap();
        load_or_create_at(&path).unwrap();

        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![IDENTITY_FILE_NAME.to_string()]);
    }

    #[test]
    fn test_corrupt_file_is_replaced_with_a_fresh_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        fs::write(&path, "this is not json").unwrap();

        let identity = load_or_create_at(&path).expect("a corrupt file must not be fatal");
        // The replacement is itself persisted, so the id is stable from here.
        assert_eq!(
            load_or_create_at(&path).unwrap().device_id(),
            identity.device_id()
        );
    }

    #[test]
    fn test_unknown_version_is_replaced_with_a_fresh_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        fs::write(
            &path,
            r#"{"version":999,"secret_key":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}"#,
        )
        .unwrap();

        let identity = load_or_create_at(&path).expect("an unknown version must not be fatal");
        let reread = load_or_create_at(&path).unwrap();
        assert_eq!(reread.device_id(), identity.device_id());
    }

    /// A key file that cannot be read (permissions) may still hold a good
    /// key: replacing it would silently make this machine a different device.
    #[cfg(unix)]
    #[test]
    fn test_unreadable_file_is_an_error_and_the_key_is_kept() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        let original = load_or_create_at(&path).unwrap();
        let before = fs::read_to_string(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_to_string(&path).is_ok() {
            // Running as a user that ignores file modes (root): nothing to test.
            return;
        }

        let result = load_or_create_at(&path);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(result.is_err(), "an unreadable key must not be replaced");
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(
            load_or_create_at(&path).unwrap().device_id(),
            original.device_id()
        );
    }

    #[test]
    fn test_file_that_is_not_text_is_replaced_with_a_fresh_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        fs::write(&path, [0xff, 0xfe, 0x00, 0x80]).unwrap();

        let identity = load_or_create_at(&path).expect("a damaged file must not be fatal");
        assert_eq!(
            load_or_create_at(&path).unwrap().device_id(),
            identity.device_id()
        );
    }

    #[test]
    fn test_wrong_length_secret_key_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        fs::write(&path, r#"{"version":1,"secret_key":"AAAA"}"#).unwrap();

        let identity = load_or_create_at(&path).expect("a short key must not be fatal");
        assert_eq!(identity.device_id().len(), crate::network::DEVICE_ID_LEN);
    }

    #[test]
    fn test_stored_file_is_json_with_a_version_and_base64_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_FILE_NAME);
        let identity = load_or_create_at(&path).unwrap();

        let stored: StoredIdentity =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored.version, IDENTITY_VERSION);
        assert_eq!(
            BASE64.decode(stored.secret_key.as_bytes()).unwrap(),
            identity.secret_bytes()
        );
    }
}
