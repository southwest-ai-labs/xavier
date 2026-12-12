# Metrics — Prometheus counters, gauge and panic hook (#4150)

Process-local metrics owned by `src/observability/metrics.rs`, rendered in the
Prometheus text exposition format. All values live in memory and reset on
process restart (monotonic counters are expected to reset; alert on
`rate()`/`increase()`, not on absolute values).

## Metric reference

| Metric | Type | Labels | Description | Helper |
|---|---|---|---|---|
| `xavier_panics_total` | counter | — | Panics observed in this process (incremented by the panic hook, see below) | `SecurityCounters::record_panic()` / `record_panic()` |
| `xavier_auth_failures_total` | counter | `scheme` | Authentication failures, by auth scheme (e.g. `bearer`, `api_key`) | `record_auth_failure(scheme)` |
| `xavier_rate_limited_requests_total` | counter | `surface` | Requests rejected by rate limiting, by surface (e.g. `http`, `mcp`) | `record_rate_limited(surface)` |
| `xavier_memory_deletions_total` | counter | `path` | Memory deletions, by path/kind bucket (e.g. `memory/delete`, `memory/prune`) | `record_memory_deletion(path)` |
| `xavier_memory_count` | gauge | — | Current number of memories in the store | `set_memory_count(n)`, `inc_memory_count()`, `dec_memory_count()` (saturates at 0) |
| `xavier_ingested_records_total` | counter | `source` | Records ingested, by source (e.g. `http`, `mcp`, `importer`) | `record_ingested(source)`, `record_ingested_records(source, n)` |

Label values are trimmed; empty values collapse to `unknown`, and `\`, `"` and
newlines are escaped per the Prometheus exposition format.

### Cardinality warning

Labels must stay bounded-cardinality: auth scheme, route surface, deletion
kind/path bucket, ingestion source. Never put raw user input, memory ids,
tokens, emails or file paths supplied by callers in a label value — use a
small fixed bucket (as in the examples above) instead.

## Rendering on the existing `/metrics` endpoint

`render_prometheus_text()` (free function, renders the process-global
`SecurityCounters`) returns the full exposition text for the metrics above.
The existing `/metrics` handler currently serves `autometrics` output only;
append this module's text to that response:

```rust,ignore
// In metrics_handler: keep the autometrics response, append this text to its body.
let extra = xavier::observability::render_prometheus_text();
debug_assert!(extra.contains("xavier_panics_total"));
```

Use `xavier::observability::global_counters()` when a handler already holds
the shared instance, or a local `SecurityCounters::new()` in tests.

## Panic hook

`install_panic_hook()` (`src/observability/panic_hook.rs`, installed first
thing in `src/main.rs::main`) is idempotent and chains the previously
installed hook. On every panic it:

1. increments `xavier_panics_total` on the global counters;
2. logs `xavier_panic` with `panic_message`, `panic_location`
   (`file:line:column`, or `unknown location`) and `thread_name` via
   `tracing`, plus one `xavier_panic at <location> in thread <name>: <message>`
   line on stderr (visible even before the logger is initialised);
3. runs the recording body under `catch_unwind`, so logging can never panic
   again or abort the process;
4. invokes the previous hook (the std default prints the standard panic line).

Testable helpers: `panic_payload_message`, `PanicRecord::from_hook_info`,
`record_panic_record(&counters, &record)` and
`record_panic_from_info(&counters, &info)`.

## Follow-ups (outside this change)

- Wiring `render_prometheus_text()` into the `/metrics` handler
  (`src/cli/server.rs`) — one-line append as sketched above; not done here
  because that file is outside the #4150 island.
- Calling the record helpers from the auth, rate-limit, memory-deletion and
  ingestion paths (same island constraint).
- OTLP export: would require new dependencies in `Cargo.toml`
  (e.g. `opentelemetry` / `opentelemetry-otlp`), which is outside the #4150
  island; revisit as a separate PR.
