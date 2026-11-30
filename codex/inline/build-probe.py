"""Build the development probe using dependencies from a completed Codex build."""
import argparse
import json
from pathlib import Path
import subprocess

parser = argparse.ArgumentParser()
parser.add_argument('--deps', type=Path, required=True)
parser.add_argument('--output', type=Path, required=True)
args = parser.parse_args()
fingerprints = args.deps.parent/'.fingerprint'
raster = max(args.deps.glob('libcodex_inline_raster-*.rlib'), key=lambda p: p.stat().st_mtime_ns)
raster_hash = raster.stem.rsplit('-', 1)[1]
metadata = json.loads((fingerprints/('codex-inline-raster-'+raster_hash)/'lib-codex_inline_raster.json').read_text())
expected = {dep[1]: dep[3] for dep in metadata['deps']}
command = ['rustc', '+stable', '--edition=2024', '--crate-name', 'codex_inline_probe',
           str(Path(__file__).with_name('probe.rs')), '-L', 'dependency='+str(args.deps),
           '-o', str(args.output)]
for crate in ['ratatui', 'serde_json', 'crossterm', 'unicode_width', 'image', 'codex_inline_raster']:
    candidates = list(args.deps.glob('lib'+crate+'-*.rlib'))
    if crate in expected:
        def matches(candidate):
            suffix = candidate.stem.rsplit('-', 1)[1]
            for fingerprint in fingerprints.glob('*-'+suffix+'/lib-'+crate):
                return int.from_bytes(bytes.fromhex(fingerprint.read_text().strip()), 'little') == expected[crate]
            return False
        candidates = [p for p in candidates if matches(p)]
    command += ['--extern', crate+'='+str(max(candidates, key=lambda p: p.stat().st_mtime_ns))]
subprocess.run(command, check=True)
