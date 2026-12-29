//! Stage a matching npm package and patched CLI, then publish the active pointer last.
mod build;
mod patches;
mod repair;
mod runtime;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use codex_local::{cache_dir, executable, ready};
use runtime::{native_runtime, package_version, version};
use std::{
    env,
    fs::{self, File},
    os::unix::fs::{OpenOptionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const PACKAGE: &str = "lib/node_modules/@openai/codex";
const NPM: &str = "lib/node_modules/npm/bin/npm-cli.js";

#[derive(Parser)]
#[command(name = "codex-update", about = "Update Codex and install the local Rust extensions")]
struct Args {
    #[arg(long)]
    prefix: Option<PathBuf>,
    #[arg(long, default_value = "latest")]
    version: String,
    /// Rebuild against the installed npm package.
    #[arg(long)]
    no_upgrade: bool,
    /// Refresh the launcher and helpers without changing the active CLI.
    #[arg(long)]
    launchers_only: bool,
    #[arg(long, hide = true)]
    native: Option<PathBuf>,
    #[arg(long, hide = true, requires = "native")]
    cached_only: bool,
    #[arg(long, hide = true, requires = "cached_only")]
    shared_history: bool,
    #[arg(long, hide = true, requires = "adopt_fingerprint")]
    adopt: Option<PathBuf>,
    #[arg(long, hide = true)]
    adopt_fingerprint: Option<String>,
    /// Print the build identity without changing the installation.
    #[arg(long)]
    fingerprint: bool,
}

fn run(cmd: &mut Command) -> Result<()> {
    let program = cmd.get_program().to_owned();
    let status = cmd.status().with_context(|| format!("launch {program:?}"))?;
    ensure!(status.success(), "{program:?} failed ({status})");
    Ok(())
}

fn lock(file: &Path) -> Result<File> {
    let file = File::options().create(true).append(true).mode(0o600).open(file)?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)?;
    Ok(file)
}

fn native(prefix: &Path) -> Result<PathBuf> {
    let bin = prefix.join(PACKAGE).join("bin/codex.js");
    ensure!(executable(&bin), "Native Codex missing. Run codex-update to install it");
    Ok(bin.canonicalize()?)
}

// Resolve the underlying npm CLI to avoid re-entering our own update lock.
fn npm(prefix: &Path) -> Result<PathBuf> {
    let cmd = std::iter::once(prefix.join("bin"))
        .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default()))
        .map(|dir| dir.join("npm"))
        .find(|p| executable(p))
        .context("Install Node.js and npm first")?
        .canonicalize()?;
    if cmd.ends_with("share/codex-inline/npm-codex") {
        return Ok(cmd.ancestors().nth(3).unwrap().join(NPM));
    }
    Ok(cmd)
}

fn link(src: &Path, dst: &Path) -> Result<()> {
    if dst.read_link().as_deref().ok() == Some(src) {
        return Ok(());
    }
    let tmp = tempfile::tempdir_in(dst.parent().unwrap())?;
    let stage = tmp.path().join("link");
    symlink(src, &stage)?;
    Ok(fs::rename(stage, dst)?)
}

fn install(src: &Path, dst: &Path) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dst.parent().unwrap())?;
    std::io::copy(&mut File::open(src)?, &mut tmp)?;
    use std::os::unix::fs::PermissionsExt;
    tmp.as_file().set_permissions(fs::Permissions::from_mode(0o755))?;
    tmp.persist(dst)?;
    Ok(())
}

fn helpers(prefix: &Path, cache: &Path, native: &Path, runtime: Option<&Path>) -> Result<()> {
    let root = Path::new(ROOT);
    let dir = prefix.join("share/codex-inline");
    let bin = prefix.join("bin");
    let launcher = dir.join("launcher");
    let updater = env::current_exe()?;
    fs::create_dir_all(&dir)?;
    fs::create_dir_all(&bin)?;
    link(native, &bin.join("codex-native"))?;
    let fallback = || native_runtime(native, &package_version(native)?);
    if let Some(path) = runtime.map(Path::to_owned).or_else(|| fallback().ok()) {
        link(&path.join("bin/codex"), &dir.join("native"))?;
    } else if dir.join("native").is_symlink() {
        fs::remove_file(dir.join("native"))?;
    }
    link(&root.join("defaults.toml"), &dir.join("defaults.toml"))?;
    link(&root.join("update"), &bin.join("codex-update"))?;
    install(&updater, &dir.join("updater"))?;
    install(&updater.with_file_name("codex-launcher"), &launcher)?;
    link(&launcher, &bin.join("codex"))?;
    run(Command::new(&launcher).args(["accounts", "link"]))?;
    let hook = dir.join("npm-codex");
    let npm = bin.join("npm");
    let cli = prefix.join(NPM);
    if npm.is_symlink() && executable(&cli) && npm.canonicalize().is_ok_and(|p| p == cli || p == hook) {
        install(&root.join("npm-codex"), &hook)?;
        link(&hook, &npm)?;
    }
    // Preserve the old renderer link for already-running, pre-migration TUI sessions.
    let mut backup = None;
    for name in [
        "inline.mjs",
        "accounts.mjs",
        "manage.py",
        "patch.py",
        "inline_media.rs",
        "inline_kitty.rs",
        "inline_raster.rs",
        "raster.Cargo.toml",
        "update.py",
        "history.py",
    ] {
        let src = dir.join(name);
        if src.is_symlink() || src.is_file() {
            if backup.is_none() {
                backup = Some(tempfile::Builder::new().prefix("updater-migration-").tempdir_in(cache)?.keep());
            }
            let dest = backup.as_ref().unwrap().join(name);
            if src.is_symlink() {
                symlink(src.read_link()?, dest)?;
            } else {
                fs::copy(&src, dest)?;
            }
            fs::remove_file(src)?;
        }
    }
    Ok(())
}

