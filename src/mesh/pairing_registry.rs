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
//! `XAVIER_DATA_DIR`, which is only the parent of the workspace dir. The
//! settings loader already resolves a relative `XAVIER_WORKSPACE_DIR` against
//! `XAVIER_DATA_DIR`, so the registry lives at
//! `<XAVIER_DATA_DIR>/<rel>/data/mesh/pairing-secrets.json`; only an empty
//! workspace dir falls back to `<XAVIER_DATA_DIR>/mesh/pairing-secrets.json`.
//!
//! - **Canonical** — the only file this module ever writes:
//!   `<f12_data_dir>/mesh/pairing-secrets.json`, created `0600` and replaced
//!   atomically.
//! - **Legacy** — read-only fallback kept for installs that minted with a
//!   release before #4237: `<XAVIER_CONFIG_DIR>/mesh_pairing_secrets.json`.
//!   While the canonical file is absent it is re-read on every load (a join
//!   before the first write must still redeem a pre-#4237 secret); the first
//!   canonical write copies its secrets there and renames it to
//!   `<name>.migrated`, after which it is never read or written again. A
//!   corrupt legacy file is not fatal: reading it is a migration step, so a
//!   failed read warns once and continues with the empty canonical registry.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};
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
    f12_data_dir_for(&PathBuf::from(
        crate::settings::XavierSettings::current()
            .memory
            .workspace_dir,
    ))
}

/// F12 mesh data directory for `workspace`, without reading the process env.
///
/// `xavier serve` mounts F12 on `f12_data_dir_for(&state.workspace_dir)`, so the
/// served root follows the CLI state the router was built with instead of
/// ambient settings (a test that builds the production router must not write
/// into the registry a packaged daemon reads).
///
/// An empty or relative `workspace` (an empty `XAVIER_WORKSPACE_DIR`, or a
/// config that blanks the key) would otherwise resolve to a `data` path relative
/// to the *process* cwd, which the CLI and the daemon do not share. Those values
/// are rejected in favour of the resolved data root.
pub fn f12_data_dir_for(workspace: &Path) -> PathBuf {
    if workspace.as_os_str().is_empty() || workspace.is_relative() {
        return crate::settings::serialization::resolve_data_dir();
    }
    workspace.join("data")
}

/// Canonical registry file for the current settings.
pub fn canonical_registry_path() -> PathBuf {
    registry_path_in(&f12_data_dir())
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
            "mesh pairing secrets are stored in the legacy config-dir file; reading it and \
             migrating to the data-dir registry on the next write. Re-mint pairing codes to stop \
             depending on the fallback."
        );
    });
}

/// A legacy file that cannot be read is a failed *migration*, not a failed
/// join: warn once and carry on with the canonical registry (#4237 review M1).
fn warn_legacy_unusable_once(legacy: &Path, canonical: &Path, cause: &anyhow::Error) {
    static WARNED: Once = Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            legacy = %legacy.display(),
            canonical = %canonical.display(),
            error = %cause,
            "mesh pairing secrets in the legacy config-dir file could not be read; ignoring the \
             migration source and continuing with the data-dir registry. Re-mint pairing codes to \
             recover."
        );
    });
}

