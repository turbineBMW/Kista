//! Opening files with apps, through GIO: the default app for each content type (from
//! `mimeapps.list`, as every desktop app reads it), the Open With list, and changing the
//! default. Also the terminal and wallpaper helpers Omarchy provides.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gio::prelude::*;

use crate::util::{have, home_dir, spawn_detached};

/// An app that can open something.
#[derive(Clone, Debug, PartialEq)]
pub struct AppChoice {
    /// The desktop file id, `org.gnome.Loupe.desktop`.
    pub id: String,
    pub name: String,
    /// An icon file for it, when one could be found.
    pub icon: Option<PathBuf>,
    pub is_default: bool,
    /// Registered for this type (not just able to open anything).
    pub recommended: bool,
}

fn choice(app: &gio::AppInfo, default_id: Option<&str>, recommended: bool) -> Option<AppChoice> {
    let id = app.id()?.to_string();
    Some(AppChoice {
        is_default: default_id == Some(id.as_str()),
        id,
        name: app.display_name().to_string(),
        icon: app.icon().and_then(|icon| icon_file(&icon)),
        recommended,
    })
}

/// The default app for `mime`, if there is one.
pub fn default_for(mime: &str) -> Option<AppChoice> {
    let app = gio::AppInfo::default_for_type(mime, false)?;
    choice(&app, app.id().as_deref(), true)
}

/// The apps that can open `mime`: the recommended ones first (the default at the top), then
/// every other app that says it can open files at all.
pub fn apps_for(mime: &str) -> Vec<AppChoice> {
    let default = gio::AppInfo::default_for_type(mime, false).and_then(|a| a.id()).map(|s| s.to_string());
    let mut out: Vec<AppChoice> = Vec::new();
    for app in gio::AppInfo::recommended_for_type(mime) {
        if let Some(c) = choice(&app, default.as_deref(), true) {
            out.push(c);
        }
    }
    let mut others: BTreeMap<String, AppChoice> = BTreeMap::new();
    for app in gio::AppInfo::all() {
        if !app.should_show() || !(app.supports_files() || app.supports_uris()) {
            continue;
        }
        if let Some(c) = choice(&app, default.as_deref(), false)
            && !out.iter().any(|o| o.id == c.id)
        {
            others.insert(c.name.to_lowercase(), c);
        }
    }
    out.sort_by_key(|c| (!c.is_default, c.name.to_lowercase()));
    out.extend(others.into_values());
    out
}

fn app_by_id(id: &str) -> Option<gio::AppInfo> {
    gio::AppInfo::all().into_iter().find(|a| a.id().as_deref() == Some(id))
}

/// Open each file with the default app for its type, grouping files that share an app so
/// it gets them in one launch.
pub fn open_default(files: &[(PathBuf, String)]) -> Result<(), String> {
    let mut groups: BTreeMap<String, (gio::AppInfo, Vec<gio::File>)> = BTreeMap::new();
    let mut missing = Vec::new();
    for (path, mime) in files {
        match gio::AppInfo::default_for_type(mime, false) {
            Some(app) => {
                let key = app.id().map(|s| s.to_string()).unwrap_or_default();
                crate::places::add_recent(
                    path,
                    mime,
                    Some(&app.name()),
                    app.executable().as_deref().and_then(|p| p.to_str()),
                );
                groups.entry(key).or_insert_with(|| (app, Vec::new())).1.push(gio::File::for_path(path));
            }
            None => missing.push(gio::content_type_get_description(mime).to_string()),
        }
    }
    for (app, list) in groups.into_values() {
        launch(&app, &list)?;
    }
    match missing.first() {
        Some(kind) => Err(format!("There is no app set to open {kind} files. Use Open With to pick one.")),
        None => Ok(()),
    }
}

/// Open files with the app `id`.
pub fn open_with(id: &str, paths: &[PathBuf]) -> Result<(), String> {
    let app = app_by_id(id).ok_or("That app isn't installed any more.")?;
    let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
    launch(&app, &files)
}

