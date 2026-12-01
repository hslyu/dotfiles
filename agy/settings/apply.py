#!/usr/bin/env python3
"""Apply the shared Antigravity CLI settings to this user's config."""

import json
from pathlib import Path
import tempfile


def apply(destination):
    defaults = json.loads(Path(__file__).with_name("settings.json").read_text())
    original = destination.read_text() if destination.exists() else None
    current = json.loads(original) if original is not None else {}
    merged = current | defaults
    if merged == current:
        return

    destination.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    if original is not None:
        with tempfile.NamedTemporaryFile(
            mode="w", encoding="utf-8", prefix="settings.json.backup-",
            dir=destination.parent, delete=False,
        ) as backup:
            backup.write(original)
    with tempfile.NamedTemporaryFile(
        mode="w", encoding="utf-8", prefix=".settings-", dir=destination.parent, delete=False,
    ) as output:
        temporary = Path(output.name)
        try:
            json.dump(merged, output, ensure_ascii=False, indent=2)
            output.write("\n")
            output.close()
            temporary.replace(destination)
        finally:
            temporary.unlink(missing_ok=True)


if __name__ == "__main__":
    apply(Path.home() / ".gemini" / "antigravity-cli" / "settings.json")
