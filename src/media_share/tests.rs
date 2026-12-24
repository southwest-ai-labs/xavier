use std::sync::atomic::{AtomicI64, Ordering};

use axum::http::{Method, Request};
use tower::ServiceExt;

use super::clean::clean;
use super::seal::{random_key, SealedFile, CHUNK};
use super::*;

const HOUR: i64 = 60 * 60 * 1000;

/// A clock per thread, so tests can move time without touching each other.
fn test_clock() -> i64 {
    NOW.with(|now| now.load(Ordering::SeqCst))
}
thread_local! {
    static NOW: AtomicI64 = const { AtomicI64::new(1_000 * HOUR) };
}
fn set_clock(ms: i64) {
    NOW.with(|now| now.store(ms, Ordering::SeqCst));
}

struct Bench {
    dir: tempfile::TempDir,
    root: seal::Key,
    store: MediaStore,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = random_key();
        let store = MediaStore::open(dir.path(), root.clone(), test_clock).unwrap();
        Self { dir, root, store }
    }
    fn restart(&mut self) {
        self.store = MediaStore::open(self.dir.path(), self.root.clone(), test_clock).unwrap();
    }
    fn upload(&self, bytes: &[u8]) -> Result<String, MediaError> {
        let id = self.store.create_file("prueba", bytes.len() as u64)?;
        for (part, bytes) in bytes.chunks(store::PART as usize).enumerate() {
            self.store.put_part(&id, part as u64, bytes)?;
        }
        self.store.finish_file(&id)?;
        Ok(id)
    }
    fn device(&self, name: &str) -> (String, String) {
        let token = self
            .store
            .pair(&self.store.create_code(name).unwrap())
            .unwrap();
        (self.store.device(&token).unwrap().id, token)
    }
    /// A shared video: (contract, device).
    fn shared(&self) -> (String, String) {
        let file = self.upload(&mp4(&[b"vide"], 600_000)).unwrap();
        let (device, _) = self.device("Samsung");
        (self.store.share(&file, &device, 24).unwrap(), device)
    }
    fn opens(&self, contract: &str, device: &str) -> bool {
        self.store.read(contract, device, 0).is_ok()
    }
    fn state(&self, contract: &str, device: &str) -> State {
        self.store.contract_for(contract, device).unwrap().state
    }
    /// Makes every write to the contract table fail.
    fn break_rows(&self) {
        rusqlite::Connection::open(self.dir.path().join("media.sqlite3"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER broken BEFORE UPDATE ON contracts
                 BEGIN SELECT RAISE(FAIL, 'disk full'); END",
            )
            .unwrap();
    }
    fn grant(&self, contract: &str) -> std::path::PathBuf {
        self.dir.path().join(format!("{contract}.grant"))
    }
}

fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32 + 8).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(payload);
    out
}

const GPS: &[u8] = b"+06.2442-075.5812/";

/// A minimal MP4 with location in every place a phone writes it.
fn mp4(tracks: &[&[u8; 4]], media: usize) -> Vec<u8> {
    let mut moov = atom(b"mvhd", &[7u8; 100]);
    for handler in tracks {
        let mut hdlr = vec![0u8; 8];
        hdlr.extend(*handler);
        hdlr.extend([0u8; 12]);
        hdlr.extend(b"SM-S906E\0");
        let stbl = atom(
            b"stbl",
            &atom(b"stco", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 9]),
        );
        let mdia = [
            atom(b"mdhd", &[7u8; 24]),
            atom(b"hdlr", &hdlr),
            atom(b"minf", &stbl),
        ]
        .concat();
        let trak = [
            atom(b"tkhd", &[7u8; 84]),
            atom(b"mdia", &mdia),
            atom(b"udta", GPS),
        ]
        .concat();
        moov.extend(atom(b"trak", &trak));
    }
    moov.extend(atom(b"udta", &atom(b"\xa9xyz", GPS)));
    moov.extend(atom(b"meta", GPS));
    [
        atom(b"ftyp", b"isom\0\0\0\0isom"),
        atom(b"mdat", &vec![0x5A; media]),
        atom(b"moov", &moov),
        atom(b"sefd", GPS),
    ]
    .concat()
}

