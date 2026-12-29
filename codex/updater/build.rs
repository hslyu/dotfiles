//! Build once under the cache lock, with at most one bounded source repair.
use crate::{patches, repair, run};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    env,
    fs::{self, File},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

fn logged(cmd: &mut Command, log: &File) -> Result<()> {
    run(cmd.stdout(log.try_clone()?).stderr(log.try_clone()?))
}

fn output(cmd: &mut Command) -> Result<String> {
    let result = cmd.output()?;
    ensure!(result.status.success(), "Failed to run {:?}", cmd.get_program());
    Ok(String::from_utf8(result.stdout)?)
}

fn toolchain(root: &Path, log: &File) -> Result<String> {
    if let Ok(name) = env::var("CODEX_INLINE_TOOLCHAIN")
        && !name.is_empty()
    {
        return Ok(name);
    }
    let tool = fs::read_to_string(root.join("rust-toolchain.toml"))?.parse::<toml::Table>()?;
    let channel =
        tool.get("toolchain").and_then(|t| t.get("channel")).and_then(|v| v.as_str()).context("No Rust channel")?;
    let parse = |v: &str| v.split('.').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>();
    let wanted = parse(channel)?;
    let list = output(Command::new("rustup").args(["toolchain", "list"]))?;
    let mut matches = Vec::new();
    for name in list.lines().filter_map(|line| line.split_whitespace().next()) {
        let Ok(out) = output(Command::new("rustc").args([&format!("+{name}"), "--version"])) else { continue };
        if let Some(v) = out.split_whitespace().nth(1)
            && let Ok(v) = parse(v)
            && v >= wanted
        {
            matches.push((v, name));
        }
    }
    if let Some((_, name)) = matches.into_iter().max() {
        return Ok(name.into());
    }
    logged(Command::new("rustup").args(["toolchain", "install", channel, "--profile", "minimal"]), log)?;
    Ok(channel.into())
}

pub fn compile(cache: &Path, native: &Path, v: &str, rev: &str) -> Result<(PathBuf, Option<Value>)> {
    let path = cache.join(format!("build-{v}-{rev}.log"));
    eprintln!("[codex-inline] Building Codex {v}. Log at {}", path.display());
    let mut log = File::options().create(true).truncate(true).write(true).read(true).mode(0o600).open(&path)?;
    let work = tempfile::tempdir_in(cache)?;
    let work = work.path();
    logged(
        Command::new("git")
            .args([
                "clone",
                "--depth",
                "1",
                "--filter=blob:none",
                "--branch",
                &format!("rust-v{v}"),
                "https://github.com/openai/codex.git",
            ])
            .arg(work.join("source")),
        &log,
    )?;
    let root = work.join("source/codex-rs");
    let tool = toolchain(&root, &log)?;
    let target = cache.join("target");
    let mut cargo = Command::new("cargo");
    let jobs = std::thread::available_parallelism().map_or(2, |n| n.get().min(12));
    cargo.current_dir(&root).env("CARGO_TARGET_DIR", &target).env("CARGO_TERM_COLOR", "never").args([
        &format!("+{tool}"),
        "build",
        "--profile",
        "inline-release",
        "-p",
        "codex-cli",
        "--bin",
        "codex",
        "-j",
        &jobs.to_string(),
    ]);
    let mut fix = None;
    if let Err(error) = patches::apply(&root, None) {
        writeln!(log, "{error:#}")?;
        if !error.to_string().starts_with("Incompatible Codex source:") {
            return Err(error);
        }
        fix = Some(repair::attempt(native, work, "patch", &mut log, &error.to_string())?);
        patches::apply(&root, fix.as_ref())?;
    }
    if let Err(e) = logged(&mut cargo, &log) {
        if fix.is_some() {
            return Err(e);
        }
        fix = Some(repair::attempt(native, work, "compile", &mut log, "")?);
        logged(&mut cargo, &log)?;
    }
    Ok((target.join("inline-release/codex"), fix))
}
