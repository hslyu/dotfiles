# Yazi PDF preview

Run `./yazi/install.sh` from dotfiles to build and install the pinned Yazi in Cargo's bin directory. The build needs Git, a C compiler, and Rust 1.95 or newer. Use the existing dotfiles symlink for `~/.config/yazi`.

Install Poppler's `pdfinfo`, `pdftoppm`, and `pdftotext` on the server. FFmpeg provides lossless WebP compression when available. The interactive preview uses WezTerm through tmux with Kitty graphics, mouse reporting, focus events, and passthrough enabled.

Yazi renders the first page of nearby PDFs at preview resolution in the background, one file at a time. Selecting a PDF uses that page when it is already prepared.

Use `+` or `=` to zoom in, `-` to zoom out, and `Ctrl-R` to reload the preview. Image zoom uses ImageMagick. In PDFs, the wheel changes pages at fit and scrolls the page when zoomed in. Drag over PDF text and release to copy it to the terminal client's clipboard. Yazi briefly displays `Yanked` after the copy.
