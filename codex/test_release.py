"""Run with python3 codex/test_release.py. No network or installed account required."""
import json
import os
import sqlite3
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import repair
import update
from inline import history
from inline import patch as inline


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / 'app').mkdir()
        self.sidebar = self.root / 'app/sidebar.rs'
        self.motion = self.root / 'app/pane_motion.rs'

    def test_release_profile(self):
        edits = []
        inline.patch_build_profile(lambda *args: edits.append(args))
        (manifest, marker, replacement), = edits
        self.assertEqual(manifest, '../../Cargo.toml')
        self.assertTrue(replacement.endswith(marker))
        self.assertIn(f'[profile.{update.BUILD_PROFILE}]', replacement)
        self.assertIn('inherits = "release"', replacement)
        self.assertIn('opt-level = 3', replacement)
        self.assertIn('strip = "symbols"', replacement)

    def test_cache_separates_build_profiles(self):
        revision = update.fingerprint()
        with patch.object(update, 'BUILD_PROFILE', 'dev-small'):
            self.assertNotEqual(update.fingerprint(), revision)

    def test_cached_lookup_checks_manifest_and_host_without_launching_node(self):
        package = self.root / 'npm'
        (package / 'bin').mkdir(parents=True)
        native = package / 'bin/codex.js'
        native.touch(mode=0o755)
        manifest = package / 'package.json'
        manifest.write_text(json.dumps(dict(name='@openai/codex', version='0.180.0')))
        release = self.root / 'release'
        (release / 'bin').mkdir(parents=True)
        binary = release / 'bin/codex'
        binary.touch(mode=0o755)
        host = release / 'bin' / update.HOST_BINARY
        host.touch(mode=0o755)
        (release / 'codex-package.json').write_text('{"version":"0.180.0"}')
        link = self.root / 'active/codex-0.180.0'
        update.atomic_link(binary, link)
        with patch.object(update, 'CACHE', self.root), patch.object(subprocess, 'run') as run:
            self.assertEqual(update.prepare(native, cached_only=True), binary)
            host.unlink()
            self.assertIsNone(update.prepare(native, cached_only=True))
            manifest.write_text('{"name":"@openai/codex","version":"../other"}')
            with self.assertRaisesRegex(RuntimeError, 'Invalid Codex package'):
                update.prepare(native, cached_only=True)
            run.assert_not_called()

    def test_model_navigation_is_part_of_the_build(self):
        files = {name: (update.HERE / name).read_bytes() for name in update.PATCH_FILES}
        files['model_steps.rs'] += b'\n'
        self.assertNotEqual(update.fingerprint(files), update.fingerprint())

    def test_failed_build_keeps_installed_helpers_and_restores_launcher(self):
        launcher = self.root / 'share/codex-inline/launcher'
        launcher.parent.mkdir(parents=True)
        launcher.touch(mode=0o755)
        with patch.object(update, 'CACHE', self.root), \
                patch.object(update, 'build_launcher'), patch.object(update, 'find_native'), \
                patch.object(update, 'prepare', side_effect=RuntimeError('failed build')), \
                patch.object(update, 'install') as install:
            with self.assertRaisesRegex(RuntimeError, 'failed build'):
                update.update(self.root, no_upgrade=True)
        install.assert_not_called()
        self.assertEqual((self.root / 'bin/codex').resolve(), launcher)

    def test_staged_upgrade_does_not_replace_live_npm_on_build_failure(self):
        current = self.root / 'active/current'
        update.atomic_link(Path('codex-0.179.0'), current)
        with patch.object(update, 'CACHE', self.root), patch.object(update, 'build_launcher'), \
                patch.object(update, 'npm_command', return_value='npm'), patch.object(update, 'run') as npm, \
                patch.object(update, 'find_native') as find, patch.object(update, 'install') as install, \
                patch.object(update, 'prepare', side_effect=RuntimeError('build failed')):
            with self.assertRaisesRegex(RuntimeError, 'build failed'):
                update.update(self.root)
        npm.assert_called_once()
        staged = Path(npm.call_args.args[0][-1])
        self.assertNotEqual(staged, self.root)
        find.assert_called_once_with(staged)
        install.assert_not_called()
        self.assertFalse(staged.exists())
        self.assertEqual(current.readlink(), Path('codex-0.179.0'))

    def test_package_promotion_rolls_back_failed_activation(self):
        staged = self.root / 'stage'
        relative = 'lib/node_modules/@openai/codex'
        for base, version in [(self.root, 'old'), (staged, 'new')]:
            package = base / relative
            (package / 'bin').mkdir(parents=True)
            (package / 'bin/codex.js').touch(mode=0o755)
            (package / 'package.json').write_text(json.dumps({'name': '@openai/codex', 'version': version}))
        manifest = self.root / relative / 'package.json'
        with patch.object(update, 'native_runtime', return_value=staged / relative / 'vendor'):
            with self.assertRaisesRegex(RuntimeError, 'activation'):
                with update.promote_package(self.root, staged, 'new'):
                    self.assertEqual(json.loads(manifest.read_text())['version'], 'new')
                    raise RuntimeError('activation')
            self.assertEqual(json.loads(manifest.read_text())['version'], 'old')
            with update.promote_package(self.root, staged, 'new'):
                pass
            self.assertEqual(json.loads(manifest.read_text())['version'], 'new')

    def test_launchers_only_skips_runtime_build(self):
        with patch.object(update, 'CACHE', self.root), \
                patch.object(update, 'build_launcher'), patch.object(update, 'find_native'), \
                patch.object(update, 'prepare') as prepare, patch.object(update, 'install') as install:
            update.update(self.root, launchers_only=True)
        prepare.assert_not_called()
        install.assert_called_once()

    def test_build_uses_matching_binary(self):
        def build_step(args, **options):
            if args[0] == 'cargo' and args[2] == 'test':
                env = options['env']
                self.assertFalse(any(k.startswith(('CODEX_', 'OPENAI_')) for k in env))
                self.assertNotEqual(Path(env['HOME']), Path.home())
                self.assertIn('app::tests::side_chat_policy_tests::', args)
                print('test result: ok. 160 passed', file=options['stdout'], flush=True)

        with patch.object(update, 'CACHE', self.root), \
                patch.object(update, 'toolchain', return_value='stable'), \
                patch.object(update, 'run', side_effect=build_step) as run, \
                patch.dict(os.environ, CODEX_SQLITE_HOME='fixture', OPENAI_API_KEY='fixture'):
            result, repair = update.build('0.177.4', 'fixture', {})
        self.assertIsNone(repair)
        self.assertEqual(run.call_args.args[0][2], 'test')
        args = run.call_args_list[-2].args[0]
        self.assertEqual(args[args.index('--profile') + 1], update.BUILD_PROFILE)
        self.assertEqual(result, self.root / 'target' / update.BUILD_PROFILE / 'codex')

    def test_dispatch_failure_leaves_original_source(self):
        name = 'app/event_dispatch.rs'
        (self.root / name).write_text('upstream')
        sources = inline.SourcePatch(self.root)
        with patch.object(subprocess, 'run', return_value=subprocess.CompletedProcess([], 1, 'partial')):
            with self.assertRaisesRegex(RuntimeError, 'document dispatch'):
                inline.patch_dispatch(sources, 'codex-dispatch')
        self.assertEqual(sources.current(name), 'upstream')

    def test_legacy_sidebar(self):
        self.sidebar.touch()
        inline.patch_ssh_sidebar(self.root, lambda *_: self.fail('no motion to patch'))

    def test_animation_guard_preserves_local_preference(self):
        self.motion.touch()
        self.sidebar.write_text(
            'let animate = allowed\n        && area.width >= side_pane::MIN_SPLIT_WIDTH'
            '\n        && app.local_settings.tui.animations\n        && app.pane_resize.is_none();'
        )
        before = self.sidebar.read_text()

        def apply(name, old, new):
            self.assertEqual(before.count(old), 1)
            (self.root / name).write_text(before.replace(old, new))

        inline.patch_ssh_sidebar(self.root, apply)
        guard = '\n        && !crate::terminal_capabilities::is_ssh_session()'
        after = self.sidebar.read_text()
        self.assertEqual(after.count(guard), 1)
        self.assertEqual(after.replace(guard, ''), before)


class RepairTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.edit = dict(file='tui/src/app.rs', before='fn old()', after='fn current()')
        self.steps = []

    def test_patch_repair_cannot_change_python_or_file_targets(self):
        snapshot = self.root / 'patch.py'
        original = "change('app.rs', 'let old = 1;', 'let new = 1;')\n"
        snapshot.write_text(original)
        for before, after in [('app.rs', '../outside.rs'), ('change(', 'other('),
                              ("'let old = 1;'", "run('unexpected')"),
                              ('1;\')', "1;')\npass")]:
            edit = dict(file='patch.py', before=before, after=after)
            with self.subTest(after=after), self.assertRaises(ValueError):
                repair.apply_edits(self.root, [edit], patch_file=snapshot)
            self.assertEqual(snapshot.read_text(), original)
        edit = dict(file='patch.py', before='let old', after='let current')
        repair.apply_edits(self.root, [edit], patch_file=snapshot)
        self.assertEqual(snapshot.read_text(), original.replace('let old', 'let current'))

    def test_patch_repair_updates_both_match_and_insert_in_snapshot(self):
        source = self.root / 'source'
        (source / 'codex-rs').mkdir(parents=True)
        snapshot = self.root / 'patch.py'
        old = "change('app/event_dispatch.rs', 'Doc { id }', 'Drop => {}, Doc { id }')"
        new = old.replace('Doc { id }', 'Doc { id, origin }')
        snapshot.write_text(old)
        edit = dict(file='patch.py', before=old, after=new)

        def reply(args, **kwargs):
            output = args[args.index('--output-last-message') + 1]
            output.write_text(json.dumps(dict(diagnosis='added field', edits=[edit])))

        with (self.root / 'log').open('w') as log, patch.object(subprocess, 'run', side_effect=reply):
            log.write('RuntimeError: Incompatible Codex source: app/event_dispatch.rs')
            result = repair.attempt('npm-native', source, 'patch', log)
            self.assertEqual(result['edits'], [edit])
            self.assertEqual(snapshot.read_text(), new)
            log.write('\nerror[E0425]: unknown name\n  --> tui/src/app.rs:3:1')
            with self.assertRaisesRegex(ValueError, 'Invalid repair path'):
                repair.attempt('npm-native', source, 'compile', log)

    def test_malformed_edit_cannot_partially_modify_sources(self):
        file = self.root / self.edit['file']
        file.parent.mkdir(parents=True)
        file.write_text('fn old() {}')
        file.with_name('link.rs').symlink_to(file)
        for name in ('../outside.rs', 'tui/src/link.rs', 'tui/src/tests.rs', '/tmp/x.rs', 'patch.py'):
            with self.subTest(name=name), self.assertRaises(ValueError):
                repair.apply_edits(self.root, [self.edit, dict(self.edit, file=name)])
            self.assertEqual(file.read_text(), 'fn old() {}')
        file.write_text('fn old() {} fn old() {}')
        with self.assertRaises(ValueError):
            repair.apply_edits(self.root, [self.edit])

    def simulate(self, failure, *, passed=1):
        def run(args, **options):
            log = options['stdout']
            if args[0] == 'git':
                file = Path(args[-1]) / 'codex-rs' / self.edit['file']
                file.parent.mkdir(parents=True)
                file.write_text('fn old() {}')
                return
            if args[0] == 'npm-native':
                self.steps.append('repair')
                self.assertEqual(args[1], 'exec')
                self.assertEqual(args[args.index('--sandbox') + 1], 'read-only')
                self.assertIn('Karpathy', options['input'])
                reply = args[args.index('--output-last-message') + 1]
                reply.write_text(json.dumps(dict(diagnosis='renamed', edits=[self.edit])))
                return
            step = args[2] if args[0] == 'cargo' else 'patch'
            self.steps.append(step)
            if step == 'test':
                print(f'test result: ok. {passed} passed', file=log, flush=True)
                return
            source = (options['cwd'] / self.edit['file']).read_text()
            if step == failure and ('old' in source or passed < 0):
                print('RuntimeError: Incompatible Codex source: app.rs' if step == 'patch'
                      else 'error[E0425]: name changed\n  --> tui/src/app.rs:3:1', file=log, flush=True)
                raise subprocess.CalledProcessError(1, args)

        with patch.object(update, 'CACHE', self.root), patch.object(update, 'toolchain', return_value='stable'), \
                patch.object(subprocess, 'run', side_effect=run):
            return update.build('0.179.0', 'fixture', {}, native='npm-native')

    def test_native_repairs_only_failed_stage_before_tests(self):
        with patch.dict(os.environ, CODEX_INLINE_AUTO_REPAIR='1'):
            for step in ('patch', 'build'):
                self.steps.clear()
                _, receipt = self.simulate(step)
                self.assertEqual(receipt['edits'], [self.edit])
                expected = ['patch', 'build', 'test']
                index = expected.index(step)
                expected[index:index] = [step, 'repair']
                self.assertEqual(self.steps, expected)

    def test_disabled_repair_and_failed_retry_stop_without_looping(self):
        for enabled, calls in [('0', ['patch']), ('1', ['patch', 'repair', 'patch'])]:
            self.steps.clear()
            with patch.dict(os.environ, CODEX_INLINE_AUTO_REPAIR=enabled), self.assertRaises(RuntimeError):
                self.simulate('patch', passed=-1)
            self.assertEqual(self.steps, calls)

    def test_zero_regression_tests_blocks_activation(self):
        with patch.dict(os.environ, CODEX_INLINE_AUTO_REPAIR='1'), self.assertRaises(RuntimeError):
            self.simulate('build', passed=0)
        self.assertEqual(self.steps[-1], 'test')

    def test_network_failures_do_not_contact_model(self):
        with (self.root / 'log').open('w') as log, patch.object(subprocess, 'run') as run:
            log.write('error: failed to download dependencies')
            self.assertIsNone(repair.attempt('npm-native', self.root, 'compile', log))
            run.assert_not_called()


