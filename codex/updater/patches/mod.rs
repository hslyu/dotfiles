//! All edits are checked in memory before writing to the disposable checkout.
// Group literal edits in source order. Every edit still checks for one exact match.
macro_rules! edits {
    ($patch:ident; $($op:ident $file:expr, $marker:literal => $text:literal;)+) => {
        $($patch.$op($file, $marker, $text)?;)+
    };
}

mod accounts;
mod clipboard;
mod composer;
mod documents;
mod markdown;
mod models;
mod terminal;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

const ASSETS: &[(&str, &str)] = &[
    ("app/account_switch.rs", include_str!("../../inline/account_switch.rs")),
    ("app/ropen.rs", include_str!("../../inline/ropen.rs")),
    ("chatwidget/model_steps.rs", include_str!("../../inline/model_steps.rs")),
    ("chatwidget/model_steps/astra.rs", include_str!("../../astra.rs")),
    ("frame_output.rs", include_str!("../../inline/frame_output.rs")),
    ("inline_diff.rs", include_str!("../../inline/inline_diff.rs")),
    ("inline_kitty.rs", include_str!("../../inline/inline_kitty.rs")),
    ("inline_media.rs", include_str!("../../inline/inline_media.rs")),
    ("inline_media/paint.rs", include_str!("../../inline/inline_media/paint.rs")),
    ("inline_media/terminal.rs", include_str!("../../inline/inline_media/terminal.rs")),
    ("sidebar_pdf.rs", include_str!("../../inline/sidebar_pdf.rs")),
    ("inline_raster.rs", "pub(crate) use codex_inline_raster::*;\n"),
    ("../../inline-raster/Cargo.toml", include_str!("../../inline/raster.Cargo.toml")),
    ("../../inline-raster/src/lib.rs", include_str!("../../inline/inline_raster.rs")),
    ("../../inline-raster/src/math.rs", include_str!("../../inline/math.rs")),
    ("../../inline-raster/src/formula.tex", include_str!("../../inline/formula.tex")),
];

pub fn fingerprint() -> String {
    let mut sha = Sha256::new();
    for src in [
        include_str!("mod.rs"),
        include_str!("accounts.rs"),
        include_str!("clipboard.rs"),
        include_str!("composer.rs"),
        include_str!("documents.rs"),
        include_str!("markdown.rs"),
        include_str!("models.rs"),
        include_str!("terminal.rs"),
    ] {
        sha.update(src);
        sha.update([0]);
    }
    for (name, content) in ASSETS {
        sha.update(name);
        sha.update([0]);
        sha.update(content);
        sha.update([0]);
    }
    format!("{:x}", sha.finalize())[..16].to_owned()
}

struct Patch<'a> {
    root: &'a Path,
    anchor: Option<(&'a str, &'a str)>,
    edits: BTreeMap<String, String>,
}

impl Patch<'_> {
    fn file(&mut self, name: &str) -> Result<&mut String> {
        use std::collections::btree_map::Entry;
        Ok(match self.edits.entry(name.into()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                e.insert(fs::read_to_string(self.root.join(name)).with_context(|| format!("read {name}"))?)
            }
        })
    }

    fn locate(&self, name: &str, text: &str, marker: &str, start: usize) -> Result<usize> {
        let marker = self.anchor.filter(|(old, _)| *old == marker).map_or(marker, |(_, new)| new);
        text[start..]
            .find(marker)
            .map(|i| start + i)
            .with_context(|| format!("Incompatible Codex source: {name}: missing {marker:?}"))
    }

    fn replace(&mut self, name: &str, old: &str, new: &str, count: usize) -> Result<()> {
        let changed;
        let (old, new) =
            if let Some((_, marker)) = self.anchor.filter(|(from, _)| *from == old && name.ends_with(".rs")) {
                changed = new.replace(old, marker);
                (marker, changed.as_str())
            } else {
                (old, new)
            };
        let text = self.file(name)?;
        let matches = text.matches(old).count();
        ensure!(
            !old.is_empty() && matches == count,
            "Incompatible Codex source: {name}: expected {count} matches, found {matches} for {old:?}"
        );
        *text = text.replace(old, new);
        Ok(())
    }

    fn change(&mut self, name: &str, old: &str, new: &str) -> Result<()> {
        self.replace(name, old, new, 1)
    }
    fn before(&mut self, name: &str, marker: &str, lines: &str) -> Result<()> {
        self.change(name, marker, &format!("{lines}\n{marker}"))
    }
    fn after(&mut self, name: &str, marker: &str, lines: &str) -> Result<()> {
        self.change(name, marker, &format!("{marker}\n{lines}"))
    }
}

pub fn apply(workspace: &Path, fix: Option<&serde_json::Value>) -> Result<()> {
    let root = workspace.join("tui/src");
    let anchor = fix.and_then(|proposal| {
        let edit = &proposal["edits"][0];
        if edit["file"] != "anchor" {
            return None;
        }
        Some((edit["before"].as_str()?, edit["after"].as_str()?))
    });
    let mut p = Patch { root: &root, anchor, edits: BTreeMap::new() };
    p.after("../../Cargo.toml", "members = [", r#"    "inline-raster","#)?;
    p.before(
        "../../Cargo.toml",
        "[profile.release]",
        r#"[profile.inline-release]
inherits = "release"
opt-level = 3
lto = false
codegen-units = 16
debug = "none"
strip = "symbols"
"#,
    )?;
    p.after(
        "../Cargo.toml",
        "[dependencies]",
        "codex-inline-raster = { path = \"../inline-raster\" }\nlru.workspace = true",
    )?;
    p.before("lib.rs", "mod custom_terminal;", "mod inline_raster;\nmod inline_media;\nmod frame_output;")?;
    p.after("app/sidebar.rs", "let animate = allowed", "        && !crate::terminal_capabilities::is_ssh_session()")?;
    models::side_reasoning(&mut p)?;
    terminal::frames(&mut p)?;
    terminal::probe(&mut p)?;
    markdown::markdown(&mut p)?;
    markdown::view_images(&mut p)?;
    clipboard::drop_cache(&mut p)?;
    clipboard::ssh_clipboard(&mut p)?;
    documents::documents(&mut p)?;
    accounts::account_switch(&mut p)?;
    terminal::motion(&mut p)?;
    markdown::copy(&mut p)?;
    accounts::account_startup(&mut p)?;
    accounts::shared_history(&mut p)?;
    composer::composer(&mut p)?;
    composer::draft_math(&mut p)?;
    terminal::graphics_reattach(&mut p)?;
    terminal::terminal(&mut p)?;

    for &(name, content) in ASSETS {
        p.edits.insert(name.into(), content.into());
    }
    for (name, text) in p.edits {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, text)?;
    }
    Ok(())
}
