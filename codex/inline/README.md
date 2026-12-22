# Codex image, math and PDF patch

Update Codex and apply the patch:

```sh
python3 ~/dotfiles/codex/update.py
# Subsequent updates:
codex-update
# Apply local changes without upgrading the npm package:
codex-update --no-upgrade
# Rebuild just the launcher and refresh its support files:
codex-update --launchers-only
```

The updater downloads the requested npm release (`--version VERSION` is optional),
builds or reuses the matching patched Codex, and restores the launcher.
The [Rust launcher](../launcher) selects the account and checks the local
runtime. With a matching installed runtime, startup
and account queries run directly in Rust. The original npm entry point remains
available as a fallback. Python handles installation, legacy cache lookup,
explicit history imports and display math.
New sessions take their model, reasoning effort and service tier from the
shared config, with fallbacks in `../defaults.toml`. The packaged Astra model
selects the latest compatible Astra in the chosen login's catalog. A different
configured model stays pinned. Explicit command-line overrides and saved
session settings still take precedence.
Launching a session only checks the cache; builds run through the updater.
The last installed build remains active while sources are edited or rebuilt.
Each build applies a fixed source snapshot. The updater activates it only after
placing the patched CLI and the matching npm runtime, including
`codex-code-mode-host`, in the same versioned package. The native CLI remains
available as `codex-native`.
Python 3, Git, Rust 1.88+ and Cargo (`rustup`), Node.js 20+, npm and native build tools
(a C/C++ compiler, CMake and pkg-config) are required for a fresh build.
The updater installs the Rust toolchain required by the Codex source when needed.
Display math requires Pillow, `pdflatex` with `IEEEtran`, `amsmath`, `amssymb`
and `preview`, plus `pdftoppm`. On Ubuntu these optional dependencies are:

```sh
sudo apt-get install python3-pil texlive-latex-extra texlive-publishers poppler-utils
```

Missing math dependencies leave the upstream text-math fallback available.
Restart Codex after an update.

The updater builds the launcher separately with its checked-in Cargo lockfile.
`--launchers-only` needs Cargo and keeps the active Codex build. To run the
launcher tests from the repository root, use
`cargo test --locked --manifest-path codex/launcher/Cargo.toml`.

## Accounts and saved chats

```sh
codex accounts                               # Show logins, remaining usage and shortcuts
codex accounts link                          # Repair shortcuts and shared settings
codex accounts add                           # Sign in repeatedly, then press Ctrl+C to finish
codex accounts import                        # Import existing local chats into ~/.codex
codex resume                                 # Open the native picker across accounts and folders
codex resume --last                          # Resume the most recently updated chat
codex-isa.kim resume                         # Pin an account using its local shortcut
codex --account user@example.org resume      # Select a login by email
codex --account user@example.org:sci resume  # Select a workspace for a shared email
codex --account auto resume                  # Compare all logins before opening the picker
codex chats --list --archived                # Print archived chats
codex --account other login --device-auth    # Register another account
```

Use the first column of `codex accounts` as the selector. When an email occurs
more than once the launcher adds the plan, then the local name if needed.
The last column shows the matching `codex-NAME` command. Its `~/.codex-NAME`
link points at the same login as `codex --account NAME`. Names come from the
part of the email before `@`. If a name is taken, the launcher adds the plan
and, if needed, a number. The launcher keeps these names local to each host.
The primary login stays in `~/.codex`. Additional logins have private homes
under `~/.codex/accounts/NAME`. Each login keeps its own credentials. Press Ctrl+C at the next device prompt to finish adding accounts.
The launcher skips an existing combination of user and workspace.
`codex accounts import` copies chats into
`~/.codex` and preserves the source homes. Run it again after any sessions from
before the import finish to pick up their latest turns. Use `/resume` within a
running session to open the same picker. After resuming a local conversation
with shared history enabled, the sidebar also lists its saved, unarchived
side chats across logins. Open a side chat to read its messages. They stay
separate from the main conversation's model context. Use `codex resume --include-non-interactive`
to include background and scripted sessions.

