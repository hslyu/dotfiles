# Codex 0.180.0 local verification — 2026-12-30

## Scrolling with two WezTerm clients — 2026-12-31

A private tmux 3.6a session used two simulated WezTerm clients at 172 × 39
and 190 × 45 cells, with 22 × 48 and 20 × 44 pixels per cell. A local
provider displayed a formula in the main chat and a chart in the side chat.
After both images loaded, each chat received 12 alternating wheel events.
The table counts bytes sent by tmux to the 172-column client, including text.

| Scrolled chat | Before | After |
|---|---:|---:|
| Main | 5,132,901 | 20,160 |
| Side | 4,643,292 | 15,030 |

Both clients kept the same image and placement IDs. Neither received
uploads, deletions or SIXEL during scrolling. Only the scrolled image
changed position. A single WezTerm client also passed. With one missing
probe reply or forced SIXEL, Codex sent only the moving image to tmux.
tmux can still redraw other native SIXEL layers. These checks measure the
terminal stream and do not test macOS display timing.

A separate Rust benchmark measured preparation of a one-row scroll with
cached images. It compared the first flicker fix with the optimized version
that reuses formatted placement commands. Each value is the median of 11
alternating runs pinned to one CPU. It excludes text layout and terminal I/O.

| Visible placements | First fix | Optimized |
|---|---:|---:|
| 2 | 699 ns | 202 ns |
| 8 | 2,705 ns | 716 ns |
| 32 | 13,415 ns | 2,701 ns |
| 128 | 88,302 ns | 10,992 ns |

## Astra shortcut boundaries

In isolated tmux sessions, a local Responses fixture confirmed the requested
model and effort in both main and side chats. From Astra 6.3 Low, `Alt+,`
selected Astra 6.2 Max. `Alt+.` reversed that step. Three more presses at
Astra 6.3 Max kept the same model and effort. The shared config stayed
byte-for-byte identical.

A synthetic catalog placed Sol between Astra versions and included Astra
6.10, a hidden 6.11, and models with only Ultra or Persistent. The shortcuts
reached 6.10 and stopped there. The picker retained its original order.
All 32 focused TUI tests passed in a temporary source tree with the upstream
test fixtures adapted for the local terminal, history and preview interfaces.

An isolated Rust benchmark counted allocations in `adjacent_model_step`
for both directions from each visible model in an 11-entry catalog.
Borrowing presets reduced the mean from 212.7 to 10.6 allocations per lookup.
This measurement excludes key dispatch, rendering and network requests.

## Long display formulas

With 88 available columns and 22 × 48 pixel cells, render
`$$a\xrightarrow{\hspace{12em}}b\xrightarrow{\hspace{12em}}c$$`.
The arrows and all three letters now fit on one line (67 × 1 cells).
The old template broke the expression across two lines (61 × 3 cells).

With the old cache still present, a formula with three underbraces went
from 61 × 7 to 65 × 4 cells. Every width from 65 to 240 reused the same
normal and selected images with TeX disabled. At 64, 56, 48, 36 and 28
columns, each scaled image matched its composer preview byte for byte.
Explicit line breaks, tags, colors, fractions, cases and matrices retained
identical normal and selected PNGs across four themes and two cell sizes.

In a 92-column terminal, dragging across either end of the formula copied
all 243 bytes of LaTeX. Pasting it produced a 1430 × 192 pixel preview,
matching the transcript. Reusing the RGB slice produced byte-identical
SIXEL output for 380 packets with and without tmux.

## Formula rendering and cache compatibility

Build `39f56b2c237e5189` used four themes, two cell sizes and three widths.
All 160 formula cache files matched the previous renderer byte for byte. The same check passed
for 296 image and PDF cache files. With TeX unavailable the new renderer
reused existing entries. With TeX restored, removing normal or selected
pixels, corrupting metadata or dropping the selection key rebuilt the
original files.

The tint comparison covered all 16,777,216 RGB values for normal and
selected output with the gold palette. Both outputs matched exactly.
The following medians cover 11 alternating runs of 300 passes each on
one CPU, including resetting a 792 × 144 grayscale input before each
pass. They exclude TeX, image encoding and terminal I/O.

| Tint pass | Before | After |
|---|---:|---:|
| Normal | 969 µs | 131 µs |
| Selected | 493 µs | 91 µs |

In an isolated terminal, five mouse drags returned the same LaTeX with
the original delimiters. Pasting the copied formula into the composer
produced an identical SIXEL preview. Switching between two Codex windows
and a text window left only the visible window's placements. At 32 and
64 MiB, pane setup took one tmux invocation instead of two. A 1 MiB
input buffer needed a second call to raise the limit to 32 MiB.

## Formula cleanup after a late graphics probe

Start tmux with `allow-passthrough on` and focus events enabled. Resume a
conversation containing two visible display formulas in a detached window.
Select that window, confirm Kitty graphics, then switch to a text window.
Check that the client receives a delete for each placement and that switching
back restores the same IDs without uploading either image again.

In a private tmux 3.6a server with a simulated WezTerm client, the prior build
sent zero deletes after a background start. Build `395ae333b4c434a1` sent
both deletes on all nine switches. The foreground startup case and two more
switches after attaching a fresh client also passed. The text pane retained
`allow-passthrough on`. These checks capture terminal output and do not
measure pixels on a physical Mac display.

