//! Locate the complete native package and replace only its CLI entry point.
use super::{Args, PACKAGE, build, lock, patches};
use anyhow::{Context, Result, ensure};
use codex_local::{executable, json, ready};
use serde_json::Value;
use std::{
    env::consts::{ARCH, OS},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

fn checked(v: &str) -> Result<String> {
    ensure!(
        regex_lite::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9_.-]+)?$")?.is_match(v),
        "Invalid Codex version"
    );
    Ok(v.into())
}

pub fn version(bin: &Path) -> Result<String> {
    let mut child = Command::new(bin).arg("--version").stdout(Stdio::piped()).spawn()?;
    let Some(status) = child.wait_timeout(Duration::from_secs(15))? else {
        let _ = child.kill();
        child.wait()?;
        anyhow::bail!("Codex --version timed out");
    };
    ensure!(status.success(), "Cannot run {} --version", bin.display());
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out)?;
    checked(out.trim_end().strip_prefix("codex-cli ").context("Unexpected CLI version output")?)
}

fn root(bin: &Path) -> Result<&Path> {
    bin.parent().and_then(Path::parent).context("Invalid Codex package path")
}

pub fn package_version(native: &Path) -> Result<String> {
    let path = native.canonicalize()?;
    if path.extension().is_none_or(|s| s != "js") {
        return version(&path);
    }
    let meta = json(&root(&path)?.join("package.json"))?;
    ensure!(meta["name"] == "@openai/codex", "Unexpected package at Codex path");
    checked(meta["version"].as_str().context("No npm package version")?)
}

pub fn native_runtime(native: &Path, v: &str) -> Result<PathBuf> {
    let path = native.canonicalize()?;
    let pkg = root(&path)?;
    let candidates = if path.extension().is_some_and(|s| s == "js") {
        let (os, suffix) = match OS {
            "linux" => ("linux", "unknown-linux-musl"),
            "macos" => ("darwin", "apple-darwin"),
            _ => anyhow::bail!("Unsupported OS"),
        };
        let cpu = match ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            _ => anyhow::bail!("Unsupported CPU"),
        };
        let package = format!("codex-{os}-{cpu}");
        let vendor = format!("vendor/{ARCH}-{suffix}");
        vec![
            pkg.join("node_modules/@openai").join(&package).join(&vendor),
            pkg.parent().context(PACKAGE)?.join(package).join(&vendor),
            pkg.join(vendor),
        ]
    } else {
        vec![pkg.to_owned()]
    };
    candidates
        .into_iter()
        .find(|p| ready(&p.join("bin/codex"), v))
        .with_context(|| format!("Reinstall the complete Codex {v} runtime with codex-code-mode-host"))
}

fn stage(runtime: &Path, cli: &Path, dest: &Path, v: &str, repair: Option<Value>) -> Result<()> {
    let dir = root(dest)?;
    let parent = dir.parent().unwrap();
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    let stage = tmp.path().join("runtime");
    for entry in walkdir::WalkDir::new(runtime).follow_links(true) {
        let entry = entry?;
        let rel = entry.path().strip_prefix(runtime)?;
        if rel == Path::new("bin/codex") {
            continue;
        }
        let file = stage.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(file)?;
        } else if entry.file_type().is_file() {
            fs::copy(entry.path(), file)?;
        }
    }
    let bin = stage.join("bin/codex");
    fs::copy(cli, &bin)?;
    ensure!(ready(&bin, v), "Staged Codex runtime is incomplete");
    // The daemon compares the package target against this executable.
    if OS == "linux" {
        let path = stage.join("codex-package.json");
        let mut manifest = json(&path)?;
        let mut header = [0; 4096];
        let n = File::open(&bin)?.read(&mut header)?;
        if manifest["target"] == format!("{ARCH}-unknown-linux-musl")
            && header[..n].windows(10).any(|w| w == b"/ld-linux-")
        {
            manifest["target"] = format!("{ARCH}-unknown-linux-gnu").into();
            fs::write(path, serde_json::to_vec_pretty(&manifest)?)?;
        }
    }
    if let Some(fix) = repair {
        fs::write(stage.join("repair.json"), serde_json::to_vec_pretty(&fix)?)?;
    }
    for flag in ["shared-history", "bin/deferred-account", "rust-media"] {
        File::create(stage.join(flag))?;
    }
    let old = tmp.path().join("previous");
    if dir.exists() {
        fs::rename(dir, &old)?;
    }
    if let Err(e) = fs::rename(&stage, dir) {
        if old.exists() && fs::rename(&old, dir).is_err() {
            anyhow::bail!("Previous runtime retained in {}", tmp.keep().display());
        }
        return Err(e.into());
    }
    Ok(())
}

pub fn prepare(args: &Args, cache: &Path, native: &Path) -> Result<Option<PathBuf>> {
    let v = package_version(native)?;
    if args.cached_only
        && let Ok(active) = cache.join(format!("active/codex-{v}")).canonicalize()
        && ready(&active, &v)
    {
        return Ok(Some(active));
    }
    let rev = patches::fingerprint();
    ensure!(
        args.adopt.is_none() || args.adopt_fingerprint.as_ref() == Some(&rev),
        "Patch sources changed since this build"
    );
    let name = format!("codex-{v}-{rev}");
    let dest = cache.join("releases").join(&name).join("bin/codex");
    if ready(&dest, &v) {
        return Ok(Some(dest));
    }
    if args.cached_only {
        return Ok(None);
    }
    fs::create_dir_all(cache)?;
    let _lock = lock(&cache.join("build.lock"))?;
    if ready(&dest, &v) {
        return Ok(Some(dest));
    }
    let runtime = native_runtime(native, &v)?;
    let legacy = cache.join("bin").join(name);
    let (bin, fix) = if let Some(path) = &args.adopt {
        (path.canonicalize()?, None)
    } else if executable(&legacy) {
        (legacy, None)
    } else {
        build::compile(cache, native, &v, &rev)?
    };
    ensure!(version(&bin)? == v, "Build version differs from npm version");
    stage(&runtime, &bin, &dest, &v, fix)?;
    let repair = root(&dest)?.join("repair.json");
    if repair.is_file() {
        eprintln!("[codex-inline] Verified local fix in {}", repair.display());
    }
    Ok(Some(dest))
}
