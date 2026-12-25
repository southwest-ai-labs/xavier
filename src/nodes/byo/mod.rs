//! Bring-Your-Own (BYO) Persistence Nodes module (Ola 1)

#[cfg(feature = "postgres")]
pub mod profile_vault;

#[cfg(feature = "postgres")]
pub use profile_vault::*;
