//! Encrypted-at-rest media files, readable and writable by byte range.
//!
//! The file is a sequence of 256 KiB chunks, each stored as
//! `nonce(12) | ciphertext | tag(16)`. The authenticated data binds a chunk to
//! its file, its position and the total count, so a moved, foreign or missing
//! chunk does not open. Plaintext only ever lives in memory.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, bail, ensure, Result};
use rand::{rngs::OsRng, RngCore};
use zeroize::Zeroizing;

pub const CHUNK: u64 = 256 * 1024;
const OVERHEAD: u64 = 12 + 16;

pub type Key = Zeroizing<[u8; 32]>;

pub fn random_key() -> Key {
    let mut key = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(key.as_mut());
    key
}

/// AES-256-GCM with a random nonce in front of the ciphertext.
pub fn seal(key: &Key, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![0u8; 12];
    OsRng.fill_bytes(&mut out);
    let sealed = Aes256Gcm::new_from_slice(key.as_ref())
        .map_err(|_| anyhow!("bad key length"))?
        .encrypt(Nonce::from_slice(&out), Payload { msg: plain, aad })
        .map_err(|_| anyhow!("encryption failed"))?;
    out.extend(sealed);
    Ok(out)
}

pub fn open(key: &Key, aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(sealed.len() as u64 >= OVERHEAD, "sealed data is too short");
    let (nonce, msg) = sealed.split_at(12);
    Aes256Gcm::new_from_slice(key.as_ref())
        .map_err(|_| anyhow!("bad key length"))?
        .decrypt(Nonce::from_slice(nonce), Payload { msg, aad })
        .map(Zeroizing::new)
        .map_err(|_| anyhow!("sealed data does not authenticate"))
}

/// One open media file. `size` is the plaintext size.
pub struct SealedFile {
    file: File,
    key: Key,
    id: String,
    size: u64,
}

impl SealedFile {
    pub fn create(path: &Path, key: Key, id: &str, size: u64) -> Result<Self> {
        crate::keystore::create_private_file_new(path, b"")?;
        Self::open_rw(path, key, id, size)
    }

    pub fn open_rw(path: &Path, key: Key, id: &str, size: u64) -> Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Self::with_file(file, key, id, size)
    }

    pub fn open_ro(path: &Path, key: Key, id: &str, size: u64) -> Result<Self> {
        Self::with_file(File::open(path)?, key, id, size)
    }

    fn with_file(file: File, key: Key, id: &str, size: u64) -> Result<Self> {
        ensure!(size > 0, "empty file");
        Ok(Self {
            file,
            key,
            id: id.to_string(),
            size,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn chunks(&self) -> u64 {
        self.size.div_ceil(CHUNK)
    }

    fn chunk_len(&self, index: u64) -> usize {
        CHUNK.min(self.size - index * CHUNK) as usize
    }

    fn aad(&self, index: u64) -> Vec<u8> {
        format!("swalmedia-v1|{}|{index}|{}", self.id, self.chunks()).into_bytes()
    }

    pub fn read_chunk(&mut self, index: u64) -> Result<Zeroizing<Vec<u8>>> {
        ensure!(index < self.chunks(), "chunk out of range");
        let mut sealed = vec![0u8; self.chunk_len(index) + OVERHEAD as usize];
        self.file
            .seek(SeekFrom::Start(index * (CHUNK + OVERHEAD)))?;
        self.file.read_exact(&mut sealed)?;
        open(&self.key, &self.aad(index), &sealed)
    }

    pub fn write_chunk(&mut self, index: u64, plain: &[u8]) -> Result<()> {
        ensure!(index < self.chunks(), "chunk out of range");
        ensure!(plain.len() == self.chunk_len(index), "wrong chunk length");
        let sealed = seal(&self.key, &self.aad(index), plain)?;
        self.file
            .seek(SeekFrom::Start(index * (CHUNK + OVERHEAD)))?;
        self.file.write_all(&sealed)?;
        Ok(())
    }

    pub fn read_at(&mut self, offset: u64, len: usize) -> Result<Zeroizing<Vec<u8>>> {
        let end = self.range_end(offset, len)?;
        let mut out = Zeroizing::new(Vec::with_capacity(len));
        let mut at = offset;
        while at < end {
            let chunk = self.read_chunk(at / CHUNK)?;
            let from = (at % CHUNK) as usize;
            let take = (chunk.len() - from).min((end - at) as usize);
            out.extend_from_slice(&chunk[from..from + take]);
            at += take as u64;
        }
        Ok(out)
    }

    /// Overwrites bytes inside the file; the size never changes.
    pub fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        let end = self.range_end(offset, bytes.len())?;
        let mut at = offset;
        while at < end {
            let index = at / CHUNK;
            let mut chunk = self.read_chunk(index)?;
            let from = (at % CHUNK) as usize;
            let take = (chunk.len() - from).min((end - at) as usize);
            let src = (at - offset) as usize;
            chunk[from..from + take].copy_from_slice(&bytes[src..src + take]);
            self.write_chunk(index, &chunk)?;
            at += take as u64;
        }
        Ok(())
    }

    fn range_end(&self, offset: u64, len: usize) -> Result<u64> {
        match offset.checked_add(len as u64) {
            Some(end) if end <= self.size => Ok(end),
            _ => bail!("range is outside the file"),
        }
    }

    /// Every chunk is present and authentic, and nothing follows the last one.
    pub fn verify(&mut self) -> Result<()> {
        ensure!(
            self.file.metadata()?.len() == self.size + self.chunks() * OVERHEAD,
            "the file is incomplete"
        );
        for index in 0..self.chunks() {
            self.read_chunk(index)?;
        }
        Ok(())
    }

    pub fn sync(&self) -> Result<()> {
        Ok(self.file.sync_all()?)
    }
}
