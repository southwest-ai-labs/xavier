use anyhow::{anyhow, Result};
use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2, Params,
};

/// Argon2id parameters as per requirements:
/// m_cost: 19456 (19MB), t_cost: 2, p_cost: 1
pub const ARGON2_M_COST: u32 = 19456;
pub const ARGON2_T_COST: u32 = 2;
pub const ARGON2_P_COST: u32 = 1;

/// Hashes a password using Argon2id with the specified parameters.
pub fn hash_password(password: &str) -> Result<String> {
    let params = Params::new(ARGON2_M_COST, ARGON2_T_COST, ARGON2_P_COST, None)
        .map_err(|e| anyhow!("Failed to create Argon2 parameters: {}", e))?;

    let argon2 = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);

    let password_hash = argon2
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("Failed to hash password: {}", e))?
        .to_string();

    Ok(password_hash)
}

/// Hashes a password on Tokio's blocking pool (#4144).
///
/// Argon2id is deliberately expensive (tens of ms of CPU): running it inline
/// would stall every other task sharing the runtime thread and, in the auth
/// handlers, happened while the `AuthDb` lock was held — one slow login
/// blocked all other auth traffic. Callers must drop any DB lock before
/// awaiting this.
pub async fn hash_password_async(password: String) -> Result<String> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|e| anyhow!("password hashing task failed: {e}"))?
}

/// Verifies a password against an Argon2id hash on Tokio's blocking pool (#4144).
/// See [`hash_password_async`] for why this must not run inline.
pub async fn verify_password_async(password: String, hash: String) -> Result<bool> {
    tokio::task::spawn_blocking(move || verify_password(&password, &hash))
        .await
        .map_err(|e| anyhow!("password verification task failed: {e}"))?
}

/// Verifies a password against an Argon2id hash.
pub fn verify_password(password: &str, hash: &str) -> Result<bool> {
    let parsed_hash =
        PasswordHash::new(hash).map_err(|e| anyhow!("Failed to parse password hash: {}", e))?;

    let argon2 = Argon2::default();

    match argon2.verify_password(password.as_bytes(), &parsed_hash) {
        Ok(_) => Ok(true),
        Err(argon2::password_hash::Error::PasswordInvalid) => Ok(false),
        Err(e) => Err(anyhow!("Failed to verify password: {}", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_and_verify() {
        let password = "my_secure_password";
        let hash = hash_password(password).expect("Should hash password");

        assert!(verify_password(password, &hash).expect("Should verify password"));
        assert!(!verify_password("wrong_password", &hash).expect("Should fail verification"));
    }

    /// #4144: on a single-threaded runtime an inline Argon2 verify would
    /// starve every other task until it finished. Offloaded to
    /// `spawn_blocking`, a trivial task that only yields must complete
    /// before the (much slower) verifications do.
    #[tokio::test(flavor = "current_thread")]
    async fn spawn_blocking_verification_does_not_starve_a_light_task() {
        use std::time::Instant;

        let password = "correct horse battery staple 2026!";
        let hash = hash_password(password).expect("Should hash password");

        let mut handles = Vec::new();
        for _ in 0..4 {
            let password = password.to_string();
            let hash = hash.clone();
            handles.push(tokio::spawn(async move {
                let ok = verify_password_async(password, hash)
                    .await
                    .expect("Should verify password");
                (ok, Instant::now())
            }));
        }

        // Hashing in parallel must also stay off the runtime thread.
        let hashing = tokio::spawn(hash_password_async(password.to_string()));

        let light = tokio::spawn(async move {
            let mut ticks = 0usize;
            for _ in 0..200 {
                ticks += 1;
                tokio::task::yield_now().await;
            }
            (ticks, Instant::now())
        });
        let (ticks, light_done_at) = light.await.expect("light task should finish");
        assert_eq!(ticks, 200);
        for handle in handles {
            let (ok, done_at) = handle.await.expect("verification task should finish");
            assert!(ok, "password should verify");
            assert!(
                light_done_at <= done_at,
                "light task was starved by inline Argon2 work behind it"
            );
        }
        assert!(
            hashing
                .await
                .expect("hashing task should finish")
                .is_ok_and(|h| { verify_password(password, &h).expect("Should verify password") }),
            "spawn_blocking hash must verify with the synchronous verifier"
        );
    }
}
