#!/usr/bin/env bash
set -euo pipefail

if ! command -v codex >/dev/null; then
    echo 'Install Codex before registering accounts.' >&2
    exit 1
fi

login_account() {
    local account_home="$1"
    CODEX_HOME="$account_home" codex login --device-auth
    CODEX_HOME="$account_home" codex login status
}

echo '[1/2] Sign in to the personal account.'
login_account "${CODEX_PERSONAL_HOME:-$HOME/.codex-personal}"
read -r -p '[2/2] Press Enter to sign in to the default account... '
login_account "$HOME/.codex"
echo 'Run codex accounts to check both logins.'
