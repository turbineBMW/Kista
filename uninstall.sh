#!/usr/bin/env bash
# Remove what install.sh put in place.
#   ./uninstall.sh            -> the app; your settings and stars stay for a reinstall
#   ./uninstall.sh --purge    -> and remove them too (~/.config/kista and ~/.local/share/kista)
set -euo pipefail
APP_ID=dev.turbinebmw.Kista
BIN=~/.local/bin/kista
SHARE=~/.local/share

purge=false
for arg in "$@"; do
  case $arg in
    --purge) purge=true ;;
    -h|--help) sed -n '2,4p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $arg (try --help)" >&2; exit 2 ;;
  esac
done

if pgrep -x kista >/dev/null 2>&1; then
  echo "Kista is running; it keeps running until you close it."
fi

# Hand folders back to Nautilus if Kista was the default.
if [ "$(xdg-mime query default inode/directory 2>/dev/null)" = "$APP_ID.desktop" ]; then
  if [ -e /usr/share/applications/org.gnome.Nautilus.desktop ]; then
    xdg-mime default org.gnome.Nautilus.desktop inode/directory
    echo "Folders open in Nautilus again."
  else
    echo "note: Kista was the default file manager; pick another with xdg-mime default <app>.desktop inode/directory"
  fi
fi

# The D-Bus activation file install.sh --default wrote; one that starts another app stays.
fm1="$SHARE/dbus-1/services/org.freedesktop.FileManager1.service"
if [ -f "$fm1" ] && grep -q "^Exec=$BIN " "$fm1"; then
  rm -f "$fm1"
fi
"$(dirname "$0")/data/dialogs.sh" off
rm -f "$BIN"
rm -f "$SHARE/applications/$APP_ID.desktop"
for n in 16 32 48 64 128 256 512; do
  rm -f "$SHARE/icons/hicolor/${n}x${n}/apps/$APP_ID.png"
done
rm -f "$SHARE/icons/hicolor/scalable/apps/$APP_ID.svg"
gtk4-update-icon-cache -q -t -f "$SHARE/icons/hicolor" 2>/dev/null || true
update-desktop-database "$SHARE/applications" 2>/dev/null || true

if $purge; then
  # Bookmarks (~/.config/gtk-3.0/bookmarks), recent files and thumbnails are shared with other
  # apps, not Kista's: kept.
  rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/kista"    # settings.toml
  rm -rf "${XDG_DATA_HOME:-$HOME/.local/share}/kista" # starred files, recent servers
  echo "Removed Kista's settings, stars and recent servers."
else
  echo "Your settings and stars are kept in ~/.config/kista and ~/.local/share/kista; --purge removes them."
fi
echo "uninstalled: $BIN"
