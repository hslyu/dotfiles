# Codex image and math patch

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
Launching a session only checks the cache; builds run through the updater.
The last installed build remains active while sources are edited or rebuilt.
Each build applies a fixed source snapshot and is activated only after success.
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
