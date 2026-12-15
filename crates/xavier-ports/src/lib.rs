#![forbid(unsafe_code)]

//! `xavier-ports` — Canonical hexagonal contracts for SWAL / Xavier (ADR-019 & ADR-033).
//!
//! Pure types, outbound port traits, `FallbackChain<A>` with circuit breaking and
//! degraded-mode observability, crypto-agility registry, anti-correlation transport
//! policies, and compile-time-safe `Ed25519AccountId` bindings for `swal-chain`.

pub mod chain;
pub mod crypto;
pub mod error;
pub mod fallback;
pub mod health;
pub mod transport;

pub use chain::{ChainVerifierPort, DatasetAccessReceipt, Ed25519AccountId, NodeKarmaProfile};
pub use crypto::{
    CipherRegistry, CipherSuiteId, CryptoStrengthTier, EnvelopeCipherPort, HybridKemPublicKey,
    SealedVectorPack, SealedVectorPackHeader,
};
pub use error::PortError;
pub use fallback::{
    CircuitBreakerConfig, FallbackChain, FallbackOutcome, FallbackPolicy, NamedAdapter,
};
pub use health::{AdapterHealthSnapshot, CapabilityHealth, SubsystemHealthState};
pub use transport::{
    validate_dispatch_plan, PackTransportPort, PaddedWireShare, RemoteStorePort, RoutingMode,
    TransportKind,
};