## Rust migration — 2026-12-29

The Rust updater applied patch `b9ab8b225b0d5041` to upstream tag
`rust-v0.180.0`. A fresh application reproduced the source used for the
optimized build, excluding the Cargo-generated lockfile. In an isolated home,
npm `latest` installed 0.180.0. The updater reused that release, refreshed
the launcher, rejected a mismatched fingerprint and restored the npm package
on a simulated activation failure. Mock repair responses exercised patch
and compiler retries and rejection of an out-of-scope path.

All 24 formula images matched the original dimensions. The cache keys for
display and selection were unchanged. Eighteen images matched pixel for
pixel. The six resized images differed by at most 0.166 out of 255 in mean
absolute error per channel. The median of six cold renders was 111 ms in
Rust and 157 ms with the previous helper on this host.

Private tmux sessions verified focus changes, restoration without a fresh
upload, file drops, clipboard paste, side chat model shortcuts and account
switching. The provider and SSH transport were local fixtures. History checks
used temporary SQLite databases with duplicate and divergent rollouts,
writer locks, archived threads, binary fields, related rows, titles and goals.

## Previous release

The npm `latest` tag resolved to 0.180.0. Patch `15fc63983a9fb69f` built
against the corresponding upstream Rust tag. A temporary home exercised
npm installation, cache lookup, launcher-only updates, reuse of the installed
version and rejection of a mismatched build fingerprint.

Compared with `c97052021ff5b948`, 564 Rust image and PDF cases produced
identical metadata and image bytes. Another 59,475 navigation and crop
cases matched. The Python fallback produced the same SIXEL bytes in 63
encoding cases and 288 slice and resize cases.

The following microbenchmarks ran on one Linux CPU with alternating versions.
These medians measure the listed operation alone.

| Operation | Previous | Current |
|---|---:|---:|
| Evict an entry and insert a new one at the 256-entry cache limit | 253 ns | 28 ns |
| Filter a graphics reply around an 8 KiB paste | 7.04 µs | 2.78 µs |
| Format one chat-list row | 552 ns | 447 ns |
| Encode a noisy 896 × 384 image in the Python fallback | 411 ms | 287 ms |

A temporary checkout passed 394 focused TUI checks, 22 launcher checks
and 36 Python checks. The private tmux session replayed 12 scroll moves
with Korean text under the image placements. The application reused
uploaded pixels and cleared the covered text. This checks the terminal
stream and pane contents. A physical Mac display was outside the check.

## Earlier measurements

Patch `c97052021ff5b948` was compared with `037bc300754f2dec` on the same
Linux host. The table gives medians across seven alternating runs on one CPU.
Each row measures the named operation. Full frame time also includes terminal
I/O and the client's own drawing.

| Operation | Previous | Current |
|---|---:|---:|
| Look up a cached formula after changing the available width | 24.10 ms | 0.013 ms |
| Process Markdown with Korean text, math and an image | 380 µs | 169 µs |
| Encode an 896 × 384 many-color SIXEL image | 8.34 ms | 4.68 ms |
| Find exposed cells after moving a 150 × 32 image by one row | 6.92 µs | 0.43 µs |
| Prepare moves for eight Kitty placements | 3.87 µs | 2.89 µs |

The formula measurements used 19 new widths per run with a warm disk cache.
Across four themes, fallback values, two cell sizes and four widths, Rust
reused 144 cached layouts without launching Python. Missing PNGs and missing
or malformed metadata triggered regeneration. The original TeX copy text
and both normal and selected images were preserved.

The account launcher wrote the same eight-login JSON in a single file write,
down from 515 writes. Median time including replacement fell from 758 µs to
46 µs across 11 paired runs.

A private tmux server simulated a WezTerm client. All 12 scroll moves kept
the area under the image free of stale Korean characters and reused the
uploaded image. The check covered tmux state and the terminal output stream.
The physical Mac display was outside this check.

Verification used a temporary copy with 394 focused TUI checks, 25 launcher
and event parser checks, and 33 Python checks. The release build and
installation used the production sources. Patches also applied to 0.177.4
and 0.179.0. Only 0.180.0 was built.

## History import and updater measurements — 2026-12-23

The title import benchmark used 100,000 synthetic JSON lines and one pending
title matching the last line. Python peak allocation during the destination
scan fell from 19,604 KiB to 12 KiB. For the updater's cached lookup through
`codex-native`, the median of 21 alternating runs fell from 62.8 ms to 28.0 ms
on the same Linux host. This measures the cache command only.

## Behavior of saved conversations and formula selection

| Scenario | Expected result |
| --- | --- |
| Resume a parent with an attached side chat under its original login | The saved chat opens and shows its earlier answer. |
| Switch logins with shared history enabled and resume the parent | The same chat opens from the sidebar. |
| Repeat without shared history using a different login on the same store | The other login's saved chat stays hidden. |
| Drag inside the left or right half of a wide display formula | The clipboard contains the complete original LaTeX. |
| Select two displays with identical bodies and different delimiters, in either direction | Each appears once with its own delimiters and the intervening text. |
| Select ordinary text between formulas | Only the selected text is copied. |
