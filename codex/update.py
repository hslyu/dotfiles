#!/usr/bin/env python3
"""Update Codex and build the local image/math patch with one command."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile

HERE=Path(__file__).resolve().parent/'inline'
CACHE=Path(os.environ.get('XDG_CACHE_HOME',str(Path.home()/'.cache')))/'codex-inline'
PATCH_FILES=('patch.py','frame_output.rs','inline_media.rs','inline_kitty.rs','inline_raster.rs',
             'raster.Cargo.toml','render.py','sidebar_pdf.rs','ropen.rs')
HOST_BINARY='codex-code-mode-host'
BUILD_PROFILE='inline-release'


def run(args, **kwargs):
    return subprocess.run(args,check=True,**kwargs)


def fingerprint(files=None):
    digest=hashlib.sha256()
    digest.update(f'profile={BUILD_PROFILE}\0'.encode())
    for name in PATCH_FILES:
        digest.update(name.encode());digest.update((HERE/name).read_bytes() if files is None else files[name])
    return digest.hexdigest()[:16]


def native_version(native):
    output=subprocess.check_output([native,'--version'],text=True,timeout=15)
    match=re.fullmatch(r'codex-cli (\d+\.\d+\.\d+(?:-[\w.-]+)?)\s*',output)
    if not match: raise RuntimeError('Cannot identify the installed Codex version')
    return match[1]


def executable(path):
    return path.is_file() and os.access(path,os.X_OK)


def runtime_ready(binary,version):
    root=binary.parent.parent
    try:
        manifest=json.loads((root/'codex-package.json').read_bytes())
    except (OSError,ValueError):
        return False
    return (isinstance(manifest,dict) and manifest.get('version')==version
            and binary.parent.name=='bin' and executable(binary)
            and any(executable(root/name/HOST_BINARY) for name in ('bin','codex-resources')))


def native_runtime(native,version):
    """Find the runtime shipped alongside the matching native CLI."""
    native=Path(native).resolve(strict=True)
    if native.suffix!='.js':
        candidates=[native.parent.parent]
    else:
        package_root=native.parent.parent
        platform_names={'Linux':'linux','Darwin':'darwin'}
        architectures={'x86_64':'x64','aarch64':'arm64','arm64':'arm64'}
        system=platform_names.get(platform.system())
        arch=architectures.get(platform.machine())
        if not system or not arch:
            raise RuntimeError('Unsupported platform for the Codex runtime')
        cpu='x86_64' if arch=='x64' else 'aarch64'
        target=f'{cpu}-unknown-linux-musl' if system=='linux' else f'{cpu}-apple-darwin'
        platform_package=f'codex-{system}-{arch}'
        candidates=[
            package_root/'node_modules'/'@openai'/platform_package/'vendor'/target,
            package_root.parent/platform_package/'vendor'/target,
            package_root/'vendor'/target,
        ]
    for root in candidates:
        if runtime_ready(root/'bin'/'codex',version):
            return root
    raise RuntimeError(f'Native Codex {version} runtime is missing {HOST_BINARY}; reinstall the matching npm package')


def install_runtime(runtime,candidate,destination,version,*,reuse=False):
    root=destination.parent.parent
    root.parent.mkdir(parents=True,exist_ok=True)

    def skip_entrypoint(directory,names):
        return ['codex'] if Path(directory)==runtime/'bin' else []

    with tempfile.TemporaryDirectory(prefix='.codex-runtime-',dir=root.parent) as temporary:
        temporary=Path(temporary)
        staged=temporary/'runtime'
        shutil.copytree(runtime,staged,ignore=skip_entrypoint)
        binary=staged/'bin'/'codex'
        if reuse:
            try:
                os.link(candidate,binary)
            except OSError:
                shutil.copy2(candidate,binary)
        else:
            shutil.copy2(candidate,binary)
        if not runtime_ready(binary,version):
            raise RuntimeError('Staged Codex runtime is incomplete')
        (staged/'shared-history').touch()
        (staged/'bin'/'deferred-account').touch()
        previous=temporary/'previous'
        if root.exists():
            root.replace(previous)
        try:
            staged.replace(root)
        except OSError:
            if previous.exists():
                previous.replace(root)
            raise


def sync_linux_target(binary):
    """The daemon validates the copied npm manifest against the patched CLI."""
    if platform.system()!='Linux':return
    path=binary.parent.parent/'codex-package.json'
    manifest=json.loads(path.read_bytes())
    cpu=platform.machine()
    if manifest.get('target')!=f'{cpu}-unknown-linux-musl':return
    # Only relabel a local build that actually uses the GNU ELF loader.
    with binary.open('rb') as stream:
        if b'/ld-linux-' not in stream.read(4096):return
    manifest['target']=f'{cpu}-unknown-linux-gnu'
    with tempfile.TemporaryDirectory(dir=path.parent.parent) as directory:
        staged=Path(directory)/path.name
        staged.write_text(json.dumps(manifest,indent=2)+'\n')
        staged.replace(path)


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


def build(version, revision, files):
    logfile=CACHE/f'build-{version}-{revision}.log'
    print(f'[codex-inline] Building Codex {version}; log: {logfile}',file=sys.stderr,flush=True)
    try:
        with logfile.open('w') as log:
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
            run(['cargo','+'+rust,'build','--profile',BUILD_PROFILE,'-p','codex-cli','--bin','codex',
                 '-j',str(min(os.cpu_count() or 2,12))],cwd=source/'codex-rs',env=env,stdout=log,stderr=log)
            return CACHE/'target'/BUILD_PROFILE/'codex'
    except Exception as error:
        raise RuntimeError(f'Patch/build failed; installed npm CLI is intact. See {logfile}') from error


def prepare(native,adopt=None,*,cached_only=False,adopt_fingerprint=None):
    version=native_version(native)
    active=CACHE/'active'/f'codex-{version}'
    if cached_only and active.is_file() and runtime_ready(active.resolve(),version):
        return active.resolve()
    files={name:(HERE/name).read_bytes() for name in PATCH_FILES}
    revision=fingerprint(files)
    if adopt and adopt_fingerprint!=revision:
        raise RuntimeError('Patch sources changed since this build; rebuild before adopting it')
    release=f'codex-{version}-{revision}'
    destination=CACHE/'releases'/release/'bin'/'codex'
    if runtime_ready(destination,version):return destination
    if cached_only:return None
    CACHE.mkdir(parents=True,exist_ok=True)
    with (CACHE/'build.lock').open('w') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX)
        if runtime_ready(destination,version):return destination
        runtime=native_runtime(native,version)
        legacy=CACHE/'bin'/release
        if adopt:
            candidate=Path(adopt).resolve(strict=True)
        elif executable(legacy):
            candidate=legacy
        else:
            candidate = build(version, revision, files)
        if native_version(str(candidate)) != version:
            raise RuntimeError('Build version differs from npm version')
        install_runtime(runtime,candidate,destination,version,reuse=candidate==legacy)
        return destination


def atomic_link(source, destination):
    destination.parent.mkdir(parents=True,exist_ok=True)
    temporary=destination.with_name(f'.{destination.name}.update-{os.getpid()}')
    try:
        temporary.symlink_to(source)
        temporary.replace(destination)
    finally:
        temporary.unlink(missing_ok=True)


def npm_command(prefix):
    current=shutil.which('npm',path=str(prefix/'bin')+os.pathsep+os.environ.get('PATH',''))
    if not current: raise RuntimeError('npm is missing; install Node.js 20+ first')
    # Never re-enter the update lock through our own npm hook.
    current=Path(current)
    managed=current.parent.parent
    if current.resolve()==managed/'share/codex-inline/npm-codex':
        return managed/'lib/node_modules/npm/bin/npm-cli.js'
    return current.resolve()


def find_native(prefix):
    native=prefix/'lib/node_modules/@openai/codex/bin/codex.js'
    if not native.is_file() or not os.access(native,os.X_OK):
        raise RuntimeError('Native Codex not found; run codex-update to install it')
    return str(native.resolve())


def restore_codex(prefix):
    for name in ('launcher', 'inline.mjs'):
        launcher=prefix/'share/codex-inline'/name
        if executable(launcher):
            atomic_link(launcher,prefix/'bin/codex')
            return


def build_launcher():
    source=HERE.parent/'launcher'
    target=CACHE/'launcher-target'
    cargo=shutil.which('cargo') or Path.home()/'.cargo/bin/cargo'
    if not executable(Path(cargo)):
        raise RuntimeError('Rust/Cargo is required to build the Codex launcher')
    run([cargo,'build','--release','--locked','--quiet','--target-dir',target],cwd=source)
    return target/'release/codex-launcher'


def install_file(source,destination):
    with tempfile.TemporaryDirectory(prefix='.inline-', dir=destination.parent) as directory:
        staged = Path(directory)/destination.name
        shutil.copyfile(source, staged)
        staged.chmod(0o755)
        staged.replace(destination)


def install(prefix,native,launcher):
    inline=prefix/'share/codex-inline'
    inline.mkdir(parents=True,exist_ok=True)
    install_file(HERE/'history.py',inline/'history.py')
    atomic_link(native,prefix/'bin/codex-native')
    # Keep the original npm command as a fallback for unfamiliar package layouts.
    try:
        version=json.loads((Path(native).parent.parent/'package.json').read_bytes())['version']
        runtime=native_runtime(native,version)
    except (OSError,ValueError,KeyError,TypeError,RuntimeError):
        (inline/'native').unlink(missing_ok=True)
    else:
        atomic_link(runtime/'bin/codex',inline/'native')
    # Keep the old renderer path valid for TUI clients that are still running.
    atomic_link(HERE/'render.py',inline/'render.py')
    atomic_link(HERE.parent/'defaults.toml',inline/'defaults.toml')
    atomic_link(Path(__file__).resolve(),inline/'update.py')
    atomic_link(Path(__file__).resolve(),prefix/'bin/codex-update')
    install_file(launcher,inline/'launcher')
    restore_codex(prefix)
    run([inline/'launcher','accounts','link'])
    # Leave system npm, version managers and third-party launchers alone.
    npm=prefix/'bin/npm'
    cli=prefix/'lib/node_modules/npm/bin/npm-cli.js'
    hook=inline/'npm-codex'
    if npm.is_symlink() and executable(cli) and npm.resolve() in (cli.resolve(),hook):
        install_file(HERE.parent/'npm-codex',hook)
        atomic_link(hook,npm)
    # One-time migration from copied build sources.
    obsolete=[inline/name for name in ['inline.mjs','accounts.mjs','manage.py','patch.py','inline_media.rs',
        'inline_kitty.rs','inline_raster.rs','raster.Cargo.toml']]
    existing=[path for path in obsolete if path.exists() or path.is_symlink()]
    if existing:
        backup=Path(tempfile.mkdtemp(prefix='updater-migration-',dir=CACHE))
        for path in existing:
            shutil.copy2(path,backup/(path.parent.name+'-'+path.name),follow_symlinks=False)
            path.unlink()
    bytecode=inline/'__pycache__'
    if bytecode.is_dir() and not bytecode.is_symlink(): shutil.rmtree(bytecode)


def update(prefix, version='latest', *, no_upgrade=False, launchers_only=False,
           adopt=None, adopt_fingerprint=None):
    CACHE.mkdir(parents=True,exist_ok=True)
    prefix=prefix.expanduser().resolve()
    with (CACHE/'update.lock').open('w') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX)
        try:
            launcher=build_launcher()
            if not no_upgrade and not launchers_only:
                npm=npm_command(prefix)
                run([str(npm),'install','--global',f'@openai/codex@{version}',
                     '--prefix',str(prefix)])
            native=find_native(prefix)
            install(prefix,native,launcher)
            if launchers_only:
                return
            binary=prepare(native,adopt,adopt_fingerprint=adopt_fingerprint)
            sync_linux_target(binary)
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
    parser.add_argument('--launchers-only',action='store_true',help='Build and install the Rust launcher without rebuilding Codex')
    parser.add_argument('--native',help=argparse.SUPPRESS)
    parser.add_argument('--adopt',help=argparse.SUPPRESS)
    parser.add_argument('--adopt-fingerprint',help=argparse.SUPPRESS)
    parser.add_argument('--cached-only',action='store_true',help=argparse.SUPPRESS)
    parser.add_argument('--shared-history',action='store_true',help=argparse.SUPPRESS)
    args=parser.parse_args()
    if args.shared_history and not (args.native and args.cached_only):
        parser.error('--shared-history requires --native and --cached-only')
    if args.native and not args.launchers_only:
        destination=prepare(args.native,args.adopt,cached_only=args.cached_only,adopt_fingerprint=args.adopt_fingerprint)
        if args.shared_history and destination and not (destination.parent.parent/'shared-history').is_file():
            raise SystemExit(2)
        if destination is not None:print(destination)
        elif args.cached_only:raise SystemExit(2)
    else:
        if args.cached_only and not args.launchers_only:parser.error('--cached-only requires --native')
        destination=update(args.prefix,args.version,no_upgrade=args.no_upgrade,launchers_only=args.launchers_only,
                           adopt=args.adopt,adopt_fingerprint=args.adopt_fingerprint)
        if destination:
            print(f'[codex-update] Ready: {destination}\nRestart Codex to load the update.')


if __name__=='__main__':
    try:main()
    except subprocess.CalledProcessError as error:
        print(f'[codex-update] Command failed ({error.returncode}): {error.cmd[0]}',file=sys.stderr)
        raise SystemExit(error.returncode)
    except Exception as error:
        print(f'[codex-update] {error}',file=sys.stderr)
        raise SystemExit(1)
