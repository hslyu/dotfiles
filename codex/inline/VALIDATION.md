# Codex 0.180.0 deployment checks — 2026-12-23

The patched CLI fingerprint is `7e255a3eba2d1c04`. Updating the launcher,
updater or history importer alone leaves this fingerprint unchanged.

| Check | Coverage |
|---|---|
| `python3 codex/test_release.py` | Cached lookup without Node, package rollback, repair restrictions, malformed input, repeat imports and preservation of local titles |
| `cargo test --locked --release --manifest-path codex/launcher/Cargo.toml` | Rust event parsing, runtime fallback, login selection, bounded concurrent queries, quota checks and account isolation |
| `test_side_reasoning.py` | Local mock provider, parent and side conversations, picker order, keyboard navigation and session-only changes |
| `test_focus.py` | Private tmux server, simulated WezTerm focus changes, image reuse and cleanup on a real tmux window switch |

An isolated prefix was tested with the cached npm package, a second install
through the npm hook, `--no-upgrade` and `--launchers-only`. No login or live
provider was needed for these checks. For the terminal tests, see the
[commands in the README](README.md#terminal-performance).

The 160 focused TUI tests passed with a temporary home, the original snapshot
files and no inherited Codex session or provider environment. Run the suite
in that environment even when the update was requested inside Codex.

The title import benchmark used 100,000 synthetic JSON lines and one pending
title matching the last line. Python peak allocation during the destination
scan fell from 19,604 KiB to 12 KiB. For the updater's cached lookup through
`codex-native`, the median of 21 alternating runs fell from 62.8 ms to 28.0 ms
on the same Linux host. This measures the cache command only.

# Codex 0.177.4 regression checks — 2026-12-17

Patch fingerprint `6735fff5c66fdbb8`. Run the launcher tests from the README
and check the following with isolated homes before promoting a new release.

| Scenario | Expected result |
| --- | --- |
| Resume a parent with an attached side chat under its original login | The saved chat opens and shows its earlier answer. |
| Switch logins with shared history enabled and resume the parent | The same chat opens from the sidebar. |
| Repeat without shared history using a different login on the same store | The other login's saved chat stays hidden. |
| Drag inside the left or right half of a wide display formula | The clipboard contains the complete original LaTeX. |
| Select two displays with identical bodies and different delimiters, in either direction | Each appears once with its own delimiters and the intervening text. |
| Select ordinary text between formulas | Only the selected text is copied. |

The local mock provider and terminal tests passed on Linux x86_64.
The account filter change is limited to saved side chat discovery.
The deletion query retains its original account scope.

# Codex 0.172.0 compatibility — 2026-11-30

Installed CLI: `0.172.0`, fingerprint `0227fbc9293e177f`.

The patch accepts both visibility forms of the resize/reflow draw method,
preserves the new upstream startup graphics probe and input replay parser,
appends viewed images through the hyperlink-aware transcript path, and retains
the new upstream image-ID/move handling around local media painting.

`codex-update --no-upgrade` builds and activates the matching CLI; repeating it
uses the cache. Python's 13 updater/source/renderer tests pass against both
0.166.0 and 0.172.0 sources, exercising both draw visibility forms. The two
launcher tests and two standalone frame-writer tests also pass.
The concrete-terminal constructors in upstream app test fixtures are wrapped
as well. With `NO_COLOR` unset for color/ANSI assertions, all 23 custom-terminal
tests (including all four viewed-image display paths) and 29 terminal-probe
tests pass. The first color-test run inherited `NO_COLOR=1`; no snapshots were
accepted or changed to accommodate that environment.

Real PTY smoke checks start and exit both the standalone CLI and installed
router without inference requests, panics, or nonzero exits. The installed
router stays connected during the check and emits no missing-patch warning.
Evidence: `~/.cache/codex-inline/startup-0.172.json`,
`startup-remote-0.172.json`, and `tests-0.172-rust-final.log`.
The final build reuses the existing checkout after comparing every patch
output against a fresh application from an immutable patch snapshot, then
builds and adopts it with the matching fingerprint. Evidence:
`verification-0.172-source.json` and `build-0.172.0-0227fbc9293e177f.log`.
These checks do not establish visual rendering on a physical terminal client.
