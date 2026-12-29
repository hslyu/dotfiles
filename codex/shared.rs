//! The launcher and updater must accept the same cached releases.
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub fn cache_dir(home: &Path) -> PathBuf {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .unwrap_or_else(|| home.join(".cache"))
        .join("codex-inline")
}

pub fn executable(p: &Path) -> bool {
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn json(file: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(
        &fs::read(file).with_context(|| format!("read {}", file.display()))?,
    )?)
}

pub fn ready(bin: &Path, v: &str) -> bool {
    let Some(dir) = bin.ancestors().nth(2) else { return false };
    bin.parent().is_some_and(|p| p.ends_with("bin"))
        && executable(bin)
        && json(&dir.join("codex-package.json")).is_ok_and(|m| m["version"] == v)
        && ["bin", "codex-resources"]
            .iter()
            .any(|d| executable(&dir.join(d).join("codex-code-mode-host")))
}
