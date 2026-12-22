---
name: overleaf
description: Use the signed-in Overleaf browser on this server when the user wants to find, open, or reference Overleaf (오버리프) projects, LaTeX sources, papers or response letters. Supports overleaf.com/project URLs and Korean requests. For local-only or GitHub-only work use the requested source.
---

# Overleaf on this server

When Overleaf is requested, run `python3 ~/.codex/skills/overleaf/scripts/session.py` once to reuse the dedicated signed-in Chrome profile. The helper starts the private desktop if needed and opens the live project dashboard. It prints the X11 display and authority file path for subsequent GUI actions. The user does not need an SSH tunnel for assistant access.

Use the displayed environment for normal browser interaction. Read the dashboard, search or page through results as needed. To open a known project in this session, use `google-chrome --user-data-dir="$HOME/.local/share/overleaf-browser" "https://www.overleaf.com/project/PROJECT_ID"` with the validated 24-hex project ID. Use private temporary files for screen captures. Close only the temporary lookup windows opened by this task when done. Keep the existing browser session open. Do not enter text in the editor when the task is to read or compare. Keep output scoped to the requested projects.

If the helper reports a busy desktop, avoid competing with the user's viewer. If the status is uncertain, check the page title or retry. If Overleaf actually requires sign-in, let the user authenticate directly in the existing viewer.

For a new login, get the actual server socket path with `printf '%s\n' "$HOME/.local/share/overleaf-view/web"`. Give the user this command for their **local** terminal, substituting the absolute socket path and their SSH destination.

```sh
ssh -t -o ExitOnForwardFailure=yes -L 127.0.0.1:17868:SOCKET_PATH SSH_HOST .local/bin/overleaf-view
```

Open `http://127.0.0.1:17868/` locally. After the user signs in and disconnects with Ctrl+C, run the helper again. Avoid handling credentials or session tokens.
