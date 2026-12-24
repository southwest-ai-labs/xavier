//! Removes location, dates, device names and other metadata before a file can
//! be shared.
//!
//! Allowlists, not blocklists: a part nobody recognises is dropped, and a file
//! that cannot be understood is refused with a reason the owner can act on.

use anyhow::{Context, Result};

use super::seal::SealedFile;

/// Shown to the owner as is.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Refused(pub &'static str);

const NOT_SUPPORTED: Refused = Refused("Formato no compatible. Usa JPG, PNG o MP4.");
const HEIC: Refused =
    Refused("Las fotos HEIC todavía no se pueden limpiar. Guárdala como JPG y vuelve a intentar.");
const DAMAGED: Refused = Refused("El archivo está dañado o incompleto.");
const FRAGMENTED: Refused = Refused("Este tipo de MP4 todavía no se puede limpiar.");
const EXTRA_TRACK: Refused = Refused(
    "El video trae una pista de datos además de imagen y sonido. Puede contener la ubicación, así que no se compartió.",
);
const IMAGE_TOO_BIG: Refused = Refused("La foto pesa más de 64 MB.");

const MAX_IMAGE: u64 = 64 * 1024 * 1024;
const MAX_MOOV: u64 = 64 * 1024 * 1024;

pub enum Cleaned {
    /// Cleaned in place: same size.
    InPlace { mime: &'static str },
    /// A shorter file that replaces the original.
    Rewritten { mime: &'static str, bytes: Vec<u8> },
}

pub fn clean(file: &mut SealedFile) -> Result<Cleaned> {
    let head = file.read_at(0, file.size().min(16) as usize)?;
    let image = |file: &mut SealedFile| -> Result<_> {
        if file.size() > MAX_IMAGE {
            return Err(IMAGE_TOO_BIG.into());
        }
        file.read_at(0, file.size() as usize)
    };
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let bytes = clean_jpeg(&image(file)?).ok_or(DAMAGED)?;
        let mime = "image/jpeg";
        return Ok(Cleaned::Rewritten { mime, bytes });
    }
    if head.starts_with(PNG_MAGIC) {
        let bytes = clean_png(&image(file)?).ok_or(DAMAGED)?;
        let mime = "image/png";
        return Ok(Cleaned::Rewritten { mime, bytes });
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        if matches!(
            &head[8..12],
            b"heic" | b"heix" | b"heif" | b"mif1" | b"msf1" | b"hevc" | b"avif"
        ) {
            return Err(HEIC.into());
        }
        let mime = clean_mp4(file)?;
        return Ok(Cleaned::InPlace { mime });
    }
    Err(NOT_SUPPORTED.into())
}

// ── JPEG ───────────────────────────────────────────────────────────────────

/// Keeps what is needed to draw the picture. Orientation is the one EXIF value
/// kept, rewritten into a fresh block: without it phone photos lie on a side.
/// Bytes after the end marker (motion photos, vendor trailers) are dropped.
fn clean_jpeg(src: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0xFF, 0xD8];
    let mut orientation = None;
    let mut body = Vec::with_capacity(src.len());
    let (mut frame, mut scan) = (false, false);
    let mut at = 2;
    loop {
        if *src.get(at)? != 0xFF {
            return None;
        }
        let marker = *src.get(at + 1)?;
        match marker {
            0xFF => at += 1,
            // Something to draw is required, not only the outer markers.
            0xD9 if !(frame && scan) => return None,
            0xD9 => {
                body.extend([0xFF, 0xD9]);
                break;
            }
            0x01 | 0xD0..=0xD7 => at += 2,
            _ => {
                let len = u16::from_be_bytes([*src.get(at + 2)?, *src.get(at + 3)?]) as usize;
                let segment = src.get(at..at + 2 + len.max(2))?;
                let payload = segment.get(4..)?;
                let keep = match marker {
                    // Frame, tables, restart interval, scan.
                    0xC0..=0xCF | 0xDA..=0xDF => true,
                    0xE0 => payload.starts_with(b"JFIF\0") && payload.len() == 14,
                    0xE2 => payload.starts_with(b"ICC_PROFILE\0"),
                    0xEE => payload.starts_with(b"Adobe"),
                    _ => false,
                };
                if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
                    orientation = orientation.or(exif_orientation(&payload[6..]));
                }
                frame |= matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                scan |= marker == 0xDA;
                if keep {
                    body.extend_from_slice(segment);
                }
                at += segment.len();
                if marker == 0xDA {
                    // Entropy-coded data runs until a marker that is not a
                    // stuffed zero or a restart.
                    let start = at;
                    while *src.get(at)? != 0xFF || matches!(*src.get(at + 1)?, 0x00 | 0xD0..=0xD7) {
                        at += 1;
                    }
                    body.extend_from_slice(&src[start..at]);
                }
            }
        }
    }
    if let Some(value) = orientation.filter(|v| (2..=8).contains(v)) {
        out.extend([0xFF, 0xE1, 0x00, 0x22]);
        out.extend(b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0");
        out.extend([value as u8, 0, 0, 0, 0, 0, 0]);
    }
    out.extend(body);
    Some(out)
}

