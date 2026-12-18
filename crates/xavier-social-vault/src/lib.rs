//! `xavier-social-vault` — M-of-N Social Recovery Vault (SPEC-002 Módulo A).
//!
//! Pure sans-IO Rust (compiles natively on PC/Android/iOS and to `wasm32-unknown-unknown`).
//! Implements real Shamir's Secret Sharing over GF(256) (irreducible polynomial 0x11B),
//! guardian epoch rotation, out-of-band SAS human verification, RAM-only reconstruction,
//! and immediate stolen-device revocation orders.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use xavier_v1_contracts::ShamirThresholdPolicy;

pub const MASTER_KEY_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultRecoveryError {
    InvalidPolicy { total: u8, threshold: u8 },
    InvalidSecretLength { expected: usize, got: usize },
    InsufficientEntropy { required: usize, got: usize },
    GuardianCountMismatch { expected: usize, got: usize },
    DuplicateShareIndex(u8),
    InvalidShareIndex(u8),
    EpochMismatch { expected: u32, got: u32 },
    InsufficientShares { required: u8, got: usize },
    GuardianNotAuthorized(String),
    SasVerificationRequired(String),
    SessionAlreadyCompleted,
    KeyChecksumMismatch,
}

/// Encrypted or wrapped share persisted opaquely by a Ring 2 (Trust) guardian node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardianShare {
    pub vault_id: String,
    pub epoch: u32,
    pub threshold_m: u8,
    pub total_guardians: u8,
    pub guardian_node_id: String,
    pub guardian_label: String,
    /// Non-zero x-coordinate in GF(256) (1..=255).
    pub share_index: u8,
    /// Shamir y-coordinates for the 32-byte MasterVaultKey.
    pub share_bytes: Vec<u8>,
    /// Deterministic 64-bit integrity tag of the original MasterVaultKey (non-reversible check).
    pub key_commitment: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardianApproval {
    pub guardian_node_id: String,
    pub approved_at_ms: u64,
    pub sas_code_verified: bool,
    pub reencrypted_for_ephemeral_pk: String,
    pub share: GuardianShare,
}

/// Signed order propagated across all Rings and Spaces to revoke a lost/stolen device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRevocationOrder {
    pub revocation_id: String,
    pub vault_id: String,
    pub revoked_device_node: String,
    pub replacement_device_node: String,
    pub new_epoch: u32,
    pub issued_at_ms: u64,
    pub approved_by_guardians: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryOutcome {
    pub vault_id: String,
    pub recovered_key: [u8; MASTER_KEY_LEN],
    pub epoch: u32,
    pub revocation_order: DeviceRevocationOrder,
}

// ---------------------------------------------------------------------------
// Finite Field GF(256) Arithmetic (AES / Rijndael polynomial x^8+x^4+x^3+x+1)
// ---------------------------------------------------------------------------

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res: u8 = 0;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1B;
        }
        b >>= 1;
    }
    res
}

fn gf_pow(mut base: u8, mut exp: u8) -> u8 {
    let mut res: u8 = 1;
    while exp > 0 {
        if (exp & 1) != 0 {
            res = gf_mul(res, base);
        }
        base = gf_mul(base, base);
        exp >>= 1;
    }
    res
}

fn gf_inv(a: u8) -> u8 {
    debug_assert!(a != 0, "division by zero in GF(256)");
    gf_pow(a, 254)
}

fn eval_polynomial(coeffs: &[u8], x: u8) -> u8 {
    let mut y: u8 = 0;
    for &c in coeffs.iter().rev() {
        y = gf_mul(y, x) ^ c;
    }
    y
}

fn lagrange_interpolate_at_zero(points: &[(u8, u8)]) -> u8 {
    let mut secret: u8 = 0;
    for (i, &(xi, yi)) in points.iter().enumerate() {
        let mut num: u8 = 1;
        let mut den: u8 = 1;
        for (j, &(xj, _)) in points.iter().enumerate() {
            if i != j {
                num = gf_mul(num, xj);
                den = gf_mul(den, xi ^ xj);
            }
        }
        let basis = gf_mul(num, gf_inv(den));
        secret ^= gf_mul(yi, basis);
    }
    secret
}

/// Non-cryptographic domain-separated commitment used to verify reconstructed key consistency
/// inside the sans-IO crate (paired with BLAKE3 / ML-DSA-65 in `mesh-crypto` at runtime).
pub fn compute_key_commitment(vault_id: &str, key: &[u8; MASTER_KEY_LEN]) -> String {
    let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in vault_id
        .as_bytes()
        .iter()
        .chain(b"::vault::")
        .chain(key.iter())
    {
        hash ^= *b as u128;
        hash = hash.wrapping_mul(0x0000000001000000000000000000013b);
    }
    format!("vault_commit:{:032x}", hash)
}

