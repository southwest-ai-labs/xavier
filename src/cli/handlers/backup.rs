use crate::cli::commands::BackupCommand;
use crate::settings::XavierSettings;
use crate::storage::backup::{format_posix_relative_path, normalize_relative_manifest_path};
use anyhow::Result;
use jiff::Timestamp;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub async fn handle_backup_command(cmd: BackupCommand) -> Result<()> {
    match cmd {
        BackupCommand::Create { out, json } => handle_backup_create(out, json).await,
        BackupCommand::Restore { from, force } => handle_backup_restore(from, force).await,
    }
}

async fn handle_backup_create(out: Option<PathBuf>, json_output: bool) -> Result<()> {
    let data_dir = XavierSettings::resolve_data_dir();

    let (dest_dir, out_explicit) = if let Some(out_dir) = out {
        (out_dir, true)
    } else {
        let timestamp = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
        (data_dir.join("backups").join(timestamp), false)
    };

    if !data_dir.exists() {
        if json_output {
            println!(
                "{}",
                json!({"ok": false, "error": "data dir does not exist"})
            );
            std::process::exit(1);
        } else {
            anyhow::bail!("Data directory does not exist: {}", data_dir.display());
        }
    }

    let dest_dir = match reserve_destination(&dest_dir, out_explicit) {
        Ok(path) => path,
        Err(e) => {
            if json_output {
                println!(
                    "{}",
                    json!({"ok": false, "error": format!("cannot create output dir: {}", e)})
                );
                std::process::exit(1);
            } else {
                anyhow::bail!("Cannot create output dir: {}", e);
            }
        }
    };

    let data_dir_canon = match fs::canonicalize(&data_dir) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("Cannot canonicalize data dir {:?}: {}", data_dir, e);
            if json_output {
                println!("{}", json!({"ok": false, "error": msg}));
                std::process::exit(1);
            } else {
                anyhow::bail!("{}", msg);
            }
        }
    };

    let dest_dir_canon = match fs::canonicalize(&dest_dir) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("Cannot canonicalize output dir {:?}: {}", dest_dir, e);
            if json_output {
                println!("{}", json!({"ok": false, "error": msg}));
                std::process::exit(1);
            } else {
                anyhow::bail!("{}", msg);
            }
        }
    };

    if out_explicit
        && (dest_dir_canon == data_dir_canon || dest_dir_canon.starts_with(&data_dir_canon))
    {
        let msg = "Output directory cannot be inside the data directory";
        if json_output {
            println!("{}", json!({"ok": false, "error": msg}));
            std::process::exit(1);
        } else {
            anyhow::bail!("{}", msg);
        }
    }

    let mut files_copied = Vec::new();

    let walker = WalkDir::new(&data_dir).into_iter().filter_entry(|e| {
        let p = e.path();
        if p == dest_dir {
            return false;
        }
        if let Ok(rel) = p.strip_prefix(&data_dir) {
            if rel.components().next().map(|c| c.as_os_str())
                == Some(std::ffi::OsStr::new("backups"))
            {
                return false;
            }
        }
        true
    });

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                if json_output {
                    println!(
                        "{}",
                        json!({"ok": false, "error": format!("failed to read directory entry: {}", e)})
                    );
                    std::process::exit(1);
                } else {
                    anyhow::bail!("Failed to read directory entry: {}", e);
                }
            }
        };

        let path = entry.path();

        let rel_path = match path.strip_prefix(&data_dir) {
            Ok(p) => p,
            Err(_) => continue,
        };

        if rel_path.as_os_str() == "manifest.json" {
            let msg =
                "Source directory contains manifest.json which conflicts with backup manifest";
            if json_output {
                println!("{}", json!({"ok": false, "error": msg}));
                std::process::exit(1);
            } else {
                anyhow::bail!("{}", msg);
            }
        }

        let metadata = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                if json_output {
                    println!(
                        "{}",
                        json!({"ok": false, "error": format!("failed to read metadata for {:?}: {}", path, e)})
                    );
                    std::process::exit(1);
                } else {
                    anyhow::bail!("Failed to read metadata for {:?}: {}", path, e);
                }
            }
        };

        if !metadata.is_file() {
            continue;
        }

        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if let Some(parent) = path.parent() {
                if let Some(base) = name
                    .strip_suffix("-wal")
                    .or_else(|| name.strip_suffix("-shm"))
                    .or_else(|| name.strip_suffix("-journal"))
                {
                    let base_path = parent.join(base);
                    let is_base_sqlite = base_path.extension().and_then(|e| e.to_str())
                        == Some("db")
                        || base_path.extension().and_then(|e| e.to_str()) == Some("sqlite3");

                    if is_base_sqlite && base_path.is_file() {
                        continue;
                    }
                }
            }
        }

        let dest_path = dest_dir.join(rel_path);

        if let Some(parent) = dest_path.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                if json_output {
                    println!(
                        "{}",
                        json!({"ok": false, "error": format!("cannot create output dir {:?}: {}", parent, e)})
                    );
                    std::process::exit(1);
                } else {
                    anyhow::bail!("Cannot create output dir {:?}: {}", parent, e);
                }
            }
        }

        let is_sqlite = path.extension().and_then(|e| e.to_str()) == Some("db")
            || path.extension().and_then(|e| e.to_str()) == Some("sqlite3");

        if is_sqlite {
            let res: anyhow::Result<()> = (|| {
                let src_conn = rusqlite::Connection::open_with_flags(
                    path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                        | rusqlite::OpenFlags::SQLITE_OPEN_URI,
                )?;
                // Reserve a private file before SQLite opens it. Apply stricter
                // source permissions after opening so read-only sources work too.
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(0o600);
                options.open(&dest_path)?;
                let mut dest_conn = rusqlite::Connection::open(&dest_path)?;
                #[cfg(unix)]
                fs::set_permissions(
                    &dest_path,
                    fs::Permissions::from_mode(metadata.permissions().mode() & 0o600),
                )?;
                let backup = rusqlite::backup::Backup::new(&src_conn, &mut dest_conn)?;
                let mut retries = 0;
                let mut success = false;
                loop {
                    match backup.step(-1)? {
                        rusqlite::backup::StepResult::Done => {
                            success = true;
                            break;
                        }
                        rusqlite::backup::StepResult::More => continue,
                        rusqlite::backup::StepResult::Busy
                        | rusqlite::backup::StepResult::Locked => {
                            if retries >= 10 {
                                break;
                            }
                            retries += 1;
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        _ => {
                            anyhow::bail!("Unexpected backup step result");
                        }
                    }
                }
                if !success {
                    anyhow::bail!("Database is locked or busy");
                }
                drop(backup);
                drop(dest_conn);
                #[cfg(unix)]
                fs::set_permissions(
                    &dest_path,
                    fs::Permissions::from_mode(metadata.permissions().mode() & 0o600),
                )?;
                Ok(())
            })();
            if let Err(e) = res {
                if json_output {
                    println!(
                        "{}",
                        json!({"ok": false, "error": format!("failed to backup sqlite {:?}: {}", path, e)})
                    );
                    std::process::exit(1);
                } else {
                    anyhow::bail!("Failed to backup sqlite {:?}: {}", path, e);
                }
            }
        } else {
            let res: std::io::Result<()> = (|| {
                let mut source = fs::File::open(path)?;
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(metadata.permissions().mode() & 0o600);
                let mut destination = options.open(&dest_path)?;
                std::io::copy(&mut source, &mut destination)?;
                Ok(())
            })();
            if let Err(e) = res {
                if json_output {
                    println!(
                        "{}",
                        json!({"ok": false, "error": format!("failed to copy {:?}: {}", path, e)})
                    );
                    std::process::exit(1);
                } else {
                    anyhow::bail!("Failed to copy {:?}: {}", path, e);
                }
            }
        }

        let dest_meta = match fs::metadata(&dest_path) {
            Ok(m) => m,
            Err(e) => {
                if json_output {
                    println!(
                        "{}",
                        json!({"ok": false, "error": format!("failed to stat dest {:?}: {}", dest_path, e)})
                    );
                    std::process::exit(1);
                } else {
                    anyhow::bail!("Failed to stat dest {:?}: {}", dest_path, e);
                }
            }
        };

        let file_content = match fs::read(&dest_path) {
            Ok(c) => c,
            Err(e) => {
                if json_output {
                    println!(
                        "{}",
                        json!({"ok": false, "error": format!("failed to read dest {:?}: {}", dest_path, e)})
                    );
                    std::process::exit(1);
                } else {
                    anyhow::bail!("Failed to read dest {:?}: {}", dest_path, e);
                }
            }
        };

        let mut hasher = Sha256::new();
        hasher.update(&file_content);
        let hash = hasher
            .finalize()
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>();

        files_copied.push(json!({
            "path": format_posix_relative_path(rel_path),
            "size": dest_meta.len(),
            "sha256": hash
        }));
    }

    let manifest = json!({
        "created_at": Timestamp::now().to_string(),
        "xavier_version": env!("CARGO_PKG_VERSION"),
        "files": files_copied
    });

    let manifest_path = dest_dir.join("manifest.json");
    if let Err(e) = fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    ) {
        if json_output {
            println!(
                "{}",
                json!({"ok": false, "error": format!("failed to write manifest: {}", e)})
            );
            std::process::exit(1);
        } else {
            anyhow::bail!("Failed to write manifest: {}", e);
        }
    }

    if json_output {
        println!(
            "{}",
            json!({
                "ok": true,
                "path": dest_dir.to_string_lossy().to_string(),
                "files": files_copied.len()
            })
        );
    } else {
        println!(
            "Backup created successfully at {} ({} files)",
            dest_dir.display(),
            files_copied.len()
        );
    }

    Ok(())
}

