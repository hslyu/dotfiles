//! Verify the dashboard in a fresh window, leaving open editors untouched.
use std::{
    env, io,
    process::{self, Command, Stdio},
    thread::sleep,
    time::Duration,
};

fn windows(profile: &str) -> io::Result<Vec<(String, String)>> {
    let out = Command::new("xwininfo").args(["-root", "-tree"]).output()?;
    if !out.status.success() {
        return Err(io::Error::other("xwininfo failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains(profile))
        .filter_map(|line| {
            let (id, rest) = line.trim_start().split_once(" \"")?;
            let (title, _) = rest.split_once("\":")?;
            id.starts_with("0x").then(|| (id.to_owned(), title.to_owned()))
        })
        .collect())
}

fn main() -> io::Result<()> {
    let home = env::home_dir().ok_or_else(|| io::Error::other("Missing home directory"))?;
    let session = Command::new(home.join(".local/bin/overleaf-view"))
        .arg("--session")
        .stderr(Stdio::inherit())
        .output()?;
    if !session.status.success() {
        process::exit(session.status.code().unwrap_or(1));
    }
    let display = env::var("OVERLEAF_DISPLAY_NUM").unwrap_or_else(|_| "168".into());
    let display = display.parse::<u16>().map_err(io::Error::other)?;
    let auth = format!("{}/Xauthority", String::from_utf8_lossy(&session.stdout).trim());
    env::set_var("DISPLAY", format!(":{display}"));
    env::set_var("XAUTHORITY", &auth);
    println!("export DISPLAY=:{display} XAUTHORITY='{}'", auth.replace('\'', "'\\''"));

    let profile = home.join(".local/share/overleaf-browser");
    let profile = profile.to_string_lossy();
    let existing = windows(&profile)?;
    if !existing.is_empty() {
        let status = Command::new("timeout")
            .args([
                "15",
                "google-chrome",
                &format!("--user-data-dir={profile}"),
                "--new-window",
                "https://www.overleaf.com/project",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other("Failed to open the dashboard"));
        }
    }
    for _ in 0..60 {
        for (id, title) in windows(&profile)? {
            if existing.iter().any(|(old, _)| *old == id) {
                continue;
            }
            if title.starts_with("Your projects - Overleaf") {
                println!("Authenticated. Overleaf dashboard window {id}");
                return Ok(());
            }
            if title.starts_with("Log in to Overleaf") {
                return Err(io::Error::other("Overleaf requires sign-in."));
            }
        }
        sleep(Duration::from_millis(250));
    }
    Err(io::Error::other("Could not confirm Overleaf access. Check the new window's title."))
}
