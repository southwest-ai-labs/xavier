# Known Vulnerabilities & Warnings

*Last updated: 2026-12-08*

## Status Summary

- **Open vulnerabilities: none.** `scripts/audit-cargo.sh` exits 0 on both `Cargo.lock` and `panel-ui/src-tauri/Cargo.lock` (0 unignored vulnerabilities).
- **Dependabot: 0 open alerts.** 8 dismissed as `tolerable_risk` (section 2). Historical fixed alerts are not listed here.
- **pnpm audit** (workspace root, covers `panel-ui` and `docs/site`): 0 advisories.
- **11 advisories are accepted** in `.cargo/audit_ignore.txt` (all root; the 2 desktop ones were fixed on 2026-12-08, see section 4). Every entry expires on **2027-03-31**: `scripts/audit-cargo.sh` adds an exception only while today is strictly earlier than its date, so it stops applying **on** 2027-03-31 — not after it — and the gate fails from that day unless the entry is fixed or renewed.
- **Informational warnings** (non-blocking, counted per lockfile): last measured 2026-12-01 and informational: re-measure with `cargo audit --no-fetch` before relying on the counts (section 3).

---

## 1. Open Vulnerabilities

None. No unignored advisory is reported by cargo-audit, pnpm audit, or Dependabot.

---

## 2. Accepted / Ignored Advisories (11 entries, expire 2027-03-31)

All 11 are listed in `.cargo/audit_ignore.txt` and are applied by `scripts/audit-cargo.sh`. Severity is the Dependabot rating where one exists; otherwise "not rated" means the advisory gives only a CVSS vector. The two desktop entries that used to be listed here (RUSTSEC-2026-0194/-0195) were fixed on 2026-12-08 and removed from both the file and this section; see section 4.

### Root workspace (`Cargo.lock`)

