# Codex 0.180.0 local verification — 2026-12-29

## Rust migration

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
