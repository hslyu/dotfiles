#!/usr/bin/env python3
"""Update Codex and build the local image/math patch with one command."""

import argparse
from contextlib import contextmanager, ExitStack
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

HERE = Path(__file__).resolve().parent / 'inline'
CACHE = Path(os.environ.get('XDG_CACHE_HOME', str(Path.home() / '.cache'))) / 'codex-inline'
PATCH_FILES = (
    'patch.py',
    'account_switch.rs',
    'dispatch.rs',
    'model_steps.rs',
    'frame_output.rs',
    'inline_media.rs',
    'inline_kitty.rs',
    'inline_raster.rs',
    'raster.Cargo.toml',
    'render.py',
    'sidebar_pdf.rs',
    'ropen.rs',
)
HOST_BINARY = 'codex-code-mode-host'
BUILD_PROFILE = 'inline-release'


def run(args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def fingerprint(files=None):
    digest = hashlib.sha256()
    digest.update(f'profile={BUILD_PROFILE}\0'.encode())
    for name in PATCH_FILES:
        digest.update(name.encode())
        digest.update((HERE / name).read_bytes() if files is None else files[name])
    return digest.hexdigest()[:16]


VERSION = re.compile(r'\d+\.\d+\.\d+(?:-[\w.-]+)?')


def native_version(native):
    output = subprocess.check_output([native, '--version'], text=True, timeout=15)
    match = re.fullmatch(rf'codex-cli ({VERSION.pattern})\s*', output)
    if not match:
        raise RuntimeError('Cannot identify the installed Codex version')
    return match[1]


def package_version(native):
    """Read the npm version without invoking Node on every cache lookup."""
    path = Path(native).resolve()
    if path.suffix != '.js':
        return native_version(native)
    package = json.loads((path.parent.parent / 'package.json').read_bytes())
    if not isinstance(package, dict):
        raise RuntimeError('Invalid Codex package metadata')
    version = package.get('version')
    if package.get('name') != '@openai/codex' or not isinstance(version, str) or not VERSION.fullmatch(version):
        raise RuntimeError('Invalid Codex package metadata')
    return version


def executable(path):
    return path.is_file() and os.access(path, os.X_OK)


def runtime_ready(binary, version):
    root = binary.parent.parent
    try:
        manifest = json.loads((root / 'codex-package.json').read_bytes())
    except (OSError, ValueError):
        return False
    return (
        isinstance(manifest, dict)
        and manifest.get('version') == version
        and binary.parent.name == 'bin'
        and executable(binary)
        and any(executable(root / name / HOST_BINARY) for name in ('bin', 'codex-resources'))
    )


def native_runtime(native, version):
    """Find the runtime shipped alongside the matching native CLI."""
    native = Path(native).resolve(strict=True)
    if native.suffix != '.js':
        candidates = [native.parent.parent]
    else:
        package_root = native.parent.parent
        platform_names = {'Linux': 'linux', 'Darwin': 'darwin'}
        architectures = {'x86_64': 'x64', 'aarch64': 'arm64', 'arm64': 'arm64'}
        system = platform_names.get(platform.system())
        arch = architectures.get(platform.machine())
        if not system or not arch:
            raise RuntimeError('Unsupported platform for the Codex runtime')
        cpu = 'x86_64' if arch == 'x64' else 'aarch64'
        target = f'{cpu}-unknown-linux-musl' if system == 'linux' else f'{cpu}-apple-darwin'
        platform_package = f'codex-{system}-{arch}'
        candidates = [
            package_root / 'node_modules' / '@openai' / platform_package / 'vendor' / target,
            package_root.parent / platform_package / 'vendor' / target,
            package_root / 'vendor' / target,
        ]
    for root in candidates:
        if runtime_ready(root / 'bin' / 'codex', version):
            return root
    raise RuntimeError(
        f'Native Codex {version} runtime is missing {HOST_BINARY}; reinstall the matching npm package'
    )


def install_runtime(runtime, candidate, destination, version, *, reuse=False, repair=None):
    root = destination.parent.parent
    root.parent.mkdir(parents=True, exist_ok=True)

    def skip_entrypoint(directory, names):
        return ['codex'] if Path(directory) == runtime / 'bin' else []

    with tempfile.TemporaryDirectory(prefix='.codex-runtime-', dir=root.parent) as temporary:
        temporary = Path(temporary)
        staged = temporary / 'runtime'
        shutil.copytree(runtime, staged, ignore=skip_entrypoint)
        binary = staged / 'bin' / 'codex'
        if reuse:
            try:
                os.link(candidate, binary)
            except OSError:
                shutil.copy2(candidate, binary)
        else:
            shutil.copy2(candidate, binary)
        if not runtime_ready(binary, version):
            raise RuntimeError('Staged Codex runtime is incomplete')
        if repair:
            (staged / 'repair.json').write_text(json.dumps(repair, indent=2) + '\n')
        (staged / 'shared-history').touch()
        (staged / 'bin' / 'deferred-account').touch()
        previous = temporary / 'previous'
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
    if platform.system() != 'Linux':
        return
    path = binary.parent.parent / 'codex-package.json'
    manifest = json.loads(path.read_bytes())
    cpu = platform.machine()
    if manifest.get('target') != f'{cpu}-unknown-linux-musl':
        return
    # Only relabel a local build that actually uses the GNU ELF loader.
    with binary.open('rb') as stream:
        if b'/ld-linux-' not in stream.read(4096):
            return
    manifest['target'] = f'{cpu}-unknown-linux-gnu'
    with tempfile.TemporaryDirectory(dir=path.parent.parent) as directory:
        staged = Path(directory) / path.name
        staged.write_text(json.dumps(manifest, indent=2) + '\n')
        staged.replace(path)


def toolchain(source, log):
    explicit = os.environ.get('CODEX_INLINE_TOOLCHAIN')
    if explicit:
        return explicit
    text = (source / 'codex-rs/rust-toolchain.toml').read_text()
    required = re.search(r'channel\s*=\s*"([\d.]+)"', text)
    if not required:
        raise RuntimeError('Unrecognized upstream Rust toolchain')
    wanted = tuple(map(int, required[1].split('.')))
    installed = subprocess.check_output(['rustup', 'toolchain', 'list'], text=True)
    candidates = []
    for line in installed.splitlines():
        name = line.split()[0]
        output = subprocess.check_output(['rustc', '+' + name, '--version'], text=True)
        match = re.match(r'rustc (\d+)\.(\d+)\.(\d+) ', output)
        if match and tuple(map(int, match.groups())) >= wanted:
            candidates.append((tuple(map(int, match.groups())), name))
    if candidates:
        return max(candidates)[1]
    run(['rustup', 'toolchain', 'install', required[1], '--profile', 'minimal'], stdout=log, stderr=log)
    return required[1]


def build(version, revision, files, *, native=None):
    logfile = CACHE / f'build-{version}-{revision}.log'
    print(f'[codex-inline] Building Codex {version}. Log at {logfile}', file=sys.stderr, flush=True)
    try:
        with logfile.open('w+', errors='replace') as log, tempfile.TemporaryDirectory(dir=CACHE) as directory:
            os.fchmod(log.fileno(), 0o600)
            snapshot = Path(directory)
            source = snapshot / 'source'
            clone = ['git', 'clone', '--depth', '1', '--filter=blob:none', '--branch', f'rust-v{version}']
            run(clone + ['https://github.com/openai/codex.git', str(source)], stdout=log, stderr=log)
            # Build the same snapshot we fingerprinted even if dotfiles change mid-build.
            for name, content in files.items():
                (snapshot / name).write_bytes(content)

            cargo = ['cargo', '+' + toolchain(source, log)]
            jobs = str(min(os.cpu_count() or 2, 12))
            env = dict(os.environ, CARGO_TARGET_DIR=str(CACHE / 'target'), CARGO_TERM_COLOR='never')
            options = dict(cwd=source / 'codex-rs', env=env, stdout=log, stderr=log)
            patch = [
                sys.executable,
                str(snapshot / 'patch.py'),
                str(source),
                str(CACHE / 'launcher-target/release/codex-dispatch'),
            ]
            compile_cli = cargo + ['build', '--profile', BUILD_PROFILE, '-p', 'codex-cli', '--bin', 'codex', '-j', jobs]
            repair = None
            for stage, command in [('patch', patch), ('compile', compile_cli)]:
                try:
                    run(command, **options)
                except subprocess.CalledProcessError:
                    if repair or not native or os.environ.get('CODEX_INLINE_AUTO_REPAIR') == '0':
                        raise
                    from repair import attempt

                    repair = attempt(native, source, stage, log)
                    if not repair:
                        raise
                    run(command, **options)

            # The updater often runs inside Codex. Keep the caller's session, login,
            # history database and terminal settings out of the test fixtures.
            test_home = snapshot / 'test-home'
            test_home.mkdir()
            for name in list(env):
                if name.startswith(('CODEX_', 'OPENAI_')) or name == 'NO_COLOR':
                    del env[name]
            env.setdefault('CARGO_HOME', str(Path.home() / '.cargo'))
            env.setdefault('RUSTUP_HOME', str(Path.home() / '.rustup'))
            env.update(HOME=str(test_home), INSTA_UPDATE='no', INSTA_WORKSPACE_ROOT=str(source / 'codex-rs'),
                       RUST_MIN_STACK='33554432')
            test_start = log.tell()
            tests = cargo + ['test', '--locked', '--profile', 'dev-small', '-j', jobs, '-p', 'codex-tui']
            suites = ['inline_media::', 'reasoning_shortcut', 'session_model_selection',
                      'model_picker', 'sidebar_pdf::', 'sidebar_document::', 'terminal_probe::',
                      'custom_terminal::', 'app::tests::side_chat_policy_tests::', 'inline_image_history_tests::',
                      'terminal_capabilities::images::', 'transcript_image::']
            run(tests + ['--lib', '--', *suites, '--test-threads=4'], **options)
            # Only the final test summary is needed, even for very verbose builds.
            log.seek(max(test_start, log.tell() - 4096))
            if not re.search(r'^test result: ok\. [1-9]\d* passed', log.read(), re.MULTILINE):
                raise RuntimeError('No matching Rust regression tests ran')
            return CACHE / 'target' / BUILD_PROFILE / 'codex', repair
    except Exception as error:
        with logfile.open('a') as log:
            print(f'Build stopped: {error}', file=log)
        raise RuntimeError(f'Patch/build failed before activation. See {logfile}') from error


def prepare(native, adopt=None, *, cached_only=False, adopt_fingerprint=None):
    version = package_version(native)
    active = CACHE / 'active' / f'codex-{version}'
    if cached_only:
        current = active.resolve()
        if runtime_ready(current, version):
            return current
    files = {name: (HERE / name).read_bytes() for name in PATCH_FILES}
    revision = fingerprint(files)
    if adopt and adopt_fingerprint != revision:
        raise RuntimeError('Patch sources changed since this build; rebuild before adopting it')
    release = f'codex-{version}-{revision}'
    destination = CACHE / 'releases' / release / 'bin' / 'codex'
    if runtime_ready(destination, version):
        return destination
    if cached_only:
        return None
    CACHE.mkdir(parents=True, exist_ok=True)
    with (CACHE / 'build.lock').open('w') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if runtime_ready(destination, version):
            return destination
        runtime = native_runtime(native, version)
        legacy = CACHE / 'bin' / release
        repair = None
        if adopt:
            candidate = Path(adopt).resolve(strict=True)
        elif executable(legacy):
            candidate = legacy
        else:
            candidate, repair = build(version, revision, files, native=native)
        if native_version(str(candidate)) != version:
            raise RuntimeError('Build version differs from npm version')
        install_runtime(runtime, candidate, destination, version, reuse=candidate == legacy, repair=repair)
        if repair:
            print(
                f'[codex-inline] Verified local fix: {destination.parent.parent / "repair.json"}', file=sys.stderr
            )
        return destination


def atomic_link(source, destination):
    if destination.is_symlink() and destination.readlink() == Path(source):
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(f'.{destination.name}.update-{os.getpid()}')
    try:
        temporary.symlink_to(source)
        temporary.replace(destination)
    finally:
        temporary.unlink(missing_ok=True)


def npm_command(prefix):
    current = shutil.which('npm', path=str(prefix / 'bin') + os.pathsep + os.environ.get('PATH', ''))
    if not current:
        raise RuntimeError('npm is missing; install Node.js 20+ first')
    # Never re-enter the update lock through our own npm hook.
    current = Path(current)
    managed = current.parent.parent
    if current.resolve() == managed / 'share/codex-inline/npm-codex':
        return managed / 'lib/node_modules/npm/bin/npm-cli.js'
    return current.resolve()


def find_native(prefix):
    native = prefix / 'lib/node_modules/@openai/codex/bin/codex.js'
    if not executable(native):
        raise RuntimeError('Native Codex not found; run codex-update to install it')
    return str(native.resolve())


def restore_codex(prefix):
    for name in ('launcher', 'inline.mjs'):
        launcher = prefix / 'share/codex-inline' / name
        if executable(launcher):
            atomic_link(launcher, prefix / 'bin/codex')
            return


def build_launcher():
    source = HERE.parent / 'launcher'
    target = CACHE / 'launcher-target'
    cargo = shutil.which('cargo') or Path.home() / '.cargo/bin/cargo'
    if not executable(Path(cargo)):
        raise RuntimeError('Rust/Cargo is required to build the Codex launcher')
    run([cargo, 'build', '--release', '--locked', '--quiet', '--target-dir', target], cwd=source)
    return target / 'release/codex-launcher'


def install_file(source, destination):
    with tempfile.TemporaryDirectory(prefix='.inline-', dir=destination.parent) as directory:
        staged = Path(directory) / destination.name
        shutil.copyfile(source, staged)
        staged.chmod(0o755)
        staged.replace(destination)


def install(prefix, native, launcher, *, runtime=None):
    inline = prefix / 'share/codex-inline'
    inline.mkdir(parents=True, exist_ok=True)
    install_file(HERE / 'history.py', inline / 'history.py')
    atomic_link(native, prefix / 'bin/codex-native')
    # A launcher-only refresh also supports npm packages of unfamiliar layout.
    if runtime is None:
        try:
            runtime = native_runtime(native, package_version(native))
        except (OSError, ValueError, RuntimeError):
            (inline / 'native').unlink(missing_ok=True)
    if runtime is not None:
        atomic_link(runtime / 'bin/codex', inline / 'native')
    # Keep the old renderer path valid for TUI clients that are still running.
    atomic_link(HERE / 'render.py', inline / 'render.py')
    atomic_link(HERE.parent / 'defaults.toml', inline / 'defaults.toml')
    atomic_link(Path(__file__).resolve(), inline / 'update.py')
    atomic_link(Path(__file__).resolve(), prefix / 'bin/codex-update')
    install_file(launcher, inline / 'launcher')
    restore_codex(prefix)
    run([inline / 'launcher', 'accounts', 'link'])
    # Leave system npm, version managers and third-party launchers alone.
    npm = prefix / 'bin/npm'
    cli = prefix / 'lib/node_modules/npm/bin/npm-cli.js'
    hook = inline / 'npm-codex'
    if npm.is_symlink() and executable(cli) and npm.resolve() in (cli.resolve(), hook):
        install_file(HERE.parent / 'npm-codex', hook)
        atomic_link(hook, npm)
    # One-time migration from copied build sources.
    obsolete = [
        inline / name
        for name in [
            'inline.mjs',
            'accounts.mjs',
            'manage.py',
            'patch.py',
            'inline_media.rs',
            'inline_kitty.rs',
            'inline_raster.rs',
            'raster.Cargo.toml',
        ]
    ]
    existing = [path for path in obsolete if path.exists() or path.is_symlink()]
    if existing:
        backup = Path(tempfile.mkdtemp(prefix='updater-migration-', dir=CACHE))
        for path in existing:
            shutil.copy2(path, backup / (path.parent.name + '-' + path.name), follow_symlinks=False)
            path.unlink()
    bytecode = inline / '__pycache__'
    if bytecode.is_dir() and not bytecode.is_symlink():
        shutil.rmtree(bytecode)


@contextmanager
def promote_package(prefix, staged, version):
    """Install exactly the npm tree we tested. Keep the previous tree until activation."""
    relative = Path('lib/node_modules/@openai/codex')
    package = prefix / relative
    incoming = staged / relative
    runtime = native_runtime(find_native(staged), version)
    if (
        incoming.is_symlink()
        or not runtime.resolve().is_relative_to(incoming.resolve())
        or json.loads((incoming / 'package.json').read_bytes())['name'] != '@openai/codex'
    ):
        raise RuntimeError('Expected a self-contained npm Codex package')
    package.parent.mkdir(parents=True, exist_ok=True)
    previous = staged / 'previous'
    if package.is_symlink():
        raise RuntimeError('Refusing to replace a linked npm package')
    with ExitStack() as rollback:
        if package.exists():
            if json.loads((package / 'package.json').read_bytes())['name'] != '@openai/codex':
                raise RuntimeError('Unexpected package at the Codex installation path')
            package.replace(previous)
            rollback.callback(previous.replace, package)
        incoming.replace(package)
        rollback.callback(package.replace, incoming)
        yield
        rollback.pop_all()


def update(
    prefix, version='latest', *, no_upgrade=False, launchers_only=False, adopt=None, adopt_fingerprint=None
):
    """Build before switching the installed package. Publish the active link last."""
    CACHE.mkdir(parents=True, exist_ok=True)
    prefix = prefix.expanduser().resolve()
    with (CACHE / 'update.lock').open('a') as lock, ExitStack() as stack:
        fcntl.flock(lock, fcntl.LOCK_EX)
        restore_codex(prefix)
        stack.callback(restore_codex, prefix)
        launcher = build_launcher()
        if launchers_only:
            install(prefix, find_native(prefix), launcher)
            return None

        candidate = prefix
        if not no_upgrade:
            prefix.mkdir(parents=True, exist_ok=True)
            candidate = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='.codex-npm-', dir=prefix)))
            npm = str(npm_command(prefix))
            run([npm, 'install', '--global', f'@openai/codex@{version}', '--prefix', str(candidate)])

        native = find_native(candidate)
        binary = prepare(native, adopt, adopt_fingerprint=adopt_fingerprint)
        sync_linux_target(binary)
        verified = native_version(binary)
        if not runtime_ready(binary, verified) or package_version(native) != verified:
            raise RuntimeError('Patched runtime does not match the requested release')
        if not no_upgrade:
            stack.enter_context(promote_package(prefix, candidate, verified))
            native = find_native(prefix)

        runtime = native_runtime(native, verified)
        if native_version(native) != verified:
            raise RuntimeError('Installed npm version changed during the build')
        install(prefix, native, launcher, runtime=runtime)
        active = CACHE / 'active' / f'codex-{verified}'
        atomic_link(binary, active)
        atomic_link(Path(active.name), active.parent / 'current')
        return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prefix', type=Path, default=Path.home() / '.local')
    parser.add_argument('--version', default='latest', help='Codex version to install (default: latest)')
    parser.add_argument(
        '--no-upgrade', action='store_true', help='Apply the patch to the installed Codex without running npm'
    )
    parser.add_argument(
        '--launchers-only',
        action='store_true',
        help='Build and install the Rust launcher without rebuilding Codex',
    )
    parser.add_argument('--native', help=argparse.SUPPRESS)
    parser.add_argument('--adopt', help=argparse.SUPPRESS)
    parser.add_argument('--adopt-fingerprint', help=argparse.SUPPRESS)
    parser.add_argument('--cached-only', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--shared-history', action='store_true', help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.shared_history and not (args.native and args.cached_only):
        parser.error('--shared-history requires --native and --cached-only')
    if args.native and not args.launchers_only:
        if not args.cached_only:
            build_launcher()
        destination = prepare(
            args.native, args.adopt, cached_only=args.cached_only, adopt_fingerprint=args.adopt_fingerprint
        )
        if args.shared_history and destination and not (destination.parent.parent / 'shared-history').is_file():
            raise SystemExit(2)
        if destination is not None:
            print(destination)
        elif args.cached_only:
            raise SystemExit(2)
    else:
        if args.cached_only and not args.launchers_only:
            parser.error('--cached-only requires --native')
        destination = update(
            args.prefix,
            args.version,
            no_upgrade=args.no_upgrade,
            launchers_only=args.launchers_only,
            adopt=args.adopt,
            adopt_fingerprint=args.adopt_fingerprint,
        )
        if destination:
            print(f'[codex-update] Ready: {destination}\nRestart Codex to load the update.')


if __name__ == '__main__':
    try:
        main()
    except subprocess.CalledProcessError as error:
        print(f'[codex-update] Command failed ({error.returncode}): {error.cmd[0]}', file=sys.stderr)
        raise SystemExit(error.returncode) from error
    except Exception as error:
        print(f'[codex-update] {error}', file=sys.stderr)
        raise SystemExit(1) from error
