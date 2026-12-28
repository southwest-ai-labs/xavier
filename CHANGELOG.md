# Changelog

## [Unreleased]

## [1.4.2] — 2026-12-28

### Added
- **`--json` works on every CLI command** (alias `--agent`), with one output format for results and errors.
- **`/v1/memories/search` returns `count`, `path` and `score`** in full and hybrid mode.

### Changed
- **The panel has one side menu.** The top bar keeps only status and search, and the first-run guide is two steps that can be skipped.
- **Peer sync refuses loopback and private addresses** unless they are listed in `XAVIER_ALLOWED_SYNC_PEERS`.
- **Mesh pairing requires a pairing secret.**
- **`scripts/backup.ps1` uses the SQLite backup API and saves to `%LOCALAPPDATA%\xavier\backups` by default.** Pass `-BackupRoot` to use another folder.

### Fixed
- **A search for an exact name finds it.** Names such as `swal-core`, `src/lib.rs` or `1.4.1` lost their separators, and unrelated documents could rank above the match.
- **`/v1/memories/search` keeps the results it has when its time limit passes.** It used to discard them and answer with a plain keyword search.
- **Deleting a memory through v1 is fast on large stores.** Each delete rewrote the whole entity graph.
- **Searches no longer serve cached results after a write or a delete.**
- **Search filters work the same in MCP and HTTP.** Several fields, such as tags and clusters, were ignored.
- **Session context has the same limits in MCP and HTTP**: 150, 800 or 2,400 tokens for `shallow`, `medium` and `deep`. Any other depth is an error.
- **Deletes in the SQLite store remove the record and its index rows in one transaction.**
- **Backups made on Windows can be restored on other systems**, and the other way round.
- **Skill lists work on Windows without `HOME`**: the default store is found through `USERPROFILE`, and an empty list says how to set `XAVIER_SKILL_STORE`.
- **The self-update checks the copied program on Windows** and finds the user folder there.
- Panel controls have labels, work with the keyboard and show the focus.

### Security
- Peer sync and mesh requests check the resolved address, not only the name.
- Child processes that use a leased secret no longer receive the credentials of the daemon.

## [1.4.1] — 2026-12-26

### Added
- **`xavier hook session-start --client claude|codex`** gives an agent CLI the latest memories of the current repository when a session starts. It stores nothing and never blocks the agent. Setup: `docs/guides/MCP_INTEGRATION.md`.

### Changed
- **Proxy requests that use a leased secret need `XAVIER_SECRET_EGRESS`**, the list of hosts each secret may be sent to.

### Fixed
- **Deleted and pruned memories leave the search results at once.** Before, `/memory/delete` and prune kept them searchable until a restart.
- **Prune and clear delete in one batch**, and a search with query expansion scans the vectors once.

### Security
- Proxy requests are limited to the secret leased to their session.

## [1.4.0] — 2026-12-25

### Added
- **Xavier updates itself on Windows:** it replaces the installed program, restarts, and goes back to the previous version if the new one fails. Versions up to 1.3.0 need one manual update.
- **Clear update notifications:** available, installed, failed and reverted, with both versions, the reason and a link. `XAVIER_AUTO_UPDATE=notify` only announces releases. The updater stays off by default.
- **Remediation & Quarantine (`xavier-remediation`, `v1-audit` promoted to `release-safe`):** Added `xavier remediate` CLI (`status`, `semantic-audit`, `quarantine-scan`, `apply`, `link-code-graph`, `restore-quarantine`) and 4 read-only MCP audit tools.
- **Effective Quarantine & Verified `BackupGate`:** Excluded `embedding_status = 'quarantined'` rows from hybrid search, graph hops, filtered queries, `load_workspace_state`, backfill, and reindex workers; added `BackupGate::verify_on_disk` (<=24h receipt freshness, streaming SHA-256 verification, and read-only `PRAGMA quick_check`).
- **`xavier mcp` indexes the repository it starts in**, in the background, and follows its commits (`XAVIER_MCP_CODEGRAPH_SYNC=0` disables it). Before, the code graph tools stayed empty until a scan, which needed a running daemon.
- **`xavier code scan` and `code reindex` work without a daemon.**

### Changed
- **Conversations and self-management state follow the data dir** (`<data dir>/conversations`, `<data dir>/state`) instead of the shared `~/.xavier`. Existing files are copied on first use, and the originals are left untouched. A conversations database sealed with another data dir's key is not imported.
- **`tools/list` offers only the tools the caller can use**: `espacio_*` needs the root credential, and `memoryfragment_delete` is no longer listed.
- **New workspaces are no longer seeded with internal SWAL project notes.** The `system/swal` memory now only says who develops Xavier. Existing workspaces are not modified.

### Fixed
- **Searches work on large stores right after a start.** A first search that ran into the request timeout discarded the loaded memories, and the next one started over. They now load in the background, and no search answers from a store that is still loading.
- **`/v1/memories/search` fills its page.** Derived fragments took places in the result limit and were dropped afterwards, so a small limit often returned nothing. A best match larger than the response cap is now cut instead of dropped.
- **The panel shows only what the running build supports.** Training Studio, Introspection, Telegram and telecom are hidden when they are not compiled in, and sample data no longer appears as real peer, sync or wallet state.
- **Searches no longer wait for Ollama on every query when it is down.** A failed probe is remembered for 30 seconds.
- **Graph hops find encrypted memories.** The text match ran on the stored ciphertext.
- **Project tools accept the repository `xavier mcp` was started in** without `XAVIER_CODE_EXTRA_ROOTS`.
- **Indexing a large repository takes seconds or a few minutes, not tens of minutes.** Each symbol scanned the whole search table when stored, and approximate name matches were recomputed on every call.

### Removed
- **Panel views that never worked:** the Plugins tab, the recovery wizard that restored nothing, and the Slack, Teams and WhatsApp entries.
- **The unused `a2a` module.**
- **Trimmed `release-safe` & `default` dependency graph (`ADR-056` Phase B3):** Removed `telegram` (`teloxide` + duplicate `reqwest 0.12`) from `release-safe` (remains opt-in via `--features telegram`), moved `mdns-sd` behind the opt-in `mesh` feature, and moved `chronicle` (`pulldown-cmark`) behind the opt-in `chronicle` feature.
- **`xavier-plugin-protocol` unused crate and default `sqlx` Postgres coupling (`ADR-056` Phase B2):** Removed the unreferenced `crates/xavier-plugin-protocol` crate (external modules integrate via HTTP/MCP) and moved `sqlx` + `time` behind an opt-in `postgres` Cargo feature flag (off in `default`, `ci-safe`, and `release-safe`).
- **12 unused workspace crates and 9 opt-in `v1-*` feature flags (`ADR-056`):** Removed `xavier-audit-semantic`, `xavier-cortex`, `xavier-decision-engine`, `xavier-decision-ondevice`, `xavier-ffi`, `xavier-net-router`, `xavier-social-vault`, `xavier-spaces`, `xavier-training-exporter`, `xavier-transport-iroh`, `xavier-v1-contracts`, and `xavier-v1-runtime`, along with feature flags `v1-decision`, `v1-spaces`, `v1-mesh`, `v1-vault`, `v1-cortex`, `v1-runtime`, `v1-ffi`, `v1-cognitive`, and `v1-all`. `v1-audit` remains with `xavier-audit`, `xavier-audit-bridge`, and `xavier-remediation`.
- **Benchmark reports that did not support their claims**, together with result files and training scripts containing internal data. `docs/benchmark/README.md` lists what a published score needs.
- Real names in tests, examples and docs are now fictional.

## [1.3.0] — 2026-12-19

Cycle 1 milestone cut on `main` (`14517b012`, PR `#4343`); `release/0.2.x` remains frozen at `v0.2.32` (`468ca1998`).

### Added
- **Core v1 Rust workspace (14 additive crates behind `v1-*` opt-in feature flags):** `xavier-v1-contracts`, `xavier-audit`, `xavier-audit-bridge`, `xavier-audit-semantic`, `xavier-spaces`, `xavier-net-router`, `xavier-transport-iroh`, `xavier-social-vault`, `xavier-decision-engine`, `xavier-decision-ondevice`, `xavier-cortex`, `xavier-v1-runtime`, `xavier-ffi`, and `xavier-training-exporter` (aligned with `ADR-055`, `RFC-001`, `SPEC-002`, `SPEC-003`).
- **Unified version sync:** Synchronized 19 workspace and desktop manifests (`Cargo.toml`, `panel-ui/package.json`, `panel-ui/src-tauri/Cargo.toml`, `tauri.conf.json`, and member crates) to `1.3.0` (`rust-version = "1.95"`).
- **Multi-platform signed release:** Published `v1.3.0` with 17/17 CI checks green, `minisign`-signed multi-platform artifacts, and GHCR Docker image (`ghcr.io/southwest-ai-labs/xavier:1.3.0`).

