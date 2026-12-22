//! Where agents keep their files on each platform.

use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_default()
}

/// Subfolders of `parent` whose name starts with `prefix`.
pub fn dirs_with_prefix(parent: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

/// `~/.claude`, or the folder `CLAUDE_CONFIG_DIR` names.
pub fn claude_config_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    dirs.push(home().join(".claude"));
    dirs.push(home().join(".config/claude"));
    dirs
}

/// The Claude desktop app's data folders: current builds, the older classic location, and the
/// private copy Windows gives a Store-packaged install.
pub fn claude_desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(local) = dirs::data_local_dir() {
        dirs.extend(dirs_with_prefix(&local.join("Claude-Data"), ""));
        for package in dirs_with_prefix(&local.join("Packages"), "Claude_") {
            dirs.push(package.join("LocalCache/Roaming/Claude"));
        }
    }
    if let Some(config) = dirs::config_dir() {
        dirs.push(config.join("Claude"));
    }
    dirs
}

/// `~/.codex`, siblings such as `~/.codex-work` used as separate homes, and `CODEX_HOME`.
pub fn codex_homes() -> Vec<PathBuf> {
    let mut dirs = dirs_with_prefix(&home(), ".codex");
    if let Some(custom) = std::env::var_os("CODEX_HOME").map(PathBuf::from)
        && !dirs.contains(&custom)
    {
        dirs.insert(0, custom);
    }
    dirs
}
