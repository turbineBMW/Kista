//! Kista: a file manager for the Omarchy desktop.
//!
//! `kista [--select] [PATH|URI]...` opens a window with a tab for each folder given. A file
//! (or any path with `--select`) opens its folder with it selected. When Kista is already
//! running, the new launch hands its folders to that one and exits (see `service`).
//! `kista --portal` shows other apps' file dialogs instead (see `portal`).

mod actions;
mod apps;
mod band;
mod chooser;
mod clipboard;
mod devices;
mod dialogs;
mod fonts;
mod foreign;
mod icons;
mod jobs;
mod listing;
mod network;
mod omarchy;
mod ops;
mod pane;
mod pathbar;
mod places;
mod portal;
mod power_profile;
mod quicklook;
mod recent_servers;
mod search;
mod service;
mod settings;
mod share;
mod tags;
mod thumbs;
mod trash;
mod util;
mod window;

use std::path::PathBuf;

use places::Location;

/// What to open, from the command line.
fn targets(args: &[String]) -> Vec<(Location, Option<PathBuf>)> {
    let select_all = args.iter().any(|a| a == "--select" || a == "-s");
    let args: Vec<String> = args.iter().filter(|a| !a.starts_with('-')).cloned().collect();
    resolve(&args, select_all)
}

/// The folder each path or URI opens, and the item to select there: a file, or anything when
/// `select_all`, opens its parent with it selected. Relative paths are taken from the current
/// folder.
pub fn resolve(args: &[String], select_all: bool) -> Vec<(Location, Option<PathBuf>)> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| util::home_dir());
    args.iter()
        .filter_map(|arg| {
            let path = if arg.contains("://") {
                match arg.as_str() {
                    "trash:///" | "trash:" => return Some((Location::Trash, None)),
                    "recent:///" => return Some((Location::Recent, None)),
                    "starred:///" => return Some((Location::Starred, None)),
                    "other-locations:///" => return Some((Location::Other, None)),
                    uri if tags::Tag::from_uri(uri).is_some() => {
                        return tags::Tag::from_uri(uri).map(|t| (Location::Tag(t), None));
                    }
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
            "Usage: kista [--select] [PATH|URI]...\n\nOpens a Kista window with a tab for each folder. A file, or any path\nwith --select, opens its folder with it selected.\n\n  --service   start without a window, to answer org.freedesktop.FileManager1\n  --portal    show other apps' open and save dialogs, for xdg-desktop-portal"
        );
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("kista {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.iter().any(|a| a == "--portal") {
        return portal_main();
    }
    let targets = targets(&args);
    // D-Bus activation starts Kista for a call that is on its way; the call opens the window.
    let service = args.iter().any(|a| a == "--service" || a == "--gapplication-service");
    let (bus, requests) = match service::start(&targets, service) {
        service::Start::Handed => return,
        service::Start::Primary { bus, requests } => (Some(bus), Some(requests)),
        service::Start::Alone => (None, None),
    };
    run(move |cx| {
        // gpui keeps running after its last window closes; Kista quits with it.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if let Some(requests) = requests {
            cx.spawn(async move |cx| {
                // Holding the bus here keeps Kista's names for as long as the app runs.
                let _bus = bus;
                while let Ok(request) = requests.recv().await {
                    cx.update(|cx| serve(request, cx));
                }
            })
            .detach();
        }
        if service {
            // Started for a call that never came: don't linger without a window.
            cx.spawn(async move |cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(30)).await;
                cx.update(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                });
            })
            .detach();
        } else {
            window::open(targets, cx);
        }
        cx.activate(true);
    });
}

/// Start gpui and set up what every Kista window needs, then run `start`.
fn run(start: impl FnOnce(&mut gpui_kit::App) + 'static) {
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
        start(cx);
    });
}

/// How long the portal waits for the next dialog. Apps often ask for several in a row, and
/// starting takes a moment.
const PORTAL_LINGER: std::time::Duration = std::time::Duration::from_secs(120);

/// `kista --portal`: show the file dialogs other apps ask for, and exit once they stop asking.
fn portal_main() {
    let (bus, requests) = match portal::start() {
        Ok(Some(started)) => started,
        Ok(None) => return,
        Err(err) => {
            eprintln!("kista: portal: {err}");
            std::process::exit(1);
        }
    };
    run(move |cx| {
        cx.set_quit_mode(gpui_kit::QuitMode::Explicit);
        cx.spawn(async move |cx| {
            // Holding the bus here keeps the portal's name for as long as it serves.
            let _bus = bus;
            loop {
                let next = smol::future::or(async { Some(requests.recv().await) }, async {
                    cx.background_executor().timer(PORTAL_LINGER).await;
                    None
                });
                match next.await {
                    Some(Ok(request)) => cx.update(|cx| {
                        // Kista itself may have changed them since the last dialog.
                        if cx.windows().is_empty() {
                            cx.set_global(settings::Settings::load());
                        }
                        window::open_chooser(request, cx);
                    }),
                    None if !cx.update(|cx| cx.windows().is_empty()) => {}
                    Some(Err(_)) | None => break,
                }
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

/// Answer a request from another launch or from the desktop with a new window.
fn serve(request: service::Request, cx: &mut gpui_kit::App) {
    match request {
        service::Request::Open(targets) => window::open(targets, cx),
        service::Request::Properties(targets) => {
            let entries: Vec<_> = targets.iter().filter_map(|(_, item)| listing::entry(item.as_ref()?)).collect();
            if let Some(handle) = window::open_window(targets, cx) {
                let _ = handle.update(cx, |_, window, cx| {
                    if !entries.is_empty() {
                        dialogs::properties(entries, window, cx);
                    }
                });
            }
        }
    }
    cx.activate(true);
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
