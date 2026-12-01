//! Environment hygiene for processes the daemon spawns.
//!
//! The daemon runs with its own credentials in the environment. Commands it
//! launches on behalf of agents or tasks must not inherit them.

use std::ffi::OsString;

/// Whether an environment variable name holds a credential the daemon owns.
///
/// Covers every `XAVIER_*` token, secret, key or password and any provider
/// `*_API_KEY`. Tool credentials such as `GITHUB_TOKEN` are left alone: the
/// tools a task runs may need them.
pub fn is_daemon_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let secret_suffix = ["TOKEN", "SECRET", "KEY", "PASSWORD", "PASSPHRASE"]
        .iter()
        .any(|suffix| upper.ends_with(suffix));
    (upper.starts_with("XAVIER_") && secret_suffix) || upper.ends_with("_API_KEY")
}

/// Names of the current process's credential variables, for `env_remove`.
pub fn daemon_secret_env_names() -> Vec<OsString> {
    std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| name.to_str().is_some_and(is_daemon_secret))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_daemon_credentials() {
        for name in [
            "XAVIER_TOKEN",
            "XAVIER_JWT_SECRET",
            "XAVIER_API_KEY",
            "OPENAI_API_KEY",
            "XAVIER_CLOUD_BACKUP_PASSPHRASE",
        ] {
            assert!(is_daemon_secret(name), "{name}");
        }
        for name in [
            "PATH",
            "HOME",
            "XAVIER_PORT",
            "GITHUB_TOKEN",
            "XAVIER_DATA_DIR",
        ] {
            assert!(!is_daemon_secret(name), "{name}");
        }
    }
}
