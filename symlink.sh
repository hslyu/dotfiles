#!/usr/bin/env bash

set -euo pipefail

CURRENT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

backup_and_link() {
	local relpath="$1"
	local target_dir="$2"

	local base
	base="$(basename "$relpath")"
	local dest="${target_dir}/${base}"

	mkdir -p "$target_dir"
	if [[ -e "$dest" || -L "$dest" ]]; then
		echo "[dotfiles] Backing up ${dest} -> ${dest}~"
		rm -rf "${dest}~"
		mv "$dest" "${dest}~"
	fi

	ln -s "${CURRENT_DIR}/${relpath}" "${target_dir}"
}

link_overleaf_file() {
	local src="$CURRENT_DIR/codex/skills/overleaf$1" dest="$2"
	local backup="$HOME/.local/state/dotfiles-backups"
	[[ "$dest" -ef "$src" ]] && return 0
	# Keep old copies outside the skill discovery tree.
	if [[ -e "$dest" || -L "$dest" ]]; then
		mkdir -p "$backup"
		mv -T --backup=numbered "$dest" "$backup/${dest##*/}"
	fi
	mkdir -p "$(dirname "$dest")"
	ln -s "$src" "$dest"
}

if [[ "$OSTYPE" == linux* ]]; then
	link_overleaf_file "" "$HOME/.codex/skills/overleaf"
	link_overleaf_file /scripts/overleaf-view "$HOME/.local/bin/overleaf-view"
elif [[ ${1:-} == --overleaf-only ]]; then
	echo "The Overleaf desktop requires Linux." >&2
	exit 1
fi
if [[ ${1:-} == --overleaf-only ]]; then
	exit 0
fi

echo "[dotfiles] Linking core configs"
backup_and_link nvim ~/.config
backup_and_link nvim/.vimrc ~
backup_and_link nvim-coc ~/.config
backup_and_link tmux/.tmux.conf ~
backup_and_link oh-my-zsh/.zshrc ~
backup_and_link oh-my-zsh/.dircolors ~
backup_and_link oh-my-zsh ~/.config
backup_and_link oh-my-zsh/starship.toml ~/.config

if [[ -f "${CURRENT_DIR}/codex/config.toml" ]]; then
	backup_and_link codex/config.toml ~/.codex
	# The launcher links managed accounts to this primary home during install.
fi

if [[ -d "${CURRENT_DIR}/wezterm" ]]; then
	backup_and_link wezterm ~/.config
fi

if [[ -d "${CURRENT_DIR}/helix" ]]; then
	backup_and_link helix ~/.config
fi

if [[ -d "${CURRENT_DIR}/yazi" ]]; then
	backup_and_link yazi ~/.config
fi

if [[ -f "${CURRENT_DIR}/cargo/config.toml" ]]; then
	mkdir -p ~/.cargo
	backup_and_link cargo/config.toml ~/.cargo
fi

if [[ -f "${CURRENT_DIR}/bin/ropen" ]]; then
	backup_and_link bin/ropen ~/.local/bin
fi

if [[ -f "${CURRENT_DIR}/bin/rscp" ]]; then
	backup_and_link bin/rscp ~/.local/bin
fi

# Optional Linux receiver for WezTerm file drops.
if [[ "$OSTYPE" == linux* ]] && { command -v rustc >/dev/null || [[ -x "$HOME/.cargo/bin/rustc" ]]; }; then
    "$CURRENT_DIR/bin/install-rdrop"
fi

if [[ -f "${CURRENT_DIR}/conda/.condarc" ]]; then
	backup_and_link conda/.condarc ~
fi

case "$OSTYPE" in
darwin*)
	for item in karabiner skhd yabai hammerspoon; do
		if [[ -d "${CURRENT_DIR}/${item}" ]]; then
			backup_and_link "${item}" ~/.config
		fi
	done
	;;
linux-gnu*)
	if [[ -d "${CURRENT_DIR}/autokey/data" ]]; then
		backup_and_link autokey/data ~/.config/autokey
	fi
	;;
esac

if [[ -x "$HOME/.local/lib/node_modules/@openai/codex/bin/codex.js" ]]; then
	if command -v cargo >/dev/null || [[ -x "$HOME/.cargo/bin/cargo" ]]; then
		python3 "${CURRENT_DIR}/codex/update.py" --launchers-only
	else
		echo "[dotfiles] Install Rust before running codex/update.py. Keeping the existing Codex launcher."
	fi
fi

echo "[dotfiles] Symlinks created."
