// WezTerm 20240203 uses SpacesOnly quoting. Never interpret paste text as shell code.
use std::{
    env, fs, io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    time::Duration,
};

// ropen uses the first 24 lowercase hex digits of its cache key. A preview
// may be in a subdirectory, so check the full path's components in paths().
fn allowed_home_path(relative: &str) -> bool {
    // Mac volumes normally ignore case. Do not let "library" bypass the filter.
    let root = relative.split_once('/').map_or(relative, |(root, _)| root);
    if !root.eq_ignore_ascii_case("Library") {
        return true;
    }
    let Some((key, file)) = relative
        .strip_prefix("Library/Caches/ropen/")
        .and_then(|path| path.split_once('/'))
    else {
        return false;
    };
    !file.is_empty()
        && key.len() == 24
        && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn paths(text: &str) -> Option<Vec<PathBuf>> {
    if text.len() > 65536 || text.chars().any(char::is_control) {
        return None;
    }
    let user = env::var("ROPEN_USER").or_else(|_| env::var("USER")).ok()?;
    let home = format!("/Users/{user}/");
    // SpacesOnly escapes spaces and leaves every other byte literal. A NUL
    // placeholder is unambiguous because we reject control characters first.
    let words = text.replace("\\ ", "\0");
    let mut files = Vec::new();
    for word in words.split(' ') {
        let name = word.replace('\0', " ");
        let rel = name.strip_prefix('/')?;
        let tmp = rel.strip_prefix("private/").unwrap_or(rel);
        let allowed = name.strip_prefix(&home).is_some_and(allowed_home_path)
            || rel.starts_with("Volumes/")
            || (tmp.starts_with("var/folders/") && tmp.contains("/T/TemporaryItems/NSIRD_"));
        if !allowed
            || files.len() >= 128
            || rel.split('/').any(|s| s.is_empty() || s.starts_with('.'))
            || Path::new(&name).try_exists().ok()?
        {
            return None;
        }
        files.push(PathBuf::from(rel));
    }
    Some(files)
}

fn receive(files: &[PathBuf], codex: bool) -> io::Result<()> {
    let home = PathBuf::from(env::var_os("HOME").ok_or(io::ErrorKind::NotFound)?);
    let mut dir = PathBuf::from(".");
    if codex {
        dir = home.join(".cache/rdrop");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)?;
        if !dir.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("expected a private cache directory"));
        }
        for entry in fs::read_dir(&dir)?.flatten() {
            if entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(7 * 86400))
            {
                let _ = fs::remove_file(entry.path());
            }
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
            return Err(io::Error::other("Mac transfer failed"));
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
    let (codex, text) = match args.as_slice() {
        [text] => (false, text),
        [mode, text] if mode == "--codex" => (true, text),
        _ => process::exit(2),
    };
    let Some(files) = paths(text) else {
        process::exit(2);
    };
    if let Err(error) = receive(&files, codex) {
        eprintln!("rdrop: {error}");
        process::exit(1);
    }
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
        "/home/me/file",
        "/Volumes/a/../b",
        "/Volumes/a/.env",
        "/Volumes/a/one two",
        "/Volumes/a/a\nb",
        "/Volumes/file /etc/hosts",
    ] {
        assert!(paths(invalid).is_none(), "{invalid}");
    }
}
