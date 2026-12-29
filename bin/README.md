# bin

## ropen

`ropen` copies a remote file into the connected local computer's cache and opens
it with macOS `open` or Linux `xdg-open`. Opening files no longer fills Downloads.
Use `-n` to save a permanent copy to `~/Downloads` without opening it.

On macOS, previews live in `~/Library/Caches/ropen`; on Linux they use
`${XDG_CACHE_HOME:-~/.cache}/ropen`. Each source host and absolute file path gets
its own directory, so two projects' `main.pdf` files do not overwrite each other.
Reopening the same source replaces its cached copy atomically. Cache entries
unused for 24 hours are removed the next time `ropen` opens a file.
These are disposable local copies: edits in the opened app are not uploaded to
the server, and reopening replaces local changes. Existing Downloads are kept.

### Connect normally, transfer without managing ports

Use `symlink.sh` to link both commands to this checkout on the server.
They share a Rust binary built from `bin/ssh` on first use and after source changes.
Building it requires Rust 1.88+ and Cargo. For `ropen ssh` on a client, keep the
same checkout or copy the compiled binary as `ropen`.
On the client, add the following to `~/.ssh/config`, retaining each host's
existing HostName, User, Port and other forwards:

```sshconfig
Host my-server
  ControlMaster auto
  ControlPath /tmp/ropen-master-%r-%C.sock
  ControlPersist 60
  RemoteForward /tmp/ropen-control-%r-%C.sock /tmp/ropen-master-%r-%C.sock
  ServerAliveInterval 30
  ServerAliveCountMax 3
```

On each Linux SSH server, add the following at the **end** of sshd_config,
validate with `sudo sshd -t`, then reload the SSH service. Replace `hslyu` with
the remote account. This lets a new connection replace the Unix socket left
after the previous transport exits, without changing settings for other users:

```sshconfig
Match User hslyu
  StreamLocalBindUnlink yes
Match all
```

Remove the old `RemoteForward 2222 localhost:22`. Reconnect once after changing
the client configuration; existing SSH transports do not acquire new forwards.
Then use plain SSH as usual:

```bash
ssh my-server
# On the server:
ropen -n paper.pdf
ropen figure.png
```

Alternatively, with `ropen` installed on the client:

```bash
ropen ssh my-server
ropen ssh -p 17771 user@server.example
```

The private Unix socket forwards only the SSH master's control interface.
For each transfer, `ropen` requests `-R 127.0.0.1:0:localhost:22` through that
control interface. OpenSSH chooses a free TCP port, reports it to `ropen`, and
the file is sent through that port. `ropen` cancels the port when finished,
including on transfer failure. Concurrent transfers on one transport serialize
their allocation and cleanup. No fixed port or `clear` step is required.

The server currently requires Linux and permission to run `sudo -n ss`
to identify SSH-owned sockets. The SSH/tmux session's connected client is chosen
first. Detached Codex/VS Code processes can use a sole connected client. When
several clients are available and the current one cannot be identified, choose
the intended socket explicitly with `ROPEN_CONTROL=/tmp/ropen-control-...sock`.
No arbitrary connection is selected.

### First-time setup

On macOS enable System Settings → General → Sharing → Remote Login. On Linux
enable the local SSH service. From the server run:

```bash
ropen login
```

This installs the server's public key in the connected client's authorized_keys.
If client and server usernames differ, set `ROPEN_USER=local_username`.
`--no-mkdir` requires the client's cache root (or Downloads with `-n`) to exist. Explicit
`ROPEN_PORT` and optional `ROPEN_HOST` remain available for manual tunnels, but
there is no default TCP port. Local host keys are remembered in
`~/.ssh/ropen_known_hosts` under an identity independent of the temporary port.

### Reset all of this account's SSH forwards

```bash
ropen reset --dry-run  # list affected transports
ropen reset
```

`reset` terminates this account's SSH transport processes holding forwarding
listeners, including old 2222 tunnels, ropen control channels, local/dynamic
forward listeners, and outgoing SSH commands with explicit forwarding options.
All forwards carried by those transports close. Their login sessions, including
the current one if it carries forwarding, may disconnect; reconnect normally to
use ropen again. Application servers and other users' processes are excluded.
Detached tmux sessions continue running. Outgoing reverse forwards configured
only via SSH config without a local listener/control socket cannot be discovered
from this server; reset those on their receiving server.

`ropen clear` has been removed.

## rscp

`rscp` copies files from the connected local computer to this server. It shares
`ropen`'s connection discovery, automatic port allocation, transfer lock, SSH key
and host-key settings, and cancels the temporary tunnel even if copying fails.
Use the connection and login setup above; no fixed port is required.

```bash
rscp '~/Downloads/file.pdf' .
rscp -r '~/Downloads/my folder' ./
rscp '/home/hslyu/Pictures/Screenshots/Screenshot From 2026-11-24 22-35-24.png' .
```

