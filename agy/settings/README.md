# Antigravity CLI settings

The settings file captures the model, orchestrator, and status-line choices
from snu10. Apply them to the current user with:

```sh
python3 agy/settings/apply.py
```

The script merges those three settings into the local Antigravity CLI config.
Existing workspace trust and other local settings are kept. Adapter
installation is separate.
