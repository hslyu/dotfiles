#!/usr/bin/env bash
set -euo pipefail

repo_dir="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
commit="$(git -C "$repo_dir" rev-parse HEAD)"
update_mode=--no-upgrade
if [[ ${1-} == --launchers-only ]]; then
  update_mode=--launchers-only
  shift
fi
if [[ $# -eq 0 ]]; then
  printf 'Usage: %s [--launchers-only] SSH_HOST [SSH_HOST ...]\nDeploy the rendering patch for the installed Codex version.\nUse --launchers-only to keep the active patched build.\nPush the desired commit to origin/main before deploying.\n' "$0" >&2
  exit 2
fi

for host in "$@"; do
  printf '[codex-inline] Deploying %s to %s\n' "$commit" "$host"
  # Never seed an interactive ControlMaster with its ropen forwards disabled.
  ssh -S none -o ClearAllForwardings=yes -o BatchMode=yes -o ConnectTimeout=10 "$host" bash -s -- "$commit" "$update_mode" <<'REMOTE'
set -euo pipefail
commit="$1"
[[ "$commit" =~ ^[0-9a-f]{40}$ ]]
update_mode="$2"
[[ "$update_mode" == --no-upgrade || "$update_mode" == --launchers-only ]]
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
repo_dir="$HOME/dotfiles"
if [[ ! -e "$repo_dir" ]]; then
  git clone git@github.com:hslyu/dotfiles "$repo_dir"
fi
git -C "$repo_dir" fetch origin
git -C "$repo_dir" merge-base --is-ancestor "$commit" origin/main
release_dir="$HOME/.local/share/dotfiles-codex-releases/$commit"
if [[ ! -e "$release_dir" ]]; then
  mkdir -p "$(dirname "$release_dir")"
  git -C "$repo_dir" worktree add --detach "$release_dir" "$commit"
fi
[[ "$(git -C "$release_dir" rev-parse HEAD)" == "$commit" ]]
if [[ -n "$(git -C "$release_dir" status --porcelain -- codex)" ]]; then
  printf '[codex-inline] Local changes in release directory %s\n' "$release_dir" >&2
  exit 1
fi
export PYTHONDONTWRITEBYTECODE=1
python3 "$release_dir/codex/test_release.py"
cargo test --quiet --locked --release --manifest-path "$release_dir/codex/launcher/Cargo.toml" \
  --target-dir "${XDG_CACHE_HOME:-$HOME/.cache}/codex-inline/launcher-target"
python3 "$release_dir/codex/update.py" "$update_mode"
[[ "$HOME/.local/bin/codex-update" -ef "$release_dir/codex/update.py" ]]
[[ "$HOME/.local/bin/codex" -ef "$HOME/.local/share/codex-inline/launcher" ]]
if [[ "$update_mode" == --no-upgrade ]]; then
  binary=$("$HOME/.local/bin/codex-update" --native "$HOME/.local/bin/codex-native" --cached-only --shared-history)
  [[ "$binary" -ef "${XDG_CACHE_HOME:-$HOME/.cache}/codex-inline/active/current" ]]
  [[ "$("$binary" --version)" == "$("$HOME/.local/bin/codex-native" --version)" ]]
fi
"$HOME/.local/bin/codex" --version
printf '[codex-inline] Deployed %s on %s (existing dotfiles changes preserved)\n' "$commit" "$(hostname)"
REMOTE
done