Single quotes, double quotes and escaped spaces all work with normal shell
syntax. Paths pasted with a single backslash before each space also work inside
quotes, as in `rscp '~/Pictures/my\ screenshot.png' a.png`. For a filename
that contains a literal backslash before a space, use an extra quote layer,
as in `rscp "'~/Pictures/my\ screenshot.png'" a.png`. `rscp` also accepts that
extra quote layer for older commands and preserves quotes embedded in filenames.
Wildcard characters are treated literally. Transfers use SCP mode
(`scp -O`) for consistent quoting across OpenSSH versions; newline characters
in source paths are not supported.

Quote `~/` paths to prevent the server shell from expanding them; the home
directory is expanded on the connected computer instead. `-r` copies
directories. `ROPEN_USER` and `ROPEN_CONTROL` select the local user and connection;
`ROPEN_PORT` and optional `ROPEN_HOST` still support manually configured tunnels.

## Unix file drops over SSH

Connect from Linux or macOS to a Linux server using the `ropen` setup above.
Drop regular files of any type, including binaries and files without extensions.
The terminal must send bracketed paste events, including inside tmux. WezTerm's
default `quote_dropped_files = "SpacesOnly"`, individually quoted absolute paths
and local `file:///` URIs are supported. For example, one paste can contain
`/home/alice/Plot\ 1.png '/mnt/USB Drive/LICENSE' file:///tmp/raw%20data.bin`.

- At an empty Zsh prompt, drop to copy into the working directory. With a
  command already on the line, the original paste widget inserts its arguments.
- Drop in Yazi's file list to copy into the current local directory on the server.
  Changing directories during transfer does not redirect it. Text fields keep
  their usual paste behavior.
- Drop in the Codex composer to attach images and insert quoted server paths
  to other files. The 18-column by 6-row preview strip sits above the text.
  Move the cursor back to edit an attachment. Small panes and terminals
  without graphics show editable labels. Codex keeps documents and submitted
  image copies under `~/.cache/rdrop/session-<pid>/`. Its running process
  protects the whole directory. After it exits, files whose access and
  modification times are both at least seven days old expire at the next check.
  Old flat cache entries follow the same age rule. Ordinary clipboard pastes
  and client originals are outside this cache. Save permanent copies using Zsh
  or Yazi before a later chat needs to reopen the local paths.

**Pasting a matching path can also transfer a file.** The terminal sends
the same event for both actions. Only use this on trusted servers. To insert
a literal path in Zsh, type the command first. In Codex, paste a sentence
that includes the path. Paths already present on the server bypass transfer.

The receiver accepts visible files under the client's `/home/$ROPEN_USER`
or `/Users/$ROPEN_USER` (default `$USER`), temporary directories and custom
mounts. It excludes dotfiles, traversal, control characters and sensitive
roots such as `/etc`, `/proc` and `/dev`. Only `ropen/<24 lowercase hex digits>/`
previews are accepted within the Linux user's `.cache` or the Mac user's
`Library/Caches`. Other Mac user Library paths are excluded. The receiver
checks the path spelling and trusts the client filesystem. A batch can contain up to 128 files in 64 KiB.
Use `rscp` for explicit transfers and `rscp -r` for directories.

The Rust helper uses the existing `rscp` tunnel and one rsync session per
batch. Text-only batches of recognized formats use SSH compression. Mixed
batches and media use the regular transport. Both ends need rsync.
A private staging directory and hard links keep incomplete files out of
the destination listing. The destination filesystem needs hard link support. Conflicts use
`name (2).ext`, `name (3).ext` and so on. Source files stay on the client.

### Paste one file or a screenshot in Codex

Copy a single regular file in the client file manager or Finder, then press
**Ctrl+V** in the SSH Codex composer. The footer shows `Receiving <filename>`
while the file transfers. Images attach directly. Other files insert the
quoted server path. A copied file takes precedence over its thumbnail and
uses the client copy even when the same path exists on the server. The
usual path protections apply. Drag and drop to transfer multiple files.

Screenshots still work directly. The patched Linux CLI reads the client
clipboard on demand over reverse SSH. No server display or X11 forwarding
is needed. Use the terminal's normal paste shortcut for text.

- Wayland uses `wl-paste` or GJS with GTK 3. On GNOME,
  the GTK reader briefly requests focus to receive the selection.
- An X11 desktop can use `xclip` or GJS with GTK 3 locally.
- macOS uses the built-in `osascript` and AppKit.

If image paste fails, verify that `ropen` works and that the client's SSH
login can access its graphical session. The Linux helper checks the user
systemd environment and the default Wayland socket. Clipboard reads have
a 15-second SSH timeout. The overall paste deadline is two minutes.

### Install or update

On a Linux host with Rust installed, the dotfiles installer builds
`~/.local/bin/rdrop`. With `ropen` and `rscp` already linked, use this command
from the repository root to test and atomically replace just the receiver.

```bash
bin/install-rdrop
```

On hosts with a user systemd manager, the installer enables the daily
`rdrop-cleanup.timer`. Missed checks run at the next login. Every Codex drop
also runs the check. Run `rdrop --cleanup` to check now.

Receiver changes apply to the next drop. To update the integrations from
this checkout, run `codex/update --no-upgrade` and
`bash yazi/install.sh`. Restart rebuilt apps and open a new Zsh prompt.
