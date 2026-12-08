//! Output directory resolution shared by desktop and headless runs.

use std::env;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

pub const PRODUCT_DIR_NAME: &str = "BilibiliCrawler";
pub const RUNS_DIR_NAME: &str = "analysis-runs";
pub const ASSETS_DIR_NAME: &str = "analysis-assets";
pub const RUNS_DIR_ENV: &str = "BILIBILI_AGENT_RUNS_DIR";

/// Return the current user's home directory without external crate dependencies.
pub fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(profile) = env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        if let (Ok(drive), Ok(path)) = (env::var("HOMEDRIVE"), env::var("HOMEPATH")) {
            let combined = format!("{drive}{path}");
            if !combined.trim().is_empty() {
                return PathBuf::from(combined);
            }
        }
    }
    if let Ok(home) = env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Expand a leading `~` segment into the user's home directory.
pub fn expand_user(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

fn absolute_env(name: &str, default: PathBuf) -> PathBuf {
    match env::var(name) {
        Ok(val) if !val.trim().is_empty() => {
            let candidate = expand_user(val.trim());
            if candidate.is_absolute() {
                candidate
            } else {
                default
            }
        }
        _ => default,
    }
}

/// Check whether `root` looks like a BilibiliCrawler source repository checkout
/// (either a unified Rust workspace checkout or a legacy Python checkout).
pub fn is_source_checkout(root: &Path) -> bool {
    let has_desktop_cargo = root.join("desktop").join("src-tauri").join("Cargo.toml").is_file();
    if !has_desktop_cargo {
        return false;
    }
    let is_rust_workspace =
        root.join("Cargo.toml").is_file() && root.join("crates").join("core").join("Cargo.toml").is_file();
    let is_legacy_python =
        root.join("pyproject.toml").is_file() && root.join("backend").join("agent.py").is_file();
    is_rust_workspace || is_legacy_python
}

/// Walk upward from the current working directory (and executable) to locate a source checkout.
pub fn detect_repo_root() -> Option<PathBuf> {
    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors() {
            if is_source_checkout(ancestor) {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    if let Ok(exe) = env::current_exe() {
        for ancestor in exe.ancestors() {
            if is_source_checkout(ancestor) {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    None
}

/// Pure platform user-data directory calculation (never creates directories).
pub fn user_data_bases() -> Vec<PathBuf> {
    let home = home_dir();
    #[cfg(windows)]
    {
        let fallback = home.join("AppData").join("Local").join(PRODUCT_DIR_NAME);
        let preferred = absolute_env("LOCALAPPDATA", home.join("AppData").join("Local"))
            .join(PRODUCT_DIR_NAME);
        let mut bases = vec![preferred];
        if bases[0] != fallback {
            bases.push(fallback);
        }
        bases
    }
    #[cfg(target_os = "macos")]
    {
        vec![home
            .join("Library")
            .join("Application Support")
            .join(PRODUCT_DIR_NAME)]
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        vec![absolute_env("XDG_DATA_HOME", home.join(".local").join("share"))
            .join("bilibili-crawler")]
    }
}

/// Platform user configuration directory (pure path calculation).
pub fn user_config_dir() -> PathBuf {
    #[cfg(any(windows, target_os = "macos"))]
    {
        user_data_bases()[0].join("config")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        absolute_env("XDG_CONFIG_HOME", home_dir().join(".config")).join("bilibili-crawler")
    }
}

/// Platform user cache directory (pure path calculation).
pub fn user_cache_dir() -> PathBuf {
    #[cfg(windows)]
    {
        user_data_bases()[0].join("cache")
    }
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("Caches")
            .join(PRODUCT_DIR_NAME)
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        absolute_env("XDG_CACHE_HOME", home_dir().join(".cache")).join("bilibili-crawler")
    }
}

/// Generate a lowercase hex token of `byte_len` cryptographically random bytes.
pub(crate) fn random_hex(byte_len: usize) -> String {
    let mut buf = vec![0u8; byte_len];
    if getrandom::getrandom(&mut buf).is_err() {
        // Fallback entropy only if OS CSPRNG fails unexpectedly.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id() as u128;
        let seed = nanos ^ (pid << 64);
        for (i, byte) in buf.iter_mut().enumerate() {
            *byte = ((seed >> ((i % 16) * 8)) & 0xFF) as u8;
        }
    }
    let mut out = String::with_capacity(byte_len * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Probe directory writability with an exclusively-created unique temp file.
pub fn is_writable(candidate: &Path) -> bool {
    if fs::create_dir_all(candidate).is_err() {
        return false;
    }
    let probe = candidate.join(format!(".write-probe-{}", random_hex(8)));
    let file = match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(f) => f,
        Err(_) => return false,
    };
    drop(file);
    fs::remove_file(&probe).is_ok()
}

/// Candidate base directories in preference order.
pub fn candidate_bases() -> Vec<PathBuf> {
    let mut bases = Vec::new();
    if let Some(repo_root) = detect_repo_root() {
        bases.push(repo_root);
    }
    bases.extend(user_data_bases());
    bases
}

/// Recursively copy a directory tree without following symlinks outside the tree.
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Copy legacy PyInstaller output directories (`<legacy_root>/<name>/*`) into `target`
/// atomically without overwriting any already-migrated runs.
pub fn migrate_legacy_output(legacy_dir: &Path, target: &Path) {
    if !legacy_dir.is_dir() {
        return;
    }
    if let (Ok(canon_legacy), Ok(canon_target)) =
        (fs::canonicalize(legacy_dir), fs::canonicalize(target))
    {
        if canon_legacy == canon_target {
            return;
        }
    }
    let Ok(entries) = fs::read_dir(legacy_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let source = entry.path();
        if !source.is_dir() {
            continue;
        }
        let Some(name) = source.file_name() else {
            continue;
        };
        let destination = target.join(name);
        if destination.exists() {
            continue;
        }
        let staging = target.join(format!(
            ".migrate-{}-{}",
            name.to_string_lossy(),
            random_hex(6)
        ));
        let migrated = copy_dir_recursive(&source, &staging)
            .and_then(|()| {
                if !destination.exists() {
                    fs::rename(&staging, &destination)
                } else {
                    Ok(())
                }
            });
        if migrated.is_err() || staging.exists() {
            let _ = fs::remove_dir_all(&staging);
        }
    }
}

/// Return the first candidate base where `base/<name>` is writable.
pub fn output_dir(name: &str) -> PathBuf {
    let bases = candidate_bases();
    for base in &bases {
        let target = base.join(name);
        if is_writable(&target) {
            if let Ok(exe) = env::current_exe() {
                if let Some(exe_dir) = exe.parent() {
                    let legacy = exe_dir
                        .join("resources")
                        .join("backend")
                        .join("sidecar")
                        .join("_internal")
                        .join(name);
                    migrate_legacy_output(&legacy, &target);
                }
            }
            return target;
        }
    }
    bases
        .last()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(name)
}

/// Return the directory that holds one sub-directory per run (`analysis-runs`).
pub fn agent_runs_root() -> PathBuf {
    if let Ok(override_dir) = env::var(RUNS_DIR_ENV) {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            let root = expand_user(trimmed);
            let _ = fs::create_dir_all(&root);
            return fs::canonicalize(&root).unwrap_or(root);
        }
    }
    let target = output_dir(RUNS_DIR_NAME);
    fs::canonicalize(&target).unwrap_or(target)
}

/// Return the directory holding per-analysis asset directories (`analysis-assets`).
pub fn analysis_assets_root() -> PathBuf {
    output_dir(ASSETS_DIR_NAME)
}
