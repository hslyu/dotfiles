# Codex image, math and PDF patch

Update Codex and apply the patch:

```sh
~/dotfiles/codex/update
# Subsequent updates:
codex-update
# Apply changes from the working tree without upgrading the npm package
~/dotfiles/codex/update --no-upgrade
# Rebuild just the launcher and refresh its support files:
codex-update --launchers-only
```

By default, `codex-update` resolves `@openai/codex@latest` each time it runs.
The patch targets the current upstream layout. Older revisions may require
different source edits. Use `--version VERSION` to request a specific release.
The updater verifies the patched CLI and runtime in a temporary prefix before
moving the staged npm package into place. If activation fails, the updater restores
the previous package. An already verified matching release can be reused.
The [launcher](../launcher) selects accounts and imports history directly
from SQLite. The [updater](../updater) applies the Rust source patches.
The original npm entry point remains available as a fallback.
New sessions take their model, reasoning effort and service tier from the
shared config, with fallbacks in `../defaults.toml`. The packaged Astra model
selects the latest compatible Astra in the chosen login's catalog. A different
configured model stays pinned. Explicit command-line overrides and saved
session settings still take precedence.
Launching a session only checks the cache; builds run through the updater.
The last installed build remains active while sources are edited or rebuilt.
Each build applies a fixed source snapshot in a temporary checkout. Build logs
and the Cargo cache survive cleanup. If patching or compilation fails, the updater
keeps the installed launcher and its helpers. It activates a new build only after
placing the patched CLI and the matching npm runtime, including
`codex-code-mode-host`, in the same versioned package. The native CLI remains
available as `codex-native`.
Git, Rust 1.88+ and Cargo (`rustup`), Node.js 20+, npm and native build tools
(a C/C++ compiler, CMake and pkg-config) are required for a fresh build.
The updater installs the Rust toolchain required by the Codex source when needed.
Math rendering requires `pdflatex` with `IEEEtran`, `amsmath`, `amssymb`,
`xcolor` (or basic `color`) and `preview`, plus `pdftoppm`. On Ubuntu install
the optional dependencies with

```sh
sudo apt-get install texlive-latex-extra texlive-publishers poppler-utils
```

Korean in `\text{…}` uses CJKutf8 and the UHC mj fonts. Failed renders fall back to text.
Restart Codex after an update.

The launcher and updater share `../Cargo.toml` and a checked-in lockfile.
`--launchers-only` needs Cargo and keeps the active Codex build.

## Accounts and saved chats

