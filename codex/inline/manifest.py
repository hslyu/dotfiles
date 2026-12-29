"""Files shared by the build fingerprint, snapshot writer and patcher."""

PATCH_SCRIPTS = (
    'patch.py',
    'patches/accounts.py',
    'patches/clipboard.py',
    'patches/composer.py',
    'patches/documents.py',
    'patches/markdown.py',
    'patches/models.py',
    'patches/terminal.py',
)

# Local module → destination under codex-rs/tui/src.
TUI_MODULES = {
    'account_switch.rs': 'app/account_switch.rs',
    'ropen.rs': 'app/ropen.rs',
    'model_steps.rs': 'chatwidget/model_steps.rs',
    'frame_output.rs': 'frame_output.rs',
    'inline_diff.rs': 'inline_diff.rs',
    'inline_kitty.rs': 'inline_kitty.rs',
    'inline_media.rs': 'inline_media.rs',
    'inline_media/paint.rs': 'inline_media/paint.rs',
    'inline_media/terminal.rs': 'inline_media/terminal.rs',
    'sidebar_pdf.rs': 'sidebar_pdf.rs',
}

PATCH_FILES = (
    'manifest.py',
    'patches/__init__.py',
    *PATCH_SCRIPTS,
    *TUI_MODULES,
    'inline_raster.rs',
    'raster.Cargo.toml',
    'render.py',
)
