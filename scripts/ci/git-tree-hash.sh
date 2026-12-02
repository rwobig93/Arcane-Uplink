#!/bin/sh
# Prints the git tree id of a checked-out directory - what
# `git rev-parse HEAD:<dir>` prints for a clean checkout - without git.
# POSIX sh plus sha1sum, xxd, sort and wc, so it runs in the kaniko debug
# image's busybox (image:ui-build), which has no git.
#
# Git hashes a tree as "tree <size>\0" followed by one
# "<mode> <name>\0<20-byte object id>" per entry, entries sorted bytewise with
# a directory compared as "<name>/"; a blob as "blob <size>\0<content>".
# Regular files are 100644, or 100755 when executable; directories 40000.
# Symlinks, submodules and names outside [A-Za-z0-9._+-] are not supported
# and fail loudly rather than hash wrongly.
#
# Usage: scripts/ci/git-tree-hash.sh <dir>
set -eu

die() {
	printf 'ERROR: git-tree-hash: %s\n' "$*" >&2
	exit 1
}

blob_hash() {
	size="$(wc -c <"$1" | tr -d ' ')"
	{
		printf 'blob %s\0' "$size"
		cat "$1"
	} | sha1sum | cut -c1-40
}

# Subshell body: recursion must not clobber the caller's variables.
tree_hash() (
	dir="$1"
	entries="$(mktemp "$scratch/entries.XXXXXX")"
	content="$(mktemp "$scratch/content.XXXXXX")"
	trap 'rm -f "$entries" "$content"' EXIT
	for path in "$dir"/* "$dir"/.[!.]* "$dir"/..?*; do
		[ -e "$path" ] || [ -L "$path" ] || continue
		name="${path##*/}"
		[ "$name" != ".git" ] || die "$path: nested git repository (submodule) not supported"
		case "$name" in
			*[!A-Za-z0-9._+-]*) die "$path: unsupported character in name" ;;
		esac
		if [ -L "$path" ]; then
			die "$path: symlinks not supported"
		elif [ -d "$path" ]; then
			id="$(tree_hash "$path")"
			printf '%s/ 40000 %s %s\n' "$name" "$name" "$id"
		elif [ -f "$path" ]; then
			mode=100644
			[ ! -x "$path" ] || mode=100755
			id="$(blob_hash "$path")"
			printf '%s %s %s %s\n' "$name" "$mode" "$name" "$id"
		else
			die "$path: not a regular file or directory"
		fi
	done >"$entries"
	[ -s "$entries" ] || die "$dir: empty directory (git does not track it)"
	LC_ALL=C sort "$entries" | while read -r _key mode name id; do
		printf '%s %s\0' "$mode" "$name"
		printf '%s' "$id" | xxd -r -p
	done >"$content"
	size="$(wc -c <"$content" | tr -d ' ')"
	{
		printf 'tree %s\0' "$size"
		cat "$content"
	} | sha1sum | cut -c1-40
)

[ "$#" -eq 1 ] || die "usage: git-tree-hash.sh <dir>"
[ -d "$1" ] || die "$1: not a directory"
scratch="${TMPDIR:-/tmp}"
mkdir -p "$scratch"
tree_hash "${1%/}"
