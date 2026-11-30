#!/usr/bin/env python3
"""Update Codex and build the local image/math patch with one command."""
import argparse
import fcntl
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

HERE=Path(__file__).resolve().parent/'inline'
CACHE=Path(os.environ.get('XDG_CACHE_HOME',str(Path.home()/'.cache')))/'codex-inline'
PATCH_FILES=('patch.py','frame_output.rs','inline_media.rs','inline_kitty.rs','inline_raster.rs',
             'inline_terminal_tests.rs','raster.Cargo.toml','render.py')


def run(args, **kwargs):
    return subprocess.run(args,check=True,**kwargs)


def fingerprint(files=None):
    digest=hashlib.sha256()
    for name in PATCH_FILES:
        digest.update(name.encode());digest.update((HERE/name).read_bytes() if files is None else files[name])
    return digest.hexdigest()[:16]


def native_version(native):
    output=subprocess.check_output([native,'--version'],text=True,timeout=15)
    match=re.fullmatch(r'codex-cli (\d+\.\d+\.\d+(?:-[\w.-]+)?)\s*',output)
    if not match: raise RuntimeError('Cannot identify the installed Codex version')
    return match[1]


def toolchain(source,log):
    explicit=os.environ.get('CODEX_INLINE_TOOLCHAIN')
    if explicit: return explicit
    text=(source/'codex-rs/rust-toolchain.toml').read_text()
    required=re.search(r'channel\s*=\s*"([\d.]+)"',text)
    if not required: raise RuntimeError('Unrecognized upstream Rust toolchain')
    wanted=tuple(map(int,required[1].split('.')))
    installed=subprocess.check_output(['rustup','toolchain','list'],text=True)
    candidates=[]
    for line in installed.splitlines():
        name=line.split()[0]
        output=subprocess.check_output(['rustc','+'+name,'--version'],text=True)
        match=re.match(r'rustc (\d+)\.(\d+)\.(\d+) ',output)
        if match and tuple(map(int,match.groups()))>=wanted:
            candidates.append((tuple(map(int,match.groups())),name))
    if candidates:return max(candidates)[1]
    run(['rustup','toolchain','install',required[1],'--profile','minimal'],stdout=log,stderr=log)
    return required[1]


def prepare(native,adopt=None,*,cached_only=False,adopt_fingerprint=None):
    version=native_version(native)
    active=CACHE/'active'/f'codex-{version}'
    if cached_only and active.is_file():return active.resolve()
    files={name:(HERE/name).read_bytes() for name in PATCH_FILES}
    revision=fingerprint(files)
    if adopt and adopt_fingerprint!=revision:
        raise RuntimeError('Patch sources changed since this build; rebuild before adopting it')
    destination=CACHE/'bin'/f'codex-{version}-{revision}'
    if destination.exists():return destination
    if cached_only:return None
    CACHE.mkdir(parents=True,exist_ok=True)
    with (CACHE/'build.lock').open('w') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX)
        if destination.exists():return destination
        destination.parent.mkdir(parents=True,exist_ok=True)
        if adopt:
            candidate=Path(adopt).resolve(strict=True)
            if native_version(str(candidate))!=version:raise RuntimeError('Build version differs from npm version')
        else:
            logfile=CACHE/f'build-{version}-{revision}.log'
            print(f'[codex-inline] Building Codex {version}; log: {logfile}',file=sys.stderr,flush=True)
            with logfile.open('w') as log:
                try:
                    source=CACHE/'sources'/f'{version}-{revision}'
                    if source.exists():shutil.rmtree(source)
                    source.parent.mkdir(parents=True,exist_ok=True)
                    run(['git','clone','--depth','1','--filter=blob:none','--branch',f'rust-v{version}',
                         'https://github.com/openai/codex.git',str(source)],stdout=log,stderr=log)
                    # Apply a fixed snapshot even if dotfiles are edited while
                    # this build runs. Never label older code with a new hash.
                    with tempfile.TemporaryDirectory(prefix='patch-',dir=CACHE) as temporary:
                        snapshot=Path(temporary)
                        for name,content in files.items():(snapshot/name).write_bytes(content)
                        run([sys.executable,str(snapshot/'patch.py'),str(source)],stdout=log,stderr=log)
                    rust=toolchain(source,log)
                    env=dict(os.environ,CARGO_TARGET_DIR=str(CACHE/'target'))
                    run(['cargo','+'+rust,'build','--profile','dev-small','-p','codex-cli','--bin','codex',
                         '-j',str(min(os.cpu_count() or 2,12))],cwd=source/'codex-rs',env=env,stdout=log,stderr=log)
                    candidate=CACHE/'target/dev-small/codex'
                    if native_version(str(candidate))!=version:raise RuntimeError('Build version verification failed')
                except Exception as error:
                    raise RuntimeError(f'Patch/build failed; installed npm CLI is intact. See {logfile}') from error
        with tempfile.NamedTemporaryFile(prefix='.codex-',dir=destination.parent,delete=False) as temporary:
            temporary_path=Path(temporary.name)
        try:
            shutil.copyfile(candidate,temporary_path);temporary_path.chmod(0o755);temporary_path.replace(destination)
        finally:temporary_path.unlink(missing_ok=True)
        return destination


