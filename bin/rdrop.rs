// WezTerm 20240203 uses SpacesOnly quoting. Never interpret paste text as shell code.
use std::{
    env, fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    time::{Duration, SystemTime},
};

const RETENTION: Duration = Duration::from_secs(7 * 86400);

fn private_dir(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != fs::metadata("/proc/self")?.uid()
    {
        return Err(io::Error::other("expected a private cache directory"));
    }
    Ok(())
}

fn pid_suffix(name: &str, prefix: &str) -> Option<u32> {
    let number = name.strip_prefix(prefix)?;
    let pid = number.parse::<u32>().ok()?;
    (pid > 0 && pid.to_string() == number).then_some(pid)
}

// The cache root also contains flat files from older receivers. Never walk
// arbitrary subdirectories or follow a symlink out of the cache.
fn clean_cache(dir: &Path, now: SystemTime, root: bool) -> io::Result<()> {
    private_dir(dir)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = match entry.metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        let expired = [meta.modified()?, meta.accessed()?]
            .into_iter()
            .all(|t| now.duration_since(t).is_ok_and(|age| age >= RETENTION));
        if meta.is_file() && expired && meta.nlink() == 1 {
            fs::remove_file(path)?;
        } else if meta.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let session = pid_suffix(&name, "session-").filter(|_| root);
            let Some(pid) = session.or_else(|| pid_suffix(&name, ".rdrop-")) else {
                continue;
            };
            if Path::new("/proc").join(pid.to_string()).try_exists()? {
                continue;
            }
            if session.is_some() {
                clean_cache(&path, now, false)?;
                if fs::read_dir(&path)?.next().is_none() {
                    fs::remove_dir(path)?;
                }
            } else if expired {
                private_dir(&path)?;
                fs::remove_dir_all(path)?;
            }
        }
    }
    Ok(())
}

fn home_dir() -> io::Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(io::ErrorKind::NotFound.into())
}

fn cleanup() -> io::Result<()> {
    let cache = home_dir()?.join(".cache/rdrop");
    if cache.try_exists()? {
        clean_cache(&cache, SystemTime::now(), true)?;
    }
    Ok(())
}

// Only the preview file below a ropen cache ID may cross a protected cache root.
fn preview_file(path: &str) -> Option<&str> {
    let (key, file) = path.split_once('/')?;
    (key.len() == 24 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(file)
}

// The terminal cannot distinguish file drops from ordinary text pastes.
// Accept custom mounts, but not system data, other users' homes or dotfiles.
fn allowed(rel: &str, user: &str) -> bool {
    let Some((root, rest)) = rel.split_once('/') else {
        return false; // Includes slash commands.
    };
    let visible = |s: &str| {
        s.split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
    };
    if root.eq_ignore_ascii_case("Users") || root == "home" {
        let Some((owner, file)) = rest.split_once('/') else {
            return false;
        };
        if owner != user || !visible(owner) {
            return false;
        }
        // Case-insensitive Mac volumes must not bypass the Library filter.
        let top = file.split_once('/').map_or(file, |(top, _)| top);
        if root == "home" && top == ".cache" {
            return file
                .strip_prefix(".cache/ropen/")
                .and_then(preview_file)
                .is_some_and(visible);
        }
        if root != "home" && top.eq_ignore_ascii_case("Library") {
            return file
                .strip_prefix("Library/Caches/ropen/")
                .and_then(preview_file)
                .is_some_and(visible);
        }
        return visible(file);
    }
    let path = rel.strip_prefix("private/").unwrap_or(rel);
    let system = [
        "etc/",
        "proc/",
        "sys/",
        "dev/",
        "boot/",
        "root/",
        "System/",
        "Library/",
        "var/root/",
        "var/lib/",
        "run/secrets/",
    ];
    visible(rel) && !system.iter().any(|prefix| path.starts_with(prefix))
}

// Decode only local file URIs. Percent escapes in ordinary filenames are literal.
fn file_uri(uri: &str) -> Option<String> {
    let mut bytes = uri.strip_prefix("file://")?.bytes();
    let mut path = Vec::with_capacity(bytes.len());
    while let Some(b) = bytes.next() {
        path.push(if b == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            b
        });
    }
    String::from_utf8(path).ok()
}

