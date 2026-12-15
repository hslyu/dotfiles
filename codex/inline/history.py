#!/usr/bin/env python3
"""Import Codex's local conversation history without moving the source homes."""

import argparse
from contextlib import closing, contextmanager, ExitStack
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import tempfile
import time
import uuid


STATE_TABLES = (
    'projects', 'project_roots', 'thread_sections', 'thread_dynamic_tools',
    'thread_spawn_edges', 'thread_attachments', 'thread_read_receipts',
    'guardian_review_feedback', 'session_model_ids',
)
BLOCK_SIZE = 1024 * 1024


@contextmanager
def locked(path, mode='a+b', flags=fcntl.LOCK_EX):
    with path.open(mode) as handle:
        deadline = time.monotonic() + 30
        while True:
            try:
                fcntl.flock(handle, flags | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if flags & fcntl.LOCK_NB or time.monotonic() >= deadline:
                    raise ValueError(f'Codex is using {path}') from None
                time.sleep(0.05)
        yield


def database(home, kind, mode='ro'):
    matches = ((int(match[1]), path) for path in home.glob(f'{kind}_*.sqlite')
               if (match := re.fullmatch(fr'{kind}_(\d+)\.sqlite', path.name)))
    _, path = max(matches, default=(0, None))
    if path is None:
        return None
    connection = sqlite3.connect(f'{path.as_uri()}?mode={mode}', uri=True, timeout=30)
    connection.row_factory = sqlite3.Row
    return connection


def compare(left, right):
    """Return which matching rollout has more bytes, or None if they diverge."""
    with left.open('rb') as left_file, right.open('rb') as right_file:
        while True:
            first, second = left_file.read(BLOCK_SIZE), right_file.read(BLOCK_SIZE)
            if first == second:
                if not first:
                    return 0
            elif first.startswith(second):
                return 1
            elif second.startswith(first):
                return -1
            else:
                return None


def rollout(home, thread):
    thread_id = thread['id']
    if str(uuid.UUID(thread_id)) != thread_id:
        raise ValueError(f'Invalid thread ID in {home}: {thread_id}')
    path = Path(thread['rollout_path']).resolve(strict=True)
    relative = path.relative_to(home)
    if relative.parts[0] not in ('sessions', 'archived_sessions') or not path.is_file():
        raise ValueError(f'Invalid rollout path: {path}')
    return path


def put_rows(connection, table, rows, *, update=False):
    rows = list(rows)
    if not rows:
        return
    columns = [f'"{column[1]}"' for column in connection.execute(f'PRAGMA table_info({table})')
               if column[1] in rows[0].keys()]
    if not columns:
        raise ValueError(f'Incompatible destination table: {table}')
    names = ', '.join(columns)
    placeholders = ', '.join('?' for _ in columns)
    conflict = 'DO NOTHING'
    if update:
        conflict = 'DO UPDATE SET ' + ', '.join(f'{name} = excluded.{name}' for name in columns if name != '"id"')
    connection.executemany(f'INSERT INTO {table} ({names}) VALUES ({placeholders}) ON CONFLICT {conflict}',
                           (tuple(row[name[1:-1]] for name in columns) for row in rows))


def names_in(home):
    index = home / 'session_index.jsonl'
    names = {}
    if index.is_file():
        with index.open('rb') as source:
            for line in source:
                try:
                    entry = json.loads(line)
                    if entry['thread_name'].strip():
                        names[entry['id']] = line.rstrip(b'\r\n') + b'\n'
                except (ValueError, TypeError, KeyError, AttributeError):
                    # Codex also skips incomplete and malformed index entries.
                    continue
    return names


def append_names(home, names):
    if not names:
        return
    with locked(home / 'session_index.jsonl.lock'):
        for thread_id in names_in(home):
            names.pop(thread_id, None)
        if names:
            with (home / 'session_index.jsonl').open('ab+') as index:
                if index.tell():
                    index.seek(-1, os.SEEK_END)
                    if index.read(1) != b'\n':
                        index.write(b'\n')
                index.writelines(names.values())
                index.flush()
                os.fsync(index.fileno())


def stage_rollout(source, staged):
    with staged.open('xb') as target:
        os.fchmod(target.fileno(), 0o600)
        for _ in range(3):
            before = source.stat()
            shutil.copyfile(source, staged)
            after = source.stat()
            if (before.st_ino, before.st_size, before.st_mtime_ns) == (after.st_ino, after.st_size, after.st_mtime_ns):
                break
        else:
            raise ValueError(f'Rollout changed while importing: {source}')
        os.fsync(target.fileno())


def choose_threads(destination, target_rows, sources):
    selected = {}
    for home, connection in sources:
        indexed = set()
        for row in connection.execute('SELECT * FROM threads'):
            thread_id = row['id']
            path = rollout(home, row)
            indexed.add(path)
            existing = selected.get(thread_id)
            target = target_rows.get(thread_id)
            old_path = existing[1] if existing else rollout(destination, target) if target else None
            order = compare(path, old_path) if old_path else 1
            if order is None:
                raise ValueError(f'Divergent copies of thread {thread_id}: {old_path} and {path}')
            if order == 1:
                selected[thread_id] = (home, path, dict(row))
        missing = next((path for path in rollout_files(home) if path.resolve() not in indexed), None)
        if missing is not None:
            raise ValueError(f'Unindexed rollout: {missing}. Open it in its original Codex home before importing.')
    return selected


def rollout_files(home):
    for directory in ('sessions', 'archived_sessions'):
        yield from (path for path in (home / directory).rglob('rollout-*')
                    if path.is_file() and path.name.endswith(('.jsonl', '.jsonl.zst')))


def thread_rows(connection):
    return {row['id']: row for row in connection.execute('SELECT * FROM threads')}


def publish_rollouts(scope, destination, lock_dir, target_rows, selected, staging):
    pending = []
    for thread_id, (home, source, row) in selected.items():
        previous = target_rows.get(thread_id)
        path = rollout(destination, previous) if previous else destination / source.relative_to(home)
        staged = staging / thread_id
        order = compare(staged, path) if path.exists() else None
        if previous and order in (-1, 0):
            continue
        if path.exists():
            writer = lock_dir / f'{thread_id}.lock'
            if writer.exists():
                scope.enter_context(locked(writer, 'r+b', fcntl.LOCK_EX | fcntl.LOCK_NB))
            order = compare(staged, path)
            if order is None or (not previous and order == -1):
                raise ValueError(f'Destination has a conflicting rollout: {path}')
            if previous and order in (-1, 0):
                continue
        if previous:
            for column in ('archived', 'archived_at', 'name', 'title', 'is_pinned',
                           'thread_section_id', 'section_position', 'section_entered_at_ms', 'project_id'):
                if column in previous.keys() and column in row:
                    row[column] = previous[column]
        row['rollout_path'] = str(path)
        pending.append((staged, path, order, row))

    for staged, path, order, _ in pending:
        if order != 0:
            path.parent.mkdir(mode=0o700, exist_ok=True, parents=True)
            if order == 1:
                os.replace(staged, path)
            else:
                os.link(staged, path)
    return [item[3] for item in pending]


def import_history(destination, homes):
    destination.mkdir(mode=0o700, exist_ok=True, parents=True)
    with ExitStack() as scope:
        sources = []
        for home in homes:
            connection = database(home, 'state')
            if connection is None:
                if next(rollout_files(home), None) is not None:
                    raise ValueError(f'Codex needs to index the existing rollouts in {home} before import')
                continue
            scope.enter_context(closing(connection))
            connection.execute('BEGIN')
            sources.append((home, connection))
        if not sources:
            return 0
        target = database(destination, 'state', 'rw')
        if target is None:
            raise ValueError(f'Open Codex once in {destination} to initialize its conversation index')
        scope.enter_context(closing(target))
        selected = choose_threads(destination, thread_rows(target), sources)
        staging = Path(scope.enter_context(tempfile.TemporaryDirectory(dir=destination, prefix='.history-import-')))
        for thread_id, (_, source, _) in selected.items():
            stage_rollout(source, staging / thread_id)

        lock_dir = destination / 'thread-writer-locks'
        lock_dir.mkdir(mode=0o700, exist_ok=True)
        scope.enter_context(locked(lock_dir / '.coordination.lock'))
        target.execute('PRAGMA foreign_keys = ON')
        with target:
            target.execute('BEGIN IMMEDIATE')
            target_rows = thread_rows(target)
            imported = publish_rollouts(scope, destination, lock_dir, target_rows, selected, staging)
            put_rows(target, 'threads', imported, update=True)
            for _, connection in sources:
                tables = {row[0] for row in connection.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
                for table in STATE_TABLES:
                    if table in tables:
                        put_rows(target, table, connection.execute(f'SELECT * FROM {table}'))
        for home, _ in sources:
            import_goals(destination, home)
        names = {thread_id: line for home, _ in sources for thread_id, line in names_in(home).items()}
        known = target_rows.keys() | {row['id'] for row in imported}
        append_names(destination, {thread_id: line for thread_id, line in names.items() if thread_id in known})
        return len(imported)


def import_goals(destination, home):
    source = database(home, 'goals')
    if source is None:
        return
    with closing(source):
        rows = list(source.execute('SELECT * FROM thread_goals'))
        if not rows:
            return
        target = database(destination, 'goals', 'rw')
        if target is None:
            raise ValueError(f'Open Codex once in {destination} to initialize its goals index')
        with closing(target), target:
            put_rows(target, 'thread_goals', rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('destination', type=Path)
    parser.add_argument('sources', nargs='*', type=Path)
    args = parser.parse_args()
    try:
        destination = args.destination.expanduser().resolve()
        sources = dict.fromkeys(home.expanduser().resolve(strict=True) for home in args.sources)
        sources.pop(destination, None)
        count = import_history(destination, sources)
        (destination / '.shared-history').touch(mode=0o600)
    except (OSError, ValueError, sqlite3.Error) as error:
        parser.exit(1, f'Codex history import: {error}\n')
    print(f'Imported {count} conversation rollouts into {destination}')


if __name__ == '__main__':
    main()
