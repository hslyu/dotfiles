#!/usr/bin/env node
import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawn, spawnSync } from 'node:child_process';

const directory = dirname(fileURLToPath(import.meta.url));

export function prepareInline(native, { env = process.env } = {}) {
  const updater = join(directory, 'update.py');
  if (!existsSync(updater) || env.CODEX_INLINE_MEDIA === '0') return { executable: native, env };
  const prepared = spawnSync('python3', [updater, '--native', native, '--cached-only'], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], env,
  });
  if (prepared.status !== 0) {
    if (prepared.status === 2) {
      console.error('[codex-inline] 이 버전의 패치가 없습니다. codex-update로 적용할 수 있습니다. 현재 세션은 원본 CLI로 실행합니다.');
    } else {
      console.error('[codex-inline] 패치를 적용하지 못해 npm 원본 CLI로 실행합니다.');
    }
    return { executable: native, env };
  }
  const executable = prepared.stdout.trim();
  if (!existsSync(executable)) return { executable: native, env };
  const renderer = join(directory, 'render.py');
  const rendering = { ...env, CODEX_MANAGED_BY_NPM: '1', CODEX_INLINE_MEDIA: '1', CODEX_INLINE_RENDERER: renderer };
  if (env.TMUX) {
    const result = spawnSync('tmux', ['display-message', '-p', ...(env.TMUX_PANE ? ['-t', env.TMUX_PANE] : []), '#{sixel_support}|#{client_termfeatures}|#{client_cell_width}|#{client_cell_height}'], {
      encoding: 'utf8', timeout: 2000, env,
    });
    const [support, features, width, height] = (result.stdout ?? '').trim().split('|');
    if (!/^%[0-9]+$/.test(env.TMUX_PANE ?? '') || result.status !== 0 || support !== '1' || !features?.split(',').includes('sixel')
        || ![width, height].every(value => /^\d+$/.test(value ?? '') && Number(value) >= 4 && Number(value) <= 96)) {
      console.error('[codex-inline] 이 tmux pane의 네이티브 Sixel 지원/셀 크기를 확인할 수 없어 문자 렌더링을 사용합니다.');
      return { executable, env: { ...env, CODEX_INLINE_MEDIA: '0' } };
    }
    rendering.CODEX_INLINE_CELL_WIDTH = width;
    rendering.CODEX_INLINE_CELL_HEIGHT = height;
  }
  return { executable, env: rendering };
}

const valueOptions = new Set(['-c', '--config', '--enable', '--disable', '-i', '--image',
    '-m', '--model', '-p', '--profile', '-s', '--sandbox', '-C', '--cd', '--add-dir',
    '-a', '--ask-for-approval', '--remote-auth-token-env']);

export function isInteractiveCommand(args) {
  const bypass = ['-h', '--help', '-V', '--version', '--remote', '--no-daemon', '--oss', '--worktree'];
  if (args.some(arg => bypass.includes(arg) || arg.startsWith('--remote='))) return false;
  const commands = new Set(['agents', 'exec', 'e', 'review', 'login', 'logout', 'mcp', 'plugin',
    'app-server', 'remote-control', 'completion', 'update', 'doctor', 'sandbox', 'debug',
    'apply', 'a', 'queue', 'archive', 'delete', 'migrate-rollouts', 'unarchive', 'cloud',
    'exec-server', 'features', 'help']);
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--') return true;
    if (valueOptions.has(args[i])) { i++; continue; }
    if (args[i].startsWith('-')) continue;
    return !commands.has(args[i]);
  }
  return true;
}

