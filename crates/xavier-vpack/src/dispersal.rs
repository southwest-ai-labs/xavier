use rand_core::{OsRng, RngCore};
use xavier_ports::{PaddedWireShare, PortError};

/// Standard bucket sizes (bytes) to defeat packet-size fingerprinting across routes.
const PADDING_BUCKETS: &[usize] = &[4_096, 16_384, 65_536, 262_144, 1_048_576];

/// GF(256) multiplication with AES irreducible polynomial x^8 + x^4 + x^3 + x + 1 (0x11b).
/// Byte-for-byte compatible with `cores/edge-mesh/src/transport/multipath-dispersal.ts`.
pub fn gf256_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p: u8 = 0;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi_bit = (a & 0x80) != 0;
        a <<= 1;
        if hi_bit {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

/// GF(256) multiplicative inverse via Fermat's Little Theorem: a^254 in GF(2^8).
pub fn gf256_inv(a: u8) -> Result<u8, PortError> {
    if a == 0 {
        return Err(PortError::InvalidInput {
            detail: "division by zero in GF(256)".to_string(),
        });
    }
    let mut res: u8 = 1;
    let mut base = a;
    let mut exp: u8 = 254;
    while exp > 0 {
        if (exp & 1) != 0 {
            res = gf256_mul(res, base);
        }
        base = gf256_mul(base, base);
        exp >>= 1;
    }
    Ok(res)
}

/// Pads payload into a uniform bucket: `[4-byte big-endian original length][payload][random pad]`.
pub fn pad_uniform(data: &[u8]) -> Result<Vec<u8>, PortError> {
    let min_len = 4 + data.len();
    let target_len = PADDING_BUCKETS
        .iter()
        .copied()
        .find(|&b| b >= min_len)
        .unwrap_or_else(|| min_len.div_ceil(65_536) * 65_536);

    let mut out = vec![0u8; target_len];
    let len_u32 = u32::try_from(data.len()).map_err(|_| PortError::InvalidInput {
        detail: "payload exceeds u32 length".to_string(),
    })?;
    out[..4].copy_from_slice(&len_u32.to_be_bytes());
    out[4..4 + data.len()].copy_from_slice(data);
    if target_len > 4 + data.len() {
        OsRng.fill_bytes(&mut out[4 + data.len()..]);
    }
    Ok(out)
}

pub fn unpad_uniform(padded: &[u8]) -> Result<Vec<u8>, PortError> {
    if padded.len() < 4 {
        return Err(PortError::CryptoVerificationFailed {
            detail: "padded buffer too short".to_string(),
        });
    }
    let len = u32::from_be_bytes([padded[0], padded[1], padded[2], padded[3]]) as usize;
    if 4 + len > padded.len() {
        return Err(PortError::CryptoVerificationFailed {
            detail: "invalid length prefix in padded buffer".to_string(),
        });
    }
    Ok(padded[4..4 + len].to_vec())
}

/// Splits an already-encrypted `SealedVectorPack` byte slice into `total_n` uniformly padded
/// Shamir GF(256) shares with threshold `threshold_k` and distinct random `wire_envelope_id`s.
pub fn split_multipath_shares(
    sealed_bytes: &[u8],
    threshold_k: u8,
    total_n: u8,
) -> Result<Vec<PaddedWireShare>, PortError> {
    if threshold_k < 2 || total_n < threshold_k {
        return Err(PortError::InvalidInput {
            detail: format!("invalid k-of-N parameters: k={threshold_k}, n={total_n}"),
        });
    }

    let padded = pad_uniform(sealed_bytes)?;
    let k = usize::from(threshold_k);
    let n = usize::from(total_n);

    let mut share_bufs = vec![vec![0u8; padded.len()]; n];
    let mut coeffs = vec![0u8; k];

    for (byte_idx, &secret_byte) in padded.iter().enumerate() {
        coeffs[0] = secret_byte;
        if k > 1 {
            OsRng.fill_bytes(&mut coeffs[1..]);
        }
        for (i, buf) in share_bufs.iter_mut().enumerate() {
            let x = (i + 1) as u8;
            // Horner's method in GF(256)
            let mut y: u8 = 0;
            for &c in coeffs.iter().rev() {
                y = gf256_mul(y, x) ^ c;
            }
            buf[byte_idx] = y;
        }
    }

    let mut out = Vec::with_capacity(n);
    for (i, buf) in share_bufs.into_iter().enumerate() {
        let mut id_bytes = [0u8; 16];
        OsRng.fill_bytes(&mut id_bytes);
        out.push(PaddedWireShare {
            wire_envelope_id: format!("sws-{}", hex::encode(id_bytes)),
            share_index: (i + 1) as u8,
            threshold_k,
            total_shares_n: total_n,
            padded_payload: buf,
        });
    }
    Ok(out)
}

/// Reconstructs the original `SealedVectorPack` bytes from any `>= threshold_k` distinct shares
/// using Lagrange interpolation at x = 0 in GF(256).
pub fn reconstruct_multipath_shares(shares: &[PaddedWireShare]) -> Result<Vec<u8>, PortError> {
    if shares.is_empty() {
        return Err(PortError::InvalidInput {
            detail: "no shares provided for reconstruction".to_string(),
        });
    }
    let k = usize::from(shares[0].threshold_k);
    if k < 2 || shares.len() < k {
        return Err(PortError::InvalidInput {
            detail: format!("need at least {k} shares, got {}", shares.len()),
        });
    }

    let selected = &shares[..k];
    let payload_len = selected[0].padded_payload.len();
    for s in selected {
        if s.padded_payload.len() != payload_len || s.share_index == 0 {
            return Err(PortError::InvalidInput {
                detail: "inconsistent share length or invalid share_index=0".to_string(),
            });
        }
    }

    // Precompute Lagrange basis coefficients L_j(0) in GF(256)
    let mut lagrange = vec![0u8; k];
    for j in 0..k {
        let xj = selected[j].share_index;
        let mut num: u8 = 1;
        let mut den: u8 = 1;
        for (m, sm) in selected.iter().enumerate().take(k) {
            if m == j {
                continue;
            }
            let xm = sm.share_index;
            if xm == xj {
                return Err(PortError::InvalidInput {
                    detail: format!("duplicate share_index {xj}"),
                });
            }
            num = gf256_mul(num, xm);
            den = gf256_mul(den, xj ^ xm);
        }
        lagrange[j] = gf256_mul(num, gf256_inv(den)?);
    }

    let mut padded = vec![0u8; payload_len];
    for (byte_idx, out) in padded.iter_mut().enumerate() {
        let mut acc: u8 = 0;
        for (sj, lj) in selected.iter().take(k).zip(&lagrange) {
            acc ^= gf256_mul(sj.padded_payload[byte_idx], *lj);
        }
        *out = acc;
    }

    unpad_uniform(&padded)
}
