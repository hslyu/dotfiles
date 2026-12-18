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


if __name__ == '__main__':
    unittest.main()
