//! Cross-platform symlink helpers shared by `projector` and `rollback`.
//!
//! Uses only `std::fs`, `std::io`, and `uuid` (for temporary staging names). On Unix,
//! `atomic_symlink_swap` stages a temporary link, renames it atomically over `destination`,
//! and fsyncs the parent directory. On Windows, directory symlinks are created with
//! `symlink_dir`, removed with `remove_dir` (falling back to `remove_file` for file links),
//! replaced via a temporary backup rename, and privilege error 1314 is mapped to an
//! actionable message.

use std::fs;
use std::io;
use std::path::Path;
use uuid::Uuid;

/// Windows `ERROR_PRIVILEGE_NOT_HELD`: creating symlinks requires Developer Mode or elevation.
const WINDOWS_ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// Map Windows `ERROR_PRIVILEGE_NOT_HELD` (OS error 1314) to an actionable permission error.
pub(super) fn map_symlink_create_error(err: io::Error) -> io::Error {
    if err.raw_os_error() == Some(WINDOWS_ERROR_PRIVILEGE_NOT_HELD) {
        return io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "insufficient privileges to create symlink (Windows OS error \
                 {WINDOWS_ERROR_PRIVILEGE_NOT_HELD}): enable Windows Developer Mode or run \
                 with elevated privileges ({err})"
            ),
        );
    }
    err
}

/// Create a symlink at `link` pointing to directory `source`.
pub(super) fn create_dir_symlink(source: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(source, link);
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_dir(source, link);
    result.map_err(map_symlink_create_error)
}

/// Remove a symlink at `path`, ignoring `NotFound`.
///
/// On Windows, directory symlinks must be removed with `fs::remove_dir`; file symlinks fall
/// back to `fs::remove_file`.
pub(super) fn remove_symlink(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
    #[cfg(windows)]
    {
        match fs::remove_dir(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            },
        }
    }
}

/// Fsync `parent` on Unix; no-op on Windows where opening a directory via `File::open` fails.
fn sync_parent_dir(parent: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(parent)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        Ok(())
    }
}

/// D9: stage a link at a unique temporary name beside `destination`, move it into place,
/// and fsync the parent directory on Unix.
pub(super) fn atomic_symlink_swap(destination: &Path, source: &Path) -> io::Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination has no parent directory",
        )
    })?;
    let tmp = parent.join(format!(".tmp-{}", Uuid::new_v4().simple()));
    create_dir_symlink(source, &tmp)?;

    #[cfg(unix)]
    {
        if let Err(err) = fs::rename(&tmp, destination) {
            let _ = remove_symlink(&tmp);
            return Err(err);
        }
    }
    #[cfg(windows)]
    {
        replace_symlink_via_backup(&tmp, destination, parent)?;
    }

    sync_parent_dir(parent)
}