// WezTerm SpacesOnly escapes spaces and leaves all other bytes literal.
// Some terminals instead enclose each complete path in quotes.
fn take_path(input: &str) -> Option<(String, &str)> {
    if input.starts_with(['\'', '"']) {
        let quote = input.chars().next()?;
        let (first, mut rest) = input[1..].split_once(quote)?;
        let mut name = first.to_owned();
        // Single quotes inside a shell-quoted filename use the sequence '\''.
        if quote == '\'' {
            while let Some(tail) = rest.strip_prefix("\\''") {
                let (part, next) = tail.split_once(quote)?;
                name.push(quote);
                name.push_str(part);
                rest = next;
            }
        }
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        return Some((name, rest));
    }
    let end = input
        .match_indices(' ')
        .find(|(i, _)| !input[..*i].ends_with('\\'))
        .map_or(input.len(), |(i, _)| i);
    let (word, rest) = input.split_at(end);
    let name = if word.starts_with("file:///") {
        file_uri(word)?
    } else {
        word.replace("\\ ", " ")
    };
    Some((name, rest))
}

// A file-manager URI identifies a client file even when the server has
// the same pathname. Decode once and never split a clipboard item into words.
fn clipboard_file(uri: &str) -> Option<PathBuf> {
    if uri.len() > 65536 || !uri.starts_with("file:///") || uri.chars().any(char::is_whitespace) {
        return None;
    }
    let name = file_uri(uri)?;
    let rel = name.strip_prefix('/')?;
    let user = env::var("ROPEN_USER").or_else(|_| env::var("USER")).ok()?;
    (!name.chars().any(char::is_control) && allowed(rel, &user)).then(|| PathBuf::from(rel))
}

fn paths(mut text: &str) -> Option<Vec<PathBuf>> {
    if text.is_empty() || text.len() > 65536 {
        return None;
    }
    let user = env::var("ROPEN_USER").or_else(|_| env::var("USER")).ok()?;
    let mut files = Vec::new();
    while !text.is_empty() {
        let (name, rest) = take_path(text)?;
        let rel = name.strip_prefix('/')?;
        if files.len() >= 128
            || name.chars().any(char::is_control)
            || !allowed(rel, &user)
            || Path::new(&name).try_exists().ok()?
        {
            return None;
        }
        files.push(PathBuf::from(rel));
        text = rest.trim_start_matches(' ');
    }
    Some(files)
}