fn jpeg() -> Vec<u8> {
    let segment = |marker: u8, payload: &[u8]| {
        let mut out = vec![0xFF, marker];
        out.extend((payload.len() as u16 + 2).to_be_bytes());
        out.extend(payload);
        out
    };
    let mut exif =
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
    exif.extend(GPS);
    [
        vec![0xFF, 0xD8],
        segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"),
        segment(0xE1, &exif),
        segment(0xE1, GPS),
        segment(0xFE, GPS),
        segment(0xDB, &[1; 65]),
        segment(0xC0, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![0x11, 0xFF, 0x00, 0x22, 0xFF, 0xD0, 0x33, 0xFF, 0xD9],
        GPS.to_vec(),
    ]
    .concat()
}

fn has(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn sealed(dir: &std::path::Path, bytes: &[u8]) -> (std::path::PathBuf, seal::Key) {
    let (path, key) = (dir.join("a.swalmedia"), random_key());
    let mut file = SealedFile::create(&path, key.clone(), "a", bytes.len() as u64).unwrap();
    for (i, chunk) in bytes.chunks(CHUNK as usize).enumerate() {
        file.write_chunk(i as u64, chunk).unwrap();
    }
    file.verify().unwrap();
    (path, key)
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

// ── Sealed files ───────────────────────────────────────────────────────────

#[test]
fn seal_then_open_returns_identical_bytes() {
    let dir = tempfile::tempdir().unwrap();
    for len in [1, CHUNK as usize, 2 * CHUNK as usize + 7] {
        let plain = pattern(len);
        let (path, key) = sealed(dir.path(), &plain);
        let mut file = SealedFile::open_ro(&path, key, "a", len as u64).unwrap();
        assert_eq!(*file.read_at(0, len).unwrap(), plain);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn range_read_matches_plain_slice() {
    let dir = tempfile::tempdir().unwrap();
    let mut plain = pattern(3 * CHUNK as usize - 5);
    let (path, key) = sealed(dir.path(), &plain);
    let mut file = SealedFile::open_rw(&path, key, "a", plain.len() as u64).unwrap();
    let edge = CHUNK as usize;
    for (from, len) in [
        (0, 1),
        (edge - 3, 6),
        (edge, edge + 1),
        (plain.len() - 1, 1),
    ] {
        assert_eq!(
            *file.read_at(from as u64, len).unwrap(),
            plain[from..from + len]
        );
    }
    file.write_at(CHUNK - 2, b"abcd").unwrap();
    plain[edge - 2..edge + 2].copy_from_slice(b"abcd");
    assert_eq!(*file.read_at(0, plain.len()).unwrap(), plain);
    assert!(file.read_at(plain.len() as u64 - 1, 2).is_err());
    assert!(file.read_at(u64::MAX, 2).is_err());
}

#[test]
fn swapped_foreign_or_tampered_chunk_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let plain = pattern(2 * CHUNK as usize);
    let (path, key) = sealed(dir.path(), &plain);
    let good = std::fs::read(&path).unwrap();
    let read = |id: &str| {
        SealedFile::open_ro(&path, key.clone(), id, plain.len() as u64)
            .unwrap()
            .read_chunk(0)
    };
    assert!(read("a").is_ok());
    assert!(read("b").is_err(), "chunk of another file");
    let half = good.len() / 2;
    std::fs::write(&path, [&good[half..], &good[..half]].concat()).unwrap();
    assert!(read("a").is_err(), "swapped chunks");
    let mut bad = good.clone();
    bad[100] ^= 1;
    std::fs::write(&path, bad).unwrap();
    assert!(read("a").is_err(), "flipped bit");
}

#[test]
fn truncated_pack_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (path, key) = sealed(dir.path(), &pattern(2 * CHUNK as usize));
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, &good[..good.len() / 2]).unwrap();
    let mut file = SealedFile::open_ro(&path, key.clone(), "a", 2 * CHUNK).unwrap();
    assert!(file.verify().is_err());
    // Declaring the shorter size does not help: the count is authenticated.
    let mut file = SealedFile::open_ro(&path, key, "a", CHUNK).unwrap();
    assert!(file.verify().is_err());
}

// ── Metadata ───────────────────────────────────────────────────────────────

#[test]
fn gps_is_removed_or_publish_is_refused() {
    let bench = Bench::new();
    let (device, _) = bench.device("Samsung");
    let read_all = |file: &str| {
        let contract = bench.store.share(file, &device, 1).unwrap();
        let size = bench.store.contract_for(&contract, &device).unwrap().size;
        let mut out = Vec::new();
        while (out.len() as u64) < size {
            out.extend(
                bench
                    .store
                    .read(&contract, &device, out.len() as u64)
                    .unwrap(),
            );
        }
        out
    };

    let source = mp4(&[b"vide", b"soun"], 300_000);
    assert!(has(&source, GPS) && has(&source, b"SM-S906E"));
    let video = read_all(&bench.upload(&source).unwrap());
    assert_eq!(video.len(), source.len(), "offsets must not move");
    assert!(!has(&video, GPS) && !has(&video, b"SM-S906E"));
    assert!(has(&video, b"stco") && has(&video, b"vide"));
    // Dates are gone, the rest of the header stays.
    let mvhd = video.windows(4).position(|w| w == b"mvhd").unwrap() + 4;
    assert_eq!(
        video[mvhd..mvhd + 14],
        [7, 7, 7, 7, 0, 0, 0, 0, 0, 0, 0, 0, 7, 7]
    );

    let photo = read_all(&bench.upload(&jpeg()).unwrap());
    assert!(!has(&photo, GPS));
    assert!(photo.ends_with(&[0x11, 0xFF, 0x00, 0x22, 0xFF, 0xD0, 0x33, 0xFF, 0xD9]));
    assert!(
        has(&photo, b"\x01\x12\0\x03\0\0\0\x01\0\x06"),
        "keeps rotation"
    );

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [
        (b"IHDR", &[1u8; 13][..]),
        (b"tEXt", GPS),
        (b"IDAT", &[2; 9]),
        (b"IEND", &[]),
    ] {
        png.extend((data.len() as u32).to_be_bytes());
        png.extend(kind.iter().chain(data).chain(&[0; 4]));
    }
    png.extend(GPS);
    let clean = read_all(&bench.upload(&png).unwrap());
    assert!(!has(&clean, GPS) && has(&clean, b"IDAT") && has(&clean, b"IEND"));

    // Whatever cannot be cleaned is refused and leaves nothing behind.
    let mut fragmented = mp4(&[b"vide"], 10);
    fragmented.extend(atom(b"moof", &[0; 8]));
    let mut cut = jpeg();
    cut.truncate(60);
    let before = bench.store.files().unwrap().len();
    for bad in [
        mp4(&[b"vide", b"meta"], 10),
        fragmented,
        atom(b"ftyp", b"heic\0\0\0\0heic"),
        [atom(b"ftyp", b"isom\0\0\0\0"), vec![0, 0, 0, 1, 2, 3, 4, 5]].concat(),
        cut,
        vec![0xFF, 0xD8, 0xFF, 0xD9],
        b"\x89PNG\r\n\x1a\n\0\0\0\0IEND\0\0\0\0".to_vec(),
        b"GIF89a, or anything else".to_vec(),
    ] {
        assert!(matches!(bench.upload(&bad), Err(MediaError::Invalid(_))));
    }
    assert_eq!(bench.store.files().unwrap().len(), before);
}

#[test]
fn cleaning_never_panics_on_damaged_files() {
    let dir = tempfile::tempdir().unwrap();
    for source in [mp4(&[b"vide"], 20), jpeg()] {
        for at in 0..source.len() {
            for value in [0x00, 0x01, 0xFF] {
                let mut bytes = source.clone();
                bytes[at] = value;
                bytes.truncate(source.len() - at % 3);
                let (path, key) = sealed(dir.path(), &bytes);
                let mut file = SealedFile::open_rw(&path, key, "a", bytes.len() as u64).unwrap();
                let _ = clean(&mut file);
                drop(file);
                std::fs::remove_file(path).unwrap();
            }
        }
    }
}

#[test]
fn no_plaintext_left_in_data_dir() {
    let bench = Bench::new();
    let marker = b"MARCA-DE-PRUEBA-VISIBLE";
    let mut video = mp4(&[b"vide"], 600_000);
    let at = video.windows(4).position(|w| w == b"mdat").unwrap() + 500;
    video[at..at + marker.len()].copy_from_slice(marker);
    let id = bench
        .store
        .create_file("nombre-secreto", video.len() as u64)
        .unwrap();
    bench.store.put_part(&id, 0, &video).unwrap();
    bench.store.finish_file(&id).unwrap();
    let (device, _) = bench.device("Samsung");
    let contract = bench.store.share(&id, &device, 1).unwrap();
    assert!(has(
        &bench.store.read(&contract, &device, 0).unwrap(),
        marker
    ));
    let mut seen = 0;
    for entry in std::fs::read_dir(bench.dir.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        assert!(!has(&bytes, marker) && !has(&bytes, b"nombre-secreto"));
        seen += 1;
    }
    assert!(seen >= 3, "database, media and grant");
}

#[test]
fn unfinished_upload_cannot_be_shared() {
    let bench = Bench::new();
    let video = mp4(&[b"vide"], 600_000);
    let id = bench.store.create_file("x", video.len() as u64).unwrap();
    let (device, _) = bench.device("Samsung");
    assert!(bench.store.finish_file(&id).is_err(), "nothing arrived");
    assert!(
        bench.store.put_part(&id, 0, &video[..9]).is_err(),
        "short part"
    );
    assert!(
        bench.store.put_part(&id, 1, &video).is_err(),
        "part past the end"
    );
    bench.store.put_part(&id, 0, &video).unwrap();
    assert!(
        bench.store.share(&id, &device, 1).is_err(),
        "not cleaned yet"
    );
}

// ── Contracts ──────────────────────────────────────────────────────────────

#[test]
fn regrant_opens_same_pack_without_transfer() {
    let bench = Bench::new();
    let (contract, device) = bench.shared();
    let media = bench
        .store
        .contract_for(&contract, &device)
        .unwrap()
        .file_id;
    let path = bench.dir.path().join(format!("{media}.swalmedia"));
    let (before, first) = (
        std::fs::read(&path).unwrap(),
        bench.store.read(&contract, &device, 0).unwrap(),
    );
    bench.store.cut(&contract).unwrap();
    assert!(!bench.opens(&contract, &device));
    bench.store.request(&contract, &device).unwrap();
    assert!(!bench.opens(&contract, &device), "asking is not getting");
    bench.store.renew(&contract, 1).unwrap();
    assert_eq!(bench.store.read(&contract, &device, 0).unwrap(), first);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn sharing_again_keeps_one_contract_per_device() {
    let bench = Bench::new();
    let (contract, device) = bench.shared();
    let file = bench
        .store
        .contract_for(&contract, &device)
        .unwrap()
        .file_id;
    assert_eq!(bench.store.share(&file, &device, 1).unwrap(), contract);
    bench.store.cut(&contract).unwrap();
    assert!(bench
        .store
        .contracts(Some(&device))
        .unwrap()
        .iter()
        .all(|c| c.state != State::Active));
    bench.store.end(&contract).unwrap();
    assert_ne!(bench.store.share(&file, &device, 1).unwrap(), contract);
}

#[test]
fn cut_survives_restart() {
    let mut bench = Bench::new();
    let (contract, device) = bench.shared();
    bench.store.cut(&contract).unwrap();
    bench.restart();
    assert!(!bench.opens(&contract, &device));
    assert_eq!(bench.state(&contract, &device), State::Cut);
}

#[test]
fn failed_cut_then_restart_stays_denied() {
    // The row cannot be written: destroying the grant is enough.
    let mut bench = Bench::new();
    let (contract, device) = bench.shared();
    bench.break_rows();
    bench.store.cut(&contract).unwrap();
    bench.restart();
    assert!(!bench.opens(&contract, &device));
    assert_eq!(bench.state(&contract, &device), State::Cut);

    // The grant comes back, say from a backup: the epoch no longer matches.
    let mut bench = Bench::new();
    let (contract, device) = bench.shared();
    let old = std::fs::read(bench.grant(&contract)).unwrap();
    bench.store.cut(&contract).unwrap();
    std::fs::write(bench.grant(&contract), &old).unwrap();
    bench.restart();
    assert!(!bench.opens(&contract, &device));
    bench.store.renew(&contract, 1).unwrap();
    assert!(bench.opens(&contract, &device));
    std::fs::write(bench.grant(&contract), &old).unwrap();
    assert!(!bench.opens(&contract, &device), "grant of an older epoch");
}

#[test]
fn cut_that_cannot_be_saved_denies() {
    let bench = Bench::new();
    let (contract, device) = bench.shared();
    let grant = std::fs::read(bench.grant(&contract)).unwrap();
    bench.break_rows();
    // A directory in the grant's place cannot be removed as a file.
    std::fs::remove_file(bench.grant(&contract)).unwrap();
    std::fs::create_dir(bench.grant(&contract)).unwrap();
    assert!(matches!(
        bench.store.cut(&contract),
        Err(MediaError::CutNotSaved)
    ));
    assert!(!bench.opens(&contract, &device));
    // Both records on disk still say yes: the memory of this process says no.
    std::fs::remove_dir(bench.grant(&contract)).unwrap();
    std::fs::write(bench.grant(&contract), grant).unwrap();
    assert!(!bench.opens(&contract, &device));
}

#[test]
fn unreadable_state_denies() {
    let bench = Bench::new();
    let (contract, device) = bench.shared();
    std::fs::write(bench.grant(&contract), b"broken").unwrap();
    assert!(!bench.opens(&contract, &device));
    bench.store.renew(&contract, 1).unwrap();
    assert!(bench.opens(&contract, &device));
    rusqlite::Connection::open(bench.dir.path().join("media.sqlite3"))
        .unwrap()
        .execute_batch("DROP TABLE clock")
        .unwrap();
    assert!(!bench.opens(&contract, &device));
}

#[test]
fn clock_rollback_does_not_extend_lease() {
    let start = 1_000 * HOUR;
    set_clock(start);
    let mut bench = Bench::new();
    let (contract, device) = bench.shared();
    set_clock(start + 24 * HOUR - 1);
    assert!(bench.opens(&contract, &device));
    set_clock(start + 24 * HOUR);
    assert!(!bench.opens(&contract, &device));
    assert_eq!(bench.state(&contract, &device), State::Expired);
    // One hour later the owner's clock goes back a day.
    set_clock(start + 25 * HOUR);
    assert!(!bench.opens(&contract, &device));
    set_clock(start + HOUR);
    assert!(!bench.opens(&contract, &device));
    bench.restart();
    assert!(!bench.opens(&contract, &device));
}

#[test]
fn permit_for_other_contract_or_device_is_refused() {
    let bench = Bench::new();
    let (contract, device) = bench.shared();
    let (other, _) = bench.device("Tablet");
    assert!(!bench.opens(&contract, &other));
    assert!(bench.store.contract_for(&contract, &other).is_err());
    assert!(bench.store.request(&contract, &other).is_err());
    assert!(bench.store.contracts(Some(&other)).unwrap().is_empty());
    // A grant moved from one contract to another does not open it.
    let file = bench
        .store
        .contract_for(&contract, &device)
        .unwrap()
        .file_id;
    let second = bench.store.share(&file, &other, 24).unwrap();
    std::fs::copy(bench.grant(&contract), bench.grant(&second)).unwrap();
    assert!(!bench.opens(&second, &other));
}

#[test]
fn terminated_contract_cannot_renew() {
    let bench = Bench::new();
    let (contract, device) = bench.shared();
    bench.store.end(&contract).unwrap();
    assert!(bench.store.renew(&contract, 1).is_err());
    assert!(bench.store.request(&contract, &device).is_err());
    assert_eq!(bench.state(&contract, &device), State::Ended);
    assert!(!bench.opens(&contract, &device));
}

#[test]
fn removed_device_or_file_closes_its_contracts() {
    let bench = Bench::new();
    let (contract, device) = bench.shared();
    bench.store.remove_device(&device).unwrap();
    assert!(!bench.opens(&contract, &device));
    assert!(!bench.grant(&contract).exists());

    let (contract, device) = bench.shared();
    let file = bench
        .store
        .contract_for(&contract, &device)
        .unwrap()
        .file_id;
    bench.store.delete_file(&file).unwrap();
    assert!(!bench.opens(&contract, &device));
    assert!(!bench.dir.path().join(format!("{file}.swalmedia")).exists());
}

// ── Devices and routes ─────────────────────────────────────────────────────

#[test]
fn device_code_is_single_use_and_expires() {
    let start = 1_000 * HOUR;
    set_clock(start);
    let bench = Bench::new();
    let code = bench.store.create_code("Samsung").unwrap();
    let token = bench.store.pair(&code).unwrap();
    assert_ne!(token, code);
    assert!(bench.store.pair(&code).is_err());
    let late = bench.store.create_code("Tablet").unwrap();
    set_clock(start + HOUR);
    assert!(bench.store.pair(&late).is_err());
    assert!(bench.store.device("").is_err());
}

struct Call {
    peer: [u8; 4],
    method: Method,
    path: String,
    headers: Vec<(&'static str, String)>,
    body: String,
}

fn call(path: &str) -> Call {
    Call {
        peer: [127, 0, 0, 1],
        method: Method::GET,
        path: path.into(),
        headers: vec![("host", "127.0.0.1:8006".into())],
        body: String::new(),
    }
}

impl Call {
    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.retain(|(n, _)| *n != name);
        self.headers.push((name, value.into()));
        self
    }
    fn token(self, token: &str) -> Self {
        self.header("cookie", &format!("other=1; {COOKIE}={token}"))
    }
    async fn send(self, app: &Router) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut request = Request::builder().method(self.method).uri(self.path);
        for (name, value) in self.headers {
            request = request.header(name, value);
        }
        let mut request = request.body(Body::from(self.body)).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((self.peer, 5000))));
        let response = app.clone().oneshot(request).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        (status, headers, body.to_vec())
    }
}