| Advisory | Crate (version) | Summary | Severity | Plan / reason |
|----------|-----------------|---------|----------|---------------|
| RUSTSEC-2023-0071 (CVE-2023-49092) | `rsa` 0.9.10 (via `jsonwebtoken` 10.4.0, and a direct dependency) | Timing side channel in PKCS#1 v1.5 decryption | Not rated (CVSS 3.1 vector) | No patched 0.9.x. Upgrade `jsonwebtoken` to 12.0.0, which uses `rsa` 0.10. Not reachable: the advisory needs a decryption oracle and this workspace only does keygen, PEM export, blinded RS256 signing and public-key verification. |
| RUSTSEC-2026-0387 | `crypto-bigint` 0.5.5 | Timing variability in supposedly constant-time operations | Not rated | Patched in `>= 0.7.6`. Pinned by `elliptic-curve` 0.13.8 on two chains: `jsonwebtoken` 10.4.0 -> `p256`/`p384`/`ecdsa`, and `alloy` (`dao-evm`) -> `k256` 0.13.4. The jsonwebtoken 12 migration clears only the first; the second needs alloy on a k256 built on crypto-bigint 0.7, or dropping `dao-evm` (#4250). Not reachable in default, `release-safe` or the Docker image (RS256/HS256 only). Reachable under `--features dao-evm`, where `PrivateKeySigner` signs secp256k1 with a configured key. |
| RUSTSEC-2026-0620 | `curve25519-dalek` 4.1.3 (via `ed25519-dalek` 2.2.0) | Scalar multiplication bug in the AVX-512 backend | Not rated | Patched in `>= 5.1.0`, a major-version change from 4.x. The 5.0.0 entry was bumped to 5.1.0 on 2026-12-01. Not fixable with a lockfile-only update; `ed25519-dalek` 3.0.0 (needed by `jsonwebtoken` 12.0.0) moves it. Not reachable here: the affected backend compiles only under `cfg(curve25519_dalek_backend=simd, nightly)` plus `avx512ifma`/`avx512vl` at runtime, and every build in this repo is stable. |
| RUSTSEC-2026-0367 (GHSA-vv5m-jxxh-4627) | `zip` 1.1.4 and 7.2.0 | Setuid/setgid bits preserved on extraction | Not rated (no Dependabot record found) | Pulled by `local-gllm` (`gllm` 0.10.6 via `candle-core` / `burn-import`), which **is** compiled into the published GHCR image (`Dockerfile` defaults `FEATURES=local-gllm`) and the production build; Xavier's own `zip` is 9.9.0. Waiting on a `gllm` release that accepts `zip >= 9.0` (burn >= 0.22 / candle >= 0.11.1). Not reachable: `extract()` and `ZipStreamReader` are never called in `candle-core`, `burn-store`, `burn-import` or `gllm`. |
| RUSTSEC-2026-0368 (GHSA-4v9h-p7m9-rh26) | `zip` 7.2.0 (and 1.1.4) | Symlink targets outside the destination on extraction | Not rated (no Dependabot record found) | Same as above. |
| RUSTSEC-2026-0369 (GHSA-4684-h2q9-2vcp) | `zip` 1.1.4 and 7.2.0 | Permissions applied through symlinks on extraction | Not rated (no Dependabot record found) | Same as above. |
| RUSTSEC-2026-0429 (GHSA-q7v9-x93c-xqv3) | `zip` 1.1.4 and 7.2.0 | Process abort on symlink entry with large declared size | High (Dependabot #131) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0545 (GHSA-8hxf-qr8p-62x4) | `zip` 1.1.4 and 7.2.0 | AES entries returned without authentication check | Medium (Dependabot #132) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0546 (GHSA-hjqx-j4rw-g7xv) | `zip` 7.2.0 | Write outside destination via absolute or chained symlinks | High (Dependabot #133) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0547 (GHSA-9hj8-73fh-9963) | `zip` 7.2.0 | Legacy decoders preallocate declared size | High (Dependabot #134) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0548 (GHSA-m665-v7pm-7grj) | `zip` 1.1.4 and 7.2.0 | Local-header names can differ from central directory | Critical (Dependabot #130) | Dismissed `tolerable_risk`. Same `local-gllm` chain. Owner decision 2026-11-30. |

### Desktop workspace (`panel-ui/src-tauri/Cargo.lock`)

No accepted advisories. RUSTSEC-2026-0194 and RUSTSEC-2026-0195 (`quick-xml` 0.38.4) are fixed by a lockfile-only bump to `plist` 1.10.0 / `quick-xml` 0.41.0 (section 4), and both entries were removed from `.cargo/audit_ignore.txt`.

---

## 3. Informational Warnings (Unmaintained / Unsound / Yanked)

These do not fail the gate. No patched version is currently available for the remaining items.

### Root workspace (`Cargo.lock`): 11 unmaintained, 1 unsound

| Advisory | Crate (version) | Kind | Note |
|----------|-----------------|------|------|
| RUSTSEC-2025-0141 | `bincode` 2.0.1 | Unmaintained | No patched version. |
| RUSTSEC-2026-0543 | `chrono` 0.4.45 | Unmaintained | No patched version. |
| RUSTSEC-2024-0388 | `derivative` 2.2.0 | Unmaintained | No patched version. |
| RUSTSEC-2025-0119 | `number_prefix` 0.4.0 | Unmaintained | No patched version. |
| RUSTSEC-2024-0436 | `paste` 1.0.15 | Unmaintained | No replacement advisory. |
| RUSTSEC-2026-0441 | `pin-utils` 0.1.0 | Unmaintained | No patched version. |
| RUSTSEC-2024-0370 | `proc-macro-error` 1.0.4 | Unmaintained | No replacement advisory. |
| RUSTSEC-2026-0173 | `proc-macro-error2` 2.0.1 | Unmaintained | No patched version. |
| RUSTSEC-2026-0370 | `zvariant` 5.15.0 | Unmaintained | No patched version. |
| RUSTSEC-2026-0372 | `zvariant_derive` 5.15.0 | Unmaintained | No patched version. |
| RUSTSEC-2026-0371 | `zbus_names` 4.3.4 | Unmaintained | No patched version. |
| RUSTSEC-2024-0429 | `glib` 0.18.5 | Unsound (`VariantStrIter`) | Fix needs `>= 0.20`, blocked by Tauri's GTK 0.18 stack. Dependabot dismissed (#1, #19); the iterator is not used. |

### Desktop workspace (`panel-ui/src-tauri/Cargo.lock`): 5 unmaintained, 1 unsound, 0 yanked

| Advisory | Crate (version) | Kind | Note |
|----------|-----------------|------|------|
| RUSTSEC-2026-0543 | `chrono` 0.4.44 | Unmaintained | No patched version. |
| RUSTSEC-2024-0370 | `proc-macro-error` 1.0.4 | Unmaintained | No patched version. |
| RUSTSEC-2026-0370 | `zvariant` 5.15.0 | Unmaintained | No patched version. |
| RUSTSEC-2026-0372 | `zvariant_derive` 5.15.0 | Unmaintained | No patched version. |
| RUSTSEC-2026-0371 | `zbus_names` 4.3.4 | Unmaintained | No patched version. |
| RUSTSEC-2024-0429 | `glib` 0.18.5 | Unsound | Same as root. |

### npm (`pnpm-lock.yaml`)

No advisories (`pnpm audit`, 0 across 769 dependencies).

---

## 4. Resolved in the v1.0 Stabilization (#4112)

Verified against the current lockfiles. Each item is either no longer reported by any audit, or its lock entry is now at or above the patched version.

| Item | Previous state | Current state |
|------|----------------|---------------|
| `rustls-webpki` | 0.103.13 (GHSA-82j2-j2ch-gfr8) | 0.103.17; RUSTSEC-2026-0381/0382 no longer match. |
| `libz-sys` | RUSTSEC-2026-0418, -0544 | 1.1.33; no longer matches. |
| `url` | RUSTSEC-2026-0592 | 2.5.9; no longer matches. |
| `serde_yml` | Previously a YAML dependency | Absent from the lock; `serde_norway` 0.9.42 is used instead. |
| SQLite (bundled) | RUSTSEC-2026-0459 | `libsqlite3-sys` 0.40.0; no longer matches. |
| `async-executor` (root) | Yanked | 1.14.1. The desktop lockfile was bumped to 1.14.1 on 2026-12-01 (see below). |
| `chacha20` (root) | Yanked | 0.10.2; not reported. |
| Desktop stack: `fxhash`, `unic-*`, GTK3 bindings, `rand` 0.7.3 | Unmaintained / unsound warnings | Not reported by the current advisory database. `glib` 0.18.5 remains (section 3). |
| `lru` | RUSTSEC-2026-0002 | `lru` 0.18.4 via `ratatui` 0.30.2. |
| `rand` | GHSA-cq8v-f236-94qc | 0.8.7 / 0.9.5 in the lock. |
| `notify` | Pre-v8.2.0 | 8.2.0. |
| `prismjs` (npm) | GHSA-x7hr-w5r2-h6wg | Pinned to 1.30.0 by a pnpm override; `pnpm audit` clean. |

Earlier resolutions from the 2026-05-06 revision (`openssl` 0.10.79, `postcss`, `astro`, `@astrojs/node`) are not re-checked individually here. None appears in the current audit output.

### Changed on 2026-12-01 (lockfile-only advisory bumps)

Semver-compatible `cargo update -p` only; no `Cargo.toml` changes. Verified with `scripts/audit-cargo.sh` on both lockfiles.

| Item | Previous state | Current state |
|------|----------------|---------------|
| `cookie` (root) | RUSTSEC-2026-0594 | 0.18.3. |
| `zstd` (root) | RUSTSEC-2026-0391 | 0.13.5. |
| `zstd-safe` (root) | RUSTSEC-2026-0398, -0403 and 10 unsound warnings | 7.4.1. |
| `rustix` (root) | RUSTSEC-2026-0486 (unsound) | 1.1.6. |
| `event-listener` (root) | RUSTSEC-2026-0221 (unsound) | 5.4.2. |
| `stable-vec` (root) | RUSTSEC-2026-0267 (unsound) | 0.4.3. |
| `curve25519-dalek` 5.0.0 (root) | RUSTSEC-2026-0620 | 5.1.0. The 4.1.3 entry remains (section 2). |
| `async-executor` (desktop) | Yanked 1.14.0 | 1.14.1. |
| `anyhow` (desktop) | RUSTSEC-2026-0190 (unsound) | 1.0.105. |
| `rustix` (desktop) | RUSTSEC-2026-0486 (unsound) | 1.1.6. |
| `tokio` (desktop) | RUSTSEC-2026-0386 (unsound) | 1.54.1. |

Removed from `.cargo/audit_ignore.txt`: the four fixed entries (RUSTSEC-2026-0391, -0398, -0403, -0594) and 17 entries that matched no advisory in either lockfile (RUSTSEC-2026-0235, -0338, -0339, -0340, -0341, -0342, -0381, -0382, -0383, -0385, -0418, -0459, -0523, -0524, -0538, -0544, -0592).

Not changed, and why: `crypto-bigint`, `curve25519-dalek` 4.1.3 and `rsa` (need major or minor-breaking bumps of the jsonwebtoken / RustCrypto chain); `zip` 1.1.4 and 7.2.0 (need the `gllm` chain to move to `zip` 9.x).

### Changed on 2026-12-08 (desktop quick-xml fix + exception renewal)

| Item | Previous state | Current state |
|------|----------------|---------------|
| `plist` (desktop lock) | 1.8.0 | 1.10.0. `cargo update -p plist --manifest-path panel-ui/src-tauri/Cargo.toml --offline`; lockfile-only, no manifest change (`tauri-utils` requires `plist ^1`). |
| `quick-xml` (desktop lock) | 0.38.4, matching RUSTSEC-2026-0194/-0195 | 0.41.0. Two packages changed; the desktop lock now has no matching advisory. |
| `.cargo/audit_ignore.txt` | 13 entries, every one expiring 2026-12-31 | 11 entries expiring 2027-03-31, each carrying its own reachability note and grouped by the migration that clears it. The two quick-xml entries were removed, not renewed. |

Verified: `scripts/audit-cargo.sh` exits 0 on both lockfiles with the quick-xml exceptions gone, and with the clock shimmed to 2027-01-01 both runs still exit 0 (every remaining advisory is ignored). With the clock at 2027-03-31 the root run fails again — that is the expiry working, not drift.

---

## 5. Items Deferred to Owner

- **Expiry 2027-03-31.** The 11 accepted advisories in section 2 stop being ignored on that date. Three chains clear them: `jsonwebtoken` 12.0.0 (with `rsa` 0.10 and `ed25519-dalek` 3.0.0) for `rsa` and `curve25519-dalek` (#4249); moving `alloy` to a k256 built on crypto-bigint 0.7, or dropping `dao-evm`, for `crypto-bigint` (#4250) - the jsonwebtoken migration does not touch that chain; and a `gllm` release on burn >= 0.22 / candle >= 0.11.1 for the eight `zip` entries. Either land them or renew the expiry with a new reason.
- **Dependabot coverage.** RUSTSEC-2026-0367, -0368 and -0369 (`zip`) have no open or dismissed Dependabot record. Check whether Dependabot tracks those advisories.

---

## Monitoring

- Gate: `scripts/audit-cargo.sh` (root), and `scripts/audit-cargo.sh --file panel-ui/src-tauri/Cargo.lock` (desktop). Requires `cargo-audit` on `PATH`.
- JS: `pnpm audit` at the repo root.
- GitHub: `gh api repos/southwest-ai-labs/xavier/dependabot/alerts?state=open`.
- Re-run all three before 2027-03-31 and whenever a dependency is upgraded.