### Shared settings

On each host, edit `~/.codex/config.toml` or change preferences in any
managed login. All managed homes link to the primary config, including its
approval policy, sandbox, model, TUI, MCP and project trust settings.
Named profiles (`~/.codex/NAME.config.toml`) are linked on registration
and refreshed when launching with `-p` or `--profile`. A profile can override
the shared model and service tier. Values stored directly in a shared config
are visible to every managed login on this host.
The primary home's `AGENTS.md`, `AGENTS.override.md`, `hooks.json`, `hooks/`,
`agents/`, `rules/`, `skills/`, `prompts/` and `themes/` are shared too.
Credentials, `.env`, account caches and runtime databases stay separate.
History sharing is configured independently.

The updater runs `codex accounts link`. Each account's previous settings are
moved to a private `~/.codex-backups/settings-NAME-*` directory before linking.
The primary settings win. Review the backup for custom rules or settings
you want to bring over. Both `codex accounts add` and
`codex --account NAME login --device-auth` link new accounts automatically.
Existing conversations can restore their own saved permissions on resume.

### Login selection

With shared history enabled, each interactive `codex` launch checks all
logins in parallel and selects the one with the highest remaining percentage.
For each login the launcher uses the lowest percentage across all reported
windows. For example, 99% left over five hours and 51% left over seven days
counts as 51%. Ties favor the default login, then local names in sorted order.

A spending cap can coexist with included usage. A login qualifies when the
server confirms ordinary usage is allowed, reports no active rate limit and
shows capacity in every window. A credit balance alone never qualifies a login.
The launcher skips logins whose usage it cannot verify. If none qualify,
startup stops.
You can type or paste during the check. The login stays fixed for the session.

Use `--account auto` for the same comparison before launch. A named
`--account`, a shortcut or an inherited `CODEX_HOME` pins a login.
Older builds and homes with a per-account `.env` use the pre-launch check
so startup reads the correct
environment. Deferred startup uses a private, per-process home link and a
local socket. The launcher removes them when the CLI exits.

The launcher caches email and plan labels for up to 24 hours in owner-only
files under `$XDG_CACHE_HOME/codex-inline/account-labels` (by default
`~/.cache/codex-inline/account-labels`). Changes to the login file, account
config or reported plan trigger a fresh lookup. Run `codex accounts` to refresh
all labels. Usage limits and credentials are never stored in this cache.

## Terminal performance

The updater uses the Cargo `inline-release` profile for the whole CLI. It
inherits `release`, uses optimization level 3, strips symbols and disables
cross-crate LTO to limit peak linker memory. The first rebuild may take
several minutes. The profile name and patch sources determine the cache key.
Existing sessions keep their running binary. Restart Codex after installation.

On SSH connections Codex draws the sidebar at its final width immediately.
This avoids repeated transcript wrapping and intermediate frames during the
slide. Local terminals retain the configured animation preference. Mouse
selection, wheel events, and other animations use their existing behavior.

When another app takes focus, the active tmux pane keeps its WezTerm
formulas and images. Idle placement refreshes pause until focus returns.
Switching tmux windows or panes still clears the old pane's placements.
The same client can restore them without uploading the pixels again.

To test focus changes on Linux with tmux 3.6a, Python `pexpect` and the math
dependencies above, run the following from the repository root. The test
uses a private tmux socket, a temporary Codex home and a simulated WezTerm
client. Pass the patched CLI binary directly.

```sh
python3 codex/test_focus.py ~/.cache/codex-inline/active/codex-0.179.0
```

Run `python3 codex/test_release.py` from the repository root to check the
build profile, binary lookup, cache separation and sidebar patch. Deployment
runs these checks and the launcher tests in the release checkout. Its SSH
connection is isolated so the next interactive login can use its own
configured forwards.

## npm updates

