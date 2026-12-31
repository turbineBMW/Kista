#!/usr/bin/env bash
# User-local install: binary, .desktop and icons. Root only to install missing system packages.
#   ./install.sh             -> install Kista
#   ./install.sh --default   -> and make it the default file manager (folders open in Kista,
#                               and apps' "Show in folder" goes to Kista)
#   ./install.sh --dialogs   -> and show other apps' open and save dialogs with it
set -euo pipefail
cd "$(dirname "$0")"
APP_ID=dev.turbinebmw.Kista

make_default=false
dialogs=false
for arg in "$@"; do
  case $arg in
    --default) make_default=true ;;
    --dialogs) dialogs=true ;;
    -h|--help) sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $arg (try --help)" >&2; exit 2 ;;
  esac
done

# gpui draws with Vulkan and reads the keyboard through xkbcommon. GLib/GIO finds apps, trashes
# and mounts; gvfs does the mounting (drives, phones, smb://, sftp://); bsdtar (libarchive)
# compresses and extracts.
deps=(vulkan-icd-loader libxkbcommon libxkbcommon-x11 libxcb glib2 gvfs libarchive)
if command -v pacman >/dev/null; then
  missing=$(pacman -T "${deps[@]}" || true)
  if [ -n "$missing" ]; then
    echo "installing missing packages: $missing"
    sudo pacman -S --needed $missing
  fi
else
  echo "not Arch: make sure these (or your distro's equivalents) are installed: ${deps[*]}"
fi
if ! command -v cargo >/dev/null; then
  echo "cargo is needed to build Kista: install Rust (pacman -S rust, or rustup)" >&2
  exit 1
fi
cargo build --release
install -Dm755 target/release/kista ~/.local/bin/kista
# Launchers often lack ~/.local/bin on PATH, and .desktop files don't expand ~,
# so bake the absolute binary path into the installed copy.
mkdir -p ~/.local/share/applications
sed "s#^Exec=kista#Exec=$HOME/.local/bin/kista#" data/$APP_ID.desktop > ~/.local/share/applications/$APP_ID.desktop
chmod 644 ~/.local/share/applications/$APP_ID.desktop
for n in 16 32 48 64 128 256 512; do
  install -Dm644 data/icons/kista-$n.png ~/.local/share/icons/hicolor/${n}x${n}/apps/$APP_ID.png
done
# The scalable icon lets launchers that prefer SVG (Omarchy's does) draw it sharp at any size.
install -Dm644 data/icons/kista.svg ~/.local/share/icons/hicolor/scalable/apps/$APP_ID.svg
gtk4-update-icon-cache -q -t -f ~/.local/share/icons/hicolor 2>/dev/null || true
update-desktop-database ~/.local/share/applications 2>/dev/null || true
if $make_default; then
  xdg-mime default $APP_ID.desktop inode/directory
  # Browsers' "Show in folder" calls org.freedesktop.FileManager1; a running Kista answers it,
  # and this file (which comes before the system's, e.g. Nautilus's) starts Kista when it isn't.
  mkdir -p ~/.local/share/dbus-1/services
  printf '[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec=%s --service\n' "$HOME/.local/bin/kista" \
    > ~/.local/share/dbus-1/services/org.freedesktop.FileManager1.service
  echo "Kista now opens folders and answers \"Show in folder\"."
fi
if $dialogs; then
  ./data/dialogs.sh on
fi
echo "installed: ~/.local/bin/kista"
# Other Locations lists the computers GVfs finds; the parts that look are optional.
for t in gvfs-dnssd:'Macs, Linux computers and NAS boxes' gvfs-wsdd:'Windows PCs'; do
  pkg=${t%%:*}
  if command -v pacman >/dev/null && ! pacman -Q "$pkg" >/dev/null 2>&1; then
    echo "note: install $pkg to find ${t#*:} on the network."
  fi
done
# Thumbnails beyond pictures come from the system's thumbnailers, which are optional.
for t in ffmpegthumbnailer:videos poppler-glib:PDFs; do
  pkg=${t%%:*}
  if command -v pacman >/dev/null && ! pacman -Q "$pkg" >/dev/null 2>&1; then
    echo "note: install $pkg for ${t#*:} thumbnails."
  fi
done
