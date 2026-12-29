//! Import local histories from consistent SQLite snapshots. Never move the source files.
use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, types::ValueRef,
};
use rustix::fs::{FlockOperation, flock};
use std::{
    cmp::Ordering,
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const RELATED: &[&str] = &[
    "projects",
    "project_roots",
    "thread_sections",
    "thread_dynamic_tools",
    "thread_spawn_edges",
    "thread_attachments",
    "thread_read_receipts",
    "guardian_review_feedback",
    "session_model_ids",
];
const LOCAL: &[&str] = &[
    "archived",
    "archived_at",
    "name",
    "title",
    "is_pinned",
    "thread_section_id",
    "section_position",
    "section_entered_at_ms",
    "project_id",
];
const TIMEOUT: Duration = Duration::from_secs(30);

fn lock(path: &Path, wait: bool) -> Result<File> {
    let file = OpenOptions::new().create(wait).read(true).write(true).mode(0o600).open(path)?;
    let start = Instant::now();
    loop {
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::WOULDBLOCK) if wait && start.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => return Err(e).with_context(|| format!("Codex is using {}", path.display())),
        }
    }
}

fn database(home: &Path, kind: &str, writable: bool) -> Result<Option<Connection>> {
    let prefix = format!("{kind}_");
    let mut candidates = Vec::new();
    for entry in fs::read_dir(home)? {
        let path = entry?.path();
        if let Some(version) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(&prefix)?.strip_suffix(".sqlite"))
            .and_then(|s| s.parse::<u32>().ok())
        {
            candidates.push((version, path));
        }
    }
    let Some((_, path)) = candidates.into_iter().max() else { return Ok(None) };
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(TIMEOUT)?;
    db.execute_batch(if writable { "PRAGMA foreign_keys=ON" } else { "BEGIN" })?;
    Ok(Some(db))
}

// A longer rollout may replace a shorter one only if all existing bytes agree.
fn compare(left: &Path, right: &Path) -> Result<Ordering> {
    let (mut a, mut b) = (File::open(left)?, File::open(right)?);
    let (x, y) = (a.metadata()?.len(), b.metadata()?.len());
    let mut remaining = x.min(y);
    let mut buf = vec![0; 2 * remaining.min(256 * 1024) as usize];
    while remaining > 0 {
        let size = remaining.min(buf.len() as u64 / 2) as usize;
        let (first, second) = buf[..size * 2].split_at_mut(size);
        a.read_exact(first)?;
        b.read_exact(second)?;
        ensure!(first == second, "Divergent rollouts: {} and {}", left.display(), right.display());
        remaining -= size as u64;
    }
    Ok(x.cmp(&y))
}

fn rollout(home: &Path, path: &str) -> Result<PathBuf> {
    let path = Path::new(path).canonicalize()?;
    let rel = path.strip_prefix(home)?;
    ensure!(
        path.is_file() && (rel.starts_with("sessions") || rel.starts_with("archived_sessions")),
        "Invalid rollout: {}",
        path.display()
    );
    Ok(path)
}

fn previous(home: &Path, db: &Connection, id: &str) -> Result<Option<PathBuf>> {
    let path: Option<String> = db
        .prepare_cached("SELECT rollout_path FROM threads WHERE id=?")?
        .query_row([id], |row| row.get(0))
        .optional()?;
    path.map(|p| rollout(home, &p)).transpose()
}

fn stage(path: &Path, copy: &Path) -> Result<()> {
    let stamp = || -> Result<_> {
        let stat = path.metadata()?;
        Ok((stat.ino(), stat.len(), stat.modified()?))
    };
    let mut dst = OpenOptions::new().create_new(true).write(true).mode(0o600).open(copy)?;
    for _ in 0..3 {
        let before = stamp()?;
        dst.rewind()?;
        dst.set_len(0)?;
        std::io::copy(&mut File::open(path)?, &mut dst)?;
        if before == stamp()? {
            dst.sync_all()?;
            return Ok(());
        }
    }
    bail!("Rollout changed while importing: {}", path.display())
}