fn exif_orientation(tiff: &[u8]) -> Option<u16> {
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let raw = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    };
    let raw: [u8; 4] = tiff.get(4..8)?.try_into().ok()?;
    let ifd = if little {
        u32::from_le_bytes(raw)
    } else {
        u32::from_be_bytes(raw)
    } as usize;
    (0..u16_at(ifd)? as usize)
        .map(|i| ifd + 2 + i * 12)
        .find(|&entry| u16_at(entry) == Some(0x0112))
        .and_then(|entry| u16_at(entry + 8))
}

// ── PNG ────────────────────────────────────────────────────────────────────

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

fn clean_png(src: &[u8]) -> Option<Vec<u8>> {
    let mut out = PNG_MAGIC.to_vec();
    let mut pixels = false;
    let mut at = PNG_MAGIC.len();
    loop {
        let len = u32::from_be_bytes(src.get(at..at + 4)?.try_into().ok()?) as usize;
        let chunk = src.get(at..at.checked_add(len)?.checked_add(12)?)?;
        let kind = &chunk[4..8];
        if (at == PNG_MAGIC.len()) != (kind == b"IHDR") {
            return None;
        }
        pixels |= kind == b"IDAT";
        if matches!(
            kind,
            b"IHDR"
                | b"PLTE"
                | b"IDAT"
                | b"IEND"
                | b"tRNS"
                | b"gAMA"
                | b"cHRM"
                | b"sRGB"
                | b"iCCP"
                | b"sBIT"
                | b"pHYs"
                | b"acTL"
                | b"fcTL"
                | b"fdAT"
        ) {
            out.extend_from_slice(chunk);
        }
        if kind == b"IEND" {
            return pixels.then_some(out);
        }
        at += chunk.len();
    }
}

// ── MP4 ────────────────────────────────────────────────────────────────────

struct BoxHeader {
    kind: [u8; 4],
    header: u64,
    /// Whole box, header included.
    size: u64,
}

fn box_header(bytes: &[u8], room: u64, top_level: bool) -> Option<BoxHeader> {
    let kind = bytes.get(4..8)?.try_into().ok()?;
    let (header, size) = match u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) {
        0 if top_level => (8, room),
        1 => (16, u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)),
        size => (8, size as u64),
    };
    (size >= header && size <= room).then_some(BoxHeader { kind, header, size })
}

