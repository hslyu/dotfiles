"""Check Overleaf through the user's dedicated Chrome desktop."""

import os
from pathlib import Path
import re
import shlex
import subprocess
import time


def windows(profile):
    result = subprocess.check_output(["xwininfo", "-root", "-tree"], text=True)
    titles = {}
    for line in result.splitlines():
        if str(profile) in line:
            match = re.match(r'\s*(0x[0-9a-f]+) "(.*?)":', line)
            if match:
                titles[match[1]] = match[2]
    return titles


def main():
    home = Path.home()
    profile = home / ".local/share/overleaf-browser"
    launcher = home / ".local/bin/overleaf-view"
    result = subprocess.run([launcher, "--session"], stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise SystemExit(result.returncode)

    display = ":" + os.environ.get("OVERLEAF_DISPLAY_NUM", "168")
    authority = str(Path(result.stdout.strip()) / "Xauthority")
    os.environ.update(DISPLAY=display, XAUTHORITY=authority)
    print(f"export DISPLAY={display} XAUTHORITY={shlex.quote(authority)}", flush=True)

    # A cold start already opens the dashboard. On reuse, check a fresh page
    # without reloading an editor or trusting a stale window title.
    existing = windows(profile)
    if existing:
        subprocess.run(
            [
                "google-chrome",
                f"--user-data-dir={profile}",
                "--new-window",
                "https://www.overleaf.com/project",
            ],
            check=True,
            timeout=15,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    for _ in range(60):
        for window, title in windows(profile).items():
            if window in existing:
                continue
            if title.startswith("Your projects - Overleaf"):
                print("Authenticated. Overleaf dashboard window", window)
                return
            if title.startswith("Log in to Overleaf"):
                raise SystemExit("Overleaf requires sign-in.")
        time.sleep(0.25)
    raise SystemExit("Could not confirm Overleaf access. Check the new window's title.")


if __name__ == "__main__":
    main()
