//! Cross-platform user home directory resolution using only `std::env` and `std::path`.

use std::path::PathBuf;

/// Returns the environment variable value if set and non-empty (ignoring whitespace-only values).
pub fn non_empty_env<F: FnMut(&str) -> Option<String>>(
    get_env: &mut F,
    key: &str,
) -> Option<String> {
    get_env(key).filter(|v| !v.trim().is_empty())
}

/// Resolves the user's home directory (`HOME` -> `USERPROFILE` -> `HOMEDRIVE`+`HOMEPATH`).
pub fn resolve_home_dir() -> Option<PathBuf> {
    resolve_home_dir_with(|key| std::env::var(key).ok())
}

/// Testable home directory resolver accepting an injected environment lookup closure.
pub fn resolve_home_dir_with<F: FnMut(&str) -> Option<String>>(mut get_env: F) -> Option<PathBuf> {
    if let Some(home) = non_empty_env(&mut get_env, "HOME") {
        return Some(PathBuf::from(home));
    }
    if let Some(profile) = non_empty_env(&mut get_env, "USERPROFILE") {
        return Some(PathBuf::from(profile));
    }
    let (Some(drive), Some(path)) = (
        non_empty_env(&mut get_env, "HOMEDRIVE"),
        non_empty_env(&mut get_env, "HOMEPATH"),
    ) else {
        return None;
    };
    let joined = if drive.ends_with([':', '/', '\\']) || path.starts_with(['/', '\\']) {
        PathBuf::from(format!("{drive}{path}"))
    } else {
        PathBuf::from(drive).join(path)
    };
    Some(joined)
}

/// Formats an actionable warning when neither an explicit override nor a home directory is set.
pub fn missing_home_warning(context: &str, override_vars: &[&str], fallback: &str) -> String {
    format!(
        "Could not resolve user home directory for {context}; set {}, HOME, USERPROFILE, or HOMEDRIVE+HOMEPATH (falling back to {fallback})",
        override_vars.join(", ")
    )
}

/// Resolves `~/proyectosSWAL` via `resolve_home_dir_with`, warning if no home variable is set.
pub fn resolve_swal_home_with<F: FnMut(&str) -> Option<String>>(
    get_env: &mut F,
    context: &str,
    override_vars: &[&str],
    warn_if_missing: bool,
) -> PathBuf {
    if let Some(home) = resolve_home_dir_with(get_env) {
        let swal_home = home.join("proyectosSWAL");
        if swal_home.exists() {
            return swal_home;
        }
    } else if warn_if_missing {
        tracing::warn!(
            "{}",
            missing_home_warning(context, override_vars, "proyectosSWAL")
        );
    }
    PathBuf::from("proyectosSWAL")
}

#[cfg(test)]
pub(crate) fn path_env_parts(p: &std::path::Path) -> (&str, &str, &str) {
    let h = p.to_str().unwrap();
    let d = p.parent().unwrap().to_str().unwrap();
    let n = p.file_name().unwrap().to_str().unwrap();
    (h, d, n)
}

#[cfg(test)]
pub(crate) fn env_from<'a, 'b>(
    p: &'a [(&'b str, &'b str)],
) -> impl FnMut(&str) -> Option<String> + 'a {
    move |key: &str| p.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_home_userprofile_homedrive_and_ignores_empty() {
        let tmp_home = tempfile::tempdir().unwrap();
        let tmp_prof = tempfile::tempdir().unwrap();
        let (h, p) = (
            tmp_home.path().to_str().unwrap(),
            tmp_prof.path().to_str().unwrap(),
        );
        let res = |e: &[(&str, &str)]| resolve_home_dir_with(env_from(e));

        assert_eq!(
            res(&[("HOME", h), ("USERPROFILE", p)]),
            Some(tmp_home.path().to_path_buf())
        );
        assert_eq!(
            res(&[("HOME", "  "), ("USERPROFILE", p)]),
            Some(tmp_prof.path().to_path_buf())
        );
        assert_eq!(
            res(&[("HOMEDRIVE", "C:"), ("HOMEPATH", r"\Users\a")]),
            Some(PathBuf::from(r"C:\Users\a"))
        );
        assert_eq!(
            res(&[("HOMEDRIVE", h), ("HOMEPATH", "alice")]),
            Some(tmp_home.path().join("alice"))
        );
        assert_eq!(res(&[]), None);
        assert_eq!(res(&[("HOMEDRIVE", "C:")]), None);
        let msg = missing_home_warning("Codex", &["CODEX_SESSIONS_DIR"], ".codex/sessions");
        assert!(
            msg.contains("CODEX_SESSIONS_DIR")
                && msg.contains("HOME")
                && msg.contains("USERPROFILE")
        );
    }
}