/// Blanks every box that is not needed to play the file. Sizes never change,
/// so the sample offsets stay valid. Returns the MIME type.
fn clean_mp4(file: &mut SealedFile) -> Result<&'static str> {
    let end = file.size();
    let mut at = 0;
    let mut video = None;
    while at < end {
        let head = file.read_at(at, (end - at).min(16) as usize)?;
        let found = box_header(&head, end - at, true).ok_or(DAMAGED)?;
        match &found.kind {
            b"ftyp" | b"mdat" => {}
            b"moof" => return Err(FRAGMENTED.into()),
            b"moov" => {
                if video.is_some() || found.size > MAX_MOOV {
                    return Err(DAMAGED.into());
                }
                let mut moov = file.read_at(at, found.size as usize)?;
                let header = found.header as usize;
                video = Some(clean_moov(&mut moov[header..])?);
                file.write_at(at, &moov)?;
            }
            _ => blank(file, at, &found)?,
        }
        at += found.size;
    }
    match video {
        Some(true) => Ok("video/mp4"),
        Some(false) => Ok("audio/mp4"),
        None => Err(DAMAGED.into()),
    }
}

fn blank(file: &mut SealedFile, at: u64, found: &BoxHeader) -> Result<()> {
    file.write_at(at + 4, b"free")?;
    let zeros = vec![0u8; 1024 * 1024];
    let (mut pos, end) = (at + found.header, at + found.size);
    while pos < end {
        let take = (end - pos).min(zeros.len() as u64);
        file.write_at(pos, &zeros[..take as usize])
            .context("cannot blank metadata")?;
        pos += take;
    }
    Ok(())
}

/// Child boxes to look into or keep, by parent. Anything else is blanked.
fn clean_moov(moov: &mut [u8]) -> Result<bool> {
    let mut handlers = Vec::new();
    clean_container(moov, b"moov", &mut handlers)?;
    if handlers.is_empty() {
        return Err(DAMAGED.into());
    }
    if handlers.iter().any(|h| h != b"vide" && h != b"soun") {
        return Err(EXTRA_TRACK.into());
    }
    Ok(handlers.iter().any(|h| h == b"vide"))
}

fn clean_container(
    bytes: &mut [u8],
    parent: &[u8; 4],
    handlers: &mut Vec<[u8; 4]>,
) -> Result<(), Refused> {
    let mut at = 0;
    let mut handler = None;
    while at < bytes.len() {
        let room = bytes.len() - at;
        let found = box_header(&bytes[at..], room as u64, false).ok_or(DAMAGED)?;
        let (header, size) = (found.header as usize, found.size as usize);
        let payload = &mut bytes[at + header..at + size];
        match (parent, &found.kind) {
            (_, b"mvex") => return Err(FRAGMENTED),
            (b"moov", b"trak")
            | (b"trak", b"mdia" | b"edts")
            | (b"mdia", b"minf")
            | (b"minf", b"stbl") => clean_container(payload, &found.kind, handlers)?,
            (b"moov", b"mvhd") | (b"trak", b"tkhd") | (b"mdia", b"mdhd") => {
                // Version, flags, then creation and modification dates.
                let dates = if payload.first() == Some(&1) { 16 } else { 8 };
                payload.get_mut(4..4 + dates).ok_or(DAMAGED)?.fill(0);
            }
            (b"mdia", b"hdlr") => {
                handler = Some(
                    payload
                        .get(8..12)
                        .ok_or(DAMAGED)?
                        .try_into()
                        .unwrap_or(*b"????"),
                );
                // The rest is a free-text name.
                payload.get_mut(24..).ok_or(DAMAGED)?.fill(0);
            }
            (b"trak", b"tref")
            | (b"edts", b"elst")
            | (b"minf", b"vmhd" | b"smhd" | b"dinf")
            | (
                b"stbl",
                b"stsd" | b"stts" | b"ctts" | b"cslg" | b"stss" | b"stsc" | b"stsz" | b"stz2"
                | b"stco" | b"co64" | b"sgpd" | b"sbgp" | b"sdtp",
            ) => {}
            _ => {
                payload.fill(0);
                bytes[at + 4..at + 8].copy_from_slice(b"free");
            }
        }
        at += size;
    }
    if parent == b"mdia" {
        handlers.push(handler.ok_or(DAMAGED)?);
    }
    Ok(())
}
