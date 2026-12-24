//! Files, devices and contracts of the media share.
//!
//! A contract is usable only when two independent records agree: its row
//! (state, epoch, expiry) and its grant file, which holds the file key sealed
//! under that same epoch and expiry. Cutting access destroys the grant and
//! bumps the epoch, so either write alone is enough to keep it closed after a
//! restart. The owner's own key stays, which is what makes renewing possible.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::clean::{self, Cleaned, Refused};
use super::seal::{self, Key, SealedFile, CHUNK};
use crate::crypto::hex_encode;

/// One upload request. Must stay under the server's 10 MB body limit.
pub const PART: u64 = 32 * CHUNK;
pub const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_HOURS: u32 = 24 * 365;
const CODE_TTL_MS: i64 = 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("not found")]
    NotFound,
    #[error("access is not active")]
    Denied,
    #[error("{0}")]
    Invalid(String),
    /// Neither record of the cut could be written. Access stays closed while
    /// this process runs.
    #[error("the cut could not be saved")]
    CutNotSaved,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<rusqlite::Error> for MediaError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(err.into())
    }
}
impl From<std::io::Error> for MediaError {
    fn from(err: std::io::Error) -> Self {
        Self::Internal(err.into())
    }
}

type Out<T> = Result<T, MediaError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    Expired,
    Cut,
    Ended,
}

#[derive(Debug, Serialize)]
pub struct FileView {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub ready: bool,
}

#[derive(Debug, Serialize)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct ContractView {
    pub id: String,
    pub file_id: String,
    pub device_id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub state: State,
    pub expires_ms: i64,
    pub requested: bool,
}

struct Contract {
    id: String,
    file_id: String,
    device_id: String,
    ended: bool,
    cut: bool,
    epoch: i64,
    expires_ms: i64,
    requested: bool,
}

struct FileRow {
    id: String,
    name: String,
    mime: String,
    size: u64,
    ready: bool,
    key: Key,
}

struct Inner {
    db: Connection,
    /// Cuts of this process, checked before anything on disk.
    closed: HashSet<String>,
}

pub struct MediaStore {
    dir: PathBuf,
    root: Key,
    inner: Mutex<Inner>,
    clock: fn() -> i64,
}

fn hash(value: &str) -> String {
    hex_encode(Sha256::digest(value.as_bytes()))
}

fn new_id() -> String {
    hex_encode(&seal::random_key()[..16])
}

fn clean_name(name: &str) -> Out<String> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(MediaError::Invalid(
            "name must have 1 to 120 characters".into(),
        ));
    }
    Ok(name)
}

fn check_hours(hours: u32) -> Out<()> {
    if hours == 0 || hours > MAX_HOURS {
        return Err(MediaError::Invalid("hours is out of range".into()));
    }
    Ok(())
}