// Match columns by name across schema versions. Keep local organization on conflicts.
fn copy_table(
    from: &Connection,
    to: &Connection,
    table: &str,
    threads: Option<&[(String, PathBuf)]>,
) -> Result<()> {
    if threads.is_some_and(|t| t.is_empty()) || !from.table_exists(None, table)? {
        return Ok(());
    }
    let filter = if threads.is_some() { " WHERE id=?" } else { "" };
    let mut select = from.prepare(&format!("SELECT * FROM {table}{filter}"))?;
    if threads.is_none() && !select.exists([])? {
        return Ok(());
    }
    let mut cols = Vec::new();
    let mut fields = Vec::new();
    let mut changes = Vec::new();
    let mut info = to.prepare_cached("SELECT name FROM pragma_table_info(?) ORDER BY cid")?;
    for name in info.query_map([table], |r| r.get::<_, String>(0))? {
        let name = name?;
        let Ok(idx) = select.column_index(&name) else { continue };
        let quoted = format!("\"{}\"", name.replace('"', "\"\""));
        if threads.is_some() && name != "id" && !LOCAL.contains(&name.as_str()) {
            changes.push(format!("{quoted}=excluded.{quoted}"));
        }
        fields.push((idx, name == "rollout_path"));
        cols.push(quoted);
    }
    ensure!(!cols.is_empty(), "Incompatible destination table: {table}");
    let conflict = if changes.is_empty() {
        "DO NOTHING".to_owned()
    } else {
        format!("(id) DO UPDATE SET {}", changes.join(","))
    };
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({}) ON CONFLICT {conflict}",
        cols.join(","),
        vec!["?"; cols.len()].join(",")
    );
    let mut insert = to.prepare_cached(&sql)?;
    let mut put = |row: &Row, path: Option<&Path>| -> Result<()> {
        for (i, &(idx, is_path)) in fields.iter().enumerate() {
            let value = match path {
                Some(p) if is_path => {
                    ValueRef::Text(p.to_str().context("Non-UTF8 rollout")?.as_bytes())
                }
                _ => row.get_ref(idx)?,
            };
            insert.raw_bind_parameter(i + 1, rusqlite::types::ToSqlOutput::Borrowed(value))?;
        }
        insert.raw_execute()?;
        Ok(())
    };
    if let Some(threads) = threads {
        for (id, path) in threads {
            let mut rows = select.query([id])?;
            put(rows.next()?.context("Missing source thread")?, Some(path))?;
        }
    } else {
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            put(row, None)?;
        }
    }
    Ok(())
}

struct Choice {
    source: usize,
    path: PathBuf,
}

type Sources = Vec<(PathBuf, Connection)>;

fn choose(home: &Path, target: &Connection, sources: &Sources) -> Result<IndexMap<String, Choice>> {
    let mut chosen = IndexMap::<String, Choice>::new();
    for (source, (dir, db)) in sources.iter().enumerate() {
        let mut indexed = HashSet::new();
        let mut stmt = db.prepare("SELECT id,rollout_path FROM threads")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            ensure!(uuid::Uuid::parse_str(&id)?.to_string() == id, "Invalid thread ID {id}");
            let path = rollout(dir, &row.get::<_, String>(1)?)?;
            indexed.insert(path.clone());
            let old = match chosen.get(&id) {
                Some(c) => Some(c.path.clone()),
                None => previous(home, target, &id)?,
            };
            if let Some(old) = old
                && !compare(&path, &old)?.is_gt()
            {
                continue;
            }
            chosen.insert(id, Choice { source, path });
        }
        check_index(dir, &indexed)?;
    }
    Ok(chosen)
}

fn check_index(home: &Path, indexed: &HashSet<PathBuf>) -> Result<()> {
    for name in ["sessions", "archived_sessions"] {
        let dir = home.join(name);
        if !dir.exists() {
            continue;
        }
        for entry in walkdir::WalkDir::new(dir) {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy();
            if name.starts_with("rollout-")
                && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
                && entry.path().is_file()
            {
                ensure!(
                    indexed.contains(&entry.path().canonicalize()?),
                    "Unindexed rollout: {}",
                    entry.path().display()
                );
            }
        }
    }
    Ok(())
}

fn names(home: &Path, mut visit: impl FnMut(&str, Vec<u8>) -> Result<bool>) -> Result<()> {
    let index = home.join("session_index.jsonl");
    if !index.is_file() {
        return Ok(());
    }
    for line in BufReader::new(File::open(index)?).split(b'\n') {
        let mut line = line?;
        let Ok(item) = serde_json::from_slice::<serde_json::Value>(&line) else { continue };
        if let Some(id) = item["id"].as_str()
            && item["thread_name"].as_str().is_some_and(|s| !s.trim().is_empty())
        {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            line.push(b'\n');
            if !visit(id, line)? {
                break;
            }
        }
    }
    Ok(())
}

