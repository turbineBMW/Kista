//! Kista: a file manager for the Omarchy desktop.
//!
//! `kista [--select] [PATH|URI]...` opens a window with a tab for each folder given. A file
//! (or any path with `--select`) opens its folder with it selected.

mod actions;
mod apps;
mod clipboard;
mod devices;
mod dialogs;
mod fonts;
mod icons;
mod jobs;
mod listing;
mod omarchy;
mod ops;
mod pane;
mod pathbar;
mod places;
mod power_profile;
mod recent_servers;
mod search;
mod settings;
mod thumbs;
mod trash;
mod util;
mod window;

use std::path::PathBuf;

use places::Location;

/// What to open, from the command line.
fn targets(args: &[String]) -> Vec<(Location, Option<PathBuf>)> {
    let select_all = args.iter().any(|a| a == "--select" || a == "-s");
    let cwd = std::env::current_dir().unwrap_or_else(|_| util::home_dir());
    args.iter()
        .filter(|a| !a.starts_with('-'))
        .filter_map(|arg| {
            let path = if arg.contains("://") {
                match arg.as_str() {
                    "trash:///" | "trash:" => return Some((Location::Trash, None)),
                    "recent:///" => return Some((Location::Recent, None)),
                    "starred:///" => return Some((Location::Starred, None)),
                    "other-locations:///" => return Some((Location::Other, None)),
                    _ => util::path_from_uri(arg)?,
                }
            } else {
                let p = util::expand_tilde(arg, &util::home_dir());
                if p.is_absolute() { p } else { cwd.join(p) }
            };
            if select_all || !path.is_dir() {
                let dir = path.parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
                Some((Location::Dir(dir), Some(path)))
            } else {
                Some((Location::Dir(path), None))
            }
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "Usage: kista [--select] [PATH|URI]...\n\nOpens a Kista window with a tab for each folder. A file, or any path\nwith --select, opens its folder with it selected."
        );
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("kista {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let targets = targets(&args);
    // The icon SVGs (the Lucide set) must be registered, or icons render blank.
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        cx.set_app_identity("dev.turbinebmw.Kista", "Kista");
        actions::init(cx);
        let settings = settings::Settings::load();
        let follow = settings.follow_omarchy_theme;
        fonts::init(cx);
        cx.set_global(settings);
        omarchy::apply(cx, follow);
        omarchy::watch(cx);
        // Draw the sidebar opaque while the system is in power-saver.
        power_profile::watch(cx);
        thumbs::init(cx);
        jobs::init(cx);
        devices::init(cx);
        // gpui keeps running after its last window closes; Kista quits with it.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        window::open(targets, cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_opens_its_folder_selected() {
        let t = targets(&["/etc/hostname".into()]);
        assert_eq!(t, vec![(Location::Dir("/etc".into()), Some("/etc/hostname".into()))]);
        let t = targets(&["/etc".into()]);
        assert_eq!(t, vec![(Location::Dir("/etc".into()), None)]);
        let t = targets(&["--select".into(), "/etc".into()]);
        assert_eq!(t, vec![(Location::Dir("/".into()), Some("/etc".into()))]);
        let t = targets(&["trash:///".into()]);
        assert_eq!(t, vec![(Location::Trash, None)]);
    }
}
