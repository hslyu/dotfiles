//! ropen and rscp share the same reverse tunnel, key and host identity.
mod tunnel;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use sha2::{Digest, Sha256};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
};
use std::{
    env,
    fs::{self, File},
    io::Write,
    os::unix::{
        fs::DirBuilderExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tunnel::Tunnel;

#[derive(Parser)]
#[command(
    name = "ropen",
    about = "Preview a file on the connected computer",
    after_help = "Commands: ropen ssh [OPTIONS] HOST, ropen login, ropen reset [--dry-run]"
)]
struct Open {
    #[arg(long)]
    no_mkdir: bool,
    /// Save in Downloads without opening.
    #[arg(short = 'n', long)]
    no_open: bool,
    file: PathBuf,
}

#[derive(Parser)]
#[command(
    name = "rscp",
    about = "Copy a file from the connected computer to this host",
    after_help = "Example: rscp -r '~/Downloads/my folder' .
Run ropen login to install the key. Overrides: ROPEN_USER, ROPEN_CONTROL, ROPEN_PORT, ROPEN_HOST."
)]
struct Copy {
    #[arg(short = 'r')]
    recursive: bool,
    local_path: String,
    host_path: String,
}

fn home() -> Result<PathBuf> {
    env::home_dir().context("Missing home directory")
}

fn ssh_dir() -> Result<PathBuf> {
    let dir = home()?.join(".ssh");
    fs::DirBuilder::new().mode(0o700).recursive(true).create(&dir)?;
    Ok(dir)
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))[..24].into()
}

fn key_pair() -> Result<Option<PathBuf>> {
    let dir = home()?.join(".ssh");
    Ok(["id_ed25519", "id_rsa"]
        .map(|name| dir.join(name))
        .into_iter()
        .find(|p| p.is_file() && p.with_extension("pub").is_file()))
}

fn public_key() -> Result<File> {
    if let Some(key) = key_pair()? {
        return Ok(File::open(key.with_extension("pub"))?);
    }
    let key = ssh_dir()?.join("id_ed25519");
    let mut keygen = Command::new("ssh-keygen");
    if key.exists() {
        let out = keygen.args(["-y", "-f"]).arg(&key).output()?;
        ensure!(out.status.success(), "Unable to derive the public key");
        File::create_new(key.with_extension("pub"))?.write_all(&out.stdout)?;
    } else {
        keygen.args(["-t", "ed25519", "-N", "", "-f"]).arg(&key).args(["-C", "ropen"]);
        ensure!(keygen.status()?.success(), "ssh-keygen failed");
    }
    Ok(File::open(key.with_extension("pub"))?)
}

fn connect(args: &[String]) -> Result<i32> {
    ensure!(!args.is_empty(), "ssh requires a destination");
    let config = Command::new("ssh").arg("-G").args(args).output()?;
    ensure!(config.status.success(), "Unable to resolve SSH configuration");
    let mut ssh = Command::new("ssh");
    for option in [
        "ControlMaster=auto",
        "ControlPersist=60",
        "ControlPath=/tmp/ropen-master-%r-%C.sock",
        "ServerAliveInterval=30",
        "ServerAliveCountMax=3",
    ] {
        ssh.args(["-o", option]);
    }
    if !String::from_utf8_lossy(&config.stdout)
        .lines()
        .any(|s| s.starts_with("remoteforward ") && s.contains("/tmp/ropen-control-"))
    {
        ssh.args(["-R", "/tmp/ropen-control-%r-%C.sock:/tmp/ropen-master-%r-%C.sock"]);
    }
    Err(ssh.args(args).exec().into())
}

fn open(args: Open) -> Result<Transfer<'static>> {
    let path = args.file.canonicalize().with_context(|| format!("File not found: {}", args.file.display()))?;
    ensure!(path.is_file(), "Expected a regular file");
    let name = path.file_name().and_then(|s| s.to_str()).context("Invalid file name")?;
    let host = rustix::system::uname();
    let mut id = host.nodename().to_bytes_with_nul().to_vec();
    id.extend_from_slice(path.as_os_str().as_encoded_bytes());
    let cmd = format!(
        "ROPEN_BASE={} ROPEN_CACHE_KEY={} ROPEN_MKDIR={} ROPEN_OPEN={} sh -c {}",
        shell_words::quote(name),
        digest(&id),
        u8::from(!args.no_mkdir),
        u8::from(!args.no_open),
        shell_words::quote(include_str!("../open.sh"))
    );
    Ok(Transfer::Upload(File::open(&path)?, cmd))
}

// In legacy SCP mode preserve only a leading home expansion. All other metacharacters are literal.
fn remote_path(input: &str) -> Result<String> {
    let quoted =
        input.len() > 1 && input.starts_with(['\'', '"']) && input.as_bytes().first() == input.as_bytes().last();
    let parsed = quoted.then(|| shell_words::split(input).ok()).flatten();
    let path = if let Some([word]) = parsed.as_deref() {
        word.clone()
    } else {
        let mut output = String::with_capacity(input.len());
        let mut chars = input.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' && chars.peek() == Some(&' ') && !output.ends_with('\\') {
                continue;
            }
            output.push(c);
        }
        output
    };
    ensure!(!path.is_empty(), "Source path must not be empty");
    ensure!(!path.contains(['\n', '\r']), "SCP paths cannot contain newlines");
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-.".contains(c);
    let home = path.strip_prefix('~').is_some_and(|p| p.split('/').next().unwrap().chars().all(safe));
    let mut out = if path.starts_with('-') { "./".to_owned() } else { String::new() };
    for (i, c) in path.chars().enumerate() {
        if !(safe(c) || c == '/' || (i == 0 && home)) {
            out.push('\\');
        }
        out.push(c);
    }
    Ok(out)
}

