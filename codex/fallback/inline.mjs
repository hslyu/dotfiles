import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const directory = dirname(fileURLToPath(import.meta.url));
export function inlineDirectory() {
  return [join(directory, '../codex-inline'), join(directory, '..')]
    .find(path => existsSync(join(path, 'update.py')));
}

export function prepareInline(native, { env = process.env } = {}) {
  const directory = inlineDirectory();
  if (!directory || env.CODEX_INLINE_MEDIA === '0') return { executable: native, env };
  const prepared = spawnSync('python3', [join(directory, 'update.py'), '--native', native, '--cached-only'], {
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
  const renderer = existsSync(join(directory, 'render.py')) ? join(directory, 'render.py') : join(directory, 'inline/render.py');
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
