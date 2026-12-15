#![forbid(unsafe_code)]

//! `xavier-vpack` — SealedVectorPack v2 dual-layer hybrid PQ cipher & GF(256) SplitMultipath dispersal.

pub mod cascade;
pub mod dispersal;
pub mod hybrid_kem;
pub mod payload;

pub use cascade::{canonical_header_aad, cascade_decrypt, cascade_encrypt, derive_cascade_keys};
pub use dispersal::{
    gf256_inv, gf256_mul, pad_uniform, reconstruct_multipath_shares, split_multipath_shares,
    unpad_uniform,
};
pub use hybrid_kem::{
    combine_hybrid_secrets, HybridPqCascadeCipher, PqKemProvider, PqSignatureProvider,
};
pub use payload::{compute_pack_content_hash, VectorPackPayload, VectorPackRecord};