fn launch(app: &gio::AppInfo, files: &[gio::File]) -> Result<(), String> {
    // An app that takes one file at a time gets one launch per file.
    if files.len() > 1 && !app.supports_files() && !app.supports_uris() {
        for f in files {
            app.launch(std::slice::from_ref(f), gio::AppLaunchContext::NONE).map_err(|e| e.message().to_string())?;
        }
        return Ok(());
    }
    app.launch(files, gio::AppLaunchContext::NONE).map_err(|e| e.message().to_string())
}

/// Make `id` the default app for `mime`.
pub fn set_default(id: &str, mime: &str) -> Result<(), String> {
    let app = app_by_id(id).ok_or("That app isn't installed any more.")?;
    app.set_as_default_for_type(mime).map_err(|e| e.message().to_string())
}

/// Open a terminal in `dir`: the one picked in Preferences, else Omarchy's launcher, else
/// xdg-terminal-exec.
pub fn open_terminal(dir: &Path, picked: &str) -> Result<(), String> {
    let result = if !picked.trim().is_empty() {
        let mut parts = picked.split_whitespace();
        let program = parts.next().unwrap_or_default();
        spawn_detached(program, parts, Some(dir))
    } else if have("omarchy-launch-terminal") {
        spawn_detached("omarchy-launch-terminal", [format!("--dir={}", dir.display())], Some(dir))
    } else if have("xdg-terminal-exec") {
        spawn_detached("xdg-terminal-exec", Vec::<String>::new(), Some(dir))
    } else {
        ["foot", "alacritty", "ghostty", "kitty", "kgx", "gnome-terminal", "konsole"]
            .into_iter()
            .find(|t| have(t))
            .map(|t| spawn_detached(t, Vec::<String>::new(), Some(dir)))
            .unwrap_or_else(|| Err(std::io::Error::other("no terminal found")))
    };
    result.map_err(|e| format!("Couldn't open a terminal: {e}"))
}

/// Whether Omarchy's background commands are here.
pub fn can_set_wallpaper() -> bool {
    have("omarchy-theme-bg-set")
}

/// Make an image the desktop background.
pub fn set_wallpaper(path: &Path) -> Result<(), String> {
    spawn_detached("omarchy-theme-bg-set", [path], None).map_err(|e| format!("Couldn't set the background: {e}"))
}

/// Copy an image into the current theme's own backgrounds, so the theme's background
/// switcher cycles through it.
pub fn add_to_theme_backgrounds(path: &Path) -> Result<PathBuf, String> {
    let theme = std::fs::read_to_string(home_dir().join(".local/state/omarchy/current/theme.name"))
        .map_err(|_| "No Omarchy theme is active.".to_string())?;
    let dir = home_dir().join(".config/omarchy/backgrounds").join(theme.trim());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = path.file_name().ok_or("Not a file")?.to_string_lossy().into_owned();
    let target = dir.join(crate::util::free_name(&dir, &name));
    std::fs::copy(path, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

/// An icon file for a GIO icon: a file icon's own path, or a themed name looked up in the
/// hicolor theme and pixmaps (where every app installs its icon).
pub fn icon_file(icon: &gio::Icon) -> Option<PathBuf> {
    if let Some(file) = icon.downcast_ref::<gio::FileIcon>() {
        return file.file().path();
    }
    let themed = icon.downcast_ref::<gio::ThemedIcon>()?;
    themed.names().iter().find_map(|name| find_icon(name))
}

/// Look an icon name up the way an icon theme would, in hicolor only.
pub fn find_icon(name: &str) -> Option<PathBuf> {
    if name.starts_with('/') {
        let p = PathBuf::from(name);
        return p.exists().then_some(p);
    }
    let mut bases = vec![crate::util::xdg_data_home().join("icons")];
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    bases.extend(data_dirs.split(':').filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("icons")));
    for base in &bases {
        for size in ["scalable", "256x256", "512x512", "128x128", "96x96", "64x64", "48x48", "32x32"] {
            for ext in ["svg", "png"] {
                let p = base.join("hicolor").join(size).join("apps").join(format!("{name}.{ext}"));
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    for ext in ["svg", "png", "xpm"] {
        let p = PathBuf::from("/usr/share/pixmaps").join(format!("{name}.{ext}"));
        if p.exists() {
            return Some(p);
        }
    }
    None
}
