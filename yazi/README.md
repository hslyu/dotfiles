# Yazi PDF preview

Run `./yazi/install.sh` from dotfiles to build and install the pinned Yazi in Cargo's bin directory. The build needs Git, a C compiler, and Rust 1.95 or newer. Use the existing dotfiles symlink for `~/.config/yazi`.

Install Poppler's `pdfinfo`, `pdftoppm`, and `pdftotext` on the server. FFmpeg provides lossless WebP compression when available. The interactive preview uses WezTerm through tmux with Kitty graphics, mouse reporting, focus events, and passthrough enabled.

Yazi prepares first-page thumbnails for PDFs around the visible file list, one at a time. The PDF preview shows a small first image while the full-resolution page renders in the background. The full-resolution image replaces it in place.

Use `+` or `=` to zoom in and `-` to zoom out. At zoomed-in levels, the wheel scrolls the page. At fit, it changes pages. Drag over text to select it and release to copy.
