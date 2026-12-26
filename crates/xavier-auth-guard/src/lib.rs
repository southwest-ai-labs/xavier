//! Linux integration (#4147, #4152). At startup store
//! CachedXavierToken::from_startup_value(Some(resolve_xavier_token()))
//! in AppState once. Evaluate the original method and URI path before routing.
//! Return 400 for malformed paths and 401 for invalid credentials.
//! Workspace queries require signed proof in the handler. Discovery returns
//! PublicNodeInfo and public attestations. Preserve nested auth router controls.
#![forbid(unsafe_code)]

//! `xavier-auth-guard` — Hardened startup token cache (#4147) & minimal public allowlist (#4152).

pub mod public_allowlist;
pub mod token_cache;

pub use public_allowlist::{PublicRoutePolicy, RouteAccessDecision};
pub use token_cache::{constant_time_eq, CachedXavierToken};
