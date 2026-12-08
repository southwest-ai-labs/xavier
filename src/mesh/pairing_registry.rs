//! Pairing Secret Registry — Persistent storage for pending pairing secrets
//!
//! Stores secrets generated for node pairing to verify them during handshake.
//! Secrets are stored as a JSON map of secret -> metadata.
//!
//! # One canonical file (#4237)
//!
//! Minting a secret and consuming it must agree on a single path, otherwise a
//! minted secret can never be redeemed. [`mint`](PairingSecretRegistry::mint)
//! (the `xavier mesh pairing-code` command and the HTTP mint endpoint) and the
//! F12 join route both resolve [`registry_path_in`] over [`f12_data_dir`], the
//! directory `xavier serve` hands to `F12State` (`<memory.workspace_dir>/data`,
//! `~/.local/share/xavier/workspaces/data` by default) — *not* the bare
//! `XAVIER_DATA_DIR`, which is only the parent of the workspace dir.
//!
//! - **Canonical** — the only file this module ever writes:
//!   `<f12_data_dir>/mesh/pairing-secrets.json`, created `0600` and replaced
//!   atomically.
//! - **Legacy** — read-only fallback kept for installs that minted with a
//!   release before #4237: `<XAVIER_CONFIG_DIR>/mesh_pairing_secrets.json`.
//!   When it is the only file present it is read once (with a `tracing::warn!`
//!   that names the migration) and the next write lands in the canonical file,
//!   which then wins on every later load. It is never written again.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{SystemTime, UNIX_EPOCH};

/// Canonical registry file, relative to the F12 mesh data directory.
pub const REGISTRY_RELATIVE_PATH: &str = "mesh/pairing-secrets.json";

/// Legacy registry file, relative to a Xavier config directory. Read-only.
pub const LEGACY_FILE_NAME: &str = "mesh_pairing_secrets.json";

/// Canonical registry path for an F12 mesh data directory: the one path minting
/// and the join route both resolve.
pub fn registry_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(REGISTRY_RELATIVE_PATH)
}

/// F12 mesh data directory for the current settings.
///
/// This is the path `xavier serve` passes to `F12State`
/// (`state.workspace_dir.join("data")`, where `state.workspace_dir` is
/// `memory.workspace_dir`), so a separate CLI process mints into exactly the
/// directory the running server reads (#4237). Both sides resolve the same
/// settings file and the same `XAVIER_WORKSPACE_DIR` override.
pub fn f12_data_dir() -> PathBuf {
    PathBuf::from(
        crate::settings::XavierSettings::current()
            .memory
            .workspace_dir,
    )
    .join("data")
}

/// Legacy config-dir registry path, if a config directory is known.
pub fn legacy_registry_path() -> Option<PathBuf> {
    if let Ok(val) = std::env::var("XAVIER_CONFIG_DIR") {
        return Some(PathBuf::from(val).join(LEGACY_FILE_NAME));
    }
    dirs::config_dir().map(|dir| dir.join("xavier").join(LEGACY_FILE_NAME))
}

fn warn_legacy_once(legacy: &Path, canonical: &Path) {
    static WARNED: Once = Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            legacy = %legacy.display(),
            canonical = %canonical.display(),
            "mesh pairing secrets are stored in the legacy config-dir file; reading it once and \
             migrating to the data-dir registry on the next write. Re-mint pairing codes to stop \
             depending on the fallback."
        );
    });
}