```sh
codex accounts                               # Show logins, remaining usage and shortcuts
codex accounts --refresh                     # Wait for a fresh usage and identity check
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

### Switch accounts in a local chat

With shared history, plain `codex`, `codex resume` and `--account auto`
balance usage automatically. After a live answer in the main chat, a background
check compares each login's lowest remaining percentage across its usage
windows. Checks run at most once every two minutes per UI. A login needs
at least two percentage points more capacity to trigger a switch. If the
current login has no remaining capacity, any verified positive balance works.
While a check runs you can keep typing. A changed turn, an open menu, a draft,
an active job or a failed current-login check prevents the handoff.

Startup, `codex accounts`, `/accounts` and automatic checks share an owner-only
usage cache under `~/.cache/codex-inline/balance` (or
`$XDG_CACHE_HOME/codex-inline/balance`). It records local names, file metadata,
usage summaries and recent switch targets. Login and configuration changes
invalidate the sample. A missing or five-minute-old sample requires a fresh
check. From 90 seconds to five minutes, the launcher returns cached values
immediately and refreshes them in the background. Every manual or automatic
switch also starts a background refresh, even for a recent sample. Concurrent
panes share one refresh. Use `codex accounts --refresh` for current figures.

To spread work across panes, each target is offered once per 90 seconds,
except when the current login has run out. Refreshing usage preserves these
reservations. The login with the most capacity can change between checks.

Use `CODEX_ACCOUNT_BALANCE=0 codex` to select once at startup. A named login,
account shortcut, inherited `CODEX_HOME` or `--with-app` pins the session.
Use a pinned login for conversations that must stay in one workspace.

With shared history enabled, use `/accounts` in a main chat to check every
managed login. The current login appears first. The other
logins are sorted by their smallest remaining percentage across usage windows.
Select an available login with the arrow keys and Enter. Esc cancels.
If the menu is over a minute old, selecting refreshes it first.

Manually selecting a login pins it for this session. Both automatic and manual
switches close the local UI and run
`codex --account NAME resume --no-daemon THREAD_ID` in the same terminal.
The thread must already be saved. Finish active turns, clear pending input
and close temporary side chats before switching. Saved messages and files in
the working directory remain available. Live processes and launch-only options
may change. The next prompt can include earlier context under the selected
login. Its workspace and app permissions apply.

For SSH clipboard support, see [file drops and Ctrl+V](../../bin/README.md#unix-file-drops-over-ssh).

### Side chat model and reasoning

In the patched CLI, open `/side` with no prompt and type
`/model` in the side chat to choose a model and reasoning level before the
first question. The main conversation and shared defaults keep their settings.
Side chats support models with Standard access and exclude Persistent mode.

* Use `/model gpt-6.2-sol --reasoning=low` to set both when the model is available.
* Use `/model --reasoning=medium` to keep the current model.

In main and side chats, `Alt+.` raises reasoning one level and `Alt+,` lowers
it. On Mac, use Option for Alt. Raising past a model's highest shortcut
level selects the next model at its lowest level. The shortcuts follow
`/model` order for non-Astra models, then step through Astra versions from
oldest to newest. The menu keeps its usual order.

For example, `Option+,` at Astra 6.3 Low selects Astra 6.2 Max, and
`Option+.` takes you back to Astra 6.3 Low. If 6.3 is the newest available
Astra, `Option+.` at Max stays there. Shortcuts skip Ultra and Persistent
and affect only the focused conversation. Use the picker to select Ultra.

A new side chat normally inherits the main conversation's model and effort.
`/side <question>` sends the question immediately. Changes made afterward
apply to future turns in that side chat.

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

### Selecting a login by app

Use the launcher to check which apps are available to each login. With
shared history enabled, you can start a session or resume a chat using
the login with the most remaining usage among the matching accounts.

```sh
codex accounts apps
codex --with-app gmail
codex --with-app gmail resume
codex --with-app 'Gmail,Google Drive' resume --last
```

Put `--with-app` first. Use the names shown by `codex accounts apps`.
Matching ignores ASCII case and requires all listed apps to have enabled,
callable tools. A failed check excludes that login. If none qualifies, the
launcher stops. A plain `codex` launch keeps the usual quota selection.
Check the chosen login when the accounts have access to different mailboxes.

Each login keeps its own app connections and plugin cache. Listing apps skips
quota requests. When selecting a login with `--with-app`, the launcher skips
app discovery for logins without confirmed capacity. It checks the Codex
runtime with `app/installed` and leaves authorization
unchanged. Apps can still require renewed consent when used. Local skills
are shared separately. On Linux, `./symlink.sh --overleaf-only` links the
Overleaf skill and viewer for all managed logins on the same Unix account.
Overleaf uses its dedicated browser profile and needs no app filter.

### Login selection

With shared history enabled, each interactive `codex` launch selects the login
with the highest remaining percentage. Refreshes check up to eight logins at a time.
Listing chats across accounts uses the same concurrency limit.
For each login the launcher uses the lowest percentage across all reported
windows. For example, 99% left over five hours and 51% left over seven days
counts as 51%. Ties favor the default login, then local names in sorted order.

A spending cap can coexist with included usage. A login qualifies when the
server confirms ordinary usage is allowed, reports no active rate limit and
shows capacity in every window. A credit balance alone never qualifies a login.
The launcher skips logins whose usage it cannot verify. If none qualify,
startup stops.
You can type or paste during the check. After startup, eligible chats use
[automatic balancing](#switch-accounts-in-a-local-chat).

Use `--account auto` for the same comparison before launch. A named
`--account`, a shortcut or an inherited `CODEX_HOME` pins a login.
Older builds and homes with a per-account `.env` use the pre-launch check
so startup reads the correct
environment. Deferred startup uses a private, per-process home link and a
local socket. The launcher removes them when the CLI exits.

The launcher caches email and plan labels for up to 24 hours in owner-only
files under `$XDG_CACHE_HOME/codex-inline/account-labels` (by default
`~/.cache/codex-inline/account-labels`). Changes to the login file, account
config or reported plan trigger a fresh lookup. Run `codex accounts --refresh` to refresh
all labels. The label cache contains only identity labels and file metadata.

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

Several WezTerm clients can share cached graphics in one tmux session
when the whole window fits each client and all clients answer the Kitty
probe. The clients can use different font sizes. Scrolling the main chat
or a side chat reuses the uploaded pixels even when the images change
order. Attaching or detaching a client triggers a new capability check.
Mixed terminals and cropped windows keep the native SIXEL fallback.
Codex skips unchanged SIXEL images when the other chat scrolls.

When another app takes focus, the active tmux pane keeps its WezTerm
formulas and images. Idle placement refreshes pause until focus returns.
Switching tmux windows or panes still clears the old pane's placements.
The same client can restore them without uploading the pixels again.
When a background pane first confirms Kitty graphics after becoming visible,
Codex sets `allow-passthrough all` on that pane. This lets tmux forward
its image deletion commands after the next window switch.

If a formula from another window remains visible after an update, check
the **source** pane. An older Codex process may still have `on` even when
new sessions have `all`.

```sh
tmux list-panes -s -F '#{window_index} #{pane_id} #{pane_current_command} #{allow-passthrough}'
```

To keep that Codex process running, use `tmux set-option -p -t %N allow-passthrough all`
with its pane ID in place of `%N`. Visit the source window and switch away
again so Codex can redraw and retire its images. Leave the global setting at `on`.

Deployment checks the launcher and updater links, the active shared-history runtime and its
version against the native CLI. The SSH connection is isolated so the next
interactive login can use its own configured forwards.

## npm updates

When `~/.local/bin/npm` is the standard symlink to the same prefix's
`lib/node_modules/npm/bin/npm-cli.js`, the updater installs a small hook at
`share/codex-inline/npm-codex` and points that symlink to it. The original npm
CLI stays in place. System npm and existing custom launchers are left alone.

The hook routes `npm install -g @openai/codex` and `npm update -g @openai/codex`
through the same staging process as `codex-update`. It honors explicit versions. A new version may take
several minutes to compile. Restart Codex when the command completes.
Local installs and unrelated npm commands pass through. For mixed global
installs or additional npm flags, npm runs first and the hook calls
`codex-update --no-upgrade` when the managed package changes.
The updater calls npm directly to avoid re-entering its own lock.

### Automatic compatibility repair

When a patch no longer matches the upstream source or the Rust compiler reports
a source error, the updater asks the candidate npm Codex for one fix.
It runs `codex exec` directly in read-only, ephemeral mode with a ten-minute
timeout. This uses the native CLI's login and can consume model quota. The model
receives a diagnostic excerpt and can read relevant build sources. Set
`CODEX_INLINE_AUTO_REPAIR=0` on the update command to skip this step.

The updater accepts up to 16 exact replacements in existing production Rust
files in the temporary checkout. A patch failure can also be repaired by
replacing just the failed Rust marker. File paths and expected match counts
stay fixed. The updater retries the failed step once and requires a
successful release build and a matching CLI version. The model's changes
run in the installed CLI.
The release keeps its diagnosis and changes in `repair.json` next to
`codex-package.json`. The fix stays local to that version and patch snapshot.
Your dotfiles checkout stays unchanged.

If the repair fails, the updater reports the build log. Retry a staged upgrade
with `codex-update` or the original versioned command. The launcher uses
`active/current` to find the last successfully activated patch even if npm has
already moved to another version. It validates the package, code-mode host
and shared history support before starting. Use `codex-update --no-upgrade` to
retry the currently installed npm version. `codex-native` always runs that
native version.

## Inline and display math

Inline formulas in `$…$` or `\(…\)` fit one transcript row. Use `$$…$$` or
`\[…\]` on separate lines for larger formulas. Both the transcript and
composer scale formulas to fit. Use `aligned` with `\\` to break lines.

Place `\tag{16}` after the expression or `\end{aligned}` to show (16) beside
the formula. Use `\tag*{A}` to show A without parentheses. Copying the
formula preserves the original tag.

The renderer accepts `\color{blue}` and `\textcolor{red}{...}`. It lightens
colored accents against dark backgrounds. Selected formulas use a single
high-contrast foreground and retain their original LaTeX.

The default `gold` preset uses gold text on the WezTerm background.
Run `CODEX_INLINE_MATH_THEME=terminal codex` to match both colors in
`wezterm/wezterm.lua`. The `mint` preset keeps the terminal background,
while `lavender` adds a tinted background. Unrecognized values fall back
to `gold`. Each palette has its own math cache. Resizing a pane reuses
the full-size formula whenever it fits. Narrower panes cache a scaled
copy separately.

## Copying math

Drag across any part of a rendered formula in the transcript to copy the
original LaTeX with its delimiters. Selecting several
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

PDF links open rendered pages in the sidebar. Install Poppler
(`pdfinfo` and `pdftoppm`, provided by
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

`../update` builds the Rust launcher and updater with Cargo. The installed
executables live in `~/.local/share/codex-inline`. Versioned releases and
build caches stay in `~/.cache/codex-inline`. Keep the checkout available
for future updates.

To deploy the patch to an SSH host, push the desired commit to `origin/main`
and run `bash ~/dotfiles/codex/deploy-inline.sh SSH_HOST`. The script builds
the launcher in a separate release checkout before installing it against
the host's existing Codex version. Local edits in `~/dotfiles` stay intact.
Pass `--launchers-only` before the host name to keep its active patched build.

## Where to make changes

- `../launcher/src/main.rs` coordinates account and command selection.
  `args.rs` parses launcher options, `runtime.rs` resolves the executable and
  `startup.rs` handles selection while the composer is already visible.
- `../updater/patches/mod.rs` defines the patch order, embedded assets and
  build fingerprint. Each feature sees earlier edits in memory. Use `before`,
  `after` or `change` for a unique marker. The patcher checks every expected
  match count before writing to the temporary checkout.
- `../updater/patches/documents.rs` adds events ahead of the existing document
  handler and offline filter. Upstream bindings and guards stay intact.
- `model_steps.rs` checks shortcut eligibility against the current catalog.
  It shares the Astra version parser in `../astra.rs` with the launcher.
- `../launcher/src/history.rs` streams related table rows and checks destination threads by ID.
  Rollouts are staged before the write lock and checked again before publication.
- `frame_output.rs` buffers complete loading/reflow frames, including cursor
  and color changes. Intermediate Crossterm flushes do not expose partial text
  updates to tmux. Startup queries and output outside a frame still flush normally.
- `inline_diff.rs` protects SIXEL and stationary images from text updates.
  When a Kitty placement follows the text update, it preserves ordinary line
  clears so a wide character cannot join adjacent image cells.
- `inline_media.rs` manages layout and preparation. `inline_media/terminal.rs`
  tracks terminal geometry and focus. `inline_media/paint.rs` orders text and
  image writes and manages the raster and packet caches. `inline_kitty.rs`
  handles client placements and `inline_raster.rs` decodes images. Concurrent requests
  for the same layout share a result. Rendering runs outside the layout lock.
  Layouts, rasters and SIXEL packets have independent byte limits and use the
  workspace LRU cache. The sidebar keeps the 32 most recently used views.
  WezTerm uploads an image once and reuses placements and crops. Eligible
  JPEGs keep their original bytes.
  When a new WezTerm client attaches to tmux, the foreground pane checks
  graphics support once and uploads the visible images to that client.
  Scrolling moves existing formula placements without clearing them first.
  Other clients use native SIXEL. All tmux queries have null stdin and timeouts.
- `math.rs` prepares uncached formulas and drafts from `formula.tex`.
  It reuses existing cache keys and checks both regular and selected images.
  Cache hits skip TeX and Poppler.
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
