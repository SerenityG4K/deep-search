#!/bin/sh
# Installs Deep Search for the current user only. No administrator rights needed.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
bin="$HOME/.local/bin"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
mkdir -p "$bin" "$share/applications" "$share/icons/hicolor/256x256/apps"
install -m 755 "$here/deep_search" "$here/dsq" "$bin/"
install -m 644 "$here/icon.png" "$share/icons/hicolor/256x256/apps/deep-search.png"
# The full path: a desktop session does not always have ~/.local/bin in its PATH.
sed "s|^Exec=.*|Exec=\"$bin/deep_search\"|" "$here/deep-search.desktop" > "$share/applications/deep-search.desktop"
echo "Installed in $bin. To remove it, delete:"
echo "  $bin/deep_search"
echo "  $bin/dsq"
echo "  $share/applications/deep-search.desktop"
echo "  $share/icons/hicolor/256x256/apps/deep-search.png"
