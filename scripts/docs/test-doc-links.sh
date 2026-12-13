#!/usr/bin/env bash
# Linux counterpart of scripts/docs/Test-DocLinks.ps1: fails when a relative
# link, heading anchor or image in tracked Markdown does not resolve and
# warns about unreferenced images in docs/user/images. Uses pwsh when it is
# installed (identical checks), else a portable awk implementation that
# slugs ASCII headings only.
#
# Usage: scripts/docs/test-doc-links.sh
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

if command -v pwsh >/dev/null 2>&1; then
  exec pwsh -NoProfile -File scripts/docs/Test-DocLinks.ps1
fi

image_dir=docs/user/images
status=0
referenced="$(mktemp)"
trap 'rm -f "$referenced"' EXIT

# slug_file FILE - GitHub style heading slugs (with -N duplicate suffixes) and
# explicit id/name anchors, one per line.
slug_file() {
  awk '
    /^[ \t]*(```|~~~)/ { fence = !fence; next }
    fence { next }
    {
      line = $0
      while (match(line, /<a[^>]* (id|name)=["\047][^"\047]+["\047]/)) {
        piece = substr(line, RSTART, RLENGTH)
        sub(/^.*=["\047]/, "", piece); sub(/["\047]$/, "", piece)
        print tolower(piece)
        line = substr(line, RSTART + RLENGTH)
      }
    }
    /^ {0,3}#+[ \t]+/ {
      h = $0
      sub(/^ {0,3}#+[ \t]+/, "", h); sub(/[ \t]+#+[ \t]*$/, "", h); sub(/[ \t]+$/, "", h)
      gsub(/!?\[[^]]*\]\([^)]*\)/, "&", h)
      while (match(h, /\[[^]]*\]\([^)]*\)/)) {
        t = substr(h, RSTART, RLENGTH); sub(/\]\(.*$/, "", t); sub(/^!?\[/, "", t)
        h = substr(h, 1, RSTART - 1) t substr(h, RSTART + RLENGTH)
      }
      gsub(/[`*]/, "", h)
      h = tolower(h)
      gsub(/[^a-z0-9 _-]/, "", h)
      gsub(/ /, "-", h)
      if (h in seen) { seen[h]++; print h "-" seen[h] } else { seen[h] = 0; print h }
    }
  ' "$1"
}

# targets_of FILE - "line<TAB>target" for every inline link, image and
# HTML src/href outside code fences and code spans.
targets_of() {
  awk '
    /^[ \t]*(```|~~~)/ { fence = !fence; next }
    fence { next }
    {
      line = $0
      gsub(/`[^`]*`/, "", line)
      while (match(line, /\]\([^)]+\)/)) {
        t = substr(line, RSTART + 2, RLENGTH - 3)
        sub(/[ \t]+["\047].*$/, "", t); gsub(/^<|>$/, "", t)
        print NR "\t" t
        line = substr(line, RSTART + RLENGTH)
      }
      line = $0
      while (match(line, /(src|href)=["\047][^"\047]+["\047]/)) {
        t = substr(line, RSTART, RLENGTH); sub(/^[a-z]+=["\047]/, "", t); sub(/["\047]$/, "", t)
        print NR "\t" t
        line = substr(line, RSTART + RLENGTH)
      }
    }
  ' "$1"
}

while IFS= read -r file; do
  [[ -f "$file" ]] || continue
  dir="$(dirname "$file")"
  while IFS=$'\t' read -r lineno target; do
    [[ -n "$target" ]] || continue
    [[ "$target" =~ ^[A-Za-z][A-Za-z0-9+.-]*: || "$target" == //* ]] && continue
    path="${target%%#*}"
    anchor=""
    [[ "$target" == *"#"* ]] && anchor="${target#*#}"
    path="${path%%\?*}"
    path="${path//%20/ }"
    if [[ -z "$path" ]]; then
      resolved="$file"
    elif [[ "$path" == /* ]]; then
      resolved=".$path"
    else
      resolved="$dir/$path"
    fi
    if [[ ! -e "$resolved" ]]; then
      echo "$file:$lineno $target (missing file)"
      status=1
      continue
    fi
    realpath -m "$resolved" >>"$referenced"
    if [[ -n "$anchor" && "$resolved" == *.md && -f "$resolved" ]]; then
      if ! slug_file "$resolved" | grep -qxF -- "$(tr 'A-Z' 'a-z' <<<"$anchor")"; then
        echo "$file:$lineno $target (missing anchor)"
        status=1
      fi
    fi
  done < <(targets_of "$file")
done < <(git ls-files -- '*.md')

if [[ -d "$image_dir" ]]; then
  while IFS= read -r image; do
    grep -qxF -- "$(realpath -m "$image")" "$referenced" || echo "warning: unreferenced image $image"
  done < <(find "$image_dir" -type f | sort)
fi

if [[ "$status" -ne 0 ]]; then
  echo "test-doc-links: broken link(s) found" >&2
  exit 1
fi
echo "test-doc-links: all relative links, anchors and images resolve"
