#!/usr/bin/env python3
"""Apply the local Codex features to a clean upstream checkout."""

import json
from pathlib import Path
import sys

if __package__:
    from . import patches, render
    from .manifest import TUI_MODULES
else:
    import patches
    import render
    from manifest import TUI_MODULES


class SourcePatch:
    """Read each upstream file once. Validate every edit before writing any output."""

    def __init__(self, root):
        self.root = root
        self.edits = {}

    @staticmethod
    def asset(name):
        return (Path(__file__).parent / name).read_text()

    def current(self, name):
        if name not in self.edits:
            self.edits[name] = (self.root / name).read_text()
        return self.edits[name]

    def change(self, name, old, new, *, count=1):
        text = self.current(name)
        matches = text.count(old)
        if not old or matches != count:
            raise RuntimeError(
                f'Incompatible Codex source: {name}: expected {count} matches, found {matches} for {old[:90]!r}'
            )
        self.edits[name] = text.replace(old, new)

    def before(self, name, marker, lines):
        self.change(name, marker, lines + '\n' + marker)

    def after(self, name, marker, lines):
        self.change(name, marker, marker + '\n' + lines)

    def write(self):
        for name, text in self.edits.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)


def patch_build_profile(patch):
    # Keep release optimizations across the full rendering and input path.
    # Avoid cross-crate LTO's link-time memory cost on shared hosts.
    patch.before('../../Cargo.toml', '[profile.release]',
        '''[profile.inline-release]
inherits = "release"
opt-level = 3
lto = false
codegen-units = 16
debug = "none"
strip = "symbols"
''')


def patch_ssh_sidebar(patch):
    # Keep the upstream preference locally and skip intermediate widths on SSH.
    patch.after('app/sidebar.rs', 'let animate = allowed',
        '        && !crate::terminal_capabilities::is_ssh_session()')


def raster_module():
    """Use the renderer's own cache tokens for Rust lookups across pane widths."""
    themes = render.MATH_THEMES.copy()
    default = themes.pop(render.DEFAULT_THEME)
    arms = []
    for name, colors in [*themes.items(), (None, default)]:
        token = render.math_token('display_math', '{cols}', '({w}, {h})', colors, '{source}')
        pattern = json.dumps(name) if name else '_'
        arms.append(f'        {pattern} => format!({json.dumps(token)}),')
    return (
        'pub(crate) use codex_inline_raster::*;\n'
        'pub(crate) fn math_token(theme: &str, cols: u16, [w, h]: CellSize, source: &str) -> String {\n'
        '    match theme {\n' + '\n'.join(arms) + '\n    }\n}\n'
    )


def patch_workspace(patch):
    patch.after('../../Cargo.toml', 'members = [', '    "inline-raster",')
    patch_build_profile(patch)
    patch.after('../Cargo.toml', '[dependencies]',
        '''codex-inline-raster = { path = "../inline-raster" }
lru.workspace = true''')
    patch.before('lib.rs', 'mod custom_terminal;',
        '''mod inline_raster;
mod inline_media;
mod frame_output;''')

    for local, target in TUI_MODULES.items():
        patch.edits[target] = patch.asset(local)
    patch.edits['inline_raster.rs'] = raster_module()
    patch.edits['../../inline-raster/Cargo.toml'] = patch.asset('raster.Cargo.toml')
    patch.edits['../../inline-raster/src/lib.rs'] = patch.asset('inline_raster.rs')


def apply(root):
    patch = SourcePatch(Path(root) / 'codex-rs/tui/src')
    patch_workspace(patch)
    patch_ssh_sidebar(patch)
    patches.models.patch_side_reasoning(patch)
    patches.terminal.patch_frames(patch)
    patches.terminal.patch_probe(patch)
    patches.markdown.patch_markdown(patch)
    patches.markdown.patch_view_images(patch)
    patches.clipboard.patch_drop_cache(patch)
    patches.clipboard.patch_ssh_clipboard(patch)
    patches.documents.patch_documents(patch)
    patches.accounts.patch_account_switch(patch)
    patches.terminal.patch_motion(patch)
    patches.markdown.patch_copy(patch)
    patches.accounts.patch_account_startup(patch)
    patches.accounts.patch_shared_history(patch)
    patches.composer.patch_composer(patch)
    patches.composer.patch_draft_math(patch)
    patches.terminal.patch_graphics_reattach(patch)
    patches.terminal.patch_terminal(patch)
    patch.write()


if __name__ == '__main__':
    apply(sys.argv[1])
