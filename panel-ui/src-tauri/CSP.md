# Tauri CSP rationale (`tauri.conf.json`)

`app.security.csp` keeps `connect-src` as narrow as the product allows:

```
connect-src 'self' https: wss: http://127.0.0.1:* ws://127.0.0.1:* http://localhost:* ws://localhost:*
```

- **`http://` and `ws://` are loopback-only** (`127.0.0.1`, `localhost`). The
  desktop shell injects the local sidecar base (`http://127.0.0.1:<port>`,
  default `8006`) and the panel derives `ws://` for notifications/telecom on
  that same loopback endpoint. `panel-ui/src/api/client.ts` enforces the same
  rule at runtime: `normalizeApiBaseUrl` rejects every plaintext `http://`
  origin that is not loopback.
- **`https:` and `wss:` must remain broad** because the Xavier server is
  user-configured at build time (`VITE_XAVIER_API_URL`) and at runtime
  (`localStorage.xavier_remote_url` / the node connection modal), so the exact
  remote host cannot be enumerated in a static CSP. The runtime URL validator
  only accepts `https://` for remote servers, so no plaintext remote origin is
  reachable despite the wildcard schemes. Pinning a single host here would
  break operator-configured nodes.