// Managed workspace defaults outrank config.toml; new sessions need explicit
// overrides. Preserve saved sessions and any model/profile chosen by the user.
function latestSol(accountDir, fallback) {
  const version = slug => /^gpt-(\d+(?:\.\d+)*)-sol$/.exec(slug)?.[1].split('.').map(Number);
  let best = fallback;
  let bestVersion = version(best);
  if (!bestVersion) return best;
  let models;
  try {
    models = JSON.parse(readFileSync(join(accountDir, 'models_cache.json'), 'utf8')).models;
  } catch {
    return best;
  }
  if (!Array.isArray(models)) return best;
  for (const model of models) {
    if (model?.visibility !== 'list' || model.supported_in_api === false) continue;
    const candidate = version(model.slug);
    if (!candidate) continue;
    const difference = Array.from({ length: Math.max(candidate.length, bestVersion.length) },
      (_, i) => (candidate[i] ?? 0) - (bestVersion[i] ?? 0)).find(value => value !== 0);
    if (difference > 0) {
      best = model.slug;
      bestVersion = candidate;
    }
  }
  return best;
}

export function defaultModelArgs(args, {
  accountDir = process.env.CODEX_HOME || join(homedir(), '.codex'),
  defaultsPath = join(directory, 'defaults.toml'),
} = {}) {
  if (!isInteractiveCommand(args) && !['exec', 'e'].includes(args[0])) return args;
  if (['exec', 'e'].includes(args[0]) && ['resume', 'fork'].includes(args[1])) return args;
  let selectedModel = false;
  let selectedTier = false;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (i === 0 && ['exec', 'e'].includes(arg)) continue;
    if (arg === '--') break;
    if (/^(?:-m|-p|--model|--profile)(?:=|$)/.test(arg)
        || /^-[mp].+/.test(arg)) selectedModel = true;
    const config = arg === '-c' || arg === '--config' ? args[i + 1]
      : arg.startsWith('--config=') ? arg.slice(9)
      : arg.startsWith('-c') ? arg.slice(2) : null;
    if (/^\s*(?:model|model_reasoning_effort)\s*=/.test(config ?? '')) selectedModel = true;
    if (/^\s*service_tier\s*=/.test(config ?? '')) selectedTier = true;
    if (valueOptions.has(arg)) { i++; continue; }
    if (!arg.startsWith('-')) {
      if (arg === 'resume' || arg === 'fork') return args;
      break;
    }
  }
  // Use the same defaults for all launchers and look up Sol in the active account's catalog.
  let root = '';
  try { root = readFileSync(defaultsPath, 'utf8').split(/^\s*\[/m)[0]; } catch {}
  const setting = (name, fallback) => {
    const match = root.match(new RegExp(`^\\s*${name}\\s*=\\s*("(?:[^"\\\\]|\\\\.)*")`, 'm'));
    try { return match ? JSON.parse(match[1]) : fallback; } catch { return fallback; }
  };
  const model = selectedModel ? undefined : latestSol(accountDir, setting('model', 'gpt-6.2-sol'));
  const effort = setting('model_reasoning_effort', 'high');
  const configuredTier = setting('service_tier', 'fast');
  const tier = configuredTier === 'fast' ? 'priority' : configuredTier;
  return [
    ...(!selectedModel ? ['-c', `model=${JSON.stringify(model)}`, '-c', `model_reasoning_effort=${JSON.stringify(effort)}`] : []),
    ...(!selectedTier ? ['-c', `service_tier=${JSON.stringify(tier)}`] : []),
    ...args,
  ];
}

function main(args) {
  const native = join(directory, '../../bin/codex-native');
  const interactive = process.stdin.isTTY && process.stdout.isTTY && isInteractiveCommand(args);
  const launch = interactive ? prepareInline(native) : { executable: native, env: process.env };
  const child = spawn(launch.executable, defaultModelArgs(args), { stdio: 'inherit', env: launch.env });
  const interrupt = () => child.kill('SIGINT');
  const terminate = () => child.kill('SIGTERM');
  process.on('SIGINT', interrupt);
  process.on('SIGTERM', terminate);
  child.on('error', error => {
    console.error(`[codex-inline] ${error.message}`);
    process.exitCode = 1;
  });
  child.on('close', (code, signal) => {
    process.off('SIGINT', interrupt);
    process.off('SIGTERM', terminate);
    if (signal) process.kill(process.pid, signal);
    else process.exitCode = code ?? 1;
  });
}

if (process.argv[1] && existsSync(process.argv[1]) && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2));
}
