#!/usr/bin/env bash
# Builds the Flatpak bundle of the desktop app from an already built uplink-ui.
# The build folder `flatpak build-init` would make is written by hand, because
# that command needs the runtime and SDK installed; the commands used here need
# neither, nor a privileged container. build-bundle takes several minutes.
#
# Prerequisites: flatpak, appstreamcli.
# Usage: packaging/linux/flatpak/build-bundle.sh <uplink-ui> <metainfo> <out-file>
#   <metainfo>  the rendered dev.arcaneuplink.app.metainfo.xml (version filled in)
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
# shellcheck source=scripts/ci/lib.sh
. "$repo_root/scripts/ci/lib.sh"

readonly APP_ID="dev.arcaneuplink.app"
readonly RUNTIME_VERSION="26.08"
# The app's own branch stays the same when the runtime version changes, so a
# newer bundle replaces the installed app instead of adding a second one.
readonly APP_BRANCH="stable"
readonly RUNTIME_REPO="https://dl.flathub.org/repo/flathub.flatpakrepo"
# The app's whole access to the host. Desktop portals need no permission.
readonly PERMISSIONS=(
	# Windows (X11 also for XWayland) and graphics
	--socket=wayland --socket=x11 --share=ipc --device=dri
	# The agent's socket
	--filesystem=/run/arcane-uplink
	# Tray, notifications, show in folder, location
	--talk-name=org.kde.StatusNotifierWatcher
	--talk-name=org.freedesktop.Notifications
	--talk-name=org.freedesktop.FileManager1
	--system-talk-name=org.freedesktop.GeoClue2
)

[[ $# -eq 3 ]] || ci_die "usage: build-bundle.sh <uplink-ui> <metainfo> <out-file>"
binary="$1" metainfo="$2" out_file="$3"
ci_require_file "$binary"
ci_require_file "$metainfo"
command -v flatpak >/dev/null || ci_die "flatpak not found (install the flatpak package)"
command -v appstreamcli >/dev/null || ci_die "appstreamcli not found (install the appstream package)"

# The bundle is compressed, so the release guard has to see the binary itself.
bash "$repo_root/scripts/ci/check-release-binaries.sh" "$binary" || ci_die "release guard failed - not bundling $binary"

work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
# build-finish creates export/ and refuses a folder that already has one.
build="$work/build"
share="$build/files/share"
app="$repo_root/packaging/linux/app"

printf '[Application]\nname=%s\nruntime=org.freedesktop.Platform/x86_64/%s\nsdk=org.freedesktop.Sdk/x86_64/%s\n' \
	"$APP_ID" "$RUNTIME_VERSION" "$RUNTIME_VERSION" | install -Dm644 /dev/stdin "$build/metadata"
install -Dm755 "$binary" "$build/files/bin/uplink-ui"
install -Dm644 "$repo_root/LICENSE" "$share/licenses/$APP_ID/LICENSE"
install -Dm644 "$repo_root/THIRD_PARTY_NOTICES" "$share/licenses/$APP_ID/THIRD_PARTY_NOTICES"
for size in 32 128 256 512; do
	install -Dm644 "$app/icons/${size}x${size}.png" "$share/icons/hicolor/${size}x${size}/apps/$APP_ID.png"
done

# Flatpak exports only files named after the app id, and the app's windows
# carry that id inside the sandbox.
mkdir -p "$share/applications" "$share/metainfo"
desktop="$share/applications/$APP_ID.desktop"
sed -e "s/^Icon=.*/Icon=$APP_ID/" -e "s/^StartupWMClass=.*/StartupWMClass=$APP_ID/" \
	"$app/uplink-ui.desktop" >"$desktop"
for line in "Icon=$APP_ID" "StartupWMClass=$APP_ID"; do
	grep -qx "$line" "$desktop" || ci_die "the desktop entry lacks $line"
done
rendered="$share/metainfo/$APP_ID.metainfo.xml"
sed "s|>uplink-ui\.desktop</launchable>|>$APP_ID.desktop</launchable>|" "$metainfo" >"$rendered"
grep -qF ">$APP_ID.desktop</launchable>" "$rendered" || ci_die "the metainfo does not launch $APP_ID.desktop"
appstreamcli validate --no-net "$rendered" >&2 || ci_die "AppStream metainfo failed validation"

# Flatpak takes the version and name it shows, also for the bundle file, from a
# catalog that flatpak-builder would compose out of the metainfo.
catalog="$share/app-info/xmls/$APP_ID.xml.gz"
mkdir -p "$(dirname "$catalog")"
{
	printf '<?xml version="1.0" encoding="UTF-8"?>\n<components version="0.8">\n'
	sed -e '/^<?xml /d' \
		-e "s|</component>|  <icon type=\"cached\" width=\"128\" height=\"128\">$APP_ID.png</icon>\n  <bundle type=\"flatpak\">app/$APP_ID/x86_64/$APP_BRANCH</bundle>\n&|" \
		"$rendered"
	printf '</components>\n'
} | gzip -n >"$catalog"
install -Dm644 "$app/icons/128x128.png" "$share/app-info/icons/flatpak/128x128/$APP_ID.png"

flatpak build-finish "$build" --command=uplink-ui "${PERMISSIONS[@]}" >&2
flatpak build-export --disable-sandbox "$work/repo" "$build" "$APP_BRANCH" >&2
ci_log "flatpak build-bundle (several minutes)"
mkdir -p "$(dirname "$out_file")"
flatpak build-bundle --runtime-repo="$RUNTIME_REPO" "$work/repo" "$out_file" "$APP_ID" "$APP_BRANCH" >&2
ci_require_file "$out_file"
ci_log "built $out_file"