When `~/.local/bin/npm` is the standard symlink to the same prefix's
`lib/node_modules/npm/bin/npm-cli.js`, the updater installs a small hook at
`share/codex-inline/npm-codex` and points that symlink to it. The original npm
CLI stays in place. System npm and existing custom launchers are left alone.

Run `npm install -g @openai/codex` or `npm update -g @openai/codex` as usual.
When npm updates the package or replaces its launcher, the hook runs
`codex-update --no-upgrade` for the same prefix. A new version may take several
minutes to compile. Restart Codex when the command completes. Local installs and
unrelated npm commands pass through. The updater calls npm directly to avoid
re-entering its own lock.

If a future Codex release changes the source layout, the hook reports the build
failure and log location. The native CLI remains usable. After updating the
patch, run `codex-update --no-upgrade` again. For an npm installation outside
the managed prefix, use `codex-update` for upgrades.

## Display math colors

The default `gold` preset uses gold text on the WezTerm background.
Run `CODEX_INLINE_MATH_THEME=terminal codex` to match both colors in
`wezterm/wezterm.lua`. The `mint` preset keeps the terminal background,
while `lavender` adds a tinted background. Unrecognized values fall back
to `gold`. Each palette has its own math cache.

## Copying display math

Drag across any part of a rendered formula in the transcript to copy the
original LaTeX, including its `$$…$$` or `\[…\]` delimiters. Selecting several
rows of one formula copies it once. The entire visible formula switches to
dark text on a light background until the selection clears. Use the ordinary
Codex selection gesture.
A selection made directly by the terminal or tmux cannot access the source.

## Composer math preview

In the local chat composer, enter or paste a complete expression using
`$…$`, `$$…$$`, `\(…\)` or `\[…\]`. The expression nearest the cursor
appears above the editable source in the transcript math palette. Moving
the cursor between formulas changes the preview. The submitted message
retains its LaTeX and delimiters.

The background worker keeps only the current preview in memory outside
the temporary TeX directory. It skips Markdown code, incomplete formulas,
shell mode and drafts over 64 KiB. A formula must be under 4096 bytes.
If the preview cannot fit or TeX fails, the editor still shows the source.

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
and run `bash ~/dotfiles/codex/deploy-inline.sh SSH_HOST`. The script tests
the launcher in a separate release checkout before installing it against
the host's existing Codex version. Local edits in `~/dotfiles` stay intact.
Pass `--launchers-only` before the host name to keep its active patched build.

- `patch.py` connects the renderer to Codex Markdown, viewed images, terminal
  redraw and focus events. Source changes are fingerprinted by the updater.
- `frame_output.rs` buffers complete loading/reflow frames, including cursor
  and color changes. Intermediate Crossterm flushes do not expose partial text
  updates to tmux. Startup queries and output outside a frame still flush normally.
- `inline_media.rs`, `inline_kitty.rs`, `inline_raster.rs` implement Rust image
  preparation, bounded caches, scrolling and tmux cleanup. WezTerm uploads an
  image once and reuses placements/crops; eligible JPEGs keep original bytes.
  When a new WezTerm client attaches to tmux, the foreground pane checks
  graphics support once and uploads the visible images to that client.
  Scrolling moves existing formula placements without clearing them first.
  Other clients use native SIXEL. All tmux queries have null stdin and timeouts.
- `render.py` prepares display math.
- `sidebar_pdf.rs` renders PDF pages with Poppler and uses the existing inline
  image painter for WezTerm over SSH/tmux.

## Local image drafts

On the owned screen, the Rust composer uses its existing background decoder
and the inline Kitty or SIXEL painter. Local attachments share an 18 × 6 cell
strip with one cell between previews. A count shows any remaining images.
The strip preserves image proportions. Preview packets stay in memory and the
Kitty cache reuses identical tiles. No thumbnail file is written to the media cache.

Typing starts below the images. Move back into the reference row to edit it.
Small panes and terminals without graphics keep the editable references.
Only layout changes. Undo, the original attachment, and submitted text keep
their original data. Pasting literal text such as \`[Image #1]\` adds no break.