def atomic_link(source, destination):
    destination.parent.mkdir(parents=True,exist_ok=True)
    temporary=destination.with_name(f'.{destination.name}.update-{os.getpid()}')
    try:
        temporary.symlink_to(source)
        temporary.replace(destination)
    finally:
        temporary.unlink(missing_ok=True)


def legacy_npm(path):
    try:
        return b'codex-fallback/npm-hook.mjs' in path.read_bytes()[:4096]
    except OSError:
        return False


def npm_command(prefix):
    current=shutil.which('npm',path=str(prefix/'bin')+os.pathsep+os.environ.get('PATH',''))
    if not current: raise RuntimeError('npm is missing; install Node.js 20+ first')
    current=Path(current)
    if legacy_npm(current):
        saved=prefix/'share/codex-fallback/.native-npm'
        if not saved.is_file(): raise RuntimeError('Cannot resolve the original npm behind the old hook')
        current=Path(saved.read_text().strip())
    if not current.is_file() or not os.access(current,os.X_OK) or legacy_npm(current):
        raise RuntimeError('Cannot execute the original npm')
    return current.resolve()


def find_native(prefix):
    saved=prefix/'share/codex-fallback/.native-codex'
    candidates=[os.environ.get('CODEX_FALLBACK_NATIVE')]
    # npm --prefix installs here; prefer that result over an older saved path.
    candidates.append(str(prefix/'lib/node_modules/@openai/codex/bin/codex.js'))
    if saved.is_file(): candidates.append(saved.read_text().strip())
    for candidate in filter(None,candidates):
        path=Path(candidate)
        try:
            with path.open('rb') as executable: prefix_bytes=executable.read(2048)
            if os.access(path,os.X_OK) and b'codex-fallback.mjs' not in prefix_bytes:
                return str(path.resolve(strict=True))
        except OSError:
            pass
    raise RuntimeError('Native Codex not found; run this command without --no-upgrade first')


def restore_codex(prefix):
    wrapper=prefix/'bin/codex-fallback'
    if wrapper.is_file(): atomic_link(wrapper,prefix/'bin/codex')