/// The device surface over a real store with one shared video.
struct Site {
    app: Router,
    store: Arc<MediaStore>,
    _dir: tempfile::TempDir,
    contract: String,
    token: String,
    other: String,
    size: usize,
}

fn site() -> Site {
    let bench = Bench::new();
    let video = mp4(&[b"vide"], 3 * CHUNK as usize);
    let file = bench.upload(&video).unwrap();
    let (device, token) = bench.device("Samsung");
    let (_, other) = bench.device("Tablet");
    let contract = bench.store.share(&file, &device, 24).unwrap();
    // The worker threads have their own test clock, so use a fixed one.
    let store = MediaStore::open(bench.dir.path(), bench.root.clone(), || 1_000 * HOUR).unwrap();
    let store = Arc::new(store);
    Site {
        app: device_routes(store.clone()),
        store,
        _dir: bench.dir,
        contract,
        token,
        other,
        size: video.len(),
    }
}

#[tokio::test]
async fn stream_answers_ranges_and_never_caches() {
    let site = site();
    let path = format!("/media/items/{}/stream", site.contract);
    let get = |range: &str| {
        let call = call(&path).token(&site.token);
        if range.is_empty() {
            call
        } else {
            call.header("range", range)
        }
    };
    let (status, headers, whole) = get("").send(&site.app).await;
    assert_eq!((status, whole.len()), (StatusCode::OK, site.size));
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["content-type"], "video/mp4");
    let edge = CHUNK as usize;
    let (status, headers, part) = get(&format!("bytes={}-{}", edge - 2, edge + 1))
        .send(&site.app)
        .await;
    assert_eq!(
        (status, &part[..]),
        (StatusCode::PARTIAL_CONTENT, &whole[edge - 2..edge + 2])
    );
    assert_eq!(
        headers["content-range"],
        format!("bytes {}-{}/{}", edge - 2, edge + 1, site.size)
    );
    let (_, _, tail) = get("bytes=-5").send(&site.app).await;
    assert_eq!(tail, whole[site.size - 5..]);
    for bad in [
        "bytes=999999999-",
        "bytes=5-2",
        "bytes=x",
        "items=0-1",
        "bytes=0-18446744073709551615x",
    ] {
        let (status, _, _) = get(bad).send(&site.app).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE, "{bad}");
    }
}