/// Splits a 32-byte `MasterVaultKey` into N shares requiring M shares to reconstruct.
///
/// `entropy` is injected by the host CSPRNG (`OsRng` on native, `crypto.getRandomValues` on WASM)
/// to preserve strict sans-IO purity. Required entropy length: `MASTER_KEY_LEN * (threshold_m - 1)`.
pub fn split_master_key(
    vault_id: &str,
    policy: &ShamirThresholdPolicy,
    master_key: &[u8; MASTER_KEY_LEN],
    guardians: &[(String, String)], // (node_id, label)
    entropy: &[u8],
) -> Result<Vec<GuardianShare>, VaultRecoveryError> {
    if !policy.is_valid() {
        return Err(VaultRecoveryError::InvalidPolicy {
            total: policy.total_guardians,
            threshold: policy.threshold_m,
        });
    }
    if guardians.len() != usize::from(policy.total_guardians) {
        return Err(VaultRecoveryError::GuardianCountMismatch {
            expected: usize::from(policy.total_guardians),
            got: guardians.len(),
        });
    }
    let degree = usize::from(policy.threshold_m - 1);
    let required_entropy = MASTER_KEY_LEN * degree;
    if entropy.len() < required_entropy {
        return Err(VaultRecoveryError::InsufficientEntropy {
            required: required_entropy,
            got: entropy.len(),
        });
    }

    let commitment = compute_key_commitment(vault_id, master_key);
    let mut shares_bytes: Vec<Vec<u8>> =
        vec![Vec::with_capacity(MASTER_KEY_LEN); usize::from(policy.total_guardians)];

    let mut coeffs = vec![0u8; degree + 1];
    for (byte_idx, &secret_byte) in master_key.iter().enumerate() {
        coeffs[0] = secret_byte;
        for c_idx in 0..degree {
            coeffs[c_idx + 1] = entropy[byte_idx * degree + c_idx];
        }
        for (g_idx, buf) in shares_bytes.iter_mut().enumerate() {
            let x = (g_idx as u8) + 1; // 1..=N (never 0)
            buf.push(eval_polynomial(&coeffs, x));
        }
    }

    let mut result = Vec::with_capacity(guardians.len());
    for (idx, ((node_id, label), bytes)) in guardians.iter().zip(shares_bytes).enumerate() {
        result.push(GuardianShare {
            vault_id: vault_id.to_string(),
            epoch: policy.epoch,
            threshold_m: policy.threshold_m,
            total_guardians: policy.total_guardians,
            guardian_node_id: node_id.clone(),
            guardian_label: label.clone(),
            share_index: (idx as u8) + 1,
            share_bytes: bytes,
            key_commitment: commitment.clone(),
        });
    }
    Ok(result)
}

/// Reconstructs the 32-byte `MasterVaultKey` from at least M shares of the same epoch.
pub fn reconstruct_master_key(
    expected_epoch: u32,
    shares: &[GuardianShare],
) -> Result<[u8; MASTER_KEY_LEN], VaultRecoveryError> {
    let first = shares
        .first()
        .ok_or(VaultRecoveryError::InsufficientShares {
            required: 2,
            got: 0,
        })?;
    let required_m = first.threshold_m;
    if shares.len() < usize::from(required_m) {
        return Err(VaultRecoveryError::InsufficientShares {
            required: required_m,
            got: shares.len(),
        });
    }

    let mut seen_indices = BTreeSet::new();
    for s in shares {
        if s.epoch != expected_epoch {
            return Err(VaultRecoveryError::EpochMismatch {
                expected: expected_epoch,
                got: s.epoch,
            });
        }
        if s.share_index == 0 {
            return Err(VaultRecoveryError::InvalidShareIndex(0));
        }
        if !seen_indices.insert(s.share_index) {
            return Err(VaultRecoveryError::DuplicateShareIndex(s.share_index));
        }
        if s.share_bytes.len() != MASTER_KEY_LEN {
            return Err(VaultRecoveryError::InvalidSecretLength {
                expected: MASTER_KEY_LEN,
                got: s.share_bytes.len(),
            });
        }
    }

    let active = &shares[..usize::from(required_m)];
    let mut out = [0u8; MASTER_KEY_LEN];
    let mut points = Vec::with_capacity(active.len());
    for (byte_idx, out_byte) in out.iter_mut().enumerate() {
        points.clear();
        for s in active {
            points.push((s.share_index, s.share_bytes[byte_idx]));
        }
        *out_byte = lagrange_interpolate_at_zero(&points);
    }

    let commitment = compute_key_commitment(&first.vault_id, &out);
    if commitment != first.key_commitment {
        return Err(VaultRecoveryError::KeyChecksumMismatch);
    }
    Ok(out)
}

