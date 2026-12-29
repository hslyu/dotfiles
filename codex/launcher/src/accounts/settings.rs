//! Only user preferences are shared. Never link whole homes, login state,
//! provider caches, .env files, or session databases.
use super::{Launcher, mkdir};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

const FILES: &[&str] = &["config.toml", "AGENTS.md", "AGENTS.override.md", "hooks.json"];
const DIRS: &[&str] = &["agents", "hooks", "prompts", "rules", "skills", "themes"];

impl Launcher {
    fn settings_backup(&self, home: &Path) -> Result<PathBuf> {
        let parent = self.home.join(".codex-backups");
        mkdir(&parent)?;
        let prefix = format!("settings-{}-", home.file_name().unwrap().to_string_lossy());
        let path = tempfile::Builder::new().prefix(&prefix).tempdir_in(parent)?.keep();
        eprintln!("[codex] {} settings backup: {}", home.display(), path.display());
        Ok(path)
    }

    pub(crate) fn share_settings(&self, home: &Path) -> Result<()> {
        if home == self.root {
            return Ok(());
        }
        ensure!(home.is_dir() && !home.is_symlink(), "Invalid account home");
        let mut backup = None;
        let mut profiles = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if let Ok(name) = entry.file_name().into_string()
                && name.ends_with(".config.toml")
                && entry.path().is_file()
            {
                profiles.push(name);
            }
        }
        let standard = DIRS.iter().chain(FILES).copied();
        for name in standard.chain(profiles.iter().map(String::as_str)) {
            let src = self.root.join(name);
            let dst = home.join(name);
            if fs::read_link(&dst).is_ok_and(|target| target == src) {
                continue;
            }
            if DIRS.contains(&name) {
                mkdir(&src)?;
            }
            // Link to the primary path, not its resolved dotfiles checkout.
            // Relinking the primary or replacing its file updates every account.
            let old = match dst.symlink_metadata() {
                Ok(_) => {
                    let dir = match &backup {
                        Some(path) => path,
                        None => backup.insert(self.settings_backup(home)?),
                    };
                    let path = dir.join(name);
                    fs::rename(&dst, &path)?;
                    Some(path)
                }
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            if let Err(e) = symlink(&src, &dst) {
                if let Some(path) = old {
                    fs::rename(path, &dst).context("Cannot restore settings backup")?;
                }
                return Err(e).with_context(|| format!("Cannot link {}", dst.display()));
            }
        }
        Ok(())
    }
}
