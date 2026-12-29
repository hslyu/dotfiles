set -eu
umask 077
platform=$(uname -s)
if [ "$ROPEN_OPEN" = 0 ]; then
    destination="$HOME/Downloads"
    if [ "$ROPEN_MKDIR" = 1 ]; then mkdir -p "$destination"; fi
    [ -d "$destination" ] || { echo "ropen: no Downloads directory" >&2; exit 1; }
else
    if [ "$platform" = Darwin ]; then
        cache="$HOME/Library/Caches/ropen"
    else
        cache="${XDG_CACHE_HOME:-$HOME/.cache}/ropen"
    fi
    if [ "$ROPEN_MKDIR" = 1 ]; then mkdir -p "$cache"; fi
    [ -d "$cache" ] || { echo "ropen: no cache directory" >&2; exit 1; }
    # Only our marked entries expire; keep the root and unrelated files intact.
    # Count full 24-hour periods even when macOS find defaults to rounding up.
    COMMAND_MODE=unix2003 find "$cache" -type d ! -path "$cache" -prune -mtime +0 -exec sh -c '
        for entry do
            if [ -f "$entry/.ropen-cache" ]; then rm -rf -- "$entry"; fi
        done
    ' sh {} +
    destination="$cache/$ROPEN_CACHE_KEY"
    mkdir -p "$destination"
    touch "$destination/.ropen-cache"
fi
file="$destination/$ROPEN_BASE"
temporary=$(mktemp "$destination/.ropen-transfer.XXXXXX")
trap 'rm -f -- "$temporary"' EXIT
trap 'exit 1' HUP INT TERM
cat > "$temporary"
mv -f -- "$temporary" "$file"
if [ "$ROPEN_OPEN" = 0 ]; then
    printf 'saved %s\n' "$file"
elif [ "$platform" = Darwin ]; then
    open "$file"
    printf 'requested open %s\n' "$file"
else
    desktop_env="$(systemctl --user show-environment 2>/dev/null || true)"
    while IFS= read -r entry; do
        case "$entry" in
            DISPLAY=*|WAYLAND_DISPLAY=*|XAUTHORITY=*|XDG_RUNTIME_DIR=*|DBUS_SESSION_BUS_ADDRESS=*|XDG_CURRENT_DESKTOP=*) export "$entry" ;;
        esac
    done <<ROPEN_DESKTOP_ENV
$desktop_env
ROPEN_DESKTOP_ENV
    if [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
        echo "ropen: saved $file, but no local desktop session was found" >&2
        exit 1
    fi
    open_log="$(mktemp "${TMPDIR:-/tmp}/ropen-open.XXXXXX")"
    if ! xdg-open "$file" </dev/null >"$open_log" 2>&1; then
        cat "$open_log" >&2
        exit 1
    fi
    printf 'requested open %s (log: %s)\n' "$file" "$open_log"
fi
