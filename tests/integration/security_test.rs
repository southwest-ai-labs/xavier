//! Security Module Tests

#[cfg(test)]
mod security_tests {
    use xavier::security::{SecurityConfig, SecurityManager};

    #[test]
    fn test_security_manager_instantiation() {
        let _manager = SecurityManager::new();
        // Just verify it doesn't panic on creation
    }

    #[test]
    fn test_security_config_creation() {
        let config = SecurityConfig::new();

        assert!(config.enabled);
        assert_eq!(config.encryption_algorithm, "AES-256-GCM");
    }

    #[test]
    fn test_encode_decode() {
        let security = SecurityManager::new();

        let encoded = security.encode("secret data").expect("test assertion");
        assert_ne!(encoded, "secret data");
        assert!(encoded.starts_with("hex:"));

        let decoded = security.decode(&encoded).expect("test assertion");
        assert_eq!(decoded, "secret data");
    }

    #[test]
    fn test_hash_password() {
        let security = SecurityManager::new();

        let hash = security
            .hash_password("test_password")
            .expect("test assertion");
        assert!(security
            .verify_password("test_password", &hash)
            .expect("test assertion"));
        assert!(!security
            .verify_password("wrong_password", &hash)
            .expect("test assertion"));
    }

    #[test]
    fn test_generate_token() {
        // Token generation requires XAVIER_TOKEN_SECRET to be set
        std::env::set_var("XAVIER_TOKEN_SECRET", "test-secret-key-for-testing");

        struct TokenSecretRestore(Option<String>);
        impl Drop for TokenSecretRestore {
            fn drop(&mut self) {
                let mut settings = xavier::settings::GLOBAL_SETTINGS.write();
                settings.security.token_secret = self.0.take();
                std::env::remove_var("XAVIER_TOKEN_SECRET");
            }
        }

        let _restore = {
            let mut settings = xavier::settings::GLOBAL_SETTINGS.write();
            let old_secret = settings.security.token_secret.clone();
            settings.security.token_secret = Some("test-secret-key-for-testing".to_string());
            TokenSecretRestore(old_secret)
        };

        let security = SecurityManager::new();

        let token = security.generate_token("user123").expect("test assertion");
        assert!(!token.is_empty());

        let validated = security.validate_token(&token);
        assert!(validated.is_ok());
    }
}

#[cfg(test)]
mod secrets_tests {
    use tempfile::tempdir;
    use xavier::secrets::local_vault::LocalSecretsVault;

    const TEST_VAULT_KEY: [u8; 32] = [0x5Au8; 32];

    #[test]
    fn test_vault_creation_and_missing_key() {
        let dir = tempdir().expect("create temp vault dir");
        let vault = LocalSecretsVault::new(dir.path(), TEST_VAULT_KEY);

        assert!(vault.list().expect("list empty vault").is_empty());
        assert!(vault.get("nonexistent_key").is_err());
    }

    #[test]
    fn test_store_secret() {
        let dir = tempdir().expect("create temp vault dir");
        let vault = LocalSecretsVault::new(dir.path(), TEST_VAULT_KEY);

        vault
            .set("api_key", "secret_value")
            .expect("store secret in vault");

        let stored = vault.list().expect("list stored secrets");
        assert_eq!(stored, vec!["api_key".to_string()]);
        assert!(dir.path().join("api_key.enc").exists());
    }

    #[test]
    fn test_retrieve_secret() {
        let dir = tempdir().expect("create temp vault dir");
        let vault = LocalSecretsVault::new(dir.path(), TEST_VAULT_KEY);

        vault
            .set("test_key", "test_value")
            .expect("store secret in vault");

        let retrieved = vault.get("test_key").expect("retrieve secret from vault");
        assert_eq!(retrieved, "test_value");
    }

    #[test]
    fn test_delete_secret() {
        let dir = tempdir().expect("create temp vault dir");
        let vault = LocalSecretsVault::new(dir.path(), TEST_VAULT_KEY);

        vault
            .set("to_delete", "value")
            .expect("store secret in vault");
        vault.delete("to_delete").expect("delete secret from vault");

        assert!(vault.get("to_delete").is_err());
        assert!(vault.list().expect("list secrets after delete").is_empty());
    }

    #[test]
    fn test_secrets_encryption_at_rest() {
        let dir = tempdir().expect("create temp vault dir");
        let vault = LocalSecretsVault::new(dir.path(), TEST_VAULT_KEY);
        let plaintext = "synthetic-vault-plaintext-secret-value";

        vault
            .set("encrypted_key", plaintext)
            .expect("store secret in vault");

        let enc_path = dir.path().join("encrypted_key.enc");
        let raw_bytes = std::fs::read(&enc_path).expect("read encrypted secret file");
        assert!(!raw_bytes.is_empty());
        assert!(
            !raw_bytes
                .windows(plaintext.len())
                .any(|window| window == plaintext.as_bytes()),
            "encrypted .enc file must not contain plaintext secret bytes"
        );
        assert_eq!(
            vault.get("encrypted_key").expect("decrypt stored secret"),
            plaintext
        );
    }
}
