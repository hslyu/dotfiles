//! Select a live SSH control channel and hold its lock until cancellation.
use super::{digest, home, ssh_dir};
use anyhow::{Context, Result, bail, ensure};
use regex_lite::Regex;
use rustix::process::{Pid, Signal, getuid, kill_process};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    fs::{self, File},
    io::Write,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Output},
    time::Duration,
};

#[derive(PartialEq)]
struct Process {
    pid: u32,
    parent: u32,
    name: String,
    start: u64,
}

fn process(pid: u32) -> Option<Process> {
    let dir = Path::new("/proc").join(pid.to_string());
    if dir.metadata().ok()?.uid() != getuid().as_raw() {
        return None;
    }
    let stat = fs::read_to_string(dir.join("stat")).ok()?;
    let (_, fields) = stat.rsplit_once(") ")?;
    let mut fields = fields.split_whitespace();
    Some(Process {
        pid,
        parent: fields.nth(1)?.parse().ok()?, // /proc/<pid>/stat field 4
        start: fields.nth(17)?.parse().ok()?, // field 22 guards against PID reuse
        name: fs::read_to_string(dir.join("comm")).ok()?.trim().to_owned(),
    })
}

fn ancestor(mut pid: u32) -> Option<u32> {
    let mut seen = HashSet::new();
    while pid > 1 && seen.insert(pid) {
        let p = process(pid)?;
        if matches!(p.name.as_str(), "sshd" | "sshd-session") {
            return Some(pid);
        }
        pid = p.parent;
    }
    None
}

fn session() -> Option<u32> {
    if env::var_os("TMUX").is_some()
        && let Ok(pane) = env::var("TMUX_PANE")
        && let Ok(out) = Command::new("timeout")
            .args(["5", "tmux", "list-clients", "-t", &pane, "-F", "#{client_activity} #{client_pid}"])
            .output()
    {
        let mut clients: Vec<(u64, u32)> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|s| {
                let (active, pid) = s.split_once(' ')?;
                Some((active.parse().ok()?, pid.parse().ok()?))
            })
            .collect();
        clients.sort_unstable();
        if let Some(pid) = clients.into_iter().rev().find_map(|(_, pid)| ancestor(pid)) {
            return Some(pid);
        }
    }
    ancestor(std::process::id())
}

fn listeners(only_channels: bool, mut visit: impl FnMut(Process, &str)) -> Result<()> {
    ensure!(Path::new("/proc").is_dir(), "SSH tunnel discovery and reset require Linux");
    let out = Command::new("timeout").args(["10", "sudo", "-n", "ss", "-H", "-ltnxp"]).output()?;
    ensure!(out.status.success(), "Cannot inspect SSH listeners (sudo -n ss is required)");
    let pid = Regex::new(r"pid=(\d+)")?;
    for row in String::from_utf8_lossy(&out.stdout).lines() {
        if only_channels && !row.contains("/tmp/ropen-control-") {
            continue;
        }
        for cap in pid.captures_iter(row) {
            if let Some(p) = cap[1].parse().ok().and_then(process)
                && matches!(p.name.as_str(), "ssh" | "sshd" | "sshd-session")
            {
                visit(p, row);
            }
        }
    }
    Ok(())
}

fn control() -> Result<String> {
    let pattern = Regex::new(r"/tmp/ropen-control-[^/\s]+-[a-f0-9]{40}\.sock")?;
    let mut sockets = BTreeMap::new();
    listeners(true, |p, line| {
        for m in pattern.find_iter(line) {
            let name = m.as_str();
            if fs::symlink_metadata(name).is_ok_and(|s| s.uid() == getuid().as_raw() && s.file_type().is_socket()) {
                sockets.insert(name.to_owned(), p.pid);
            }
        }
    })?;
    if let Ok(name) = env::var("ROPEN_CONTROL")
        && !name.is_empty()
    {
        ensure!(sockets.contains_key(&name), "ROPEN_CONTROL is not a live channel owned by this account");
        return Ok(name);
    }
    if sockets.len() == 1 {
        return Ok(sockets.pop_first().unwrap().0);
    }
    ensure!(!sockets.is_empty(), "No ropen control channel. Reconnect with ropen ssh <server>");
    let active = session();
    let mut selected = sockets.into_iter().filter(|(_, pid)| Some(*pid) == active);
    if let (Some((name, _)), None) = (selected.next(), selected.next()) {
        return Ok(name);
    }
    bail!("Multiple clients. Select an attached SSH/tmux session or set ROPEN_CONTROL")
}

fn mux(control: &str, action: &str) -> std::io::Result<Output> {
    Command::new("timeout")
        .args(["15", "ssh", "-F", "/dev/null", "-S", control, "-O", action])
        .args(["-R", "127.0.0.1:0:localhost:22", "localhost"])
        .output()
}