def install(prefix,native):
    runtime=prefix/'share/codex-fallback'
    router=runtime/'codex-fallback.mjs'
    # Preserve an installed router's account/model customizations. Bootstrap
    # from dotfiles only if it has no inline-rendering integration yet.
    if not router.is_file() or 'prepareInline' not in router.read_text():
        run(['bash',str(HERE.parent/'install-fallback.sh'),'--prefix',str(prefix),
             '--native',native,'--no-shell'])
    shutil.copy2(HERE.parent/'fallback/inline.mjs',runtime/'inline.mjs')
    (runtime/'.native-codex').write_text(native+'\n')
    (runtime/'.native-codex').chmod(0o600)
    inline=prefix/'share/codex-inline'
    inline.mkdir(parents=True,exist_ok=True)
    # Keep the old renderer path valid for TUI clients that are still running.
    atomic_link(HERE/'render.py',inline/'render.py')
    atomic_link(Path(__file__).resolve(),inline/'update.py')
    atomic_link(Path(__file__).resolve(),prefix/'bin/codex-update')
    restore_codex(prefix)
    # One-time migration from copied build sources and the npm-wide hook.
    obsolete=[inline/name for name in ['manage.py','patch.py','inline_media.rs',
        'inline_kitty.rs','inline_raster.rs','inline_terminal_tests.rs','raster.Cargo.toml']]
    obsolete += [runtime/name for name in ['npm-hook.mjs','inline-update.mjs',
        '.npm-launcher','.npm-original-entry','.native-npm']]
    existing=[path for path in obsolete if path.exists() or path.is_symlink()]
    if existing:
        backup=Path(tempfile.mkdtemp(prefix='updater-migration-',dir=CACHE))
        for path in existing:
            shutil.copy2(path,backup/(path.parent.name+'-'+path.name),follow_symlinks=False)
            path.unlink()
    bytecode=inline/'__pycache__'
    if bytecode.is_dir() and not bytecode.is_symlink(): shutil.rmtree(bytecode)


def update(prefix,version='latest',*,no_upgrade=False,adopt=None,adopt_fingerprint=None):
    CACHE.mkdir(parents=True,exist_ok=True)
    prefix=prefix.expanduser().resolve()
    with (CACHE/'update.lock').open('w') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX)
        try:
            old_npm=prefix/'bin/npm'
            if not no_upgrade or legacy_npm(old_npm):
                npm=npm_command(prefix)
                if legacy_npm(old_npm): atomic_link(npm,old_npm)
            if not no_upgrade:
                run([str(npm),'install','--global',f'@openai/codex@{version}',
                     '--prefix',str(prefix)])
            native=find_native(prefix)
            install(prefix,native)
            binary=prepare(native,adopt,adopt_fingerprint=adopt_fingerprint)
            atomic_link(binary,CACHE/'active'/f'codex-{native_version(native)}')
            return binary
        finally:
            # npm may replace its codex symlink even if installation/build fails.
            restore_codex(prefix)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prefix',type=Path,default=Path.home()/'.local')
    parser.add_argument('--version',default='latest',help='Codex version to install (default: latest)')
    parser.add_argument('--no-upgrade',action='store_true',help='Apply the patch to the installed Codex without running npm')
    parser.add_argument('--native',help=argparse.SUPPRESS)
    parser.add_argument('--adopt',help=argparse.SUPPRESS)
    parser.add_argument('--adopt-fingerprint',help=argparse.SUPPRESS)
    parser.add_argument('--cached-only',action='store_true',help=argparse.SUPPRESS)
    args=parser.parse_args()
    if args.native:
        destination=prepare(args.native,args.adopt,cached_only=args.cached_only,adopt_fingerprint=args.adopt_fingerprint)
        if destination is not None:print(destination)
        elif args.cached_only:raise SystemExit(2)
    else:
        if args.cached_only:parser.error('--cached-only requires --native')
        destination=update(args.prefix,args.version,no_upgrade=args.no_upgrade,
                           adopt=args.adopt,adopt_fingerprint=args.adopt_fingerprint)
        print(f'[codex-update] Ready: {destination}\nRestart Codex to load the update.')


if __name__=='__main__':
    try:main()
    except subprocess.CalledProcessError as error:
        print(f'[codex-update] Command failed ({error.returncode}): {error.cmd[0]}',file=sys.stderr)
        raise SystemExit(error.returncode)
    except Exception as error:
        print(f'[codex-update] {error}',file=sys.stderr)
        raise SystemExit(1)