// Only the invocation that creates the leaf directory may write into it.
fn reserve_destination(base: &Path, explicit: bool) -> std::io::Result<PathBuf> {
    if let Some(parent) = base.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut candidate = base.to_path_buf();
    let mut suffix = 0u64;
    loop {
        #[allow(unused_mut)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if explicit {
                    return Err(std::io::Error::new(
                        e.kind(),
                        "Destination directory already exists (not empty or not created by this invocation)",
                    ));
                }
                suffix += 1;
                let mut name = base.as_os_str().to_os_string();
                name.push(format!("-{suffix}"));
                candidate = PathBuf::from(name);
            }
            Err(e) => return Err(e),
        }
    }
}

async fn handle_backup_restore(from: PathBuf, force: bool) -> Result<()> {
    let data_dir = XavierSettings::resolve_data_dir();
    if !force {
        let port = std::env::var("XAVIER_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(8006);
        if daemon_listening(port) {
            anyhow::bail!(
                "A Xavier daemon is listening on port {port}; stop it before restoring (or pass --force)"
            );
        }
    }
    let outcome = restore_backup(&from, &data_dir)?;
    println!("Backup restored successfully from {}", from.display());
    if let Some(previous) = outcome {
        println!(
            "Previous data directory kept for rollback at {}",
            previous.display()
        );
    }
    Ok(())
}

fn daemon_listening(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)).is_ok()
}

