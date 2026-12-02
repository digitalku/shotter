#!/bin/sh
# Install Shotter for the current user only: no root needed.
#   scripts/install-local.sh            build and install
#   scripts/install-local.sh uninstall  remove it again
set -eu

APP_ID=com.digitalku.shotter
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$HOME/.local/bin"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
ICONS="$DATA/icons/hicolor"

refresh() {
    gtk-update-icon-cache -q -t "$ICONS" 2>/dev/null || true
    update-desktop-database -q "$DATA/applications" 2>/dev/null || true
}

if [ "${1:-}" = uninstall ]; then
    rm -f "$BIN/shotter" \
          "$DATA/applications/$APP_ID.desktop" \
          "$ICONS/scalable/apps/$APP_ID.svg" \
          "$ICONS/symbolic/apps/$APP_ID-symbolic.svg" \
          "$ICONS"/scalable/actions/"$APP_ID".*-symbolic.svg
    refresh
    echo "Shotter removed."
    exit 0
fi

cargo build --release --manifest-path "$ROOT/Cargo.toml"
install -Dm755 "$ROOT/target/release/shotter" "$BIN/shotter"
install -Dm644 "$ROOT/data/$APP_ID.desktop" "$DATA/applications/$APP_ID.desktop"
install -Dm644 "$ROOT/data/icons/hicolor/scalable/apps/$APP_ID.svg" "$ICONS/scalable/apps/$APP_ID.svg"
install -Dm644 "$ROOT/data/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg" "$ICONS/symbolic/apps/$APP_ID-symbolic.svg"
for icon in "$ROOT"/data/icons/hicolor/scalable/actions/*.svg; do
    install -Dm644 "$icon" "$ICONS/scalable/actions/$(basename "$icon")"
done
refresh
echo "Shotter installed. Find it in Activities; the binary is $BIN/shotter."
