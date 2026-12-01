# Known Vulnerabilities & Warnings

*Last updated: 2026-12-01*

## Status Summary

- **Open vulnerabilities: none.** `scripts/audit-cargo.sh` exits 0 on both `Cargo.lock` and `panel-ui/src-tauri/Cargo.lock` (0 unignored vulnerabilities).
- **Dependabot: 0 open alerts.** 8 dismissed as `tolerable_risk` (section 2). Historical fixed alerts are not listed here.
- **pnpm audit** (workspace root, covers `panel-ui` and `docs/site`): 0 advisories.
- **17 advisories are accepted** in `.cargo/audit_ignore.txt`. Every entry expires on **2026-12-31**; after that date `scripts/audit-cargo.sh` stops ignoring them and the gate will fail unless they are fixed or renewed.
- **Informational warnings** (non-blocking, counted per lockfile): 16 unmaintained, 18 unsound, 1 yanked (section 3).

---

## 1. Open Vulnerabilities

None. No unignored advisory is reported by cargo-audit, pnpm audit, or Dependabot.

Open follow-up (not a vulnerability): `async-executor` 1.14.0 is yanked in `panel-ui/src-tauri/Cargo.lock`. The root lockfile already uses 1.14.1. Fix with `cargo update -p async-executor` in that lockfile.

---

## 2. Accepted / Ignored Advisories (expire 2026-12-31)

All 17 are listed in `.cargo/audit_ignore.txt` and are applied by `scripts/audit-cargo.sh`. Severity is the Dependabot rating where one exists; otherwise "not rated" means the advisory gives only a CVSS vector.

### Root workspace (`Cargo.lock`)

