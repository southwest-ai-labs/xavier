#![forbid(unsafe_code)]

//! `xavier-adapter-remote` — Hexagonal BYO Multi-Backend adapters (Cloudflare + Neon + cPanel + LocalQueue).

pub mod adapters;
pub mod http_client;
pub mod mesh_store;

pub use adapters::{HttpDeadDropStoreAdapter, LocalOfflineQueueStore};
pub use http_client::{HttpClientPort, HttpResponse};
pub use mesh_store::{BoxedRemoteStore, MultiBackendByoStore};
