# Kista

A file manager for [Omarchy](https://omarchy.org), written in Rust with gpui. It keeps
Nautilus's layout: one sidebar and one file view. There are no Miller columns and no preview
pane. It follows the Omarchy theme, colours its own icons with it, and draws the sidebar
see-through, going opaque in power-saver.

## Install

```bash
./install.sh
```

`./install.sh --default` also makes Kista open folders and answer other apps' "Show in folder"
(`org.freedesktop.FileManager1`). `./install.sh --dialogs` makes other apps' open and save dialogs
Kista's, through xdg-desktop-portal; restart the portal or log in again to use them.
`./uninstall.sh` removes it
(`--purge` also removes settings and stars).

## What it does

- **Views:** list (Name, Size, Type, Modified; click a header to sort) and grid (Ctrl+1 / Ctrl+2),
  zoom with Ctrl+= and Ctrl+-, hidden files with Ctrl+H, `.hidden` files respected.
- **Going places:** tabs (Ctrl+T, Ctrl+Shift+T reopens), back and forward with history on
  right-click, Alt+↑, breadcrumbs with right-click menus.
- **Typed locations:** Ctrl+L, `/` or `~` opens the location bar. Type a folder; → fills in
  the picked one, `/` goes into it, Enter goes there. A file opens its folder with it selected,
  and `smb://` or `sftp://` addresses connect.
- **Places:** Recent, Starred, Home and the XDG folders, Trash, GTK bookmarks (Ctrl+D; drag to reorder, rename
  and remove on right-click), drives and phones with eject, Other Locations with the computers
  on your network and their shares, Connect to Server and recent servers. Finding computers needs
  `gvfs-dnssd` (Macs, Linux, NAS boxes) and `gvfs-wsdd` (Windows). Everything in the sidebar is a drop target.
- **Colour tags:** seven, in the theme's colours, from the right-click menu or Alt+1 to Alt+7.
  Tags in use are in the sidebar: click one for its files, or drop files on it. They follow files
  Kista moves, renames, trashes and restores.
- **Files:** copy, cut and paste work with Nautilus and other GNOME apps (the clipboard format
  is the same). Drag in and out, with Nautilus's modifier keys. Also:
  - Rename, including batch rename with find and replace or a `{name}` `{n}` `{ext}` pattern.
  - New folder, new file and templates, duplicate, make link.
  - Compress (zip, tar.xz, tar.gz, tar.zst, 7z) and extract.
  - Move to… and Copy to… with the typed-location picker.
  - Trash with restore, delete permanently, undo and redo (Ctrl+Z / Ctrl+Shift+Z).
  - A dialog for name conflicts: replace, merge, keep both or skip, optionally for the rest.
- **Search:** type in the view, or Ctrl+F. Search covers the current folder, and inside its
  folders too when you turn that on.
- **One Kista:** a second `kista` hands its folders to the running one, which opens them in a new
  window.
- **Quick Look:** Space shows the selected file in a popup: pictures, videos, PDFs and text. The
  arrow keys move to the next file; Space or Esc closes it.
- **Opening:** default apps, Open With (with "always use this"), Open in Terminal (Omarchy's
  terminal), Set as Background, and Add to the theme's backgrounds.
- **Sending and converting:** Send via LocalSend, send to a phone paired with KDE Connect, and
  transcode pictures and videos (Omarchy's transcoder), each when its program is installed.
- **Open and save dialogs** for other apps, with Kista's sidebar, views, search and Quick Look.
  They float over the app that asked. Some apps (X11 ones, mostly) don't say which window that is;
  a window rule on the class `dev.turbinebmw.Kista.Dialog` floats theirs too.
- **Properties:** size counted in the background, dates, owner and permissions, the
  executable switch, free space.
- **Thumbnails:** shared with every freedesktop app (`~/.cache/thumbnails`). Pictures are
  drawn by Kista; everything else uses the installed thumbnailers.

## Settings

Preferences (Ctrl+,) writes `~/.config/kista/settings.toml`. An Omarchy theme can ship
`kista.css` with `--kista-sidebar-opacity: 0.7;` to set the sidebar's see-through level.