/// Stateful social recovery coordinator executed on the user's replacement device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoverySession {
    pub session_id: String,
    pub vault_id: String,
    pub expected_epoch: u32,
    pub threshold_m: u8,
    pub lost_device_node: String,
    pub replacement_device_node: String,
    pub ephemeral_kem_pk: String,
    pub sas_verification_code: String,
    pub authorized_guardians: BTreeSet<String>,
    approvals: BTreeMap<String, GuardianApproval>,
    pub completed: bool,
}

impl RecoverySession {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        session_id: impl Into<String>,
        vault_id: impl Into<String>,
        expected_epoch: u32,
        threshold_m: u8,
        lost_device_node: impl Into<String>,
        replacement_device_node: impl Into<String>,
        ephemeral_kem_pk: impl Into<String>,
        sas_verification_code: impl Into<String>,
        authorized_guardians: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            vault_id: vault_id.into(),
            expected_epoch,
            threshold_m,
            lost_device_node: lost_device_node.into(),
            replacement_device_node: replacement_device_node.into(),
            ephemeral_kem_pk: ephemeral_kem_pk.into(),
            sas_verification_code: sas_verification_code.into(),
            authorized_guardians: authorized_guardians.into_iter().collect(),
            approvals: BTreeMap::new(),
            completed: false,
        }
    }

    pub fn submit_guardian_approval(
        &mut self,
        approval: GuardianApproval,
    ) -> Result<usize, VaultRecoveryError> {
        if self.completed {
            return Err(VaultRecoveryError::SessionAlreadyCompleted);
        }
        if !self
            .authorized_guardians
            .contains(&approval.guardian_node_id)
        {
            return Err(VaultRecoveryError::GuardianNotAuthorized(
                approval.guardian_node_id,
            ));
        }
        if !approval.sas_code_verified {
            return Err(VaultRecoveryError::SasVerificationRequired(
                approval.guardian_node_id,
            ));
        }
        if approval.share.epoch != self.expected_epoch {
            return Err(VaultRecoveryError::EpochMismatch {
                expected: self.expected_epoch,
                got: approval.share.epoch,
            });
        }
        self.approvals
            .insert(approval.guardian_node_id.clone(), approval);
        Ok(self.approvals.len())
    }

    pub fn approval_count(&self) -> usize {
        self.approvals.len()
    }

    /// Completes recovery once M verified guardians have approved, reconstructs the key
    /// in RAM, and emits a `DeviceRevocationOrder` advancing epoch to invalidate the lost device.
    pub fn finalize_and_revoke_lost_device(
        &mut self,
        now_ms: u64,
    ) -> Result<RecoveryOutcome, VaultRecoveryError> {
        if self.completed {
            return Err(VaultRecoveryError::SessionAlreadyCompleted);
        }
        let shares: Vec<GuardianShare> = self.approvals.values().map(|a| a.share.clone()).collect();
        let recovered_key = reconstruct_master_key(self.expected_epoch, &shares)?;
        let approved_by_guardians: Vec<String> = self.approvals.keys().cloned().collect();
        self.completed = true;

        let revocation_order = DeviceRevocationOrder {
            revocation_id: format!("rev_{}_{}", self.session_id, now_ms),
            vault_id: self.vault_id.clone(),
            revoked_device_node: self.lost_device_node.clone(),
            replacement_device_node: self.replacement_device_node.clone(),
            new_epoch: self.expected_epoch + 1,
            issued_at_ms: now_ms,
            approved_by_guardians,
        };

        Ok(RecoveryOutcome {
            vault_id: self.vault_id.clone(),
            recovered_key,
            epoch: self.expected_epoch,
            revocation_order,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deterministic_test_entropy(len: usize, seed: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut state = seed.wrapping_add(0x5A);
        for i in 0..len {
            state = state
                .wrapping_mul(37)
                .wrapping_add((i as u8).wrapping_mul(17))
                .wrapping_add(13);
            out.push(state);
        }
        out
    }

    fn five_guardians() -> Vec<(String, String)> {
        vec![
            ("did:xavier:pc_cali".into(), "PC Desktop Cali".into()),
            ("did:xavier:sammy_phone".into(), "Sammy".into()),
            ("did:xavier:family_1".into(), "Familia 1".into()),
            ("did:xavier:leonardo_cl".into(), "Leonardo Chile".into()),
            ("did:xavier:backup_tablet".into(), "Tablet Backup".into()),
        ]
    }

    #[test]
    fn shamir_3_of_5_reconstructs_exact_key_and_rejects_m_minus_1() {
        let master_key: [u8; 32] = *b"XAVIER-MASTER-VAULT-KEY-2026-V05";
        let policy = ShamirThresholdPolicy {
            total_guardians: 5,
            threshold_m: 3,
            epoch: 1,
        };
        let entropy = deterministic_test_entropy(64, 7);
        let shares = split_master_key(
            "vault_belal",
            &policy,
            &master_key,
            &five_guardians(),
            &entropy,
        )
        .unwrap();
        assert_eq!(shares.len(), 5);

        // Adversarial check: 2 colluding guardians (M - 1) MUST be rejected
        assert_eq!(
            reconstruct_master_key(1, &shares[0..2]),
            Err(VaultRecoveryError::InsufficientShares {
                required: 3,
                got: 2
            })
        );

        // Any 3 distinct shares reconstruct bit-for-bit identically
        let subset_a = vec![shares[0].clone(), shares[2].clone(), shares[4].clone()];
        let subset_b = vec![shares[1].clone(), shares[3].clone(), shares[4].clone()];
        assert_eq!(reconstruct_master_key(1, &subset_a).unwrap(), master_key);
        assert_eq!(reconstruct_master_key(1, &subset_b).unwrap(), master_key);
    }

    #[test]
    fn full_lost_phone_recovery_flow_and_stale_epoch_rejection() {
        let master_key: [u8; 32] = [0x42; 32];
        let guardians = five_guardians();
        let policy_e1 = ShamirThresholdPolicy {
            total_guardians: 5,
            threshold_m: 3,
            epoch: 1,
        };
        let shares_e1 = split_master_key(
            "vault_belal",
            &policy_e1,
            &master_key,
            &guardians,
            &deterministic_test_entropy(64, 11),
        )
        .unwrap();

        let policy_e2 = ShamirThresholdPolicy {
            total_guardians: 5,
            threshold_m: 3,
            epoch: 2,
        };
        let shares_e2 = split_master_key(
            "vault_belal",
            &policy_e2,
            &master_key,
            &guardians,
            &deterministic_test_entropy(64, 99),
        )
        .unwrap();

        let mut session = RecoverySession::start(
            "rec_2026_12_18",
            "vault_belal",
            2,
            3,
            "did:xavier:lost_s22",
            "did:xavier:new_android",
            "mlkem768_ephemeral_pk",
            "SAS-884-219",
            guardians.iter().map(|(id, _)| id.clone()),
        );

        // Stale epoch 1 share MUST be rejected
        assert!(matches!(
            session.submit_guardian_approval(GuardianApproval {
                guardian_node_id: shares_e1[0].guardian_node_id.clone(),
                approved_at_ms: 1_800_000_000_000,
                sas_code_verified: true,
                reencrypted_for_ephemeral_pk: "mlkem768_ephemeral_pk".into(),
                share: shares_e1[0].clone(),
            }),
            Err(VaultRecoveryError::EpochMismatch {
                expected: 2,
                got: 1
            })
        ));

        // Unverified SAS human check MUST be rejected
        assert!(matches!(
            session.submit_guardian_approval(GuardianApproval {
                guardian_node_id: shares_e2[0].guardian_node_id.clone(),
                approved_at_ms: 1_800_000_000_100,
                sas_code_verified: false,
                reencrypted_for_ephemeral_pk: "mlkem768_ephemeral_pk".into(),
                share: shares_e2[0].clone(),
            }),
            Err(VaultRecoveryError::SasVerificationRequired(_))
        ));

        // 3 valid epoch 2 approvals succeed and emit revocation order for lost phone
        for share in [
            shares_e2[0].clone(),
            shares_e2[1].clone(),
            shares_e2[3].clone(),
        ] {
            session
                .submit_guardian_approval(GuardianApproval {
                    guardian_node_id: share.guardian_node_id.clone(),
                    approved_at_ms: 1_800_000_001_000,
                    sas_code_verified: true,
                    reencrypted_for_ephemeral_pk: "mlkem768_ephemeral_pk".into(),
                    share,
                })
                .unwrap();
        }
        assert_eq!(session.approval_count(), 3);

        let outcome = session
            .finalize_and_revoke_lost_device(1_800_000_005_000)
            .unwrap();
        assert_eq!(outcome.recovered_key, master_key);
        assert_eq!(
            outcome.revocation_order.revoked_device_node,
            "did:xavier:lost_s22"
        );
        assert_eq!(outcome.revocation_order.new_epoch, 3);
        assert_eq!(outcome.revocation_order.approved_by_guardians.len(), 3);
    }
}