fn batch(mut ssh: Command, target: &str, files: &[String]) -> Result<(Command, String)> {
    ensure!(files.iter().all(|p| !p.contains(['\n', '\r'])), "Invalid batch entry");
    ssh.arg("-oBatchMode=yes");
    const TEXT: &[&str] = &["txt", "md", "csv", "tsv", "json", "jsonl", "log", "tex", "py", "rs", "svg"];
    if files
        .iter()
        .all(|name| Path::new(name).extension().is_some_and(|ext| TEXT.iter().any(|s| ext.eq_ignore_ascii_case(s))))
    {
        ssh.arg("-oCompression=yes");
    }
    let args = std::iter::once(ssh.get_program()).chain(ssh.get_args()).map(|s| s.to_string_lossy());
    let mut cmd = Command::new("rsync");
    cmd.args([
        "-e",
        &shell_words::join(args),
        "--timeout=45",
        "--files-from=-",
        "--chmod=Du=rwx,Dgo=,Fu=rw,Fgo=",
        "--",
        &format!("{target}:/"),
        ".",
    ])
    .stdout(Stdio::null());
    Ok((cmd, files.join("\n")))
}

enum Transfer<'a> {
    Upload(File, String),
    Download(Copy),
    Drop(&'a [String]),
    Clipboard,
}

fn transfer(op: Transfer, signal: &AtomicUsize) -> Result<i32> {
    let tunnel = Tunnel::open()?;
    let (mut cmd, target) = tunnel.command(matches!(op, Transfer::Download(_)))?;
    let clipboard = matches!(op, Transfer::Clipboard);
    let mut data = None;
    match op {
        Transfer::Upload(file, script) => {
            cmd.arg(target).arg(script).stdin(file);
        }
        Transfer::Download(copy) => {
            cmd.arg("-O");
            if copy.recursive {
                cmd.arg("-r");
            }
            let src = remote_path(&copy.local_path)?;
            let dest = if copy.host_path.starts_with('/') { copy.host_path } else { format!("./{}", copy.host_path) };
            cmd.args(["--", &format!("{target}:{src}"), &dest]);
        }
        Transfer::Drop(files) => {
            let (rsync, names) = batch(cmd, &target, files)?;
            cmd = rsync;
            data = Some(names);
        }
        Transfer::Clipboard => {
            cmd.args(["-oBatchMode=yes", "-T", &target, "sh -s"]);
            data = Some(include_str!("../clipboard.sh").into());
        }
    }
    if data.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    // A long file list can fill the pipe. Keep signal handling independent of writes.
    if let Some(data) = data {
        let mut input = child.stdin.take().unwrap();
        std::thread::spawn(move || input.write_all(data.as_bytes()));
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
        }
        let received = signal.load(Ordering::Relaxed);
        if received != 0 || (clipboard && start.elapsed() > Duration::from_secs(15)) {
            let _ = child.kill();
            child.wait()?;
            if received != 0 {
                return Ok(128 + received as i32);
            }
            bail!("Clipboard read timed out")
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run(copy: bool) -> Result<i32> {
    let argv: Vec<_> = env::args_os()
        .skip(1)
        .map(|s| s.into_string().map_err(|_| anyhow::anyhow!("Invalid UTF-8 argument")))
        .collect::<Result<_>>()?;
    let (op, args) = argv.split_first().map_or(("", &[][..]), |(name, args)| (name.as_str(), args));
    // Parse before acquiring the tunnel. clap can exit on help or invalid usage.
    let action = match (copy, op) {
        (true, "--clipboard" | "--clipboard-png") if args.is_empty() => Transfer::Clipboard,
        (true, "--drop-batch") => Transfer::Drop(args),
        (true, _) => Transfer::Download(Copy::parse()),
        (false, "ssh") => return connect(args),
        (false, "clear") => bail!("Use ropen reset to close SSH forwarding connections"),
        (false, "reset") => {
            if args == ["-h"] || args == ["--help"] {
                println!("ropen reset [--dry-run] closes this account's forwarding SSH sessions");
            } else {
                ensure!(args.is_empty() || args == ["--dry-run"], "Usage: ropen reset [--dry-run]");
                tunnel::reset(!args.is_empty())?;
            }
            return Ok(0);
        }
        (false, "login" | "--install-key") => {
            ensure!(args.is_empty(), "login does not accept arguments");
            Transfer::Upload(public_key()?, format!("sh -c {}", shell_words::quote(include_str!("../login.sh"))))
        }
        (false, _) => open(Open::parse())?,
    };
    let signal = Arc::new(AtomicUsize::new(0));
    for sig in [SIGHUP, SIGINT, SIGTERM] {
        flag::register_usize(sig, signal.clone(), sig as usize)?;
    }
    transfer(action, &signal)
}

fn main() {
    let copy = env::args_os().next().is_some_and(|s| Path::new(&s).ends_with("rscp"));
    match run(copy) {
        Ok(code) => process::exit(code),
        Err(e) => {
            eprintln!("{}: {e:#}", if copy { "rscp" } else { "ropen" });
            process::exit(1)
        }
    }
}