## [0.2.32] — 2026-12-15

The `v0.2.31` tag exists but its release run failed and published nothing; 0.2.32 is the first published release with everything listed under [0.2.31] below.

### Fixed
- **Release: Windows installer check** (#4326). `installer/build-installer.ps1` leaves the session in `installer/`, so the release step looked for `dist\XavierInstaller.msi` in the wrong directory and failed the 0.2.31 run although WiX had built it. Paths now resolve from `$GITHUB_WORKSPACE`, and archive names stay flat when `release.yml` runs on a branch.
- **E2E mesh private sync** (#4323). The test queried node B before its Iroh receiver was listening; it now waits (bounded to 30 s) for both receivers. Test-only.
- **Ledger verification** (#4324). Three `src/` test ids are declared by module path so `verify-pipeline.sh` executes them (the `file.rs::fn` form matched 0 tests).
- **Docs** (#4331). The Windows service guide points at `E:\proyectosSWAL\apps\xavier`.

## [0.2.31] — 2026-12-15

### Added
- **Fases 1–6 and B–D integrated** (#4316, #4320). Hexagonal ports with fallback, vpack PQ2, RAG gap ledger, BYO storage with the chain bridge, and the Training Studio (Colab/Drive with `drive.file` OAuth and P3 redaction of local paths before export). `HybridRetrievalPipeline` with `LexicalWindowReranker` now backs `/memory/search`, `/v1/memories/search` and MCP `mem_search`/`mem_context` (query-based lookups; `mem_context` by explicit id bypasses it). On the HTTP endpoints a backend error answers 503 with a `degraded` flag instead of an empty 200; over MCP it returns a tool error. `/health` reports `capabilities` with secrets redacted. `SwalChainMarketGate` (Ed25519 account ids) is always on in market-v2 and fails closed (503) without a chain RPC; new `XAVIER_SWAL_CHAIN_STANDBY_RPCS`.
- **Multiplatform builds** (#4320): Android APK (Tauri 2 mobile, remote API URL configurable via `VITE_XAVIER_API_URL` or login), Linux desktop (AppImage/deb/rpm), Windows installers (msi/exe) and server packages (x86_64/aarch64). macOS ships the CLI; no `.dmg` yet.

### Security
- **Panel credentials are bound to the origin that issued them** (#4320). HTTP requests carrying the Xavier API token use one primitive (`authorizedFetch`); WebSocket and EventSource URLs use origin-checked builders that remove a caller-supplied `token` parameter and append a token only when it is authorized for the target origin. A token is never attached for an origin other than its recorded issuer. `authorizedFetch` strips caller-supplied authentication headers and forces `redirect: "error"` when it attaches a token. Provenance is immutable; legacy plain `xavier.rt` values are rejected. A checker-based guard test fails the build on credential handling outside four allowlisted modules. Google Drive OAuth for the Training Studio is handled separately. Magic-link login is only offered when the panel targets `xavier-cloud.swal.network`.
- **The desktop token only reaches the app's own documents** (#4320). The Tauri init script writes `xavier_desktop_token` only when the page origin is the app itself (`tauri:`/`tauri.localhost`, plus the dev URL in debug builds), and the panel only sends it to the loopback base the native shell reports.
- **Server-side auth hardening** (#4316, #4320): remote BYO bearer only over https (http allowed for loopback only), constant-time comparison without a length leak, malformed, empty, duplicate or conflicting credential headers answer 400, and the Training Studio permission has a denial test.
- **P3 redaction covers absolute, embedded, quoted, `file://`, `~` and Windows paths** with a linear-time scanner that fails closed to end of line on an ambiguous quote.

### Changed
- **CI builds once and tests many** (#4318): one nextest archive feeds the 14 suites; wall-clock 35 min → 15 min 40 s. Windows and macOS cross-platform jobs run on every Rust change, PRs included; the archive integration suites run on `main` and with the `full-ci` label.
- Pre-existing failing tests in suites 01 and 12 fixed (#4317).

## [0.2.30] — 2026-12-09

### Fixed
- **The detached updater hands the target SHA to the unit, not to the script** (#4270). The 0.2.29 form emitted `--setenv=XAVIER_TARGET_SHA=<sha>` after the `--` separator, and `systemd-run` only reads `--setenv` as an option before it: after the separator the flag became a program argument, so the transient unit never got the variable and the deploy hook fell back to the checkout's `HEAD`, building `30f8707` instead of the target `3c393e9`. `build_hook_command` now emits `--setenv` before `--unit`/`--`, and the hook-args test asserts the flag's position (`setenv_at < separator_at`) instead of only its presence, so the regression cannot pass on a reordering. `scripts/deploy-local-xavier.sh` also parses the stray positional `--setenv=...` form as a fallback, so a node still running the 0.2.29 binary can fast-forward to the target without waiting for this release. The 33-test auto-update suite and `bash -n` are green.

## [0.2.29] — 2026-12-09

### Fixed
- **The detached updater unit is handed the SHA it must install** (#4267). The earlier hook chain set `XAVIER_TARGET_SHA` with `Command::env`, but `systemd-run` does not forward the client environment to the transient unit it starts, so the only production path saw no target: the 2026-12-09 end-to-end run left no fast-forward line in the deploy log and stamped the checkout's `HEAD` instead of the target SHA, making the guard inert where it mattered. `build_hook_command` now also passes `--setenv=XAVIER_TARGET_SHA=<sha>` alongside `.env()`, and the hook args test pins `--property=Type=exec`, `--same-dir`, `--expand-environment=no` and the `--setenv` value that the merged test had dropped. The auto-update suite (33 tests) covers both the detached command and the recorded SHA.

## [0.2.28] — 2026-12-09

### Fixed
- **An auto-update now reports applied only what it actually applied** (#4262). The node stayed on 0.2.25 through three releases while every cycle logged "Silent update applied": `scripts/deploy-local-xavier.sh` was committed as 100644, so spawning it failed with `EACCES`, and both call sites discarded the spawn result and saved the SHA as applied regardless. The hook is now committed 100755, `run_update_hook_or_fail` fails before `save_last_known_sha` when it cannot start (so the next tick retries instead of swallowing the failure), and `last_main_sha` no longer advances for an update that never ran. The hook runs detached from the service cgroup as a transient `systemd-run --user --collect` unit with a unique unit name and `--property=Type=exec`, `--same-dir` and `--expand-environment=no`, so its own `systemctl stop` no longer kills it mid-install under `KillMode=mixed` (observed 2026-12-09, node left down); a `systemd-run` start is trusted only after an executable-bit pre-check (`is_executable_file`: regular file plus an execute bit) and a checked unit exit status, and a missing user bus fails closed.
- **The updater builds the commit it saw, not whatever is checked out** (#4262). The SHA is recorded as soon as the hook is known to have started, before the notification providers are awaited, so a detached hook that stops the service cannot make the startup check deploy the same SHA twice. The updater passes `XAVIER_TARGET_SHA` and the hook fast-forwards to it (`git fetch` + `merge --ff-only`), so a dirty or divergent checkout fails closed instead of installing the wrong tree. The auto-update suite (33 tests) pins both regressions: `a_hook_that_cannot_start_does_not_record_the_sha_as_applied` hands `apply_silent_update` a 0644 hook in a tempdir and asserts an error with no `.last_main_sha`, and `the_update_hook_escapes_the_service_cgroup_when_systemd_run_exists` pins the detached command, `Type=exec` and `XAVIER_TARGET_SHA`.
- **Panel UI reads hostile responses defensively** (#4263). Magic-link login no longer throws a `TypeError` when a response carries no headers, non-JSON auth responses are rejected, session verification is awaited, quota division by zero is guarded, the marketplace probe requires a JSON content type, and `DataNodeDashboard` restores real timers in a `finally` block.

### Security
- **Secret egress is allowlisted and never redirected** (#4263). `upload_capsule` and `download_capsule` vet the endpoint before the `Bearer` token is read — https only, `.supabase.co` / `.r2.cloudflarestorage.com` or an exact `XAVIER_CAPSULE_ALLOWED_HOSTS` entry, loopback only with `XAVIER_CAPSULE_ALLOW_LOOPBACK=1` — and build one client with the no-redirect policy instead of silently falling back to 10 redirects. `CloudPeer::new` rejects a `pgheart.url` that is not https on a `<project>.supabase.co` host or an exact `XAVIER_SUPABASE_ALLOWED_HOSTS` entry, and the PgHeart plugin stays inert (no request, no header) when validation fails. All five egress allowlist variables are registered in the env registry, so an operator can close egress without reading the source.
- **Three gates that could report green while verifying nothing now fail closed** (#4263). `fast-gate.yml` regains a blocking secret scan (`scripts/check-secrets.sh` with a pinned gitleaks) over the incoming commit range as the required `Shadow Fast Gate` step, with classification kept as an explicit non-blocking report; `affected-tests.sh` no longer runs clippy with `|| true`, so a compile error outside the diff fails instead of printing the green line; proxy lease admission and accounting return `ProxyError::RateLimitUnavailable` (HTTP 503) instead of admitting on an unreadable counter, and `check_rpm_limit` no longer turns a failed count into "0 used". Both new deny paths have end-to-end tests that fail when the call sites revert to fail-open.
- **Crypto and market boundaries hardened** (#4263). The DEK-wrapping nonce is derived from a domain-separated SHA-256 digest instead of copying the DEK's own bytes into the nonce, and session-key reads recover from a poisoned lock; DEKs wrapped before this change stay decryptable with the old nonce form and are re-wrapped when rewritten (documented, no migration). IVN evaluation can no longer report `Passed` with zero validators assigned, X25519 wrap/unwrap rejects non-contributory shared secrets, signed-request skew uses `abs_diff` to avoid `i64` overflow, grant hex is canonicalized to lowercase before storage — so a client must sign the lowercase form it sends — and listing updates enforce `price_floor_credits` like creation does. `verify_and_open_pack` is `pub(crate)`, leaving the receipt variant as the public verification entry point.
- **Auth, rate limiting and code-graph guards** (#4263). A `DB_MASTER_KEY` shorter than 32 bytes is rejected instead of panic-sliced, the agent rate limiter is bounded to 10k tracked keys with expiry pruning so spoofed client keys cannot exhaust memory, `rate_limit_middleware` answers 503 when the limiter cannot be read, the espacio Admin check in `may_manage_links` is restored, the code-graph CLI no longer panics on a missing subcommand, the plugin descriptor clone no longer re-reads the registry under a write lock, token previews no longer slice a non-char boundary, and `xavier-embed-ort` validates that `last_hidden_state` exists, is rank 3 and has a positive hidden dimension before indexing it.

### Added
- `scripts/swal-queue.sh` — file-island work queue (`add`/`list`/`claim`/`done`/`fail`/`who`, exit 2 on conflict) with its lifecycle and agent protocol in `docs/AGENT_QUEUE.md`; `scripts/swal-swarm.sh` — bounded swarm runner over detached worktrees (#4263).

### Changed
- `scripts/cargo-agent.sh` accepts `SWAL_CARGO_PACKAGE` so the non-`xavier` crates can run through the shared build semaphore, and every run writes its own log file instead of a fixed `/tmp/cargo-agent-<kind>.log` that two sessions could overwrite (#4263).
- `docs/reference/ENV_VARS.md` and `env_vars.toml` regenerated from the registry; CI's env-var check passes (#4263).

## [0.2.27] — 2026-12-09

### Fixed
- **Mesh pairing codes are minted into the registry the join route reads** (#4258). `xavier mesh pairing-code` and the HTTP mint endpoint now mint through the running daemon (`POST /v1/mesh/peers/generate-code` with the CLI token), so a packaged systemd install no longer mints a secret into its own data dir while the daemon reads another. The canonical registry is `<workspace_dir>/data/mesh/pairing-secrets.json` (0600, atomic rename); the CLI writes it locally only when the daemon connection fails, a daemon that answers but refuses (for example a mesh-license 403) is reported as an error, and `XAVIER_PORT` selects the same daemon for mint and private-sync. The legacy `<config dir>/mesh_pairing_secrets.json` stays readable as a one-time migration (a corrupt or unreadable file warns and is ignored) and is retired to `*.migrated` on the first canonical write, so a secret consumed through the migration cannot be replayed. Mint and consume are serialized in-process, `build_app` mounts F12 through `f12_data_dir_for(&state.workspace_dir)`, and an empty or relative workspace dir is rejected instead of resolving a cwd-relative path. Covered by tests for daemon mint → join/handshake, unreachable-daemon and license-refusal paths, legacy migration/retirement, unreadable canonical file, port selection, and the production router.

## [0.2.26] — 2026-12-08

### Added
- **Sovereign DEK gate for `market-v2`** (`XAVIER_SWAL_CHAIN_RPC`): grant creation and both grant-read routes verify a `swal-chain` access receipt before returning a wrapped dataset key. The buyer is the signed request's ed25519 `AccountId` and the wrap key must be its Montgomery form; dataset id and content hash come from the listing (`on_chain_dataset_id`, `on_chain_content_hash`). Missing receipt → 403, node down/invalid config → 503, no key without a positive receipt. Off when the variable is unset. See ADR-054 (#4234).
- **`market_v2::client` — the missing grants client for the local pilot.** `MarketClient` signs every call with the caller's ed25519 account, `BuyerIdentity` derives the X25519 wrap key from that account (Montgomery link), `publish_pack_listing` derives the on-chain binding from the pack bytes, and `verify_and_open_pack` recomputes the content hash over the downloaded bytes before parsing the pack. Plaintext `http://` stays on loopback; `https://` uses rustls. End-to-end pilot test: publish → receipt → grant → signed read → unwrap → verified pack → local decrypt, with a loopback `swal-node` stub and no funds (#4234).
- `Signer::sign_message_hex` in `xavier-market` for protocol messages that carry their own domain tag (the access-grant bytes).
- **MCP 2026-07-28 result envelope**: every result carries `resultType: "complete"`, and the tools/resources/prompts lists, `resources/read` and `server/discover` also carry `ttlMs: 0` and `cacheScope: "private"` unless a handler set them, so strict clients (Python MCP SDK 2.0) no longer reject `tools/list`. Earlier revisions allow the extra result keys, so older clients are unaffected (#4197, ADR-053).
- **Opt-in code-graph index watcher** (`XAVIER_CODEGRAPH_WATCH=1`): the HTTP daemon watches its workspace repo and applies file changes to that repo's own `.xavier/code_graph.db`, only when the graph already exists. Indexing runs on the blocking pool and events under ignored directories are dropped on the notify thread (#4197).
- **`GET /code/sidecar/status` is mounted**, and `xavier index status` reports files/symbols/age/stale from the repo's own graph, exiting non-zero when the index is missing or empty (#4195).

### Changed
- **Code-graph data is per repository.** `xavier code sync --git` and `POST /code/sync` write `<repo>/.xavier/code_graph.db` instead of the daemon's shared graph; `XAVIER_CODE_GRAPH_DB_PATH` applies only to the daemon's own workspace, `find`/`stats` no longer fall back to the shared legacy database, and a sync no longer cancels its post-scan bookkeeping when the client disconnects (#4195, #4198). `scripts/codegraph-quarantine-legacy.sh` reports a leftover shared graph and moves it to quarantine on `--apply`.
- **Docker Compose defaults point at the published image**: `ghcr.io/southwest-ai-labs/xavier:latest` (overridable with `XAVIER_IMAGE_TAG`) replaces the never-published `xavier:0.0.1` tag, `host.docker.internal` maps to the host gateway so the default Ollama URLs resolve on Linux Docker, and `docker-compose.dev.yml` documents the `-f` override instead of a profile that does not exist (#4251).
- **The docs site builds as static output again**: `docs/system` drops the Node adapter so its static build emits a single `dist/index.html`, and `docs/site` declares `output: "static"` with no adapter; the in-repo markdown trust decision is documented and covered by a `node:test` guard in `deploy-docs.yml` (#4204).
- **Installer docs**: Linux-only artifact labels corrected and the v0.2.25 download recipes refreshed across the README, quickstart, Windows guide and downloads page (#4252).
- **Dependencies**: rust-minor group bumped, 20 crates (#4192); `serde_json` 1.0.157 (#4203); pending frontend npm updates applied (#4199). Foundry projects pin `evm_version = "shanghai"` so contract builds are reproducible, and the release workflow refuses to publish a project without the pin or with tracked compiled output (#4202).
- **CI**: actions bumped — rust-toolchain (#4187), setup-java (#4188), install-nix-action (#4189), attest-build-provenance (#4190), dependency-review (#4191).

### Fixed
- **Revoked or expired grants no longer release a key after a slow chain check.** The grant read re-reads the record from the store after the node round trip, so a revoke or expiry that lands during the `await` returns the sanitized grant. Covered by three regression tests (single read, buyer list, expiry) that fail without the re-read.
- **Maloca registry load errors are reported as typed errors.** A registry that cannot be parsed now answers 503 instead of silently falling back to an empty or partial state, and poisoned locks are recovered on the request path (#4207).
- **`f12_routes` answers 503 instead of panicking** when the registry state cannot be loaded: load helpers return `RegistryUnavailable`, the response is the standard `ErrorResponse` with `code: SERVICE_UNAVAILABLE`, the failing path and cause are logged once, a failed load is cached by file length + mtime so a repaired file recovers without a restart, and a missing file still yields an empty registry (#4233, closes #4153).
- **Test-only store ids no longer write into the repository.** `test_*` / `conv_test_*` ids resolve to `<data dir>/tests/<id>.db` in production (never the process working directory), honour `XAVIER_TEST_STORE_DIR` when set, and use the process temp root only under `cfg(test)` / the `test-utils` feature (#4208).
- **Ledger metadata is recomputed on every promoter run**, dry runs included, and reported as `present/stale/written/values/drift` in the JSON report plus a metadata section in the Markdown report; only `--apply` writes, `percent` stays a legacy alias of `overall_progress_pct`, and `last_verified` moves forward only on a successful run (#4244).
- **The ledger promoter opens its PR when only metadata drifted**: the propose gate also reads `report.metadata.stale`, so a metadata-only run no longer leaves the derived block stale forever (#4255).
- **Desktop quick-xml advisories cleared and audit exceptions renewed**: `plist` 1.10.0 + `quick-xml` 0.41.0 in the Tauri shell drop RUSTSEC-2026-0194 and RUSTSEC-2026-0195, and the 11 remaining exceptions now expire 2027-03-31, grouped by the migration that closes each one (#4247).
- **`get_code_graph` returns `structuredContent`** when the repo dump exists: `structuredContent` is the summary, the text stays the full dump, `dump_path` is always relative, and the documented contract matches the behaviour (#4248).
- **The Windows installer fails closed.** `build-installer.ps1` aborts on a missing or empty `xavier-tui.exe`, or a missing/empty/placeholder panel `index.html`, instead of packaging a 0-byte binary or a stub UI, and checks the cargo build exit code. `install.ps1` finds `.env.example` under `irm ... | iex` and always provisions `%LOCALAPPDATA%/Xavier/config/.env` with the generated token (#4253).
- **Test hygiene**: QMD lexical score equivalence inputs pinned (#4205); the code-graph sidecar guard test isolated from ambient environment (#4206); production test-store routing pinned and the env test isolated (#4256).

### Removed
- `xavier-market` `settlement` module (unused Amoy settlement/escrow planning); `market.settlement=on_chain` and `market.anchor_mode=live_amoy` are still rejected at startup.

## [0.2.25] — 2026-12-06

### Added
- **Auto-Update Modalidad B & Blue-Green Resilience**: Wired `SlotManager` and `RollbackSentinel` into `MemoryDaemon` via `AutoUpdateService::with_node_resilience()`, and added GitHub Releases binary auto-updating (`XAVIER_UPDATE_MODE=release`) with fail-closed SHA-256 verification, sandboxed canary pre-flight, atomic slot swap, and rich changelog notifications.
- **Release gate**: releases require a green full ledger run (#4193); checksums are signed and the signature is verified before an auto-update.
- **Experimental features** partitioned behind cargo flags (`experimental-*`); V1.1 route groups gated behind `v1-deferred-routes`.
- **CAPTCHA** token required on password login (#4181); Telegram webhook secret format validated (#4185).
- **Tooling**: low-noise `scripts/cargo-agent.sh` wrapper (#4186); SWAL ship gate (`REVIEW.md`, `.swal/policy.yml`, `scripts/swal-gate.sh`).
- **Tests**: end-to-end coverage through the production router for auth2, clavis, secret MCP, navigation, agent, session, context, skill, health, system, usage, notification and plugin routes (#4178, #4179, #4183, #4184).

### Changed
- **Security hardening** across audit pillars: role permissions enforced on mutating routes by default, session creation restricted to root credentials, Maloca reads require auth, destructive maintenance kept on the HTTP admin surface, untrusted memory results framed, workspace queries bound to locally issued grants, client-side token fallback removed, content security policy on daemon-served panel pages, backup restores validated and staged before swap.
- **Dependencies**: bundled SQLite upgraded (rusqlite 0.42, sqlx 0.9), `serde_yml` replaced by `serde_norway`, advisory-affected lock entries patched, stale audit ignores pruned.
- **CI**: actions pinned to commit SHAs, workflow permissions and checkout credentials hardened, secret and dependency scans enforced, llvm-cov coverage for lib and integration tests, Rust lint results required in the CI gate.

### Fixed
- Handler panics now return 500 and poisoned locks are tolerated; shared HTTP client keeps timeouts and a redirect limit; concurrent QMD lazy loads happen once; repo-scoped code-graph queries isolated (#4182).
- Test utilities excluded from shipped builds; daemon credentials kept out of child process environments; offline model names and download URLs validated.
- AppImage packaging and desktop smoke-test fixes in CI.

### Security & CI/CD
- **Release & Installer Integrity**: Fail-closed SHA-256 verification in `scripts/install.ps1` and `.sha256` sidecar emission for `.msi`, `.exe`, `.deb`, `.rpm`, and `.AppImage` artifacts.
- **Docker & Workflow Hardening**: Bound Compose host ports to `127.0.0.1`, dropped root privileges in `docker/benchmark-runner.Dockerfile`, removed `docker.sock` mount in benchmark compose, added explicit `permissions` and `persist-credentials: false` across GitHub Actions workflows.

## [0.2.24] — 2026-11-22

### Added
- **Encrypted P2P chat, isolated file sandbox and DAO governance** (`telecom`): `DirectChatView` carries encrypted peer chat with attachments and clearance levels, `FileSandboxModal` an isolated file-transfer surface, `ShareContextModal` RAG/code/config/graph context sharing, and `MeshHubView` a `DaoGovernancePanel` with proposals, for/against/abstain votes and validator penalty metrics.
- **V1.0 sanitization and MCP transport isolation**: the hardcoded root license signing seed (`SWAL-COMMERCIAL-LICENSE-KEY-2026`) is gone from production code (the literal survives only as a test fixture), so a license can no longer be forged from source, shell-execution MCP tools are restricted to local Stdio IPC, and the deprecated `serde_yaml` is replaced by `serde_yml` 0.0.12.

### Fixed
- Panel session hash hydration restored synchronously with the operator role; P2P memory sync routes keep direct peer invocation behind the SSRF/traversal guards; D-Bus keyring tests run against a dead bus address so Secret Service autolaunch no longer stalls the suite; manifests synchronized to 0.2.24, env vars documented, Windows symlink mode fixed and the wallet rollup trigger restored.

### Security
- SSRF and path-traversal defences on the memory sync endpoints, the Cloudflare Pages proxy hardened, panel-UI hash privilege escalation closed, fake UI counters and `setTimeout` latency mocks removed, and poisoned mutexes handled across the HTTP handlers.

## [0.2.23] — 2026-11-22

### Changed
- **Workspace migrated from `chrono` to `jiff` and `croner`** (#4080) across 12 commits: core-logic and satellite crates (`code-graph`, `xavier-crypto`, `xavier-wasm`), mesh/sync/api/auth2/recovery, memory consolidation/decay/access telemetry, QMD search and hybrid ranking, belief graph and retrieval navigation, retrieval gating, security/enterprise/timeline/agent registry, server routes/MCP tools/session modules, TGD/checkpoint/cycle breaks, and the espacio and HTTP adapters.

### Fixed
- Telegram login and memory-record creation use `jiff` timestamps.
- D-Bus isolated in `test_mesh_keystore`, affected-tests suite targets resolved, and the nextest serial-group override fixed for the environment-mutating tests.

## [0.2.22] — 2026-11-21

### Added
- **Resilient auto-update proof of concept**: blue-green A/B binary slots, a `RollbackSentinel` canary health gate and a 500 ms startup check.
- **Security sanitization**: a committed Telegram bot token purged, local MCP secrets scrubbed, the corrupted RustSec advisory mappings fixed and `scripts/audit-cargo.sh` added.
- Method homonym collision guard and SQLite fallback in the wiki linter (#4072).
- Panel theme token unification and session resilience.
- One-line installers and coding-agent prompt in the docs (#4071), with release reusable-workflow permissions fixed.

### Changed
- `sysinfo` 0.40.4 and MSRV 1.95 (#4076); `@tauri-apps/api` and `@tauri-apps/cli` 2.12.5, `@biomejs/biome` 2.6.8, `motion` 14.14.0, `lucide-react` 1.73.0, `jsdom` 31.0.1, `postcss` 8.5.33 and `@playwright/test` 1.65.1 (#4047, #4048, #4049, #4053, #4069, #4078, #4085, #4086), the 11-crate rust-minor group (#4051), and `actions/checkout` 4 → 7 (#4084) with `actions/upload-artifact` 4 → 7 (#4083).
- Version strings synced to 0.2.21 in `Cargo.toml` and both `package.json` files, then to 0.2.22 with the Tauri manifests; verified ledger features promoted (#4070) and the chrono → jiff migration recorded as an audit backlog item.

### Fixed
- **Audit gap remediation**: permissive CORS replaced by an origin allowlist, admin endpoints protected, security-header middleware added, shell injection in `XAVIER_UPDATE_HOOK` closed with safe tokenization and metacharacter validation, capacity enforcement and idle-key eviction added to `TelecomRateLimiter`, telemetry sample/key eviction scheduled in the daemon, and `project_root` propagated through the AST parsers for multi-project code-graph isolation.
- Vesting cliff month-rollover logic and the inverted queue-depth metrics corrected; canonical terminal glassmorphism restored, top-navigation margin collisions and mobile status-bar overflow fixed, fake simulation loops removed, and the notifications dropdown date guard fixed.
- `aarch64-apple-darwin` release runner moved to `macos-latest` (#4073) and AppImage repack squashfs permissions fixed (#4077).
- Test isolation preserves test-owned environment directories; the panel-UI theme notification contrast test and typecheck pass.

## [0.2.21] — 2026-11-18

### Added
- **CodeGraph knowledge pipeline CI and Brain 2 VRAM dashboard** (#4065): the living wiki engine, its SQLite container and the VRAM Graph-RAG dashboard in `panel-ui`, with the knowledge-packaging pipeline in CI.
- **Native desktop automation** (#4065): a computer-use visual UI capture skill, a shortcut-terminal launch fix and desktop session persistence.

### Fixed
- Panel UI keeps `chat` as the default top tab while still honouring a URL or stored Brain 2 selection, and the wallet `genesisNode` domain is restored to `xaviercloud.swal.network`.
- CI jobs pass again: GPU VRAM test link types, auth domain mock, sync test timeout, clippy struct defaults, W30.11 dossier guard, memory symbol candidate links, wiki MCP tool contract and frontend e2e timeout.

## [0.2.20] — 2026-11-18

### Added
- **PureRAG Real-Time Retrieval Explorer**: Zero-AI inverted UI with human titles, authentic mtime dates, keyword match badges (`🔥 nx`), Codebase and Session badges, full SWAL codebase indexing (853 files, 45,077 embeddings), and auto-recovering 401 Unauthorized handling (REQ-088, #3931).
- **Cognitive Memory & Retrieval Algorithm Improvements**:
  - **Bi-directional Associative Multi-Hop Re-ranking**: Multi-hop pathfinder associative graph traversal (#3937).
  - **ContextZone-Differentiated Memory Pruning Protection**: Protection of active workspace and project memory zones during GC sweeps (#3936).
  - **Personalized PageRank (PPR)**: Multi-agent belief graph traversal with normalized entity IDs (#3935).
  - **Ebbinghaus Forgetting Curve**: Spaced retention stability ($R = e^{-t/S}$) for long-term memory consolidation (#3933).
  - **Soft Query-Time Memory Decay**: Dynamic recency weighting in hybrid vector/lexical retrieval without destroying foundational knowledge anchors (#3932).
- **Core Wave 100 & Light-Theme Studio UI**: Complete light theme contrast (`studio-bone`), telemetry audit trail (`#/telecom/audit-trail`), file transfers, voice note player, WebAuthn keys (#3931).
- **Sentinel & Quota Monitoring**: Cloudflare quota sentinel script and automated GitHub Action cron monitor (`cf-quota-sentinel.yml`).
- **Embedding & Orthogonal Model Assets**: `xavier-embed-ort` crate (#3822), on-demand multimodal embedding selector (#3824, #3831), zero-Ollama asset downloader.
- **Security & Threat Model**: CSPRNG entropy verification, Turnstile edge verification, and replay resistance (#3817).
- **CLI & Onboarding**: Interactive 2FA challenge prompt in `xavier login` (#3867), Zero-Handoff context capsule upload to Cloudflare R2 (#3864), deep chunk SHA256 verify and dry-run restore drills (#3863).

### Changed
- Refactored `panel-ui` authentication to support passwordless magic-link sessions, desktop token auto-hydration, and instant PureRAG navigation.
- Desktop daemon launcher and NixOS wrapper auto-export `XAVIER_TOKEN` and start directly in PureRAG mode.
- System resources status bar badges dynamically adapt to mobile and desktop viewports.

### Fixed
- **PureRAG 401 Unauthorized Self-Healing**: Automated token sanitization and fallback recovery on invalid operator credentials.
- **Hybrid Search Latency**: Systemd drop-in configuration adjusting search deadline to 10s and embedding fallback budget to 5s.
- **Gitleaks Test Sanitization**: Prevent dummy API keys in telemetry tests from triggering false-positive secret leaks.

## [0.2.19] — 2026-10-24

### Added
- **Explain**: `POST /v1/explain` mounted with real sources and the configured LLM (#3545), LLM explanations rendered as generative UI (#3536), call-graph evidence for code explanations (#3537).
- **Maloca panel**: Roadmap and Explain tabs (#3544).
- **Explain** uses its own LLM configuration instead of the global fallback chain (#3562).
- **MCP context snapshots** for context save/restore, opt-in via `XAVIER_CONTEXT_SNAPSHOTS=1` (off by default) (#3555).
### Changed
- **Mesh sync**: the receiving node decides the destination workspace (#3553).
- **Health**: an unconfigured LLM is reported as information instead of a degraded subsystem; no default model is assumed (#3558).
- Tauri-generated mobile scaffolding marked as linguist-generated (#3563).
- Scripts: a linked worktree can opt in to CI-deferred cargo checks (#3546).
### Fixed
- **Daemon startup**: `/health` and 503 responses are served while starting instead of a long accept hang (#3549).
- **Explain** resolves the git repository that contains the explained file (#3561).
- **Claude 5 providers**: temperature omitted for Claude 5 models, Anthropic error messages surfaced, and more room to think before answering (#3565, #3566).
- **Windows release build**: unix-only signal code gated, WiX MSI build fixed (#3548).
### Security
- Conversation sealed fields are bound to their row context (#3557).

## [0.2.18] — 2026-10-23

### Added
- read-only skills inventory script (#2974)
- **`xavier users` onboarding CLI** (#2541): `create`, `totp-enroll`, `totp-disable`.
- **Observability contract E2E** (#2578, WAVE-29.10): `tests/observability_contract.rs` boots a hermetic `xavier http` and asserts `/health` / MCP `health_check` / stats consistency; new CI job *Rust Integration (Observability Contract)*.
- **`/health` reports `version` and `degraded_reasons`** (#2568, #2574): one `host:<cpu|memory|disk>` or `subsystem:<database|embedding|llm|vector_db|mesh>` entry per non-healthy component, empty iff `healthy`.
- **`xavier improve` deadlines** (#2579): `XAVIER_IMPROVE_STAGE_TIMEOUT_SECS` (default 120) and `XAVIER_IMPROVE_TOTAL_TIMEOUT_SECS` (default 300), capped at 24h; overruns end the cycle as `truncated` with partial progress persisted. Exit codes: `0` completed, `124` truncated, `1` failed.
### Changed
- Configurable general LLM provider and model; removed built-in default model (`qwen3-coder` / `DEFAULT_LOCAL_MODEL`) in favor of explicit configuration with clear unconfigured errors and real availability reporting in health.
- scheduled TGD consolidation is opt-in (`XAVIER_TGD_SCHEDULER`) (#2994)
- exact migration paths, stricter usage telemetry (#2992)
- **`xavier health` exits non-zero when the node is `unhealthy`** and prints the server version and degraded reasons (#2574); `xavier stats` reads every counter from the same workspace as MCP `xavier_stats`, unmeasured counters are `unknown`.
- **`xavier code dump/scan`** resolve the target as explicit path → caller cwd → daemon default and report `requested_path` / `resolved_path` (#2576); hubs/god nodes exclude trivial constructors.
- **Skill dispatch** returns `_none` below confidence 0.40 and wraps skill content in an UNTRUSTED boundary; registry rejects non-skill entries (#2567).
- Repository hygiene: minimal root, community files under `.github/`, dead scripts/workflows removed (#2536, #2538).
### Fixed
- fast-gate evidence notices (#2972)
- compaction never truncates memories, scheduled run opt-in (#2978)
- **Health honesty (WAVE-29)**: unmeasured embedding coverage no longer reported as 100% healthy (#2568); MCP `sys_health` uses a `-1.0` sentinel for unmeasured benchmarks and reports `db_integrity: null` when integrity was not measured instead of a fabricated Critical gap; `health_check.memoryStoreOk` reflects a store that answers (#2577).
- **`xavier doctor`** bounds every probe and always prints its report (#2571); **`xavier improve`** no longer hangs after its banner (#2579).
- **Guardian**: `env_status` queries the `--user` systemd scope; `log_scan` reads newest-first, resets stale cursors with a reason and never skips lines dropped on overflow (#2575).
- **Memory write integrity** (#2573): corrupt mixed-script content rejected, acronym+CJK flagged but stored, writes idempotent per path+content+metadata.
- **Memory search** degrades to lexical/FTS instead of hanging without embeddings (#2548); telemetry noise excluded from search, `/memory/get` 404 fixed (#2542); health integrity/FTS probe on an ephemeral read-only connection (#2537).
- **Panel**: Providers page no longer crashes on the real `/v1/system/scan` shape (#2552, #2572); 2FA works end-to-end over `/auth/*` (#2543); memory delete cache bug and token leak (#2549); flaky settings e2e (#2570).
- **Maloca**: unified store path, CORS/auth on Maloca routes (#2540).
### Security
- permission checks aligned on the v1 consolidate route and mesh peer writes (#3001)
- consistent checks across skill publication paths (#2979)
- skill controller security review (#2990)
- **Constant-time OAuth state validation** (#2551).
- `POST /code/dump` / `/code/load` accept arbitrary paths behind the API token (pre-existing); hardening tracked in #2580.

### Documentation
- single skill adapter status table in ADR-044 (#2996)
- main branch ruleset as code, not yet applied (#2961)
- features ledger reconciled for the Clavis namespace (#3000)
- ADR-045 (#2993)
- docs for skills and recovery disconnect CLI commands (#2973)
- skill-controller migration runbook (#2976)
- README/CLI docs aligned with v0.2.17 and MSRV (#2977)
### Maintenance
- hermetic release-binary smoke test (#2991)
- postcss-selector-parser pin (#2975)
- Dependencies: 10 updates (#2980, #2981, #2982, #2983, #2984, #2985, #2986, #2987, #2988, #2989 incl. zip 9)

## [0.2.17] — 2026-09-29 — desktop attach fix

### Fixed
- **Desktop app did not attach to a running Xavier** (v0.2.16): the identity check added to `probe_health` required a `service` field that the `xavier http` health snapshot does not return, so the app reported "Port 8006 is in use by another application". It now also accepts Xavier's stable health shape (`database`, `embedding` and `vector_db` objects plus `status`); a unit test uses the real 0.2.16 response.
- **Windows release build** (#2748): `skill_controller` symlink import gated by `cfg(unix)` / `symlink_dir` on Windows.

## [0.2.16] — 2026-09-29 — PageIndex + Linux desktop app

### Added
- **PageIndex tree-based document retrieval** (ADR-036, #2735; inspired by Vectify AI's MIT-licensed [PageIndex](https://github.com/VectifyAI/PageIndex), reimplemented in Rust in the new `crates/xavier-pageindex`): documents are indexed as a hierarchical ToC tree and navigated by the calling agent. Six MCP tools and `/v1/pageindex/*` routes: `pageindex_browse_documents`, `pageindex_get_document`, `pageindex_get_document_structure`, `pageindex_get_page_content`, `pageindex_search` (in-document BM25 search with node id, breadcrumb and snippet) and `pageindex_index_document`. Builders for markdown, plain text, legal text and PDF; the PDF cascade is bookmarks, pdfium layout analysis, optional LLM ToC, then titled fixed windows (empty-password PDFs open). Trees build with no LLM. Optional BM25 tree-node arm in gating, off by default (`XAVIER_PAGEINDEX_ARM_ENABLED`); its vector leg is follow-up issue 15. Cargo features `pageindex` (default), `pageindex-pdf`, `pageindex-pdfium`. Evaluated on PageIndex-OSS-Benchmark (62 questions, 34 PDFs): 61/62 tree-only at 11.6 pages/question and 60/62 with in-document search at 1.7 pages/question, versus 0.484 hit@1 for a page-level BM25 baseline; the LLM-free fixture eval is weak, so it complements BM25/vector retrieval. Guide: `docs/features/pageindex.md`; reproduce with `scripts/pageindex-e2e/`.
- **Linux desktop app (AppImage + .deb)**: the Tauri shell now bundles the `xavier` sidecar (built with `ci-safe` + `pageindex-pdfium`, optional bundled libpdfium) and ships from `.github/workflows/desktop.yml` (also called by `release.yml` on tag). The shell attaches to an already-running Xavier on `127.0.0.1:${XAVIER_PORT:-8006}` and never stops one it did not start; the old "kill existing Xavier" path was removed. See `docs/desktop.md`.

### Changed
- **`scripts/verify-pipeline.sh`**: crate tests under `crates/<name>/tests/*.rs` run as `--test <name>` with `--all-features`, crates that declare cargo features run their lib tests with all features so gated tests execute, and `--test` filters are matched correctly when the invocation carries a package prefix.

### Fixed
- **`shell.nix`**: the `CARGO_TARGET_DIR` default guard escaped `${...}` correctly for Nix (`''${CARGO_TARGET_DIR:-}`), and the shell now provides `pdfium-binaries` and sets `XAVIER_PAGEINDEX_PDFIUM_LIB` for the `pageindex-pdfium` feature.
- **Dead `/v1/auth/*` user-login API removed** (#2546): `/v1/auth/login`, `/register`, `/refresh`, `/logout`, `/totp/verify` and `/totp/setup` were backed by `security::auth_store::AuthStore`, a user store nothing in the codebase ever wrote a user into — every login against it failed forever, on every fresh install. These paths now answer `308 Permanent Redirect` (login/register/refresh/logout/recover, same or superset request body) or `410 Gone` (totp/verify, totp/setup — no compatible successor) with a JSON body naming the real `/auth/*` route. The dead `AuthStore` login/TOTP/recovery methods were removed; `AuthStore` itself stays (still backs the unrelated `/v1/auth/sessions` root-token session endpoints). `docs/api/openapi.yaml`, `docs/api/README.md` and the Postman collection now document the real `/auth/*` flow (register, login with inline `totp_code`, refresh, logout, 2FA setup/verify, recovery) instead of the dead one.

## [0.2.15] — 2026-09-24 — license embed fix release

### Fixed
- **Docker include_str robustness** (#2531): AGPL text embedded from a src-local mirror with a sync test instead of `../../../LICENSE` (failed in the builder despite COPY succeeding). v0.2.14 tag ran the pre-fix image; full release (binaries + GHCR) publishes from this tag.

## [0.2.14] — 2026-09-24 — Docker LICENSE fix release

### Fixed
- **Docker builder context** (#2529): COPY LICENSE into both builder stages (`include_str!` needs it at compile time). v0.2.13 tag ran the pre-fix image; full release (binaries + GHCR) publishes from this tag. No code changes.

## [0.2.13] — 2026-09-23 — Docker builder fix release

### Fixed
- **Docker builder MSRV** (#2527): `rust:1.90` → `1.94-bookworm` in both Dockerfiles (v0.2.12 tag ran the stale image). Tags pin everything; full release (binaries + GHCR) publishes from this tag. No code changes.

## [0.2.12] — 2026-09-23 — Docker publish fix release

### Fixed
- **Docker GHCR publish** (#2525): same `dangerouslyAllowAllBuilds` flag in the Dockerfile image build (v0.2.11 tag ran the pre-flag image). Tags pin Docker context too; artifacts publish from this tag. No code changes.

## [0.2.11] — 2026-09-23 — installer flag fix release

### Fixed
- **Inno Setup invalid flag** (#2523): drop unknown `skipfsreqterminate` from the `[Run]` section of `installer/setup.iss` (iscc aborted the Windows release build). v0.2.10 tag ran the pre-fix workflow; artifacts publish from this tag. No code changes.

## [0.2.10] — 2026-09-23 — release install fix

### Fixed
- **Release Windows install step, round 2** (#2521): `onlyBuiltDependencies` does not apply to `--prefix` installs; use the repo's own `--config.dangerouslyAllowAllBuilds=true` flag (same as ci.yml). v0.2.9 tag ran the pre-flag workflow; artifacts publish from this tag. No code changes.

## [0.2.9] — 2026-09-23 — release pipeline fix

### Fixed
- **Release Windows install step** (#2519): pre-approve esbuild+sharp postinstall scripts (`onlyBuiltDependencies`) so `pnpm install` passes on pnpm>=10 runners. v0.2.7/v0.2.8 tags ran pre-fix workflows; artifacts publish from this tag. No code changes.

## [0.2.8] — 2026-09-23 — release workflow fix

### Fixed
- **Release Windows panel-ui step** (#2517): install pnpm (action-setup@v6) + Node 22 before `pnpm --prefix panel-ui` on the Windows runner. The v0.2.7 tag ran the pre-fix workflow (tag pins the workflow file), so artifacts are published from this tag instead. No code changes.

## [0.2.7] — 2026-09-23 — release fix

### Fixed
- **Windows build** (#2510): `collect_skill_files` no longer uses `std::os::unix` unconditionally (`DirId` cfg-gated, symlink-cycle test unix-gated). Unblocks the multi-platform release artifacts (Windows + Docker publish) that v0.2.6 could not produce.

## [0.2.6] — 2026-09-23 — stability wave S1

Measured outcome: ingestion-loop embedding rate 439-502 → 4 emb/min, cache hit_rate 41% → 88.4% (12.351 entries), GPU junction back to idle, NRestarts 0. Production binary rebuild pending maintainer approval; fixes verified in CI (fmt + clippy `-D warnings` + lib/integration tests green, incl. negative controls).

### Added
- Wave skill-injection: 6 planned issues (301-306) and ledger scaffolding.
- **Stability watch script** (`scripts/xavier-stability-watch.sh`, #2493): one-command KPI corroboration (emb/min, hit_rate, restarts, GPU, DB integrity), read-only.
- **FTS health reporting** (`src/observability/health.rs`, #2498): additive `database.fts_ok` probe; `/health` no longer certifies a corrupt FTS index as healthy.
- **Stability env docs** (`.env.example`, #2496): `XAVIER_INGESTION_INTERVAL_SECS`, `XAVIER_BUS_QUOTA_*` documented; TTL naming drift resolved (`XAVIER_EMBEDDING_CACHE_TTL` reads first, `TTL_HOURS` fallback).
- **Ingestion single-flight guard** (`src/cli/server.rs`, #2497): overlapping full-corpus cycles are skipped with a warning.
- **Cross-importer stability tests** (`tests/stability_ingestion_tests.rs`, #2505): 5/5 — second identical pass performs zero re-encodes, incl. shared-store cycle.
- **Cache persist roundtrip test** (`src/embedding/cache.rs`, #2505): 15/15.

### Changed
- **Storage PRAGMA layering** (`src/storage/pragma.rs`, `src/codebase/connection_manager.rs`): pooled connections now only re-apply the cheap per-connection pragmas (`busy_timeout`, `foreign_keys`) on acquire; the heavy settings are applied once per connection at pool construction and the opportunistic WAL checkpoint moved off the acquire path. This removes the `wal_checkpoint(TRUNCATE)` stalls that could block every checkout behind a long-running read.
- **Workspace store caching** (`src/storage/multi_db.rs`): `MultiDbManager::get_store` now returns a clone of the already-initialised store instead of re-opening the database file and replaying the migration set on every call; entries are invalidated by `delete_database`.
- **Idempotent migration bookkeeping** (`src/storage/mod.rs`): migration versions are recorded with `INSERT OR IGNORE`, so two concurrent initialisations of the same database no longer fail with a `schema_migrations` primary-key violation.

### Fixed
- **HermesImporter incremental skip** (#2476): identical content reuses the stored record — second identical pass performs zero `encode` calls (regression-tested, incl. JSON path and exactly-once re-embed on change).
- **Bus quota precheck** (#2477): read-only `bus_quota_exhausted()` peek skips GPU work the writer would drop; quota tests made order-independent.
- **Ingestion interval env** (#2478): `XAVIER_INGESTION_INTERVAL_SECS` (default 600, 0 disables the loop).
- **Importer skips for Antigravity/OpenCode/Codex** (#2505, S1.06/07/08): same incremental pattern, second-pass tests each.
- **Cache read-path lazy open** (`src/embedding/cache.rs`, #2505, S1.11): `try_lookup_sqlite` now opens an existing backing DB — previously the first lookup after every restart missed and re-embedded (caught by the new roundtrip test, 51-vs-50 without the fix).

### Known issues
- **FTS5 malformed index** (#2479, #2494): `malformed inverted index for FTS5 table main.memory_fts` recurred ~146×/day; `quick_check` stays `ok` (index-only corruption). Rebuild procedure specified and rehearsed on a copy — repair on prod requires fresh backup + maintainer approval.

## [0.2.5] — 2026-09-20

### Added
- **Telecom & Mesh Communication Runtime** (`src/telecom/`, Wave 26 & 27): Full peer-to-peer and relayed encrypted communication layer for multi-agent swarms.
  - X25519 / ChaCha20-Poly1305 double-ratchet session encryption (`crypto.rs`).
  - Wire framing and zero-copy packet serialization (`protocol.rs`).
  - Peer session state management with keep-alive beacons and heartbeat monitoring (`session.rs`).
  - Direct routes and fallback mesh relay routing (`routing.rs`).
  - Role-based clearance gate with Ed25519 wallet signature verification (`clearance_gate.rs`).
  - Chunked file transfer engine with SHA-256 verification and dropped chunk recovery (`file_transfer.rs`, `chunk_assembler.rs`).
  - Multi-party encrypted group chat rooms with epoch key rotation (`group_rooms.rs`).
  - Cognitive agent responder binding with policy evaluation triggers (`agent_responder.rs`).
  - Ephemeral message auto-cleanup worker (`ephemeral_cleanup.rs`).
  - NAT hole punching with STUN fallback (`nat_punch.rs`).
  - LZ4 payload compression with auto-thresholding (`payload_compression.rs`).
  - Sliding-window rate limiting (`rate_limiter.rs`).
  - Structured security audit logger for clearance rejections & signature verification (`audit_logger.rs`).
  - Native Prometheus metrics exporter (`metrics.rs`).
  - Stdio & HTTP MCP telecom tools integration (`src/server/mcp/telecom_tools.rs`).
  - Full CLI interface `xavier telecom` (listen, send, ping, rooms).
- **Panel UI Telecom Suite** (`panel-ui/`):
  - Multi-channel container `TelecomHubView` and 1-to-1 encrypted chat `DirectChatView`.
  - Group room viewer with topic editor and roster `GroupRoomView`.
  - Security timeline and audit view `TelecomAuditTrailView`.
  - Interactive file transfer drawer with progress and SHA-256 validation `FileTransferDrawer`.
  - Node latency & ping status monitor `PeerDiscoveryCard`.
  - Clearance level badge and classification visualizer `ClearanceBadge`.
  - Voice note audio player with waveform visualizer `VoiceNotePlayer`.
  - Ephemeral message toggle `EphemeralMessageToggle`.
  - Agent responder selector `AgentResponderSelect`.
  - Real-time WebSocket hook with exponential backoff `useTelecomSocket`.
  - Reactive room store hook with optimistic updates `useTelecomRooms`.
  - Streaming agent responder hook `useTelecomAgentResponse`.
- **Jules Multi-Account Autonomous Protocol v2.0**:
  - Centralized multi-account orchestration via dual keys (`JULES_API_KEY` & `JULES_API_KEY_2`).
  - Mandatory 3-phase internal execution workflow per issue (Types -> Core Logic -> Isolated Tests & PR Delivery).
  - Anti-Ambiguity / anti-`"?"` unblock rule preventing Google Labs VM sandbox resets and timeouts.
  - Automated blocker recovery through web research and findings documentation.
  - Autonomous unblocking daemon `jules-auto-unblock.py`.

### Fixed
- **Constant-Time Equality DoS**: Applied constant-time token comparison across CLI memory handlers and headless endpoints.
- **UI Reactivity**: Memoized notification center callbacks and `KarmaEventItem` in `WalletView`.
- **Indexer Reliability**: Resolved silent directory drop on backup folders during full-repo AST indexing.
- **Version Sync**: Enforced automated preflight gate across `Cargo.toml`, `package.json`, and `panel-ui/package.json`.

## [0.2.4] — 2026-09-17

### Added
- **True Hybrid RRF & Reciprocal Rank Fusion**: Full hybrid retrieval pipeline fusing BM25 lexical and vector embeddings with RRF rank scoring (`src/memory/qmd/search/hybrid.rs`).
- **Temporal Half-Life Decay**: Recency weighting in candidate scoring using exponential decay (`(-age_days / half_life_days).exp()`) in `src/memory/qmd/search/scoring.rs`.
- **TGD Path-Based Utility Heuristics**: Automatic categorization and low-utility scoring for ephemeral execution traces, periodic crons, and synthetic agent memory paths in `src/memory/tgd.rs`.
- **Autonomous Memory Pruner CLI**: New `xavier memory prune` CLI with `--dry-run`, `--yes`, `--older-than-days`, and category-level reporting (`src/cli/commands/memory.rs`).
- **Word-Boundary Smart Snippet Clipping**: Punctuation- and word-boundary aware search preview clipping avoiding mid-token cutoffs in `src/memory/snippet.rs`.

### Fixed
- **MCP Process Memory Duplication & Bloat**: Eliminated redundant eager memory document pool loading in `build_mcp_state` (`src/cli/mcp.rs`), preventing duplicate 40k+ document arrays and freeing ~5.5 GB RAM.
- **Corpus Garbage Collection**: Pruned 28,043 stale records (~77.5 MB) via TGD utility pruner, reducing working set size by 64% and stabilizing dual HTTP/MCP runtimes.
- **Resilient Store Decryption**: Graceful fallback and error recovery during workspace state migration with encrypted payloads.
- **Nested Tokio runtime panic**: `VecSqliteMemoryStore::init_schema` built a runtime inside `block_in_place` (panics on current-thread runtimes, stalls the scheduler). Now runs the async init on a dedicated OS thread via `thread::scope`.
- **CodeGraph WAL corruption on recreate**: `CodeGraphDB::create_new` deleted the main file but left `-wal`/`-shm` sidecars behind (stale WAL → "disk image is malformed"). Sidecars are now removed too.
- **Stdio MCP no longer requires HTTP token**: `validate_stdio_connection` rejected local sessions without `XAVIER_TOKEN`. Local stdio inherits OS process trust (warn + allow); HTTP/SSE transports still enforce token/JWT strictly.
- **Mutex poisoning DoS**: `F12State` registry and `GoogleOAuthManager` used `std::sync::Mutex` with `.lock().unwrap()` in Axum handlers. Migrated to `parking_lot::Mutex` (already a dependency).
- **Verify pipeline accepts `in_progress`**: `scripts/verify-pipeline.sh` aborted on the `feat-classified-clearance` status; the status tuple (schema gate + test selection) now includes it. `--check-only` green: 59 features, 54 stable, score 91.1%.
- **Broken DX defaults**: removed `target-dir = "/tmp/xavier-target"` from `.cargo/config.toml` (docs say `./target/...`); excluded `panel-ui/src-tauri` (+ formal `xavier-core`) from the root workspace so headless/CI builds no longer require desktop GUI libs (also pruned ~800 lines of Tauri GUI deps from `Cargo.lock`); `.mcp.json` no longer references the nonexistent `gestalt-mcp` and uses repo-relative paths (`./scripts/mcp/xavier-mcp-cursor.sh`, no hardcoded `XAVIER_DATA_DIR_OVERRIDE` — the launcher auto-detects `REPO_ROOT/data`); `shell.nix` defaults to a local `./target` (`CARGO_TARGET_DIR="$(pwd)/target"`) instead of a forced `$HOME/.cargo/xavier-target` so nix-shell users find their binary at `./target/release/xavier`; `scripts/verify-pipeline.sh` is executable; repo-root runtime junk (`*.db*`, `*.o`, `patch_*`) removed (all gitignored, none tracked).

### Security
- **Recovery secrets now Argon2id**: `hash_seed_phrase` / `hash_backup_code` (`src/security/recovery.rs`) emitted unsalted SHA-256. They now emit salted Argon2id PHC strings via `crypto::password`, with new `verify_seed_phrase` / `verify_backup_code` helpers that still accept legacy SHA-256 hex as a migration fallback. All callers migrated (CLI recovery handlers, `auth2` register/reset/2FA, `verify_and_consume_backup_code` now matches the raw code in Rust instead of by SQL equality).
- **FTS5 injection closed**: `search_code` (`src/codebase/db.rs`) and `search_logs` (`src/observability/service_log.rs`) passed raw user input to `MATCH`, turning FTS5 syntax into HTTP 500s. Both now sanitize through `sqlite_vec_store::fts::build_fts_query`; token-less queries return empty results.
- **Dependency vulnerabilities patched**: `h2` 0.4.15 → 0.4.19 (RUSTSEC-2026-0258), `ruint` 1.19.0 → 1.20.1 (RUSTSEC-2026-0220), `rustls` 0.23.42 → 0.23.45 (RUSTSEC-2026-0285). `rsa` 0.9.10 (RUSTSEC-2023-0071, no fix available) risk-accepted: usage is JWT RS256 sign/verify only, no PKCS#1 v1.5 decryption.

## [0.2.2] — 2026-09-14 (retrospective)

> **Note:** tag `v0.2.2` was cut on PR #2248 without a manifest bump (`Cargo.toml` / `package.json` stayed at `0.2.1`). This entry documents it retrospectively; the manifests jump directly to `0.2.3`.
- **Docker BuildKit optimization release** (#2248): BuildKit cache mounts for pnpm store, Cargo registry and target in `Dockerfile`; release binary copied to `/app/xavier` inside the builder stage to survive the target cache mount; explicit `HEALTHCHECK` on `http://127.0.0.1:8006/health`; `.dockerignore` extended to exclude build artifacts, test results, docs, scripts, agent files and sqlite caches.

## [0.2.1] — 2026-09-13

### Added
- **CodeGraph UDS Sidecar & Zero-Overhead IPC**: Native Unix Domain Socket client for fast symbol queries, automated installer routines, and process health telemetry.
- **Air-Gap Capsule Protocol & USB Storage Transport**: AES-256-GCM encrypted air-gap capsules with Argon2id KDF, integrity inspection, and auto-detection of removable USB volumes.
- **Multimodal Virtual Vector Manager**: Modal partition isolation (`MultimodalVecManager`) in `sqlite-vec` for unified multi-modal RAG across text, audio, images, and documents.
- **Maloca Introspection & Challenge Curation API**: REST endpoints for human challenge curation, Socratic introspection session logging, and training readiness verification.
- **Google OAuth2 & Colab Compute Uplink**: Authenticated flow for external compute access and decentralized SLM fine-tuning.
- **CodeGraph Walk Hardening**: Binary extension filtering without IO, 64 MiB `DEFAULT_MAX_FILE_SIZE` walk cap, and 8 KiB NUL byte header sniffing.

### Fixed
- **CI/CD Parallel Rust Test Stability**: Integrated 4 GB Linux swapfile allocation in GitHub Actions runner, preventing OOM exit code 137 on large test batches.
- **Code Formatting Compliance**: Synchronized codebase formatting with `cargo fmt --all`.
- **Frontend Test Suite Parity**: Validated 185 Vitest unit tests and 8 Playwright E2E suites passing cleanly.

### Marked for Upcoming Work Waves (Olas 9-11)
- **Ola Theme Redesign**: Theme token engine, color attenuation, and Studio Dark / Bone White visual modernization (`.gitcore/issues/wave-theme/`).
- **Sovereign Node Vault & WebAuthn PRF Bridge**: WebAuthn hardware-backed PRF extension integration and decentralized node login flow.
- **Sovereign Wallet & Merkle Rollup**: TopStatusBar Karma integration and Polygon payout Merkle rollup sync.
- **Disaster Recovery Wizard**: PWA mnemonic phrase backup quiz and restore wizard.

## [0.1.1] — 2026-09-02

### Fixed
- **WAL health pragmas** (#1793, #1801): `wal_autocheckpoint=1000` + `journal_size_limit=10485760` + opportunistic checkpoint on open if WAL ≥ 50MB.
- **Documentation i18n** (#1797): translated remaining Spanish to English across `docs/SRC/` and `docs/explanation/`.
- **Playwright E2E** (#1799): fixed `generative-ui.spec.ts` drift from OpenUI cockpit to XAVIER LOGIN flow.
- **Preflight docs** (#1798): updated README + QUICKSTART with `periferia/swal-preflight` repo-only usage (no npm).
- **KNOWN_ISSUES** (#1796): documented WAL 55MB remediation and verification steps.

## [0.1.0] — 2026-09-01

## [0.0.1] — 2026-08-30 (Initial Public Release)

### Added
- **Foundational Cognitive Memory Core**:
  - Multi-tiered memory architecture (Working, Epistemic, Episodic, and Procedural).
  - Fast vector embedding and hybrid search engine powered by `sqlite-vec` and RRF.
  - Native Model Context Protocol (MCP) server integration for AI agents (Hermes, OpenCode, Claude, Codex).
  - AST Code Graph indexing with semantic navigation and call-graph traversal.
- **Enterprise Mesh & Decentralized Synchronization**:
  - Secure peer-to-peer mesh replication with ed25519 cryptographic keypairs.
  - Role-Based Access Control (RBAC), multi-tenant isolation, and read-once ephemeral token passes.
  - Dynamic peer discovery via LAN broadcast, ICE/STUN NAT traversal, and Tor onion routing fallback.
- **Cross-Platform Multi-Architecture Releases**:
  - Automated release pipeline for Linux (x86_64, aarch64), macOS (Intel, Apple Silicon), and Windows (`xavier.exe`).
  - Official multi-architecture Docker container images published to GHCR.
- **Documentation & User Manuals**:
  - Comprehensive user guides, API reference, deployment architectures, and connected knowledge graph documentation located in `docs/`.

