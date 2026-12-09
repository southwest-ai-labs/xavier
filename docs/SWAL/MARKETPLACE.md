# Marketplace (v2) — overview

Status: **beta, off by default.** The v2 marketplace is behind the `market-v2` cargo feature and the `XAVIER_MARKET_V2=beta` runtime flag. The existing `src/data_commons/*` and `/v1/marketplace/*` routes keep working unchanged.

## Decisions

The money model, settlement and license menu are fixed in [ADR-046 — Marketplace currency, settlement and licensing](../adr/ADR-046-marketplace-currency-settlement-licensing.md).

Defaults for v1:

- Currency: non-transferable internal credits (`market.currency = internal_credits`).
- Real money: USD through Polar, only after marketplace terms are published (`usd_polar`, disabled).
- `$SWAL` settlement: waits for the canonical-token ADR and a legal opinion (`swal_token`, disabled).
- Settlement: off-chain (`market.settlement = off_chain`).
- Licenses: `CC-BY-4.0`, `CC-BY-NC-4.0`, `SWAL Data License v0`. Seller warrants rights and consent. Legal text is a placeholder until a lawyer reviews it (`market.legal_text_status = placeholder`).

## Configuration keys

| Key | Default |
|-----|---------|
| `market.currency` | `internal_credits` |
| `market.settlement` | `off_chain` |
| `market.licenses` | `["CC-BY-4.0", "CC-BY-NC-4.0", "SWAL Data License v0"]` |
| `market.legal_text_status` | `placeholder` |
| `XAVIER_MARKET_V2` | `off` |

Keys are defined by ADR-046. Implementation lands in the `xavier-market` crate (MKT-02 onward).

## Clients and the sovereign DEK gate

There was no grants client: the Maloca panel (`panel-ui/src/maloca/api.ts`) reads listings, receipts and consent, and `@swal/chain-client` talks to the chain. Neither signs with an ed25519 account nor holds a wrapped DEK.

`src/market_v2/client.rs` is the reference client:

- `MarketClient` signs every mutation and every key-reading request with the caller's ed25519 account; `BuyerIdentity` derives the X25519 wrap key as the Montgomery form of that account (ADR-054).
- `publish_pack_listing` derives `on_chain_content_hash` from the pack bytes with `polygon_anchor::sealed_pack_content_hash`; `pilot_dataset_id` derives a dataset id from the content for the local pilot only.
- `verify_and_open_pack_against_receipt` recomputes the hash over the downloaded bytes and compares it with the `content_hash` of the on-chain receipt the buyer reads from `swal-node` (`fetch_access_receipt`), before parsing the pack. Anchoring to the receipt is what rejects a compromised market node that serves a listing and a pack coherent with each other but not with the chain. `verify_and_open_pack` is `pub(crate)`: external callers cannot use the listing-anchored path, and the tests keep it to exercise the gap. Neither path authenticates the listing metadata against the chain.
- Transport: plaintext `http://` only on loopback, `https://` anywhere (rustls). A remote pilot uses an authenticated tunnel that keeps the last hop on loopback; `http://` remote stays disabled.

The pilot test `src/market_v2/tests/client_pilot_tests.rs` runs publish → receipt → grant → signed read → unwrap → verified pack → local decrypt against loopback stubs. It uses no funds and does not touch a real `swal-node`.