pub struct Tunnel {
    port: u16,
    identity: String,
    channel: Option<(String, File)>,
}

fn port(value: &str) -> Result<u16> {
    ensure!(value.bytes().all(|c| c.is_ascii_digit()), "Invalid ROPEN_PORT");
    let port = value.parse().context("Invalid ROPEN_PORT")?;
    ensure!(port != 0, "Invalid ROPEN_PORT");
    Ok(port)
}

impl Tunnel {
    pub fn open() -> Result<Self> {
        if let Ok(value) = env::var("ROPEN_PORT")
            && !value.is_empty()
        {
            return Ok(Self { port: port(&value)?, identity: format!("manual-{}", host()), channel: None });
        }
        let channel = control()?;
        let identity = digest(channel.as_bytes());
        let file = File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(ssh_dir()?.join(format!("ropen-{identity}.lock")))?;
        // OpenSSH reuses identical -R 0 requests. Serialize the entire transfer.
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)?;
        let result = mux(&channel, "forward")?;
        ensure!(result.status.success(), "Reverse forwarding failed: {}", String::from_utf8_lossy(&result.stderr));
        let mut tunnel = Self { port: 0, identity, channel: Some((channel, file)) };
        tunnel.port = port(std::str::from_utf8(&result.stdout)?.trim())?;
        Ok(tunnel)
    }

    pub fn command(&self, scp: bool) -> Result<(Command, String)> {
        let mut target = host();
        ensure!(
            !target.is_empty() && !target.starts_with('-') && !target.contains(char::is_whitespace),
            "Invalid ROPEN_HOST"
        );
        if scp && target.contains(':') && !target.starts_with('[') {
            target = format!("[{target}]");
        }
        if let Ok(user) = env::var("ROPEN_USER")
            && !user.is_empty()
        {
            ensure!(!user.starts_with('-') && !user.contains(char::is_whitespace), "Invalid ROPEN_USER");
            target = format!("{user}@{target}");
        }
        let mut cmd = Command::new(if scp { "scp" } else { "ssh" });
        cmd.args(["-F", "/dev/null", if scp { "-P" } else { "-p" }, &self.port.to_string()]);
        for option in [
            "ConnectTimeout=8",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=2",
            "ControlMaster=no",
            "ControlPath=none",
            "IdentitiesOnly=yes",
            "StrictHostKeyChecking=accept-new",
            &format!("HostKeyAlias=ropen-{}", self.identity),
            &format!("UserKnownHostsFile={}", home()?.join(".ssh/ropen_known_hosts").display()),
        ] {
            cmd.args(["-o", option]);
        }
        if let Some(key) = super::key_pair()? {
            cmd.arg("-i").arg(key);
        }
        Ok((cmd, target))
    }
}

fn host() -> String {
    env::var("ROPEN_HOST").unwrap_or_else(|_| "localhost".into())
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some((channel, _)) = &self.channel
            && !mux(channel, "cancel").is_ok_and(|o| o.status.success())
        {
            eprintln!("ropen: could not cancel the temporary tunnel");
        }
    }
}

pub fn reset(dry_run: bool) -> Result<()> {
    let mut targets = BTreeMap::new();
    listeners(false, |p, _| {
        targets.insert(p.pid, p);
    })?;
    // Outgoing reverse forwards may have no local listening socket.
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(p) = entry.file_name().to_str().and_then(|n| n.parse().ok()).and_then(process) else {
            continue;
        };
        if p.name != "ssh" {
            continue;
        }
        let Ok(bytes) = fs::read(entry.path().join("cmdline")) else { continue };
        if String::from_utf8_lossy(&bytes).split('\0').skip(1).any(|s| {
            ["-R", "-L", "-D"].iter().any(|flag| s.starts_with(flag))
                || ["RemoteForward=", "LocalForward=", "DynamicForward="].iter().any(|key| s.contains(key))
        }) {
            targets.insert(p.pid, p);
        }
    }
    if targets.is_empty() {
        println!("ropen: no SSH forwarding connections for this account");
        return Ok(());
    }
    let action = if dry_run { "would stop" } else { "stopping" };
    for p in targets.values() {
        println!("ropen: {action} forwarding SSH connection PID {} ({})", p.pid, p.name);
    }
    if dry_run {
        return Ok(());
    }
    println!("ropen: all listed SSH forwards will close, login sessions may disconnect");
    std::io::stdout().flush()?;
    let active = session();
    let mut targets: Vec<_> = targets.into_values().collect();
    targets.sort_by_key(|p| Some(p.pid) == active);
    std::thread::sleep(Duration::from_millis(500));
    for p in targets {
        if process(p.pid).as_ref() == Some(&p)
            && let Some(pid) = Pid::from_raw(p.pid as i32)
        {
            let _ = kill_process(pid, Signal::TERM);
        }
    }
    Ok(())
}