impl MediaStore {
    pub fn open(dir: &Path, root: Key, clock: fn() -> i64) -> Result<Self> {
        crate::keystore::ensure_private_dir(dir)?;
        let path = dir.join("media.sqlite3");
        match crate::keystore::create_private_file_new(&path, b"") {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => return Err(err.into()),
            _ => {}
        }
        let db = Connection::open(&path)?;
        db.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS files (
                id TEXT PRIMARY KEY, name BLOB NOT NULL, mime TEXT NOT NULL DEFAULT '',
                size INTEGER NOT NULL, key BLOB NOT NULL, ready INTEGER NOT NULL DEFAULT 0,
                created_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS devices (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
                created_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS codes (
                hash TEXT PRIMARY KEY, name TEXT NOT NULL, expires_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS contracts (
                id TEXT PRIMARY KEY,
                file_id TEXT NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
                ended INTEGER NOT NULL DEFAULT 0, cut INTEGER NOT NULL DEFAULT 0,
                epoch INTEGER NOT NULL DEFAULT 1, expires_ms INTEGER NOT NULL,
                requested INTEGER NOT NULL DEFAULT 0, created_ms INTEGER NOT NULL);
             -- Highest time seen: setting the clock back gives nobody extra time.
             CREATE TABLE IF NOT EXISTS clock (one INTEGER PRIMARY KEY CHECK (one = 1), ms INTEGER NOT NULL);
             INSERT OR IGNORE INTO clock VALUES (1, 0);",
        )?;
        Ok(Self {
            dir: dir.to_path_buf(),
            root,
            inner: Mutex::new(Inner {
                db,
                closed: HashSet::new(),
            }),
            clock,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn now(&self, db: &Connection) -> Out<i64> {
        let seen: i64 = db.query_row("SELECT ms FROM clock", [], |r| r.get(0))?;
        let now = (self.clock)().max(seen);
        // Saved in steps, so playback does not write on every chunk.
        if now - seen >= 1_000 {
            db.execute("UPDATE clock SET ms = ?1", [now])?;
        }
        Ok(now)
    }

    fn media_path(&self, file_id: &str) -> PathBuf {
        self.dir.join(format!("{file_id}.swalmedia"))
    }

    fn grant_path(&self, contract_id: &str) -> PathBuf {
        self.dir.join(format!("{contract_id}.grant"))
    }

    // ── Files ──────────────────────────────────────────────────────────────

    pub fn create_file(&self, name: &str, size: u64) -> Out<String> {
        let name = clean_name(name)?;
        if size == 0 || size > MAX_FILE {
            return Err(MediaError::Invalid(
                "size must be between 1 byte and 2 GB".into(),
            ));
        }
        let (id, key) = (new_id(), seal::random_key());
        let inner = self.lock();
        let now = self.now(&inner.db)?;
        let path = self.media_path(&id);
        SealedFile::create(&path, key.clone(), &id, size)?;
        let saved = inner.db.execute(
            "INSERT INTO files (id, name, size, key, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                id,
                seal::seal(&self.root, format!("name|{id}").as_bytes(), name.as_bytes())?,
                size as i64,
                seal::seal(&self.root, format!("key|{id}").as_bytes(), key.as_ref())?,
                now
            ],
        );
        if let Err(err) = saved {
            let _ = remove(&path);
            return Err(err.into());
        }
        Ok(id)
    }

    fn file(&self, db: &Connection, id: &str) -> Out<FileRow> {
        let (name, mime, size, ready, key) = db
            .query_row(
                "SELECT name, mime, size, ready, key FROM files WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, bool>(3)?,
                        r.get::<_, Vec<u8>>(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or(MediaError::NotFound)?;
        let name = seal::open(&self.root, format!("name|{id}").as_bytes(), &name)?;
        let key = seal::open(&self.root, format!("key|{id}").as_bytes(), &key)?;
        Ok(FileRow {
            id: id.to_string(),
            name: String::from_utf8_lossy(&name).into_owned(),
            mime,
            size: size as u64,
            ready,
            key: to_key(&key)?,
        })
    }

    pub fn put_part(&self, id: &str, part: u64, bytes: &[u8]) -> Out<()> {
        let row = self.file(&self.lock().db, id)?;
        if row.ready {
            return Err(MediaError::Invalid("the file is already sealed".into()));
        }
        let start = part.checked_mul(PART).filter(|start| *start < row.size);
        let Some(start) = start else {
            return Err(MediaError::Invalid("part is out of range".into()));
        };
        if bytes.len() as u64 != PART.min(row.size - start) {
            return Err(MediaError::Invalid("part has the wrong length".into()));
        }
        let mut file = SealedFile::open_rw(&self.media_path(id), row.key, id, row.size)?;
        for (i, chunk) in bytes.chunks(CHUNK as usize).enumerate() {
            file.write_chunk(start / CHUNK + i as u64, chunk)?;
        }
        Ok(())
    }

    /// Checks that everything arrived, removes the metadata and only then lets
    /// the file be shared. A refused file is deleted.
    pub fn finish_file(&self, id: &str) -> Out<()> {
        let row = self.file(&self.lock().db, id)?;
        if row.ready {
            return Ok(());
        }
        let path = self.media_path(id);
        let mut file = SealedFile::open_rw(&path, row.key.clone(), id, row.size)?;
        file.verify()
            .map_err(|_| MediaError::Invalid("the upload is incomplete".into()))?;
        let (mime, size) = match clean::clean(&mut file) {
            Ok(Cleaned::InPlace { mime }) => {
                file.sync()?;
                (mime, row.size)
            }
            Ok(Cleaned::Rewritten { mime, bytes }) => {
                drop(file);
                let next = path.with_extension("next");
                let _ = std::fs::remove_file(&next);
                let size = bytes.len() as u64;
                let mut out = SealedFile::create(&next, row.key, id, size)?;
                for (i, chunk) in bytes.chunks(CHUNK as usize).enumerate() {
                    out.write_chunk(i as u64, chunk)?;
                }
                out.sync()?;
                drop(out);
                std::fs::rename(&next, &path)?;
                (mime, size)
            }
            Err(err) => {
                drop(file);
                let reason = err.downcast_ref::<Refused>().map(|r| r.0);
                self.delete_file(id)?;
                return Err(match reason {
                    Some(reason) => MediaError::Invalid(reason.into()),
                    None => MediaError::Internal(err),
                });
            }
        };
        self.lock().db.execute(
            "UPDATE files SET ready = 1, mime = ?2, size = ?3 WHERE id = ?1",
            params![id, mime, size as i64],
        )?;
        Ok(())
    }

    pub fn delete_file(&self, id: &str) -> Out<()> {
        let mut inner = self.lock();
        self.file(&inner.db, id)?;
        for contract in contracts(&inner.db)?.iter().filter(|c| c.file_id == id) {
            self.close(&mut inner, contract)?;
        }
        // The row holds the key: without it the bytes left on disk are noise.
        inner.db.execute("DELETE FROM files WHERE id = ?1", [id])?;
        remove(&self.media_path(id))?;
        Ok(())
    }

    // ── Devices ────────────────────────────────────────────────────────────

    /// A single-use code, valid for one hour.
    pub fn create_code(&self, name: &str) -> Out<String> {
        let name = clean_name(name)?;
        let code = new_id();
        let inner = self.lock();
        let now = self.now(&inner.db)?;
        inner
            .db
            .execute("DELETE FROM codes WHERE expires_ms <= ?1", [now])?;
        inner.db.execute(
            "INSERT INTO codes VALUES (?1, ?2, ?3)",
            params![hash(&code), name, now + CODE_TTL_MS],
        )?;
        Ok(code)
    }

    /// Trades a code for the device's own token.
    pub fn pair(&self, code: &str) -> Out<String> {
        let mut inner = self.lock();
        let now = self.now(&inner.db)?;
        let tx = inner.db.transaction()?;
        let name: String = tx
            .query_row(
                "DELETE FROM codes WHERE hash = ?1 AND expires_ms > ?2 RETURNING name",
                params![hash(code), now],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(MediaError::Denied)?;
        let token = format!("{}{}", new_id(), new_id());
        tx.execute(
            "INSERT INTO devices VALUES (?1, ?2, ?3, ?4)",
            params![new_id(), name, hash(&token), now],
        )?;
        tx.commit()?;
        Ok(token)
    }

    pub fn device(&self, token: &str) -> Out<DeviceView> {
        self.lock()
            .db
            .query_row(
                "SELECT id, name FROM devices WHERE token_hash = ?1",
                [hash(token)],
                device_view,
            )
            .optional()?
            .ok_or(MediaError::Denied)
    }

    pub fn remove_device(&self, id: &str) -> Out<()> {
        let mut inner = self.lock();
        for contract in contracts(&inner.db)?.iter().filter(|c| c.device_id == id) {
            self.close(&mut inner, contract)?;
        }
        match inner
            .db
            .execute("DELETE FROM devices WHERE id = ?1", [id])?
        {
            0 => Err(MediaError::NotFound),
            _ => Ok(()),
        }
    }

    // ── Contracts ──────────────────────────────────────────────────────────

    /// One live contract per file and device: sharing again extends it, so a
    /// single cut always closes the file on that device.
    pub fn share(&self, file_id: &str, device_id: &str, hours: u32) -> Out<String> {
        check_hours(hours)?;
        let mut inner = self.lock();
        if !self.file(&inner.db, file_id)?.ready {
            return Err(MediaError::Invalid("the file is not ready".into()));
        }
        let known: bool = inner.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM devices WHERE id = ?1)",
            [device_id],
            |r| r.get(0),
        )?;
        if !known {
            return Err(MediaError::NotFound);
        }
        let live = contracts(&inner.db)?
            .into_iter()
            .find(|c| !c.ended && c.file_id == file_id && c.device_id == device_id);
        if let Some(contract) = live {
            self.open_grant(&mut inner, &contract.id, hours)?;
            return Ok(contract.id);
        }
        let now = self.now(&inner.db)?;
        let id = new_id();
        // Born cut: only a written grant opens it.
        inner.db.execute(
            "INSERT INTO contracts (id, file_id, device_id, cut, expires_ms, created_ms)
             VALUES (?1, ?2, ?3, 1, 0, ?4)",
            params![id, file_id, device_id, now],
        )?;
        self.open_grant(&mut inner, &id, hours)?;
        Ok(id)
    }

    /// Opens a contract again. Only a new grant is written: the media file is
    /// not touched.
    pub fn renew(&self, id: &str, hours: u32) -> Out<()> {
        check_hours(hours)?;
        self.open_grant(&mut self.lock(), id, hours)
    }

    fn open_grant(&self, inner: &mut Inner, id: &str, hours: u32) -> Out<()> {
        let mut contract = contract(&inner.db, id)?;
        if contract.ended {
            return Err(MediaError::Invalid("the contract has ended".into()));
        }
        let file = self.file(&inner.db, &contract.file_id)?;
        let now = self.now(&inner.db)?;
        contract.epoch += 1;
        contract.expires_ms = now + i64::from(hours) * HOUR_MS;
        let grant = seal::seal(&self.root, &grant_aad(&contract), file.key.as_ref())?;
        // Until the row changes, the new grant does not match its epoch.
        crate::keystore::write_private_file(&self.grant_path(id), &grant)?;
        inner.db.execute(
            "UPDATE contracts SET cut = 0, requested = 0, epoch = ?2, expires_ms = ?3 WHERE id = ?1",
            params![id, contract.epoch, contract.expires_ms],
        )?;
        inner.closed.remove(id);
        Ok(())
    }

    pub fn cut(&self, id: &str) -> Out<()> {
        let mut inner = self.lock();
        let contract = contract(&inner.db, id)?;
        self.close(&mut inner, &contract)
    }

    /// Cut for good: no renewal.
    pub fn end(&self, id: &str) -> Out<()> {
        let mut inner = self.lock();
        let contract = contract(&inner.db, id)?;
        self.close(&mut inner, &contract)?;
        inner
            .db
            .execute("UPDATE contracts SET ended = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    fn close(&self, inner: &mut Inner, contract: &Contract) -> Out<()> {
        inner.closed.insert(contract.id.clone());
        let grant = remove(&self.grant_path(&contract.id));
        let row = inner.db.execute(
            "UPDATE contracts SET cut = 1, epoch = epoch + 1 WHERE id = ?1",
            [&contract.id],
        );
        match (grant, row) {
            (Err(grant), Err(row)) => {
                tracing::error!(%grant, %row, "media cut could not be saved");
                Err(MediaError::CutNotSaved)
            }
            _ => Ok(()),
        }
    }

    /// The device asks the owner to open the contract again.
    pub fn request(&self, id: &str, device_id: &str) -> Out<()> {
        let inner = self.lock();
        let contract = owned(&inner.db, id, device_id)?;
        if contract.ended {
            return Err(MediaError::Denied);
        }
        inner
            .db
            .execute("UPDATE contracts SET requested = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    fn state(&self, inner: &Inner, contract: &Contract, now: i64) -> State {
        if contract.ended {
            State::Ended
        } else if contract.cut || inner.closed.contains(&contract.id) {
            State::Cut
        } else if contract.expires_ms <= now {
            State::Expired
        } else if self.grant_key(contract).is_err() {
            State::Cut
        } else {
            State::Active
        }
    }

    fn grant_key(&self, contract: &Contract) -> Result<Key> {
        let sealed = std::fs::read(self.grant_path(&contract.id))?;
        to_key(&seal::open(&self.root, &grant_aad(contract), &sealed)?)
    }

    /// The only way to the bytes. Every read of every chunk goes through here,
    /// and any doubt is a refusal.
    pub fn read(&self, id: &str, device_id: &str, offset: u64) -> Out<Vec<u8>> {
        let (key, row) = {
            let inner = self.lock();
            let contract = owned(&inner.db, id, device_id)?;
            let now = self.now(&inner.db)?;
            if self.state(&inner, &contract, now) != State::Active {
                return Err(MediaError::Denied);
            }
            let row = self.file(&inner.db, &contract.file_id)?;
            (self.grant_key(&contract)?, row)
        };
        let mut file = SealedFile::open_ro(&self.media_path(&row.id), key, &row.id, row.size)?;
        if offset >= row.size {
            return Err(MediaError::Invalid("offset is outside the file".into()));
        }
        // Up to the end of the chunk that holds `offset`.
        let mut chunk = file.read_chunk(offset / CHUNK)?;
        chunk.drain(..(offset % CHUNK) as usize);
        Ok(std::mem::take(&mut *chunk))
    }

    pub fn contract_for(&self, id: &str, device_id: &str) -> Out<ContractView> {
        let inner = self.lock();
        let contract = owned(&inner.db, id, device_id)?;
        let now = self.now(&inner.db)?;
        self.view(&inner, contract, now)
    }

    fn view(&self, inner: &Inner, contract: Contract, now: i64) -> Out<ContractView> {
        let file = self.file(&inner.db, &contract.file_id)?;
        Ok(ContractView {
            state: self.state(inner, &contract, now),
            id: contract.id,
            file_id: contract.file_id,
            device_id: contract.device_id,
            name: file.name,
            mime: file.mime,
            size: file.size,
            expires_ms: contract.expires_ms,
            requested: contract.requested,
        })
    }

    pub fn contracts(&self, device_id: Option<&str>) -> Out<Vec<ContractView>> {
        let inner = self.lock();
        let now = self.now(&inner.db)?;
        contracts(&inner.db)?
            .into_iter()
            .filter(|c| device_id.is_none_or(|id| id == c.device_id))
            .map(|c| self.view(&inner, c, now))
            .collect()
    }

    pub fn files(&self) -> Out<Vec<FileView>> {
        let inner = self.lock();
        let ids = inner
            .db
            .prepare("SELECT id FROM files ORDER BY created_ms DESC")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        ids.iter()
            .map(|id| {
                let row = self.file(&inner.db, id)?;
                Ok(FileView {
                    id: row.id,
                    name: row.name,
                    mime: row.mime,
                    size: row.size,
                    ready: row.ready,
                })
            })
            .collect()
    }

    pub fn devices(&self) -> Out<Vec<DeviceView>> {
        Ok(self
            .lock()
            .db
            .prepare("SELECT id, name FROM devices ORDER BY created_ms")?
            .query_map([], device_view)?
            .collect::<Result<Vec<_>, _>>()?)
    }
}

fn device_view(r: &Row<'_>) -> rusqlite::Result<DeviceView> {
    Ok(DeviceView {
        id: r.get(0)?,
        name: r.get(1)?,
    })
}

fn to_key(bytes: &[u8]) -> Result<Key> {
    let raw: [u8; 32] = bytes.try_into().map_err(|_| anyhow!("bad key length"))?;
    Ok(Key::new(raw))
}

fn grant_aad(c: &Contract) -> Vec<u8> {
    format!(
        "swalmedia-grant-v1|{}|{}|{}|{}|{}",
        c.id, c.file_id, c.device_id, c.epoch, c.expires_ms
    )
    .into_bytes()
}

fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

const CONTRACT_COLUMNS: &str =
    "SELECT id, file_id, device_id, ended, cut, epoch, expires_ms, requested FROM contracts";

fn contract_row(r: &Row<'_>) -> rusqlite::Result<Contract> {
    Ok(Contract {
        id: r.get(0)?,
        file_id: r.get(1)?,
        device_id: r.get(2)?,
        ended: r.get(3)?,
        cut: r.get(4)?,
        epoch: r.get(5)?,
        expires_ms: r.get(6)?,
        requested: r.get(7)?,
    })
}

fn contracts(db: &Connection) -> Out<Vec<Contract>> {
    Ok(db
        .prepare(&format!("{CONTRACT_COLUMNS} ORDER BY created_ms DESC"))?
        .query_map([], contract_row)?
        .collect::<Result<Vec<_>, _>>()?)
}

fn contract(db: &Connection, id: &str) -> Out<Contract> {
    db.query_row(
        &format!("{CONTRACT_COLUMNS} WHERE id = ?1"),
        [id],
        contract_row,
    )
    .optional()?
    .ok_or(MediaError::NotFound)
}

/// A contract of another device looks the same as one that does not exist.
fn owned(db: &Connection, id: &str, device_id: &str) -> Out<Contract> {
    let found = contract(db, id)?;
    if found.device_id != device_id {
        return Err(MediaError::NotFound);
    }
    Ok(found)
}
