#![forbid(unsafe_code)]

//! `xavier-adapter-chain` — Fail-closed `swal-chain v0.5.0` marketplace verifier (P0 Ed25519 fix)
//! and Soulbound Karma source discovery.

pub mod market_gate;
pub mod rpc_adapter;

pub use market_gate::{AuthorizedDekRelease, MarketGrantRequest, SwalChainMarketGate};
pub use rpc_adapter::{ChainHttpGetPort, SwalNodeRpcAdapter};
