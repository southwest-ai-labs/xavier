# ADR-051: Release signing and update trust

| Campo | Valor |
|-------|--------|
| **ID** | ADR-051 |
| **Estado** | Aceptado |
| **Fecha** | 2026-11-30 |
| **Autores** | Xavier architecture contributors |
| **Relacionados** | #4112 (v1.0 audit H-05) |

## Context

The release auto-updater (Modalidad B, `src/mesh/auto_update.rs`) verified each
archive against a SHA-256 published in the same GitHub release, either a
per-asset `.sha256` sidecar or `SHA256SUMS.txt`. Anyone able to replace a
release asset could replace its checksum too, so the check proved integrity in
transit but not who built the archive. `release.yml` also published on tag push
without checking that CI was green on the tagged commit.

## Decision

1. **minisign signature on `SHA256SUMS.txt`.** `publish-release` writes
   `SHA256SUMS.txt` over every release asset and signs it with the minisign key
   stored as the `MINISIGN_SECRET_KEY` repository secret, publishing
   `SHA256SUMS.txt.minisig`. The workflow verifies the signature with the
   public key before uploading.
2. **The updater trusts only the embedded key.** `RELEASE_SIGNING_PUBLIC_KEY`
   is compiled into the binary. An update needs both `SHA256SUMS.txt` and its
   `.minisig`; the signature is verified (`minisign-verify`, no network, no
   extra trust roots) before the archive hash is read from the signed manifest.
   Every failure is fail-closed. Sidecars stay for humans and never decide an
   update. Only tests can swap the key.
3. **Keyless provenance for auditors.** `actions/attest-build-provenance`
   attests every asset listed in `SHA256SUMS.txt` (Sigstore, SLSA provenance),
   verifiable with `gh attestation verify`.
4. **Release gate.** A `ci-gate` job requires a successful `CI Gate` check run
   on the released commit before `publish-release` runs.

minisign was chosen for the updater over verifying Sigstore bundles in Rust:
verification is a tiny dependency that works offline. Keyless attestations
cover the public, auditable side without holding a key.

## Consequences

- Releases published before this change carry no signature, so the updater
  will refuse them. That is intended: `XAVIER_AUTO_UPDATE` stays off by default
  and must not be enabled for releases older than this ADR.
- The owner holds the private key (`~/.config/xavier-release/` plus an offline
  vault copy). Losing it means rotating `RELEASE_SIGNING_PUBLIC_KEY` in a
  release signed with the old key, or a manual reinstall.
- Rotating the key: generate a new pair, ship a release signed with the old key
  that embeds the new public key, then switch the secret.
