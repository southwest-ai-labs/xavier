---
title: "Encryption at Rest"
description: "AES-256-GCM encryption for stored memory data with Argon2 key derivation"
---

**Status:** `stable` | **Last Tested:** 2026-11-17

## Overview
Xavier encrypts stored memory records and space data at rest using authenticated AES-256-GCM encryption paired with Argon2 key derivation. Stored payloads are sealed prior to persistence so plaintext memory content does not leak to disk.

## Architecture & Design
- **Authenticated Encryption Engine:** Uses AES-256-GCM to seal and authenticate memory records (`XDK2` default-space key and `XRK1` node-record key) with explicit failure on wrong keys.
- **Key Derivation & Management:** Derives key-encryption keys with Argon2 and resolves master key material from environment variables or the platform keychain.
- **Storage Integration:** Transparently seals and unseals records in the SQLite vector store and space memory layers while preserving legacy row passthrough and migration support.

## Implementation Paths
- `src/crypto/` (AES-256-GCM encryption and Argon2 key derivation primitives)
- `src/security/` (key resolution and platform keychain integration)
- `src/memory/sqlite_vec_store/at_rest.rs` (sealed record storage, migration, and legacy passthrough)
- `src/espacio/` (encrypted space memory persistence)

## Test References
- `test_aes_encrypt_decrypt` and `test_kek_derive_and_verify`
- `at_rest_roundtrip`, `at_rest_adversary_no_plaintext_in_file`, `at_rest_wrong_key_fails_loudly`, `at_rest_legacy_row_passthrough`, `at_rest_key_resolution_order`, and `at_rest_migrate_connection_counts`
- `tests/espacio_memory_encryption.rs::symbols_path_never_writes_sealed_words`
- `tests/encrypt_private_e2e.rs::roundtrip_500_mixed_rows_and_canary_absent`

### Functional Encryption Example
Configure encryption key material in your `.env` file:

```sh
# Enable secure storage encryption at rest
XAVIER_ENCRYPTION_KEY="argon2-derived-base64-or-raw-32byte-hex-string"
XAVIER_JWT_SECRET="secure-jwt-signing-secret"
```

When active, memory records are sealed with AES-256-GCM before being written to SQLite.