fn receive(files: &[PathBuf], codex: bool) -> io::Result<()> {
    let home = home_dir()?;
    let mut dir = PathBuf::from(".");
    if codex {
        dir = home.join(".cache/rdrop");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)?;
        private_dir(&dir)?;
        // Retain on-drop cleanup on hosts without a user timer.
        if let Err(error) = clean_cache(&dir, SystemTime::now(), true) {
            eprintln!("rdrop: cleanup: {error}");
        }
        if let Some(pid) = env::var("RDROP_CODEX_PID")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|pid| *pid > 0)
        {
            dir.push(format!("session-{pid}"));
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&dir)?;
            private_dir(&dir)?;
        }
    }
    let stage = dir.join(format!(".rdrop-{}", process::id()));
    fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let result = (|| {
        let status = Command::new(home.join(".local/bin/rscp"))
            .arg("--drop-batch")
            .args(files)
            .current_dir(&stage)
            .stdin(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other("SSH transfer failed"));
        }
        if !files
            .iter()
            .all(|p| stage.join(p).symlink_metadata().is_ok_and(|m| m.is_file()))
        {
            return Err(io::Error::other("drop regular files only"));
        }
        // Both paths are on the destination filesystem. A hard link publishes
        // the complete file in one operation and never overwrites a race winner.
        for file in files {
            let name = file.file_name().unwrap();
            let source = stage.join(file);
            let mut dest = dir.join(name);
            for n in 2.. {
                match fs::hard_link(&source, &dest) {
                    Ok(()) => break,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        let name = name.to_string_lossy();
                        let (stem, ext) = name.split_at(name.rfind('.').unwrap_or(name.len()));
                        dest = dir.join(format!("{stem} ({n}){ext}"));
                    }
                    Err(e) => return Err(e),
                }
            }
            if codex {
                println!("{}", dest.display());
            } else if files.len() == 1 {
                println!("Received {}", dest.file_name().unwrap().to_string_lossy());
            }
        }
        if !codex && files.len() > 1 {
            println!("Received {} files", files.len());
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(stage);
    result
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if args == ["--cleanup"] {
        if let Err(error) = cleanup() {
            eprintln!("rdrop: cleanup: {error}");
            process::exit(1);
        }
        return;
    }
    let (codex, files) = match args.as_slice() {
        [text] => (false, paths(text)),
        [mode, text] if mode == "--codex" => (true, paths(text)),
        [mode, uri] if mode == "--clipboard-file" => {
            (true, clipboard_file(uri).map(|file| vec![file]))
        }
        _ => process::exit(2),
    };
    let Some(files) = files else {
        process::exit(2);
    };
    if let Err(error) = receive(&files, codex) {
        eprintln!("rdrop: {error}");
        process::exit(1);
    }
}

#[test]
fn expire_only_idle_drop_files() -> io::Result<()> {
    use std::os::unix::fs::symlink;
    let dir = env::temp_dir().join(format!("rdrop-test-{}", process::id()));
    let mkdir = |path: &Path| fs::DirBuilder::new().mode(0o700).create(path);
    mkdir(&dir)?;
    let session = dir.join("session-4294967295");
    let live = dir.join(format!("session-{}", process::id()));
    let partial = dir.join(".rdrop-4294967295");
    let outside = dir.join("unrelated");
    for sub in [&session, &live, &partial, &outside] {
        mkdir(sub)?;
        fs::write(sub.join("old"), b"image")?;
    }
    symlink(&outside, dir.join("session-4294967294"))?;
    symlink(outside.join("old"), dir.join("link"))?;
    fs::write(dir.join("old.pdf"), b"document")?;
    let now = SystemTime::now() + RETENTION + Duration::from_secs(10);
    fs::File::create(dir.join("edited"))?.set_modified(now)?;
    fs::File::create(dir.join("read"))?.set_times(fs::FileTimes::new().set_accessed(now))?;
    clean_cache(&dir, now, true)?;
    assert!(!dir.join("old.pdf").exists());
    assert!(!session.exists());
    assert!(!partial.exists());
    assert!(live.join("old").exists());
    assert!(outside.join("old").exists());
    assert!(dir.join("link").is_symlink());
    assert!(dir.join("edited").exists());
    assert!(dir.join("read").exists());
    assert!(clean_cache(&dir.join("session-4294967294"), now, true).is_err());
    fs::remove_dir_all(dir)
}

#[test]
fn ropen_preview_drops() {
    let user = env::var("ROPEN_USER")
        .or_else(|_| env::var("USER"))
        .unwrap();
    let library = format!("/Users/{user}/Library");
    let root = format!("{library}/Caches/ropen");
    let key = "0123456789abcdef01234567";
    let preview = format!("{root}/{key}/folder/photo\\ 1.jpg");
    assert!(paths(&format!("{root}/{key}/preview.png")).is_some());
    assert_eq!(
        paths(&preview).unwrap()[0].file_name().unwrap(),
        "photo 1.jpg"
    );
    for invalid in [
        format!("{library}/Mail/photo.jpg"),
        format!("/Users/{user}/library/Mail/photo.jpg"),
        format!("/Users/{user}/LIBRARY/Caches/other/{key}/photo.jpg"),
        format!("{library}/Caches/other/{key}/photo.jpg"),
        format!("{root}/photo.jpg"),
        format!("{root}/short/photo.jpg"),
        format!("{root}/{key}0/photo.jpg"),
        format!("{root}/z123456789abcdef01234567/photo.jpg"),
        format!("{root}/{key}/.ropen-cache"),
        format!("{root}/{key}/../photo.jpg"),
        format!("{root}/{key}//photo.jpg"),
        format!("/Users/{user}-other/Library/Caches/ropen/{key}/photo.jpg"),
        format!("{preview} {library}/Mail/photo.jpg"),
    ] {
        assert!(paths(&invalid).is_none(), "{invalid}");
    }
}

