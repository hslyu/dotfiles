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
Existing router/account settings are preserved. npm is not wrapped.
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

There is one updater, `../update.py`. Installed support consists of two symlinks
in `~/.local/share/codex-inline`: `update.py` and `render.py`. Source stays in
dotfiles; compiled binaries and build caches stay in `~/.cache/codex-inline`.
Keep this checkout available after installation.

After committing and pushing the changes to `origin/main`, deploy to SSH hosts:

```sh
bash ~/dotfiles/codex/deploy-fallback.sh snu9
```

Deployment installs the router and builds the patch for each target's existing
Codex version, using a separate release checkout to preserve local dotfiles edits.
Required build tools and optional math dependencies must be installed on the
target first. No login credentials or compiled binaries are copied between hosts.

- `patch.py` connects the renderer to Codex Markdown, viewed images, terminal
  redraw and focus events. Source changes are fingerprinted by the updater.
- `frame_output.rs` buffers complete loading/reflow frames, including cursor
  and color changes. Intermediate Crossterm flushes do not expose partial text
  updates to tmux. Startup queries and output outside a frame still flush normally.
- `inline_media.rs`, `inline_kitty.rs`, `inline_raster.rs` implement Rust image
  preparation, bounded caches, scrolling and tmux cleanup. WezTerm uploads an
  image once and reuses placements/crops; eligible JPEGs keep original bytes.
  Other clients use native SIXEL. All tmux queries have null stdin and timeouts.
- `render.py` prepares display math. Tests and probes are development files;
  the updater does not copy them into the runtime directory.

Validation:

```sh
python3 -m unittest discover -s ~/dotfiles/codex/inline -p test_inline.py -v
node --test ~/dotfiles/codex/fallback/inline.test.mjs
python3 -m unittest discover -s ~/dotfiles/codex -p test_deploy.py -v
```

Set `CODEX_INLINE_SOURCE` to a matching upstream checkout for source-patch tests.
Real tmux regressions are opt-in with `CODEX_INLINE_TMUX_TESTS=1` and
`CODEX_INLINE_RUST_PROBE=/path/to/probe`; `build-probe.py` builds that development
probe against the CLI's dependency artifacts. See [VALIDATION.md](VALIDATION.md)
for tested versions and rendering limits. Deployment tests use local Git
repositories and a simulated SSH transport without contacting remote hosts.
