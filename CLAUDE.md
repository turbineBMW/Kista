# Kista

## Before every commit

CI runs these three in order and stops at the first failure, so run all of them
before committing and fix anything they report:

```bash
cargo fmt
```

```bash
cargo clippy --all-targets -- -D warnings
```

```bash
cargo test
```

`rustfmt.toml` sets `max_width = 120` and `use_small_heuristics = "Max"`, so
rustfmt often joins builder chains onto one line. Don't hand-format them; let
`cargo fmt` decide, or `cargo fmt --check` fails in CI.

## Layout

- `src/window.rs` — a window: sidebar, header, tabs, window-wide actions.
- `src/pane.rs` — one tab's file view (list and grid), selection, context menu.
- `src/pathbar.rs` — breadcrumbs and the typed-location opener (ported from TJ's).
- `src/dialogs.rs` — every dialog. `src/ops.rs` + `src/jobs.rs` — file operations and undo.
- `src/icons.rs` — Kista's own icons, SVG built from the theme palette (`omarchy.rs`).
- `src/portal.rs` — the xdg-desktop-portal FileChooser backend, `kista --portal`, a process of its
  own. `src/chooser.rs` — its dialog, a `Browser` window with a bar. `src/foreign.rs` — the dialog's
  parent window. `data/dialogs.sh` registers it.
- `src/tags.rs` — colour tags: their list, and what file operations do to it.
- `src/devices.rs` — GIO on its own thread (volumes, mounts, passwords, network listings).
  `src/network.rs` — what those listings mean (servers, shares, missing GVfs backends).

The UI font is never monospace. Test the window on a hidden workspace, from the repo root, with
`hyprctl dispatch "hl.dsp.exec_cmd('$PWD/target/debug/kista', { workspace = '9 silent', float = true, size = '1180 760' })"`
and `grim -T <stableId>`; hidden windows redraw slowly, so wait a few seconds between captures.
