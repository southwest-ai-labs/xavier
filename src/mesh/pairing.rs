use crate::mesh::node::NodeId;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCodeData {
    pub node_id: NodeId,
    pub endpoint: String,
    pub public_key_hex: String,
    pub secret: String,
    pub expires_at: u64,
}

/// Generate pairing code.
///
/// The returned secret must be persisted with
/// [`PairingSecretRegistry::mint`](crate::mesh::pairing_registry::PairingSecretRegistry::mint)
/// so the node that verifies the join reads it from the canonical registry
/// (#4237).
pub fn generate_pairing_code(
    node_id: NodeId,
    endpoint: String,
    public_key_hex: String,
) -> (String, String) {
    let secret = uuid::Uuid::new_v4().to_string();
    let expires_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600; // 1 hour

    let data = PairingCodeData {
        node_id,
        endpoint,
        public_key_hex,
        secret: secret.clone(),
        expires_at,
    };

    let json = serde_json::to_string(&data).unwrap();
    (crate::crypto::base64_encode(json), secret)
}

/// Decode pairing code.
pub fn decode_pairing_code(code: &str) -> Result<PairingCodeData> {
    let decoded = crate::crypto::base64_decode(code)
        .ok_or_else(|| anyhow::anyhow!("Failed to decode base64 pairing code"))?;
    let data: PairingCodeData =
        serde_json::from_slice(&decoded).context("Failed to parse pairing code JSON")?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    if data.expires_at < now {
        anyhow::bail!("Pairing code has expired");
    }

    Ok(data)
}

/// Verify and consume a pairing JoinDecision against a PairingSecretRegistry.
pub fn verify_join_decision(
    decision: &crate::mesh::join::JoinDecision,
    secret: &str,
    registry: &mut crate::mesh::pairing_registry::PairingSecretRegistry,
) -> Result<()> {
    if !decision.approved {
        let reason = decision
            .reason
            .as_deref()
            .unwrap_or("Join decision was not approved");
        anyhow::bail!("Join decision rejected: {}", reason);
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    if decision.is_expired(now) {
        anyhow::bail!("Join decision has expired");
    }

    let valid = registry
        .verify_and_remove(secret)
        .context("Failed to verify pairing secret in registry")?;

    if !valid {
        anyhow::bail!("Invalid or expired pairing secret");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pairing_code_roundtrip() {
        let node_id = NodeId("xv1-testnode".to_string());
        let (code, secret) = generate_pairing_code(
            node_id.clone(),
            "http://localhost:8006".to_string(),
            "aabbccdd".to_string(),
        );

        assert!(!code.is_empty());
        assert_eq!(secret.len(), 36); // UUID length

        let decoded = decode_pairing_code(&code).unwrap();
        assert_eq!(decoded.node_id, node_id);
        assert_eq!(decoded.endpoint, "http://localhost:8006");
        assert_eq!(decoded.public_key_hex, "aabbccdd");
        assert_eq!(decoded.secret, secret);
        assert!(decoded.expires_at > 0);
    }

    #[test]
    fn test_pairing_code_expiration() {
        let data = PairingCodeData {
            node_id: NodeId("test".to_string()),
            endpoint: "test".to_string(),
            public_key_hex: "test".to_string(),
            secret: "test".to_string(),
            expires_at: 1000, // Long ago
        };

        let json = serde_json::to_string(&data).unwrap();
        let code = crate::crypto::base64_encode(json);

        let result = decode_pairing_code(&code);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().to_string(), "Pairing code has expired");
    }

    #[test]
    fn test_verify_join_decision_valid() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage_path = temp_dir.path().join("secrets.json");
        let mut registry =
            crate::mesh::pairing_registry::PairingSecretRegistry::load_from(storage_path).unwrap();

        let secret = "valid-secret-123".to_string();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        registry
            .register_secret(secret.clone(), now + 3600)
            .unwrap();

        let decision = crate::mesh::join::JoinDecision {
            network_id: "net-alpha".to_string(),
            node_id: "node-101".to_string(),
            approved: true,
            reason: None,
            expires_at: now + 3600,
        };

        // First verification succeeds
        let res = verify_join_decision(&decision, &secret, &mut registry);
        assert!(res.is_ok());

        // Second verification fails because secret was consumed (single-use)
        let res2 = verify_join_decision(&decision, &secret, &mut registry);
        assert!(res2.is_err());
        assert!(res2
            .unwrap_err()
            .to_string()
            .contains("Invalid or expired pairing secret"));
    }

    #[test]
    fn test_verify_join_decision_expired() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage_path = temp_dir.path().join("secrets.json");
        let mut registry =
            crate::mesh::pairing_registry::PairingSecretRegistry::load_from(storage_path).unwrap();

        let secret = "expired-secret".to_string();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        registry
            .register_secret(secret.clone(), now + 3600)
            .unwrap();

        let decision = crate::mesh::join::JoinDecision {
            network_id: "net-alpha".to_string(),
            node_id: "node-101".to_string(),
            approved: true,
            reason: None,
            expires_at: now.saturating_sub(100),
        };

        let res = verify_join_decision(&decision, &secret, &mut registry);
        assert!(res.is_err());
        assert_eq!(res.unwrap_err().to_string(), "Join decision has expired");
    }

    #[test]
    fn test_verify_join_decision_rejected() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage_path = temp_dir.path().join("secrets.json");
        let mut registry =
            crate::mesh::pairing_registry::PairingSecretRegistry::load_from(storage_path).unwrap();

        let secret = "rejected-secret".to_string();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        registry
            .register_secret(secret.clone(), now + 3600)
            .unwrap();

        let decision = crate::mesh::join::JoinDecision {
            network_id: "net-alpha".to_string(),
            node_id: "node-101".to_string(),
            approved: false,
            reason: Some("Node is banned".to_string()),
            expires_at: now + 3600,
        };

        let res = verify_join_decision(&decision, &secret, &mut registry);
        assert!(res.is_err());
        assert_eq!(
            res.unwrap_err().to_string(),
            "Join decision rejected: Node is banned"
        );
    }

    #[test]
    fn test_verify_join_decision_invalid_secret() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage_path = temp_dir.path().join("secrets.json");
        let mut registry =
            crate::mesh::pairing_registry::PairingSecretRegistry::load_from(storage_path).unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        registry
            .register_secret("actual-secret".to_string(), now + 3600)
            .unwrap();

        let decision = crate::mesh::join::JoinDecision {
            network_id: "net-alpha".to_string(),
            node_id: "node-101".to_string(),
            approved: true,
            reason: None,
            expires_at: now + 3600,
        };

        let res = verify_join_decision(&decision, "wrong-secret", &mut registry);
        assert!(res.is_err());
        assert!(res
            .unwrap_err()
            .to_string()
            .contains("Invalid or expired pairing secret"));
    }
}
