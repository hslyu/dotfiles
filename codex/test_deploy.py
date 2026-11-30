"""Exercise SSH deployment with local Git repositories and a fake SSH transport."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class DeployTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='codex deploy ')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.repo = self.root / 'checkout'
        self.home = self.root / 'remote home'
        self.repo.mkdir()
        self.home.mkdir()
        self.git('init', '-b', 'main')
        codex = self.repo / 'codex'
        codex.mkdir()
        shutil.copy2(Path(__file__).with_name('deploy-fallback.sh'), codex)
        (codex / 'config.toml').write_text('original configuration\n')
        (codex / 'update.py').write_text(
            'import json,os,sys\nfrom pathlib import Path\n'
            'Path.home().joinpath("patch-call.json").write_text(json.dumps(sys.argv))\n'
            'sys.exit(int(os.environ.get("TEST_PATCH_STATUS", "0")))\n')
        (codex / 'install-fallback.sh').write_text('''#!/bin/bash
set -eu
mkdir -p "$HOME/.local/bin"
printf '#!/bin/sh\\necho codex-cli 0.172.0\\n' > "$HOME/.local/bin/codex"
chmod +x "$HOME/.local/bin/codex"
ln -sf codex "$HOME/.local/bin/codex-personal"
''')
        self.git('add', '.')
        self.git('-c', 'user.name=Deploy Test', '-c', 'user.email=deploy@example.invalid',
                 'commit', '-m', 'Deployment fixture')
        self.commit = self.git('rev-parse', 'HEAD').stdout.strip()
        origin = self.root / 'origin.git'
        self.git('clone', '--bare', str(self.repo), str(origin))
        self.git('clone', str(origin), str(self.home / 'dotfiles'))
        self.config = self.home / 'dotfiles/codex/config.toml'
        self.config.write_text('keep server configuration\n')
        bin_dir = self.root / 'bin'
        bin_dir.mkdir()
        ssh = bin_dir / 'ssh'
        ssh.write_text('''#!/usr/bin/env python3
import os,sys
args=sys.argv[1:]
command=args[args.index('fixture-host')+1:]
env=dict(os.environ,HOME=os.environ['TEST_REMOTE_HOME'])
os.execvpe(command[0],command,env)
''')
        ssh.chmod(0o755)
        self.env = {**os.environ, 'PATH': str(bin_dir)+os.pathsep+os.environ['PATH'],
                    'TEST_REMOTE_HOME': str(self.home), 'TEST_PATCH_STATUS': '0'}

    def git(self, *args):
        return subprocess.run(['git', *args], cwd=self.repo, text=True,
                              capture_output=True, check=True)

    def deploy(self, status='0'):
        return subprocess.run(['bash', str(self.repo/'codex/deploy-fallback.sh'), 'fixture-host'],
                              env={**self.env, 'TEST_PATCH_STATUS': status},
                              text=True, capture_output=True, timeout=15)

    def test_deploy_patches_installed_version_and_preserves_remote_edits(self):
        for _ in range(2):
            result = self.deploy()
            self.assertEqual(result.returncode, 0, result.stderr+result.stdout)
            args = json.loads((self.home/'patch-call.json').read_text())
            release = self.home/'.local/share/dotfiles-codex-releases'/self.commit
            self.assertEqual(args, [str(release/'codex/update.py'), '--no-upgrade'])
            self.assertEqual(self.config.read_text(), 'keep server configuration\n')

    def test_failed_patch_does_not_report_success(self):
        result = self.deploy('17')
        self.assertEqual(result.returncode, 17, result.stderr+result.stdout)
        self.assertNotIn('Deployed ', result.stdout)

    def test_commit_missing_from_remote_is_rejected(self):
        (self.repo/'unpublished').touch()
        self.git('add', 'unpublished')
        self.git('-c', 'user.name=Deploy Test', '-c', 'user.email=deploy@example.invalid',
                 'commit', '-m', 'Not published')
        result = self.deploy()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.home/'patch-call.json').exists())


if __name__ == '__main__':
    unittest.main()