fn hash_pairing_secret(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    crate::utils::crypto::hex_encode(&hasher.finalize())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingSecretMetadata {
    pub expires_at: u64,
    pub created_at: i64,
}

pub struct PairingSecretRegistry {
    secrets: HashMap<String, PairingSecretMetadata>,
    storage_path: PathBuf,
}

impl PairingSecretRegistry {
    /// Load the canonical registry of the current settings, keeping the legacy
    /// read fallback.
    pub fn load() -> Result<Self> {
        Self::load_at_data_dir(&f12_data_dir())
    }

    /// Load the canonical registry of `data_dir`.
    pub fn load_at_data_dir(data_dir: &Path) -> Result<Self> {
        Self::load_at_registry_path(registry_path_in(data_dir))
    }

    /// Load the canonical registry at `path`, keeping the legacy read fallback.
    pub fn load_at_registry_path(path: PathBuf) -> Result<Self> {
        Self::load_with_legacy(path, legacy_registry_path())
    }

    /// Load `canonical`, or — when it does not exist — `legacy` once, with every
    /// later write going to `canonical`.
    pub fn load_with_legacy(canonical: PathBuf, legacy: Option<PathBuf>) -> Result<Self> {
        if canonical.exists() {
            return Self::load_from(canonical);
        }
        let Some(legacy) = legacy.filter(|path| path.exists()) else {
            return Self::load_from(canonical);
        };

        warn_legacy_once(&legacy, &canonical);
        let mut registry = Self::load_from(legacy)?;
        // Only the canonical path may be written (#4237): the first
        // register/consume persists every secret read from the legacy file
        // there, and the canonical file then wins on every later load.
        registry.storage_path = canonical;
        Ok(registry)
    }

    /// Load from.
    pub fn load_from(storage_path: PathBuf) -> Result<Self> {
        if let Some(parent) = storage_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        if !storage_path.exists() {
            return Ok(Self {
                secrets: HashMap::new(),
                storage_path,
            });
        }

        let raw = std::fs::read_to_string(&storage_path).with_context(|| {
            format!(
                "Failed to read pairing secret registry file {}",
                storage_path.display()
            )
        })?;
        let secrets: HashMap<String, PairingSecretMetadata> = serde_json::from_str(&raw)
            .with_context(|| {
                format!(
                    "Failed to parse pairing secret registry JSON at {}",
                    storage_path.display()
                )
            })?;

        Ok(Self {
            secrets,
            storage_path,
        })
    }

    /// Mint `secret` into the canonical registry of the current settings.
    pub fn mint(secret: &str, expires_at: u64) -> Result<()> {
        Self::mint_at_data_dir(&f12_data_dir(), secret, expires_at)
    }

    /// Mint `secret` into the canonical registry of `data_dir`.
    ///
    /// `xavier mesh pairing-code`, the HTTP mint endpoint and the tests all go
    /// through here, so minting and joining cannot drift onto different files
    /// again (#4237).
    pub fn mint_at_data_dir(data_dir: &Path, secret: &str, expires_at: u64) -> Result<()> {
        let mut registry = Self::load_at_data_dir(data_dir)?;
        registry.register_secret(secret.to_string(), expires_at)
    }

    /// Save using a private 0600 file and atomic rename.
    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.storage_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&self.secrets)?;
        let temp_path = self
            .storage_path
            .with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
        crate::keystore::create_private_file_new(&temp_path, json.as_bytes())
            .context("Failed to write temporary pairing secret registry file")?;
        std::fs::rename(&temp_path, &self.storage_path)
            .context("Failed to replace pairing secret registry file")?;
        Ok(())
    }

    /// Register secret.
    pub fn register_secret(&mut self, secret: String, expires_at: u64) -> Result<()> {
        let key = hash_pairing_secret(&secret);
        self.secrets.insert(
            key,
            PairingSecretMetadata {
                expires_at,
                created_at: jiff::Timestamp::now().as_second(),
            },
        );
        self.save()
    }

    /// Verify and remove.
    pub fn verify_and_remove(&mut self, secret: &str) -> Result<bool> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let hashed = hash_pairing_secret(secret);
        let key = if self.secrets.contains_key(&hashed) {
            Some(hashed)
        } else if self.secrets.contains_key(secret) {
            Some(secret.to_string())
        } else {
            None
        };

        if let Some(k) = key {
            if let Some(metadata) = self.secrets.remove(&k) {
                self.save()?;
                return Ok(metadata.expires_at >= now);
            }
        }
        Ok(false)
    }

    /// Cleanup expired.
    pub fn cleanup_expired(&mut self) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let initial_len = self.secrets.len();
        self.secrets.retain(|_, meta| meta.expires_at >= now);

        if self.secrets.len() < initial_len {
            self.save()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// Test fixture value: a pairing secret that must never look like a real
    /// credential, so secret scanners have nothing to flag.
    fn fixture_secret(tag: &str) -> String {
        format!("pairing-fixture-{tag}")
    }

    #[cfg(unix)]
    fn file_mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn test_pairing_registry_permissions_and_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pairing.json");
        let mut reg = PairingSecretRegistry::load_from(path.clone()).unwrap();
        let secret = "secret-token-xyz-123".to_string();
        reg.register_secret(secret.clone(), 9_999_999_999).unwrap();

        #[cfg(unix)]
        {
            assert_eq!(
                file_mode(&path),
                0o600,
                "pairing secret registry file must be mode 0600"
            );
        }

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            !content.contains(&secret),
            "pairing secret must not be stored in plaintext"
        );

        assert!(reg.verify_and_remove(&secret).unwrap());
        assert!(!reg.verify_and_remove(&secret).unwrap());
    }

    /// #4237: minting and the join loader must resolve one canonical path, so a
    /// secret minted by the helper the CLI and the HTTP endpoint use is
    /// redeemable by the join route.
    #[test]
    fn minted_secret_is_redeemable_through_the_join_loader() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let secret = fixture_secret("minted");

        PairingSecretRegistry::mint_at_data_dir(&data_dir, &secret, now_secs() + 600).unwrap();

        let canonical = registry_path_in(&data_dir);
        assert_eq!(canonical, data_dir.join("mesh/pairing-secrets.json"));
        assert!(
            canonical.exists(),
            "minting must write <data_dir>/mesh/pairing-secrets.json"
        );
        #[cfg(unix)]
        assert_eq!(file_mode(&canonical), 0o600);

        // The loader the F12 join route uses for the same data dir.
        let mut join_registry = PairingSecretRegistry::load_at_data_dir(&data_dir).unwrap();
        assert!(join_registry.verify_and_remove(&secret).unwrap());
        // Single use: the consuming side persisted the removal to the canonical
        // file, so a fresh join loader cannot redeem it again.
        let mut reloaded = PairingSecretRegistry::load_at_data_dir(&data_dir).unwrap();
        assert!(!reloaded.verify_and_remove(&secret).unwrap());
    }

    /// The pre-#4237 config-dir file stays readable (deprecation path), and the
    /// first write migrates its contents to the canonical file only.
    #[test]
    fn legacy_config_dir_file_stays_redeemable_and_migrates_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = dir.path().join("data/mesh/pairing-secrets.json");
        let legacy = dir.path().join("config/mesh_pairing_secrets.json");
        let secret = fixture_secret("legacy");

        // An install minted by a release before #4237.
        let mut old = PairingSecretRegistry::load_from(legacy.clone()).unwrap();
        old.register_secret(secret.clone(), now_secs() + 600)
            .unwrap();
        let legacy_bytes = std::fs::read(&legacy).unwrap();
        assert!(!canonical.exists());

        let mut join_registry =
            PairingSecretRegistry::load_with_legacy(canonical.clone(), Some(legacy.clone()))
                .unwrap();
        assert!(join_registry.verify_and_remove(&secret).unwrap());

        assert!(
            canonical.exists(),
            "the first write must land on the canonical path"
        );
        assert_eq!(
            std::fs::read(&legacy).unwrap(),
            legacy_bytes,
            "the legacy file is read-only for this module"
        );

        // The consumed secret was persisted as gone in the canonical file, and
        // the legacy fallback is not consulted once that file exists.
        let mut reloaded =
            PairingSecretRegistry::load_with_legacy(canonical, Some(legacy)).unwrap();
        assert!(!reloaded.verify_and_remove(&secret).unwrap());
    }

    /// Minting never writes the legacy config-dir path.
    #[test]
    fn minting_never_writes_the_legacy_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let global_legacy = legacy_registry_path();
        let before = global_legacy
            .as_ref()
            .and_then(|path| std::fs::read(path).ok());

        PairingSecretRegistry::mint_at_data_dir(
            &data_dir,
            &fixture_secret("once"),
            now_secs() + 600,
        )
        .unwrap();

        let after = global_legacy
            .as_ref()
            .and_then(|path| std::fs::read(path).ok());
        assert_eq!(
            before, after,
            "minting must not write the legacy config-dir registry"
        );
        assert!(registry_path_in(&data_dir).exists());
    }
}
