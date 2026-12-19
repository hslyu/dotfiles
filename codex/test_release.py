"""Run with python3 codex/test_release.py. No network or installed account required."""
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import update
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

    def test_build_uses_matching_binary(self):
        with patch.object(update, 'CACHE', self.root), \
                patch.object(update, 'toolchain', return_value='stable'), \
                patch.object(update, 'run') as run:
            result = update.build('0.177.4', 'fixture', {})
        args = run.call_args.args[0]
        self.assertEqual(args[args.index('--profile') + 1], update.BUILD_PROFILE)
        self.assertEqual(result, self.root / 'target' / update.BUILD_PROFILE / 'codex')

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