class HistoryTests(unittest.TestCase):
    def test_title_import_stops_after_all_local_titles_are_found(self):
        def titles():
            yield 'a', b'local'
            self.fail('scanned beyond the last requested id')

        with tempfile.TemporaryDirectory() as folder, patch.object(history, 'names_in', return_value=titles()):
            home = Path(folder)
            history.append_names(home, {'a': b'other'})
            self.assertFalse((home / 'session_index.jsonl').exists())

    def test_streaming_copy_preserves_destination_on_conflict(self):
        db = sqlite3.connect(':memory:')
        self.addCleanup(db.close)
        db.execute('CREATE TABLE tools (id INTEGER PRIMARY KEY, name TEXT)')

        def rows():
            yield {'name': 'first', 'id': 1, 'extra': 0}
            self.assertEqual(db.execute('SELECT * FROM tools').fetchone(), (1, 'first'))
            yield {'name': 'second', 'id': 1, 'extra': 1}

        history.put_rows(db, 'tools', rows())
        self.assertEqual(db.execute('SELECT * FROM tools').fetchall(), [(1, 'first')])

    def test_import_keeps_local_title_and_refuses_divergent_rollouts(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        source, target = root / 'source', root / 'target'
        thread = '00000000-0000-4000-8000-000000000001'
        relative = Path('sessions/rollout-test.jsonl')
        for home, text in ((source, 'one\ntwo\n'), (target, 'one\n')):
            path = home / relative
            path.parent.mkdir(parents=True)
            path.write_text(text)
            db = sqlite3.connect(home / 'state_1.sqlite')
            self.addCleanup(db.close)
            with db:
                db.execute('CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT)')
                db.execute('INSERT INTO threads VALUES (?, ?, ?)', (thread, str(path), home.name))
        name = '{"id":"' + thread + '","thread_name":"first"}\n'
        (source / 'session_index.jsonl').write_text(
            name.replace('first', 'old') + name + '{"id":"missing","thread_name":"other"}\n' + 'invalid'
        )
        self.assertEqual(history.import_history(target, [source]), 1)
        self.assertEqual(history.import_history(target, [source]), 0)
        self.assertEqual((target / 'session_index.jsonl').read_text(), name)
        self.assertEqual(db.execute('SELECT title FROM threads').fetchone(), ('target',))
        (source / relative).write_text('different\n')
        with self.assertRaisesRegex(ValueError, 'Divergent'):
            history.import_history(target, [source])
        self.assertEqual((target / relative).read_text(), 'one\ntwo\n')

    def test_goals_copy_handles_empty_source_and_repeated_import(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        source = Path(directory.name)
        target = source / 'target'
        target.mkdir()
        db = sqlite3.connect(source / 'goals_1.sqlite')
        self.addCleanup(db.close)
        db.execute('CREATE TABLE thread_goals (id INTEGER PRIMARY KEY, goal TEXT)')
        history.import_goals(target, source)
        with db:
            db.execute("INSERT INTO thread_goals VALUES (1, 'a'), (2, 'b')")
        dest = sqlite3.connect(target / 'goals_1.sqlite')
        self.addCleanup(dest.close)
        dest.execute('CREATE TABLE thread_goals (id INTEGER PRIMARY KEY, goal TEXT)')
        history.import_goals(target, source)
        history.import_goals(target, source)
        self.assertEqual(dest.execute('SELECT * FROM thread_goals ORDER BY id').fetchall(), [(1, 'a'), (2, 'b')])


class InlineCompatibilityTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / "bottom_pane").mkdir()

    def test_validation_precedes_writes(self):
        path = self.root / "example.rs"
        path.write_text("first then second")
        sources = inline.SourcePatch(self.root)
        sources.change(path.name, "first", "second")
        self.assertEqual(sources.source(path.name), "first then second")
        self.assertEqual(sources.current(path.name), "second then second")
        for marker, reason in [("absent", "missing"), ("second", "ambiguous")]:
            with self.assertRaisesRegex(RuntimeError, f"example.rs: {reason}"):
                sources.change(path.name, marker, "unexpected")
        self.assertEqual(path.read_text(), "first then second")

    def test_startup_constructor_ends_before_daemon_discovery(self):
        name = "startup_orchestration.rs"
        connection = "    let implicit_connection = test_connection();\n"
        for recent in (False, True):
            with self.subTest(recent=recent):
                src = (
                    "pub(super) async fn run_main_inner() {\n"
                    "    let (sandbox_mode, approval_policy) = if cli.dangerously_bypass_approvals_and_sandbox {\n"
                    + (connection if recent else "")
                    + "    let session_action = if cli.fork_picker { fork() } else { resume() };\n"
                    "    // Local-daemon discovery\n"
                    "    let presentation = startup_presentation::load(\n"
                    + ("        motion_ready,\n" if recent else "")
                    + "    ).await?;\n"
                    "    let (initialized_terminal, terminal_restore_guard) = init();\n"
                    "    // Snapshot the backend size\n"
                    "    let startup_presentation::StartupPresentation { mut screen, } = presentation;\n"
                    "    screen.use_alt_screen = true;\n"
                    "    let mut startup_draft = startup_draft::StartupDraft::new(\n"
                    "        initialized_terminal, terminal_restore_guard,\n"
                    "    )?;\n\n"
                    + ("" if recent else connection)
                    + "    let default_daemon = discover(implicit_connection);\n"
                )
                (self.root / name).write_text(src)
                sources = inline.SourcePatch(self.root)
                inline.patch_account_startup(sources)
                result = sources.current(name)
                constructor, main = result.split("pub(super) async fn run_main_inner")
                self.assertIn("StartupDraft::new(", constructor)
                self.assertNotIn("implicit_connection", constructor)
                self.assertEqual(main.count(connection), 1)
                self.assertEqual(main.count("let default_daemon ="), 1)
                self.assertEqual(main.count("let session_action ="), 1)
                self.assertEqual(main.count("motion_ready.as_mut()"), int(recent))
                self.assertEqual(main.count("crate::system_motion::mode()"), int(recent))

    def test_wrapping_preserves_the_terminal_width_policy(self):
        name = "bottom_pane/textarea.rs"
        for arg in ("", ", self.ambiguous_width"):
            with self.subTest(arg=arg):
                src = ("    /// Returns cached grapheme-safe visual ranges, including cursor-position sentinel bytes.\n"
                       f"    let lines =\n        wrapping::wrapped_lines(display_text.as_ref(), width{arg});")
                (self.root / name).write_text(src)
                sources = inline.SourcePatch(self.root)
                inline.patch_image_wrapping(sources)
                after = sources.current(name)
                self.assertIn("self.draft_lines(&display_text, width)", after)
                for part in ["start..end", "start.."]:
                    self.assertIn(f"wrapped_lines(&text[{part}], width{arg})", after)
                self.assertNotIn("__WRAP_WIDTH__", after)


if __name__ == '__main__':
    unittest.main()