#[tokio::test]
async fn cut_contract_serves_no_key_and_no_chunk() {
    let site = site();
    let path = format!("/media/items/{}/stream", site.contract);
    let request = || call(&path).token(&site.token);
    assert_eq!(request().send(&site.app).await.0, StatusCode::OK);
    site.store.cut(&site.contract).unwrap();
    let (status, _, body) = request().send(&site.app).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.len() < 200);
    let (status, _, body) = call(&format!("/media/items/{}", site.contract))
        .token(&site.token)
        .send(&site.app)
        .await;
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!((status, &body["state"]), (StatusCode::OK, &json!("cut")));
}

#[tokio::test]
async fn cut_stops_an_answer_already_on_its_way() {
    use http_body_util::BodyExt;
    let site = site();
    let mut request = Request::builder()
        .uri(format!("/media/items/{}/stream", site.contract))
        .header("host", "127.0.0.1:8006")
        .header("cookie", format!("{COOKIE}={}", site.token))
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))));
    let mut body = site.app.clone().oneshot(request).await.unwrap().into_body();
    assert!(body.frame().await.unwrap().is_ok());
    site.store.cut(&site.contract).unwrap();
    assert!(body.frame().await.unwrap().is_err());
}

#[tokio::test]
async fn ticket_is_bound_to_session_and_contract() {
    let site = site();
    let path = format!("/media/items/{}/stream", site.contract);
    let status = |call: Call| {
        let app = site.app.clone();
        async move { call.send(&app).await.0 }
    };
    assert_eq!(status(call(&path)).await, StatusCode::FORBIDDEN);
    assert_eq!(
        status(call(&path).token("nope")).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(call(&path).token(&site.other)).await,
        StatusCode::NOT_FOUND
    );
    // Opened as a page it would show a player with a download button.
    let as_page = call(&path)
        .token(&site.token)
        .header("sec-fetch-dest", "document");
    assert_eq!(status(as_page).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn unpaired_device_gets_nothing() {
    let site = site();
    let good = || call("/media/items").token(&site.token);
    assert_eq!(good().send(&site.app).await.0, StatusCode::OK);
    let mut lan = good();
    lan.peer = [192, 168, 1, 20];
    for refused in [
        lan,
        good().header("host", "evil.example"),
        good().header("host", "127.0.0.1.evil.example:8006"),
        good().header("origin", "http://evil.example"),
        good().header("origin", "null"),
    ] {
        assert_eq!(refused.send(&site.app).await.0, StatusCode::FORBIDDEN);
    }
    // Without peer information nobody is local.
    let bare = Request::builder()
        .uri("/media")
        .header("host", "127.0.0.1")
        .body(Body::empty())
        .unwrap();
    let response = site.app.clone().oneshot(bare).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn pairing_sets_a_private_cookie_and_limits_attempts() {
    let site = site();
    let pair = |code: &str| {
        let mut call = call("/media/pair").header("content-type", "application/json");
        call.method = Method::POST;
        call.body = json!({ "code": code }).to_string();
        call
    };
    let code = site.store.create_code("PC").unwrap();
    let (status, headers, body) = pair(&code).send(&site.app).await;
    assert_eq!(status, StatusCode::OK);
    let cookie = headers["set-cookie"].to_str().unwrap();
    for part in ["HttpOnly", "SameSite=Strict", "Path=/media"] {
        assert!(cookie.contains(part), "{cookie}");
    }
    let token = cookie.split(['=', ';']).nth(1).unwrap();
    assert!(site.store.device(token).is_ok());
    assert!(
        !has(&body, token.as_bytes()),
        "the page never sees the token"
    );
    for _ in 1..PAIR_ATTEMPTS_PER_MINUTE {
        assert_eq!(pair("nope").send(&site.app).await.0, StatusCode::FORBIDDEN);
    }
    let code = site.store.create_code("Tarde").unwrap();
    let (status, _, _) = pair(&code).send(&site.app).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn owner_routes_refuse_callers_without_the_config_role() {
    use crate::security::auth::{Claims, UserRole};
    let site = site();
    let send = |role: Option<UserRole>, path: String| {
        let app: Router = owner_routes(site.store.clone());
        async move {
            let method = if path == "/v2/media" { "GET" } else { "POST" };
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                // What the panel sends, even without a body.
                .header("content-type", "application/json")
                .body(Body::empty())
                .unwrap();
            if let Some(role) = role {
                request.extensions_mut().insert(Claims::new(
                    "u".into(),
                    "u@example.com".into(),
                    role,
                    jiff::Span::new().hours(1),
                ));
            }
            app.oneshot(request).await.unwrap().status()
        }
    };
    let cut = format!("/v2/media/contracts/{}/cut", site.contract);
    for path in ["/v2/media".to_string(), cut.clone()] {
        assert_eq!(send(None, path.clone()).await, StatusCode::FORBIDDEN);
        assert_eq!(
            send(Some(UserRole::User), path).await,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        send(Some(UserRole::Admin), "/v2/media".into()).await,
        StatusCode::OK
    );
    assert_eq!(send(Some(UserRole::Admin), cut).await, StatusCode::OK);
}