/// On Windows, `fs::rename` does not overwrite an existing directory symlink. Move the
/// existing symlink to a temporary backup name first, rename `tmp` into place, and remove
/// the backup on success (or restore it if the rename fails).
#[cfg(any(windows, test))]
fn replace_symlink_via_backup(tmp: &Path, destination: &Path, parent: &Path) -> io::Result<()> {
    match fs::symlink_metadata(destination) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let backup = parent.join(format!(".bak-{}", Uuid::new_v4().simple()));
            if let Err(err) = fs::rename(destination, &backup) {
                let _ = remove_symlink(tmp);
                return Err(err);
            }
            if let Err(err) = fs::rename(tmp, destination) {
                let _ = remove_symlink(tmp);
                let _ = fs::rename(&backup, destination);
                return Err(err);
            }
            let _ = remove_symlink(&backup);
            Ok(())
        }
        Ok(_) => {
            if let Err(err) = fs::rename(tmp, destination) {
                let _ = remove_symlink(tmp);
                return Err(err);
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Err(err) = fs::rename(tmp, destination) {
                let _ = remove_symlink(tmp);
                return Err(err);
            }
            Ok(())
        }
        Err(err) => {
            let _ = remove_symlink(tmp);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn has_temp_artifacts(dir: &Path) -> bool {
        fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with(".tmp-") || name.starts_with(".bak-")
            })
    }

    #[test]
    fn test_atomic_symlink_swap_creates_and_replaces_link_without_temp_leftovers() {
        let tmp = tempdir().expect("tempdir");
        let source_a = tmp.path().join("source_a");
        let source_b = tmp.path().join("source_b");
        let target_dir = tmp.path().join("target");
        fs::create_dir_all(&source_a).expect("mkdir source_a");
        fs::create_dir_all(&source_b).expect("mkdir source_b");
        fs::create_dir_all(&target_dir).expect("mkdir target");

        let link = target_dir.join("skill_link");
        atomic_symlink_swap(&link, &source_a).expect("create symlink");
        assert!(fs::symlink_metadata(&link)
            .expect("meta")
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&link).expect("readlink"), source_a);
        assert!(!has_temp_artifacts(&target_dir));

        atomic_symlink_swap(&link, &source_b).expect("replace symlink");
        assert_eq!(fs::read_link(&link).expect("readlink"), source_b);
        assert!(!has_temp_artifacts(&target_dir));
    }

    #[test]
    fn test_replace_symlink_via_backup_replaces_and_restores_on_failure() {
        let tmp = tempdir().expect("tempdir");
        let source_a = tmp.path().join("source_a");
        let source_b = tmp.path().join("source_b");
        let target_dir = tmp.path().join("target");
        fs::create_dir_all(&source_a).expect("mkdir source_a");
        fs::create_dir_all(&source_b).expect("mkdir source_b");
        fs::create_dir_all(&target_dir).expect("mkdir target");

        let link = target_dir.join("skill_link");
        create_dir_symlink(&source_a, &link).expect("seed link");

        let staged = target_dir.join(".tmp-staged");
        create_dir_symlink(&source_b, &staged).expect("stage link");
        replace_symlink_via_backup(&staged, &link, &target_dir).expect("replace via backup");
        assert_eq!(fs::read_link(&link).expect("readlink"), source_b);
        assert!(!has_temp_artifacts(&target_dir));

        let missing_tmp = target_dir.join(".tmp-missing");
        let err = replace_symlink_via_backup(&missing_tmp, &link, &target_dir)
            .expect_err("missing staged link must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            fs::read_link(&link).expect("original link restored"),
            source_b
        );
        assert!(!has_temp_artifacts(&target_dir));
    }

    #[test]
    fn test_remove_symlink_removes_owned_link_and_ignores_not_found() {
        let tmp = tempdir().expect("tempdir");
        let source = tmp.path().join("source");
        let target_dir = tmp.path().join("target");
        fs::create_dir_all(&source).expect("mkdir source");
        fs::create_dir_all(&target_dir).expect("mkdir target");

        let link = target_dir.join("owned");
        create_dir_symlink(&source, &link).expect("create symlink");
        assert!(fs::symlink_metadata(&link).is_ok());

        remove_symlink(&link).expect("remove symlink");
        assert!(fs::symlink_metadata(&link).is_err());

        remove_symlink(&link).expect("removing missing symlink is idempotent");
    }

    #[test]
    fn test_atomic_symlink_swap_cleans_up_temp_link_on_rename_failure() {
        let tmp = tempdir().expect("tempdir");
        let source = tmp.path().join("source");
        let target_dir = tmp.path().join("target");
        let blocking_dir = target_dir.join("existing_dir");
        fs::create_dir_all(&source).expect("mkdir source");
        fs::create_dir_all(&blocking_dir).expect("mkdir blocking_dir");
        fs::write(blocking_dir.join("keep.txt"), "keep").expect("seed blocking dir");

        let err = atomic_symlink_swap(&blocking_dir, &source)
            .expect_err("renaming a symlink over a non-empty directory must fail");
        assert_ne!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            !has_temp_artifacts(&target_dir),
            "temporary symlink must be cleaned up on rename failure"
        );
        assert_eq!(
            fs::read_to_string(blocking_dir.join("keep.txt")).expect("blocking dir intact"),
            "keep"
        );
    }

    #[test]
    fn test_map_symlink_create_error_formats_windows_privilege_error_1314() {
        let err = map_symlink_create_error(io::Error::from_raw_os_error(
            WINDOWS_ERROR_PRIVILEGE_NOT_HELD,
        ));
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let msg = err.to_string();
        assert!(msg.contains("1314"), "expected error code 1314 in: {msg}");
        assert!(
            msg.contains("Windows Developer Mode"),
            "expected Developer Mode guidance in: {msg}"
        );
        assert!(
            msg.contains("elevated privileges"),
            "expected elevation guidance in: {msg}"
        );

        let other =
            map_symlink_create_error(io::Error::new(io::ErrorKind::AlreadyExists, "exists"));
        assert_eq!(other.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(other.to_string(), "exists");
    }
}
