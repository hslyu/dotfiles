if [ "$(uname -s)" = Darwin ]; then
    exec /usr/bin/osascript -l JavaScript <<'JXA'
ObjC.import('AppKit')
const board = $.NSPasteboard.generalPasteboard
const items = board.pasteboardItems
let files = []
for (let i = 0; i < items.count; ++i) {
    const url = items.objectAtIndex(i).stringForType($.NSPasteboardTypeFileURL)
    if (!url.isNil()) files.push(ObjC.unwrap(url))
}
if (files.length) {
    $.NSFileHandle.fileHandleWithStandardOutput.writeData($('rdrop-uri:' + files.join('\n')).dataUsingEncoding($.NSUTF8StringEncoding))
} else {
    let data = board.dataForType($.NSPasteboardTypePNG)
    if (data.isNil()) {
        const tiff = board.dataForType($.NSPasteboardTypeTIFF)
        if (!tiff.isNil()) data = $.NSBitmapImageRep.imageRepWithData(tiff).representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}))
    }
    if (!data.isNil()) $.NSFileHandle.fileHandleWithStandardOutput.writeData(data)
}
JXA
fi

# SSH logins typically lack the graphical session environment. Never eval it.
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
if [ -z "$WAYLAND_DISPLAY" ] && command -v systemctl >/dev/null; then
    while IFS='=' read -r key value; do
        case "$key" in
            WAYLAND_DISPLAY|DISPLAY|XAUTHORITY) export "$key=$value" ;;
        esac
    done <<ENV
$(systemctl --user show-environment 2>/dev/null)
ENV
fi
if [ -z "$WAYLAND_DISPLAY" ] && [ -S "$XDG_RUNTIME_DIR/wayland-0" ]; then
    export WAYLAND_DISPLAY=wayland-0
fi
# Only request a file list when the desktop explicitly advertises one.
# Never interpret plain clipboard text as a filename.
types=
if [ -n "$WAYLAND_DISPLAY" ]; then
    export GDK_BACKEND=wayland
    if command -v wl-paste >/dev/null; then
        types=$(wl-paste --list-types)
        read_type() { wl-paste --no-newline --type "$1"; }
    fi
elif command -v xclip >/dev/null; then
    read_type() { xclip -selection clipboard -out -target "$1"; }
    types=$(read_type TARGETS)
fi
if [ -n "$types" ]; then
    if printf '%s\n' "$types" | grep -Fxq text/uri-list; then
        printf 'rdrop-uri:'
        read_type text/uri-list
        exit $?
    elif printf '%s\n' "$types" | grep -Fxq x-special/gnome-copied-files; then
        printf 'rdrop-uri:'
        read_type x-special/gnome-copied-files | sed '1{/^copy$/d;/^cut$/d;}'
        exit $?
    fi
    read_type image/png && exit 0
fi

# GNOME Wayland hands the selection to focused clients. Request focus
# briefly, keep PNG bytes intact, and encode other bitmap types only once.
exec gjs -c '
imports.gi.versions.Gtk = "3.0"
imports.gi.versions.Gdk = "3.0"
const {Gtk, Gdk, Gio, GLib} = imports.gi
Gtk.init(null)
const board = Gtk.Clipboard.get(Gdk.Atom.intern("CLIPBOARD", false))
if (Gdk.Display.get_default().get_name().startsWith("wayland")) {
    const window = new Gtk.Window({title: "Paste from clipboard", decorated: false})
    window.set_default_size(1, 1)
    GLib.timeout_add(0, 25, () => {
        if (!board.wait_for_targets()[0]) return true
        Gtk.main_quit()
        return false
    })
    GLib.timeout_add(0, 1500, () => { Gtk.main_quit(); return false })
    window.present()
    Gtk.main()
}
const read = type => board.wait_for_contents(Gdk.Atom.intern(type, false))?.get_data()
let files = board.wait_for_uris()
if (!files?.length) {
    const copied = read("x-special/gnome-copied-files")
    if (copied?.length) {
        const [action, ...uris] = imports.byteArray.toString(copied).trimEnd().split(/\r?\n/)
        if (action === "copy" || action === "cut") files = uris
    }
}
const data = files?.length ? imports.byteArray.fromString("rdrop-uri:" + files.join("\n"))
    : read("image/png") ?? board.wait_for_image()?.save_to_bufferv("png", [], [])[1]
if (!data?.length) imports.system.exit(1)
new Gio.UnixOutputStream({fd: 1, close_fd: false}).write_all(data, null)
'
