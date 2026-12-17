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