/// Serializes the load → modify → save cycle inside this process, so a mint and
/// a consume cannot both read the registry and let the later write erase the
/// other's change. Both callers are synchronous, so the lock is never held
/// across an `.await`.
static REGISTRY_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn registry_write_lock() -> std::sync::MutexGuard<'static, ()> {
    REGISTRY_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
    /// Legacy file this registry was loaded from, retired after the first
    /// canonical write so a consumed secret cannot be replayed through it.
    legacy_source: Option<PathBuf>,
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

    /// Load `canonical`, or — when it does not exist — the legacy file, with
    /// every later write going to `canonical`.
    ///
    /// The legacy file is a migration source only: a canonical file that exists
    /// always wins, an unreadable canonical file is an error (it must not be
    /// shadowed by the legacy copy), and an unreadable or corrupt legacy file
    /// warns once and continues with the empty canonical registry.
    pub fn load_with_legacy(canonical: PathBuf, legacy: Option<PathBuf>) -> Result<Self> {
        // `exists()` reports `false` for EACCES, which would let the legacy file
        // shadow a canonical file this node cannot stat (#4237 review L2).
        match canonical.try_exists() {
            Ok(true) => return Self::load_from(canonical),
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!(
                    "Failed to stat the pairing secret registry file {}",
                    canonical.display()
                )))
            }
        }

        let Some(legacy) = legacy else {
            return Self::load_from(canonical);
        };
        match legacy.try_exists() {
            Ok(true) => {}
            Ok(false) => return Self::load_from(canonical),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Self::load_from(canonical)
            }
            Err(error) => {
                warn_legacy_unusable_once(&legacy, &canonical, &anyhow::Error::new(error));
                return Self::load_from(canonical);
            }
        }

        let mut registry = match Self::load_from(legacy.clone()) {
            Ok(registry) => registry,
            Err(error) => {
                warn_legacy_unusable_once(&legacy, &canonical, &error);
                return Self::load_from(canonical);
            }
        };
        warn_legacy_once(&legacy, &canonical);
        // Only the canonical path may be written (#4237): the first
        // register/consume persists every secret read from the legacy file
        // there, retires the legacy file, and the canonical file then wins on
        // every later load.
        registry.storage_path = canonical;
        registry.legacy_source = Some(legacy);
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
                legacy_source: None,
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
            legacy_source: None,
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
        let _write = registry_write_lock();
        let mut registry = Self::load_at_data_dir(data_dir)?;
        registry.register_secret(secret.to_string(), expires_at)
    }

    /// Mint into the canonical registry of `data_dir` *without* reading or
    /// retiring the legacy config-dir file.
    ///
    /// The CLI's no-daemon fallback uses this: the daemon may still be reading
    /// the pre-#4237 file (it is down only from the CLI's point of view), so a
    /// fallback mint must not rename it to `*.migrated` and strand the secrets
    /// the daemon still needs (#4237 review L2).
    pub fn mint_at_data_dir_without_legacy(
        data_dir: &Path,
        secret: &str,
        expires_at: u64,
    ) -> Result<()> {
        let _write = registry_write_lock();
        let mut registry = Self::load_from(registry_path_in(data_dir))?;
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
        self.retire_legacy_source();
        Ok(())
    }

    /// Retires the legacy config-dir file once its secrets live in the canonical
    /// registry (#4237 review L3): the renamed `*.migrated` file is never read
    /// again, so a secret consumed through the migration cannot be replayed.
    ///
    /// Idempotent and best-effort: the canonical write already landed, so a
    /// retirement failure only logs. A second save finds the file already gone.
    fn retire_legacy_source(&self) {
        let Some(legacy) = self.legacy_source.as_ref() else {
            return;
        };
        let retired = legacy.with_extension("json.migrated");
        match std::fs::rename(legacy, &retired) {
            Ok(()) => tracing::warn!(
                legacy = %legacy.display(),
                retired = %retired.display(),
                "migrated the legacy mesh pairing secrets into the data-dir registry and retired \
                 the legacy file"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                legacy = %legacy.display(),
                error = %error,
                "migrated the mesh pairing secrets but could not retire the legacy file; it stays \
                 unread while the canonical registry exists"
            ),
        }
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
        let _write = registry_write_lock();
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

    /// The pre-#4237 config-dir file stays readable (deprecation path), the
    /// first write migrates its contents to the canonical file only, and the
    /// legacy file is retired so a consumed secret cannot be replayed.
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
        let retired = legacy.with_extension("json.migrated");
        assert!(
            !legacy.exists() && retired.exists(),
            "the migrated legacy file must be retired as {}, not left readable",
            retired.display()
        );
        assert_eq!(
            std::fs::read(&retired).unwrap(),
            legacy_bytes,
            "retiring is a rename: the frozen copy must not be rewritten"
        );

        // The consumed secret was persisted as gone in the canonical file, and
        // neither the retired file nor a reload can redeem it again.
        let mut reloaded =
            PairingSecretRegistry::load_with_legacy(canonical, Some(legacy.clone())).unwrap();
        assert!(!reloaded.verify_and_remove(&secret).unwrap());
    }

    /// #4237 review M1: a corrupt legacy file is a failed migration, not a
    /// failed join. Loading and minting must both keep working.
    #[test]
    fn corrupt_legacy_file_does_not_block_load_or_mint() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = dir.path().join("data/mesh/pairing-secrets.json");
        let legacy = dir.path().join("config/mesh_pairing_secrets.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "{ this is not json").unwrap();

        let mut registry =
            PairingSecretRegistry::load_with_legacy(canonical.clone(), Some(legacy.clone()))
                .unwrap();
        let secret = fixture_secret("after-corrupt-legacy");
        registry
            .register_secret(secret.clone(), now_secs() + 600)
            .unwrap();

        assert!(
            canonical.exists(),
            "the write must still land on the canonical path"
        );
        let mut reloaded =
            PairingSecretRegistry::load_with_legacy(canonical, Some(legacy.clone())).unwrap();
        assert!(reloaded.verify_and_remove(&secret).unwrap());
        assert!(
            legacy.exists(),
            "an unreadable legacy file is left in place for the operator"
        );
    }

    /// #4237 review L2: a canonical registry this process cannot stat must be an
    /// error, not a silent fall back to the legacy file.
    #[cfg(unix)]
    #[test]
    fn unreadable_canonical_registry_is_not_shadowed_by_the_legacy_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        let canonical = locked.join("mesh/pairing-secrets.json");
        let legacy = dir.path().join("config/mesh_pairing_secrets.json");
        let secret = fixture_secret("shadow");
        let mut old = PairingSecretRegistry::load_from(legacy.clone()).unwrap();
        old.register_secret(secret.clone(), now_secs() + 600)
            .unwrap();

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root ignores the mode; only assert where the permission bits bind.
        let enforced = canonical.try_exists().is_err();
        let loaded =
            PairingSecretRegistry::load_with_legacy(canonical.clone(), Some(legacy.clone()));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();

        if enforced {
            let error = loaded
                .err()
                .expect("an unreadable canonical file must not fall back");
            assert!(
                error.to_string().contains("Failed to"),
                "the error must name the failed stat: {error}"
            );
        }
    }

    /// #4237 review L6: an empty or relative workspace dir must not turn the
    /// registry into a cwd-relative `data` path.
    #[test]
    fn data_dir_rejects_empty_and_relative_workspace_dir() {
        let _env = crate::settings::tests::TempEnv::new();
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("data-root");
        std::env::set_var("XAVIER_DATA_DIR", &data_root);

        std::env::set_var("XAVIER_WORKSPACE_DIR", "");
        let empty = f12_data_dir();
        assert!(
            empty.is_absolute(),
            "an empty workspace dir must not yield a relative data path: {}",
            empty.display()
        );

        std::env::set_var("XAVIER_WORKSPACE_DIR", "relative/workspace");
        let relative = f12_data_dir();
        assert!(
            relative.is_absolute(),
            "a relative workspace dir must not yield a relative data path: {}",
            relative.display()
        );

        std::env::set_var("XAVIER_WORKSPACE_DIR", tmp.path().join("workspace"));
        assert_eq!(f12_data_dir(), tmp.path().join("workspace/data"));
        assert_eq!(
            canonical_registry_path(),
            tmp.path().join("workspace/data/mesh/pairing-secrets.json")
        );

        // The pure helper behind `f12_data_dir`: the production router mounts
        // F12 on this call, so it must apply the same guard without the env.
        assert_eq!(f12_data_dir_for(Path::new("")), data_root);
        assert_eq!(f12_data_dir_for(Path::new("relative/workspace")), data_root);
        assert_eq!(
            f12_data_dir_for(&tmp.path().join("workspace")),
            tmp.path().join("workspace/data")
        );
    }

    /// #4237 review L2: the CLI's no-daemon fallback must not retire the shared
    /// legacy file, because the daemon it cannot reach may still need it.
    #[test]
    fn fallback_mint_does_not_retire_the_legacy_file() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let legacy = dir.path().join("config/mesh_pairing_secrets.json");
        let secret = fixture_secret("fallback-mint");
        let mut old = PairingSecretRegistry::load_from(legacy.clone()).unwrap();
        old.register_secret(fixture_secret("pre-4237"), now_secs() + 600)
            .unwrap();

        PairingSecretRegistry::mint_at_data_dir_without_legacy(
            &data_dir,
            &secret,
            now_secs() + 600,
        )
        .unwrap();

        assert!(
            legacy.exists(),
            "the fallback mint must leave the legacy file for the daemon"
        );
        assert!(!legacy.with_extension("json.migrated").exists());
        let mut canonical = PairingSecretRegistry::load_from(registry_path_in(&data_dir)).unwrap();
        assert!(canonical.verify_and_remove(&secret).unwrap());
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