fn activate(prefix: &Path, cache: &Path, bin: &Path, v: &str) -> Result<()> {
    let native = native(prefix)?;
    let runtime = native_runtime(&native, v)?;
    ensure!(version(&native)? == v, "npm version changed while building");
    helpers(prefix, cache, &native, Some(&runtime))?;
    let active = cache.join("active");
    fs::create_dir_all(&active)?;
    let name = format!("codex-{v}");
    link(bin, &active.join(&name))?;
    link(Path::new(&name), &active.join("current"))
}

fn promote(prefix: &Path, stage: &Path, cache: &Path, bin: &Path, v: &str) -> Result<()> {
    let incoming = stage.join(PACKAGE);
    let runtime = native_runtime(&native(stage)?, v)?;
    ensure!(
        !incoming.is_symlink() && runtime.canonicalize()?.starts_with(incoming.canonicalize()?),
        "Expected a self-contained npm package"
    );
    let dest = prefix.join(PACKAGE);
    ensure!(!dest.is_symlink(), "Refusing to replace a linked npm package");
    fs::create_dir_all(dest.parent().unwrap())?;
    let previous = stage.join("previous");
    if dest.exists() {
        package_version(&dest.join("bin/codex.js"))?;
        fs::rename(&dest, &previous)?;
    }
    let result = fs::rename(&incoming, &dest).map_err(Into::into).and_then(|_| activate(prefix, cache, bin, v));
    if result.is_err() {
        if dest.exists() {
            fs::rename(&dest, incoming)?;
        }
        if previous.exists() {
            fs::rename(previous, dest)?;
        }
    }
    result
}

fn update(args: &Args, prefix: &Path, cache: &Path) -> Result<()> {
    fs::create_dir_all(cache)?;
    fs::create_dir_all(prefix)?;
    let prefix = prefix.canonicalize()?;
    let _lock = lock(&cache.join("update.lock"))?;
    let dir = prefix.join("share/codex-inline");
    for name in ["launcher", "inline.mjs"] {
        if executable(&dir.join(name)) {
            fs::create_dir_all(prefix.join("bin"))?;
            link(&dir.join(name), &prefix.join("bin/codex"))?;
            break;
        }
    }
    if args.launchers_only {
        return helpers(&prefix, cache, &native(&prefix)?, None);
    }
    let stage = if args.no_upgrade {
        None
    } else {
        let tmp = tempfile::Builder::new().prefix(".codex-npm-").tempdir_in(&prefix)?;
        run(Command::new(npm(&prefix)?)
            .args(["install", "--global", &format!("@openai/codex@{}", args.version), "--prefix"])
            .arg(tmp.path()))?;
        Some(tmp)
    };
    let native = native(stage.as_ref().map_or(prefix.as_path(), |dir| dir.path()))?;
    let binary = runtime::prepare(args, cache, &native)?.context("Missing patched CLI")?;
    let v = version(&binary)?;
    ensure!(ready(&binary, &v) && package_version(&native)? == v, "Patched runtime differs from npm version");
    if let Some(tmp) = stage {
        if let Err(e) = promote(&prefix, tmp.path(), cache, &binary, &v) {
            if tmp.path().join("previous").exists() {
                bail!("Activation failed ({e}). Previous package retained in {}", tmp.keep().display());
            }
            return Err(e);
        }
    } else {
        activate(&prefix, cache, &binary, &v)?;
    }
    println!("[codex-update] Ready: {}\nRestart Codex to load the update.", binary.display());
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    if args.fingerprint {
        println!("{}", patches::fingerprint());
        return Ok(());
    }
    let home = env::home_dir().context("Missing home")?;
    let cache = cache_dir(&home);
    if let Some(native) = &args.native
        && !args.launchers_only
    {
        let Some(bin) = runtime::prepare(&args, &cache, native)? else { std::process::exit(2) };
        if args.shared_history && !bin.parent().unwrap().parent().unwrap().join("shared-history").is_file() {
            std::process::exit(2)
        }
        println!("{}", bin.display());
        return Ok(());
    }
    let prefix = match &args.prefix {
        Some(p) => p.strip_prefix("~").map(|s| home.join(s)).unwrap_or_else(|_| p.clone()),
        None => home.join(".local"),
    };
    update(&args, &prefix, &cache)
}