| Advisory | Crate (version) | Summary | Severity | Plan / reason |
|----------|-----------------|---------|----------|---------------|
| RUSTSEC-2023-0071 (CVE-2023-49092) | `rsa` 0.9.10 (via `jsonwebtoken` 9.3.0) | Timing side channel in PKCS#1 v1.5 decryption | Not rated (CVSS 3.1 vector) | No patched 0.9.x. Upgrade `jsonwebtoken` to a release that uses `rsa` 0.10 or later. |
| RUSTSEC-2026-0594 (GHSA-8wcq-xq25-7fhm) | `cookie` 0.18.1 | Private cookie nonces can repeat in forked processes | Not rated (CVSS 3.1 vector) | Patched in `>= 0.18.3`. Bump. |
| RUSTSEC-2026-0387 | `crypto-bigint` 0.5.5 | Timing variability in supposedly constant-time operations | Not rated | Patched in `>= 0.7.6`. Requires upgrading the RustCrypto chain used by the key stack. |
| RUSTSEC-2026-0620 | `curve25519-dalek` 4.1.3 and 5.0.0 | Scalar multiplication bug in the AVX-512 backend | Not rated | Patched in `>= 5.1.0`. Both versions are in the lock; bump both. |
| RUSTSEC-2026-0367 (GHSA-vv5m-jxxh-4627) | `zip` 1.1.4 and 7.2.0 | Setuid/setgid bits preserved on extraction | Not rated (no Dependabot record found) | Pulled only by the optional `local-gllm` feature (`gllm` 0.10.6 via `candle-core` / `burn-import`). Xavier's own `zip` is 9.5.1. Waiting on a `gllm` release that accepts `zip >= 9.0`. |
| RUSTSEC-2026-0368 (GHSA-4v9h-p7m9-rh26) | `zip` 7.2.0 (and 1.1.4) | Symlink targets outside the destination on extraction | Not rated (no Dependabot record found) | Same as above. |
| RUSTSEC-2026-0369 (GHSA-4684-h2q9-2vcp) | `zip` 1.1.4 and 7.2.0 | Permissions applied through symlinks on extraction | Not rated (no Dependabot record found) | Same as above. |
| RUSTSEC-2026-0429 (GHSA-q7v9-x93c-xqv3) | `zip` 1.1.4 and 7.2.0 | Process abort on symlink entry with large declared size | High (Dependabot #131) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0545 (GHSA-8hxf-qr8p-62x4) | `zip` 1.1.4 and 7.2.0 | AES entries returned without authentication check | Medium (Dependabot #132) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0546 (GHSA-hjqx-j4rw-g7xv) | `zip` 7.2.0 | Write outside destination via absolute or chained symlinks | High (Dependabot #133) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0547 (GHSA-9hj8-73fh-9963) | `zip` 7.2.0 | Legacy decoders preallocate declared size | High (Dependabot #134) | Dismissed `tolerable_risk`. Same `local-gllm` chain. |
| RUSTSEC-2026-0548 (GHSA-m665-v7pm-7grj) | `zip` 1.1.4 and 7.2.0 | Local-header names can differ from central directory | Critical (Dependabot #130) | Dismissed `tolerable_risk`. Same `local-gllm` chain. Owner decision 2026-11-30. |
| RUSTSEC-2026-0391 | `zstd` 0.13.3 | Data from an abandoned stream leaks into the next one | Not rated | Patched in `^0.13.4`. Bump. |
| RUSTSEC-2026-0398 | `zstd-safe` 7.2.4 | Uninitialised memory exposed on failed legacy-frame decompression | Not rated | Patched in `^7.4.0` / `>= 8.2.0`. Bump with the zstd chain. |
| RUSTSEC-2026-0403 | `zstd-safe` 7.2.4 | Uninitialised memory exposed on failed streaming decompression | Not rated | Same as RUSTSEC-2026-0398. |

### Desktop workspace (`panel-ui/src-tauri/Cargo.lock`)

| Advisory | Crate (version) | Summary | Severity | Plan / reason |
|----------|-----------------|---------|----------|---------------|
| RUSTSEC-2026-0194 | `quick-xml` 0.38.4 | Quadratic run time on duplicate attribute check | Not rated (CVSS 3.1 vector, DoS) | Patched in `>= 0.41.0`. Needs a newer `quick-xml` through the Tauri/wry chain; deferred for owner review. |
| RUSTSEC-2026-0195 | `quick-xml` 0.38.4 | Unbounded namespace-declaration allocation (DoS) | Not rated (CVSS 3.1 vector) | Same as RUSTSEC-2026-0194. |

---

## 3. Informational Warnings (Unmaintained / Unsound / Yanked)

These do not fail the gate. Items marked "fix available" have a patched version that is not yet in the lock.

### Root workspace (`Cargo.lock`): 11 unmaintained, 14 unsound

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
| RUSTSEC-2026-0221 | `event-listener` 5.4.1 | Unsound (`!Send` across threads via `StackSlot`) | Fix available: `>= 5.4.2`. |
| RUSTSEC-2024-0429 | `glib` 0.18.5 | Unsound (`VariantStrIter`) | Fix needs `>= 0.20`, blocked by Tauri's GTK 0.18 stack. Dependabot dismissed (#1, #19); the iterator is not used. |
| RUSTSEC-2026-0486 | `rustix` 1.1.4 | Unsound (xattr zero-length buffer) | Fix available: `>= 1.1.6`. |
| RUSTSEC-2026-0267 | `stable-vec` 0.4.2 | Unsound (panic safety in `clear`) | Fix available: `>= 0.4.3`. |
| RUSTSEC-2026-0395, -0396, -0397, -0399, -0400, -0401, -0402, -0404, -0405, -0406 | `zstd-safe` 7.2.4 | Unsound (10 advisories) | Fix available: `^7.4.0` / `>= 8.2.0`. Bump with the zstd chain (see section 2). |

### Desktop workspace (`panel-ui/src-tauri/Cargo.lock`): 5 unmaintained, 4 unsound, 1 yanked

| Advisory | Crate (version) | Kind | Note |
|----------|-----------------|------|------|
| RUSTSEC-2026-0543 | `chrono` 0.4.44 | Unmaintained | No patched version. |
| RUSTSEC-2024-0370 | `proc-macro-error` 1.0.4 | Unmaintained | No patched version. |
| RUSTSEC-2026-0370 | `zvariant` 5.15.0 | Unmaintained | No patched version. |
| RUSTSEC-2026-0372 | `zvariant_derive` 5.15.0 | Unmaintained | No patched version. |
| RUSTSEC-2026-0371 | `zbus_names` 4.3.4 | Unmaintained | No patched version. |
| RUSTSEC-2026-0190 | `anyhow` 1.0.102 | Unsound (`downcast_mut`) | Fix available: `>= 1.0.103`. |
| RUSTSEC-2024-0429 | `glib` 0.18.5 | Unsound | Same as root. |
| RUSTSEC-2026-0486 | `rustix` 1.1.5 | Unsound | Fix available: `>= 1.1.6`. |
| RUSTSEC-2026-0386 | `tokio` 1.52.0 | Unsound (`AsyncFd` I/O safety) | Fix available: `>= 1.53.3`. |
| (yanked) | `async-executor` 1.14.0 | Yanked | Root uses 1.14.1. See section 1. |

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
| `async-executor` (root) | Yanked | 1.14.1. (The desktop lockfile still has 1.14.0; see section 1.) |
| `chacha20` (root) | Yanked | 0.10.2; not reported. |
| Desktop stack: `fxhash`, `unic-*`, GTK3 bindings, `rand` 0.7.3 | Unmaintained / unsound warnings | Not reported by the current advisory database. `glib` 0.18.5 remains (section 3). |
| `lru` | RUSTSEC-2026-0002 | `lru` 0.18.4 via `ratatui` 0.30.2. |
| `rand` | GHSA-cq8v-f236-94qc | 0.8.7 / 0.9.5 in the lock. |
| `notify` | Pre-v8.2.0 | 8.2.0. |
| `prismjs` (npm) | GHSA-x7hr-w5r2-h6wg | Pinned to 1.30.0 by a pnpm override; `pnpm audit` clean. |

Earlier resolutions from the 2026-05-06 revision (`openssl` 0.10.79, `postcss`, `astro`, `@astrojs/node`) are not re-checked individually here. None appears in the current audit output.

---

## 5. Items Deferred to Owner

- **Expiry 2026-12-31.** The 17 accepted advisories in section 2 stop being ignored on that date. Either fix them or renew the expiry with a new reason.
- **Stale ignore entries.** `.cargo/audit_ignore.txt` has 17 entries that match no advisory in the current lockfiles: RUSTSEC-2026-0235, -0338, -0339, -0340, -0341, -0342, -0381, -0382, -0383, -0385, -0418, -0459, -0523, -0524, -0538, -0544, -0592. Remove them so the file reflects only live exceptions.
- **Dependabot coverage.** RUSTSEC-2026-0367, -0368 and -0369 (`zip`) have no open or dismissed Dependabot record. Check whether Dependabot tracks those advisories.

---

## Monitoring

- Gate: `scripts/audit-cargo.sh` (root), and `scripts/audit-cargo.sh --file panel-ui/src-tauri/Cargo.lock` (desktop). Requires `cargo-audit` on `PATH`.
- JS: `pnpm audit` at the repo root.
- GitHub: `gh api repos/southwest-ai-labs/xavier/dependabot/alerts?state=open`.
- Re-run all three before 2026-12-31 and whenever a dependency is upgraded.