#[test]
fn wezterm_paths() {
    let mac = "/var/folders/dy/abc/T/TemporaryItems/NSIRD_example";
    let name = "Screen Shot at 9.59 AM 한글 ['*] $.png";
    let paste = format!("{mac}/{} /Volumes/Disk/b.txt", name.replace(' ', "\\ "));
    let files = paths(&paste).unwrap();
    assert_eq!(files[0].file_name().unwrap(), name);
    assert_eq!(files[1], Path::new("Volumes/Disk/b.txt"));
    for invalid in [
        "/etc/passwd",
        "/Volumes/a/../b",
        "/Volumes/a/.env",
        "/Volumes/a/one two",
        "/Volumes/a/a\nb",
        "/Volumes/file /etc/hosts",
    ] {
        assert!(paths(invalid).is_none(), "{invalid}");
    }
}

#[test]
fn unix_drops() {
    let user = env::var("ROPEN_USER")
        .or_else(|_| env::var("USER"))
        .unwrap();
    let home = format!("/home/{user}");
    let preview = format!("{home}/.cache/ropen/0123456789abcdef01234567/a.pdf");
    let files = paths(&format!(
        r#"{home}/Pictures/화면\ 캡처.png '/mnt/project A/raw.binary' "/scratch/results/final output" file:///data/a%20b%23%25 {preview} "#
    )).unwrap();
    assert_eq!(files.len(), 5);
    assert_eq!(
        paths(r"'/tmp/it'\''s here' ").unwrap()[0],
        Path::new("tmp/it's here")
    );
    assert_eq!(
        files[0],
        Path::new(&format!("home/{user}/Pictures/화면 캡처.png"))
    );
    assert_eq!(files[1], Path::new("mnt/project A/raw.binary"));
    assert_eq!(files[2], Path::new("scratch/results/final output"));
    assert_eq!(files[3], Path::new("data/a b#%"));
    assert_eq!(files[4], Path::new(&preview[1..]));
    assert!(paths(&format!("{home}/.ssh/id_ed25519")).is_none());
    assert!(paths(&format!("{home}/.cache/ropen/bad/a")).is_none());
    assert!(paths(&format!("{home}-other/Pictures/a")).is_none());
    assert!(paths(&format!(
        "{home}/.cache/ropen/0123456789abcdef01234567/../bad"
    ))
    .is_none());
    for invalid in [
        "",
        "/status",
        "/review /tmp/query",
        "/proc/self/environ",
        "/private/etc/shadow",
        "/users/other/library/Mail/secret",
        "/run/secrets/key",
        "/dev/zero",
        "/scratch/.git/key",
        "/scratch//file",
        "/scratch/../file",
        "'/scratch/open",
        "'/scratch/a'junk",
        "file://other/tmp/a",
        "file:///tmp/x%00y",
        "file:///tmp/a%0Ab",
        "file:///tmp/%2e%2e/etc/passwd",
        "file:///tmp/%xy",
        "file:///tmp/%ff",
        "/tmp/a /etc/hosts",
    ] {
        assert!(paths(invalid).is_none(), "{invalid:?}");
    }
    assert!(paths(&"/scratch/drop.bin ".repeat(128)).is_some());
    assert!(paths(&"/scratch/drop.bin ".repeat(129)).is_none());
    assert!(paths(&format!("/scratch/{}", "x".repeat(65536))).is_none());
    assert!(paths(env::current_exe().unwrap().to_str().unwrap()).is_none());
}