fn extras(home: &Path, db: &Connection, sources: &Sources) -> Result<()> {
    let mut pending = IndexMap::<String, Vec<u8>>::new();
    let mut known = db.prepare("SELECT 1 FROM threads WHERE id=?")?;
    for (dir, _) in sources {
        if let Some(goals) = database(dir, "goals", false)?
            && goals.prepare("SELECT 1 FROM thread_goals LIMIT 1")?.exists([])?
        {
            let mut dest =
                database(home, "goals", true)?.context("Open Codex once to initialize goals")?;
            let tx = dest.transaction()?;
            copy_table(&goals, &tx, "thread_goals", None)?;
            tx.commit()?;
        }
        names(dir, |id, line| {
            if pending.contains_key(id) || known.exists([id])? {
                pending.insert(id.into(), line);
            }
            Ok(true)
        })?;
    }
    if pending.is_empty() {
        return Ok(());
    }
    let _lock = lock(&home.join("session_index.jsonl.lock"), true)?;
    let mut remaining = pending.len();
    names(home, |id, _| {
        if let Some(line) = pending.get_mut(id)
            && !line.is_empty()
        {
            line.clear();
            remaining -= 1;
        }
        Ok(remaining > 0)
    })?;
    if remaining == 0 {
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .append(true)
        .read(true)
        .create(true)
        .mode(0o600)
        .open(home.join("session_index.jsonl"))?;
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
        }
    }
    for line in pending.values() {
        file.write_all(line)?;
    }
    file.sync_all()?;
    Ok(())
}

fn import(home: &Path, sources: &Sources) -> Result<usize> {
    if sources.is_empty() {
        return Ok(0);
    }
    let mut db = database(home, "state", true)?
        .context("Open Codex once to initialize the conversation index")?;
    let choices = choose(home, &db, sources)?;
    let tmp = tempfile::Builder::new().prefix(".history-import-").tempdir_in(home)?;
    for (id, c) in &choices {
        stage(&c.path, &tmp.path().join(id))?;
    }

    let locks = home.join("thread-writer-locks");
    super::accounts::mkdir(&locks)?;
    let _gate = lock(&locks.join(".coordination.lock"), true)?;
    let mut writers = Vec::new();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut updates = vec![Vec::new(); sources.len()];
    let mut pending = Vec::new();
    for (id, c) in choices {
        let dir = &sources[c.source].0;
        let staged = tmp.path().join(&id);
        let old = previous(home, &tx, &id)?;
        let path = old.clone().unwrap_or(home.join(c.path.strip_prefix(dir)?));
        let mut replace = false;
        let exists = path.try_exists()?;
        if exists {
            let writer = locks.join(format!("{id}.lock"));
            if writer.try_exists()? {
                if old.is_some() && !compare(&staged, &path)?.is_gt() {
                    continue;
                }
                writers.push(lock(&writer, false)?);
            }
            let order = compare(&staged, &path)?;
            if old.is_some() && !order.is_gt() {
                continue;
            }
            ensure!(!order.is_lt(), "Conflicting rollout: {}", path.display());
            replace = order.is_gt();
        }
        if !exists || replace {
            pending.push((staged, path.clone(), replace));
        }
        updates[c.source].push((id, path));
    }
    for ((_, from), rows) in sources.iter().zip(&updates) {
        copy_table(from, &tx, "threads", Some(rows))?;
    }
    for (_, from) in sources {
        for table in RELATED {
            copy_table(from, &tx, table, None)?;
        }
    }
    // Publish only after validating all rows and checking all writer locks.
    for (staged, path, replace) in &pending {
        let parent = path.parent().unwrap();
        super::accounts::mkdir(parent)?;
        ensure!(parent.canonicalize()?.starts_with(home), "Rollout outside history root");
        if *replace {
            fs::rename(staged, path)?;
        } else {
            fs::hard_link(staged, path)?;
        }
    }
    tx.commit()?;
    extras(home, &db, sources)?;
    Ok(updates.iter().map(Vec::len).sum())
}

pub fn run(root: &Path, homes: Vec<(String, PathBuf)>) -> Result<()> {
    super::accounts::mkdir(root)?;
    let home = root.canonicalize()?;
    let mut sources = Vec::new();
    for (_, dir) in homes {
        let dir = dir.canonicalize()?;
        if dir == home || sources.iter().any(|(p, _)| p == &dir) {
            continue;
        }
        if let Some(db) = database(&dir, "state", false)? {
            sources.push((dir, db));
        } else {
            check_index(&dir, &HashSet::new())?;
        }
    }
    let count = import(&home, &sources)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(home.join(".shared-history"))?;
    println!("Imported {count} conversation rollouts into {}", home.display());
    Ok(())
}
