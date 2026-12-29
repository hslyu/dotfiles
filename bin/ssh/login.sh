set -eu
key=$(cat)
mkdir -p "$HOME/.ssh"
auth="$HOME/.ssh/authorized_keys"
touch "$auth"
grep -qxF "$key" "$auth" || printf '%s\n' "$key" >> "$auth"
chmod 700 "$HOME/.ssh"
chmod 600 "$auth"
printf 'installed ropen key in %s\n' "$auth"
