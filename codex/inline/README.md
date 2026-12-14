# Codex image, math and PDF patch

Update Codex and apply the patch:

```sh
python3 ~/dotfiles/codex/update.py
# Subsequent updates:
codex-update
# Apply local changes without upgrading the npm package:
codex-update --no-upgrade
```

The updater downloads the requested npm release (`--version VERSION` is optional),
builds or reuses the matching patched Codex, and restores the launcher.
The launcher starts Codex directly with the selected account settings.
New sessions in `codex`, `codex1`, and `codex2` use the latest available Sol
from each account's cached model list with high reasoning and Fast mode.
The launcher reads `../defaults.toml` for the reasoning and service tier and
uses its model when the account catalog has no newer Sol. This file is shared
across hosts. Account config files hold local settings such as trusted paths.
Explicit command-line settings and resumed sessions keep their own choices.
Launching a session only checks the cache; builds run through the updater.
The last installed build remains active while sources are edited or rebuilt.
Each build applies a fixed source snapshot. The updater activates it only after
placing the patched CLI and the matching npm runtime, including
`codex-code-mode-host`, in the same versioned package. Incomplete caches use
the native CLI until the updater can assemble a complete package.
Python 3, Git, Rust/Cargo (`rustup`), Node.js 20+, npm and native build tools
(a C/C++ compiler, CMake and pkg-config) are required for a fresh build.
The updater installs the Rust toolchain required by the Codex source when needed.
Display math requires Pillow, `pdflatex` with `IEEEtran`, `amsmath`, `amssymb`
and `preview`, plus `pdftoppm`. On Ubuntu these optional dependencies are:

```sh
sudo apt-get install python3-pil texlive-latex-extra texlive-publishers poppler-utils
```

Missing math dependencies leave the upstream text-math fallback available.
Restart Codex after an update.

## npm updates

When `~/.local/bin/npm` is the standard symlink to the same prefix's
`lib/node_modules/npm/bin/npm-cli.js`, the updater installs a small hook at
`share/codex-inline/npm-codex` and points that symlink to it. The original npm
CLI stays in place. System npm and existing custom launchers are left alone.

Run `npm install -g @openai/codex` or `npm update -g @openai/codex` as usual.
If npm replaces the managed Codex launcher with the native CLI, the hook runs
`codex-update --no-upgrade` for the same prefix. A new version may take several
minutes to compile. Restart Codex when the command completes. Local installs and
unrelated npm commands pass through. The updater calls npm directly to avoid
re-entering its own lock.

If a future Codex release changes the source layout, the hook reports the build
failure and log location. The native CLI remains usable. After updating the
patch, run `codex-update --no-upgrade` again. For an npm installation outside
the managed prefix, use `codex-update` for upgrades.

## Sidebar previews

On Codex versions with file-preview tabs (0.172+), PDF links open rendered pages
in the sidebar. Install Poppler (`pdfinfo` and `pdftoppm`, provided by
`poppler-utils` on Ubuntu) on the host running the CLI. No macOS helper or SSH
forwarding is needed. PNG, JPEG, GIF and WebP links use the same sidebar viewer.
Click a file link to open the sidebar. Option-click (Alt-click) runs `ropen`
using the existing SSH connection to open the file on your computer.
Use `+` or `=` to zoom in, `-` to zoom out, and `0` to reset to fit (100%).
Ctrl+wheel (or Alt+wheel) zooms; Shift+wheel pans horizontally. The plain wheel
scrolls vertically when zoomed in and changes PDF pages at fit.
Zoom ranges from 25% to 400%. Above 100%, arrows or h/j/k/l pan, and the mouse
wheel pans vertically. PgUp/PgDn and n/p always change PDF pages; Home/End jump
to the first/last page. At fit, ↑/↓, j/k, Space and the wheel also change pages.
Esc closes the preview. Zoom persists between pages; each page starts at the top.
WezTerm is detected by a terminal identity and graphics probe even if SSH/tmux
reports `xterm-256color`. Fixed viewports keep the current image visible while
the replacement uploads, then show the new image before deleting the old one.
Menus and dialogs cover only the part of the preview they overlap. Closing an
overlay restores the same page, zoom and pan.
The viewer reads through the existing workspace file RPC and renders at the
original 2200-pixel preview resolution using quality-90 JPEGs. It passes these
directly to the graphics cache, avoiding PNG compression and conversion during
redraw. A page worker preloads neighboring pages. In WezTerm each image is
uploaded once, and zoom and pan reuse it with a new crop. The SIXEL fallback
still prepares cropped viewports in a background worker. Temporary files
are removed after the tab closes and its worker finishes. Rendering has a
30-second timeout and a 32 MB input limit.

There is one updater, `../update.py`. The launcher and links to `update.py`
and `render.py` live in `~/.local/share/codex-inline`. Compiled binaries and
build caches stay in `~/.cache/codex-inline`.
Keep this checkout available after installation.

To deploy the patch to an SSH host, push the desired commit to `origin/main`
and run `bash ~/dotfiles/codex/deploy-inline.sh SSH_HOST`. The script builds
against the host's installed Codex version from a separate release checkout.
Pass `--launchers-only` before the host name to keep its active patched build.

- `patch.py` connects the renderer to Codex Markdown, viewed images, terminal
  redraw and focus events. Source changes are fingerprinted by the updater.
- `frame_output.rs` buffers complete loading/reflow frames, including cursor
  and color changes. Intermediate Crossterm flushes do not expose partial text
  updates to tmux. Startup queries and output outside a frame still flush normally.
- `inline_media.rs`, `inline_kitty.rs`, `inline_raster.rs` implement Rust image
  preparation, bounded caches, scrolling and tmux cleanup. WezTerm uploads an
  image once and reuses placements/crops; eligible JPEGs keep original bytes.
  Other clients use native SIXEL. All tmux queries have null stdin and timeouts.
- `render.py` prepares display math.
- `sidebar_pdf.rs` renders PDF pages with Poppler and uses the existing inline
  image painter for WezTerm over SSH/tmux.