/// A manifest path must stay inside the directory it is joined to.
fn validated_relative_path(raw: &str) -> Result<PathBuf> {
    normalize_relative_manifest_path(raw)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// Restores `from` into `data_dir` through a sibling staging directory.
///
/// Nothing under `data_dir` is touched until every file is validated and
/// copied. The previous directory is renamed, never deleted, and its new
/// location is returned for rollback.
fn restore_backup(from: &Path, data_dir: &Path) -> Result<Option<PathBuf>> {
    if !from.is_dir() {
        anyhow::bail!("Backup directory does not exist: {}", from.display());
    }
    let manifest_path = from.join("manifest.json");
    if !manifest_path.exists() {
        anyhow::bail!(
            "Invalid backup: manifest.json not found in {}",
            from.display()
        );
    }
    let manifest_content = fs::read_to_string(&manifest_path)
        .map_err(|e| anyhow::anyhow!("Failed to read manifest.json: {}", e))?;
    let manifest: serde_json::Value = serde_json::from_str(&manifest_content)
        .map_err(|e| anyhow::anyhow!("Corrupted backup: invalid manifest.json: {}", e))?;
    let files = manifest
        .get("files")
        .and_then(|f| f.as_array())
        .ok_or_else(|| {
            anyhow::anyhow!("Corrupted backup: missing or invalid 'files' array in manifest")
        })?;

    let mut entries = Vec::with_capacity(files.len());
    for file_entry in files {
        let raw = file_entry
            .get("path")
            .and_then(|p| p.as_str())
            .ok_or_else(|| {
                anyhow::anyhow!("Corrupted backup: missing or invalid file path in manifest")
            })?;
        let rel = validated_relative_path(raw)?;
        let expected = file_entry
            .get("sha256")
            .and_then(|h| h.as_str())
            .ok_or_else(|| {
                anyhow::anyhow!("Corrupted backup: missing or invalid sha256 for {raw}")
            })?
            .to_string();
        entries.push((rel, expected));
    }

    for (rel, expected) in &entries {
        let source = from.join(rel);
        if !source.exists() {
            anyhow::bail!(
                "Corrupted backup: file {} listed in manifest but missing from backup",
                rel.display()
            );
        }
        if source.is_file() {
            let content = fs::read(&source).map_err(|e| {
                anyhow::anyhow!("Failed to read backup file {}: {}", rel.display(), e)
            })?;
            let actual = sha256_hex(&content);
            if &actual != expected {
                anyhow::bail!(
                    "Corrupted backup: hash mismatch for {}. Expected {}, got {}",
                    rel.display(),
                    expected,
                    actual
                );
            }
        }
    }

    let parent = data_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Data directory has no parent: {}", data_dir.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| anyhow::anyhow!("Failed to create {}: {}", parent.display(), e))?;
    let name = data_dir
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Invalid data directory: {}", data_dir.display()))?
        .to_string_lossy()
        .into_owned();
    let id = ulid::Ulid::new();
    let staging = parent.join(format!("{name}.restore-{id}"));
    fs::create_dir(&staging).map_err(|e| {
        anyhow::anyhow!("Failed to create staging dir {}: {}", staging.display(), e)
    })?;

    let staged = (|| -> Result<()> {
        for (rel, expected) in &entries {
            let source = from.join(rel);
            if !source.is_file() {
                continue;
            }
            let dest = staging.join(rel);
            if let Some(dir) = dest.parent() {
                fs::create_dir_all(dir).map_err(|e| {
                    anyhow::anyhow!("Failed to create directory {}: {}", dir.display(), e)
                })?;
            }
            fs::copy(&source, &dest).map_err(|e| {
                anyhow::anyhow!(
                    "Failed to copy file {} to {}: {}",
                    source.display(),
                    dest.display(),
                    e
                )
            })?;
            let copied = fs::read(&dest)
                .map_err(|e| anyhow::anyhow!("Failed to verify {}: {}", dest.display(), e))?;
            if &sha256_hex(&copied) != expected {
                anyhow::bail!("Restored copy of {} does not match its hash", rel.display());
            }
        }
        Ok(())
    })();
    if let Err(e) = staged {
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }

    let previous = if data_dir.exists() {
        let previous = parent.join(format!("{name}.pre-restore-{id}"));
        fs::rename(data_dir, &previous).map_err(|e| {
            anyhow::anyhow!(
                "Failed to move {} aside (staged restore kept at {}): {}",
                data_dir.display(),
                staging.display(),
                e
            )
        })?;
        Some(previous)
    } else {
        None
    };
    if let Err(e) = fs::rename(&staging, data_dir) {
        if let Some(prev) = &previous {
            let _ = fs::rename(prev, data_dir);
        }
        anyhow::bail!(
            "Failed to move the restored data into place (staged restore kept at {}): {}",
            staging.display(),
            e
        );
    }
    Ok(previous)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_backup(dir: &Path, files: &[(&str, &[u8])], manifest_paths: &[&str]) {
        fs::create_dir_all(dir).unwrap();
        let mut entries = Vec::new();
        for (path, content) in files {
            let target = dir.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, content).unwrap();
        }
        for path in manifest_paths {
            let content = files
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, c)| *c)
                .unwrap_or(b"");
            entries.push(json!({"path": path, "sha256": sha256_hex(content)}));
        }
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_string(&json!({"files": entries})).unwrap(),
        )
        .unwrap();
    }

    fn seeded_data_dir(root: &Path) -> PathBuf {
        let data = root.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("keep.txt"), "original").unwrap();
        data
    }

    #[test]
    fn restore_rejects_parent_traversal_without_touching_data() {
        let temp = tempfile::tempdir().unwrap();
        let data = seeded_data_dir(temp.path());
        let backup = temp.path().join("backup");
        write_backup(&backup, &[("ok.txt", b"x")], &["ok.txt", "../evil"]);
        // The traversal target exists and matches its hash, so only path
        // validation can stop it.
        fs::write(temp.path().join("evil"), b"").unwrap();
        assert!(restore_backup(&backup, &data).is_err());
        assert_eq!(
            fs::read_to_string(data.join("keep.txt")).unwrap(),
            "original"
        );
        assert!(!data.join("ok.txt").exists());
    }

    #[test]
    fn restore_rejects_absolute_paths() {
        let temp = tempfile::tempdir().unwrap();
        let data = seeded_data_dir(temp.path());
        let backup = temp.path().join("backup");
        write_backup(&backup, &[], &["/etc/x"]);
        assert!(restore_backup(&backup, &data).is_err());
        assert_eq!(
            fs::read_to_string(data.join("keep.txt")).unwrap(),
            "original"
        );
    }

    #[cfg(unix)]
    #[test]
    fn restore_failure_keeps_original_data_dir() {
        let temp = tempfile::tempdir().unwrap();
        let data = seeded_data_dir(temp.path());
        let backup = temp.path().join("backup");
        write_backup(
            &backup,
            &[("a.txt", b"a"), ("b.txt", b"b")],
            &["a.txt", "b.txt"],
        );
        let unreadable = backup.join("b.txt");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        let readable_as_owner = fs::read(&unreadable).is_ok();
        let result = restore_backup(&backup, &data);
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
        if !readable_as_owner {
            assert!(result.is_err());
        }
        if result.is_err() {
            assert_eq!(
                fs::read_to_string(data.join("keep.txt")).unwrap(),
                "original"
            );
            let leftovers: Vec<_> = fs::read_dir(temp.path())
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains(".restore-"))
                .collect();
            assert!(leftovers.is_empty(), "staging dir must be cleaned up");
        }
    }

    #[test]
    fn restore_swaps_in_backup_and_keeps_previous_dir() {
        let temp = tempfile::tempdir().unwrap();
        let data = seeded_data_dir(temp.path());
        let backup = data.join("backups").join("snap");
        write_backup(&backup, &[("db/x.sqlite3", b"payload")], &["db/x.sqlite3"]);
        let previous = restore_backup(&backup, &data).unwrap().unwrap();
        assert_eq!(fs::read(data.join("db/x.sqlite3")).unwrap(), b"payload");
        assert!(!data.join("keep.txt").exists());
        assert_eq!(
            fs::read_to_string(previous.join("keep.txt")).unwrap(),
            "original"
        );
    }

    #[test]
    fn default_destinations_are_exclusive() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("backups").join("20261030T120000Z");
        let first = reserve_destination(&base, false).unwrap();
        fs::write(first.join("sentinel"), "original").unwrap();
        let second = reserve_destination(&base, false).unwrap();
        assert_ne!(first, second);
        assert!(second.is_dir());
        assert_eq!(
            fs::read_to_string(first.join("sentinel")).unwrap(),
            "original"
        );
    }

    #[test]
    fn explicit_destination_rejects_existing_empty_directory() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("output");
        reserve_destination(&base, true).unwrap();
        let error = reserve_destination(&base, true).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(base).unwrap().count(), 0);
    }

    #[test]
    fn manifest_path_serialization_uses_forward_slashes() {
        let nested = Path::new("db").join("nested").join("memory.sqlite3");
        assert_eq!(
            format_posix_relative_path(&nested),
            "db/nested/memory.sqlite3"
        );
        assert_eq!(
            format_posix_relative_path(Path::new(r"db\nested\memory.sqlite3")),
            "db/nested/memory.sqlite3"
        );
    }

    #[test]
    fn restore_accepts_windows_backslash_manifest_paths() {
        let temp = tempfile::tempdir().unwrap();
        let data = seeded_data_dir(temp.path());
        let backup = temp.path().join("backup");
        let nested_file = backup.join("db").join("nested").join("memory.sqlite3");
        fs::create_dir_all(nested_file.parent().unwrap()).unwrap();
        let payload = b"windows-backup-payload";
        fs::write(&nested_file, payload).unwrap();
        let manifest = json!({
            "files": [{
                "path": r"db\nested\memory.sqlite3",
                "sha256": sha256_hex(payload),
            }]
        });
        fs::write(
            backup.join("manifest.json"),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();

        let previous = restore_backup(&backup, &data).unwrap().unwrap();
        assert_eq!(
            fs::read(data.join("db").join("nested").join("memory.sqlite3")).unwrap(),
            payload
        );
        assert!(previous.join("keep.txt").exists());
    }

    #[test]
    fn validated_relative_path_rejects_traversal_empty_leading_and_drive_prefixes() {
        let invalid_paths = [
            "",
            "/etc/passwd",
            r"\etc\passwd",
            r"\\server\share\db.sqlite3",
            "../evil",
            r"..\evil",
            r"db\..\evil",
            "db/./file.db",
            "db//file.db",
            r"db\\file.db",
            "db/",
            r"db\",
            "C:memory.db",
            r"C:\backups\memory.db",
            "c:/backups/memory.db",
        ];
        for raw in invalid_paths {
            assert!(
                validated_relative_path(raw).is_err(),
                "expected invalid manifest path to be rejected: {raw:?}"
            );
        }

        assert_eq!(
            validated_relative_path(r"db\nested\memory.sqlite3").unwrap(),
            PathBuf::from("db").join("nested").join("memory.sqlite3")
        );
        assert_eq!(
            validated_relative_path("db/nested/memory.sqlite3").unwrap(),
            PathBuf::from("db").join("nested").join("memory.sqlite3")
        );
    }
}
