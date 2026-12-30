#!/usr/bin/env bash
# Kista as xdg-desktop-portal's file chooser, so other apps' open and save dialogs are Kista's.
#   data/dialogs.sh on    -> register it and prefer it (install.sh --dialogs)
#   data/dialogs.sh off   -> undo that (uninstall.sh)
set -euo pipefail
BIN=$HOME/.local/bin/kista
SHARE=${XDG_DATA_HOME:-$HOME/.local/share}
CONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal
NAME=org.freedesktop.impl.portal.desktop.kista
KEY=org.freedesktop.impl.portal.FileChooser
portal="$SHARE/xdg-desktop-portal/portals/kista.portal"
service="$SHARE/dbus-1/services/$NAME.service"

# The portal reads one preferences file: the first of these that exists.
desktop=${XDG_CURRENT_DESKTOP:-hyprland}
desktop=${desktop%%:*}
desktop=${desktop,,}
prefs="$CONFIG/$desktop-portals.conf"
[ -f "$prefs" ] || [ ! -f "$CONFIG/portals.conf" ] || prefs="$CONFIG/portals.conf"

restart_hint() {
  echo "To use this now, run: systemctl --user restart xdg-desktop-portal"
  echo "(it ends any screen sharing that's on), or log in again."
}

case ${1:-} in
  on)
    mkdir -p "$(dirname "$portal")" "$(dirname "$service")" "$CONFIG"
    printf '[portal]\nDBusName=%s\nInterfaces=%s;\nUseIn=%s\n' "$NAME" "$KEY" "$desktop" > "$portal"
    printf '[D-BUS Service]\nName=%s\nExec=%s --portal\n' "$NAME" "$BIN" > "$service"
    if [ ! -f "$prefs" ]; then
      # A file here replaces the system's, so start from that one.
      base=
      for dir in /etc/xdg/xdg-desktop-portal /usr/share/xdg-desktop-portal; do
        for name in "$desktop-portals.conf" portals.conf; do
          [ -n "$base" ] || [ ! -f "$dir/$name" ] || base="$dir/$name"
        done
      done
      if [ -n "$base" ]; then cat "$base" > "$prefs"; else printf '[preferred]\ndefault=gtk\n' > "$prefs"; fi
    fi
    now=$(sed -n "s/^$KEY=//p" "$prefs" | head -n1)
    if [ -z "$now" ]; then
      now=$(sed -n 's/^default=//p' "$prefs" | head -n1)
      sed -i "0,/^\[preferred\]/s//[preferred]\n$KEY=kista;${now:-gtk}/" "$prefs"
    elif [[ ";$now;" != *";kista;"* ]]; then
      sed -i "s/^$KEY=/$KEY=kista;/" "$prefs"
    fi
    echo "Other apps' open and save dialogs are Kista's (set in $prefs)."
    restart_hint
    ;;
  off)
    [ -e "$portal" ] || [ -e "$service" ] || exit 0
    rm -f "$portal" "$service"
    if [ -f "$prefs" ]; then
      sed -i "/^$KEY=/s/\(=\|;\)kista\(;\|$\)/\1/" "$prefs"
      # Nothing else was preferred: leave it to the default.
      sed -i "/^$KEY=$/d" "$prefs"
    fi
    echo "Other apps' open and save dialogs are the desktop's own again."
    restart_hint
    ;;
  *)
    sed -n '2,4p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
