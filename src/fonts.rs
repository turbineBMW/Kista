//! The fonts Kista draws with: the UI font (never a monospace one), and gpui-kit's monospace
//! font for the odd path. `ui_font` and `mono_font` in settings.toml can pick either;
//! otherwise the UI font is the desktop's (see [`desktop_ui_font`]).
//!
//! gpui panics on the first line it lays out in a family it can't find, so a pick is only
//! used while that family is installed: a font removed since falls back to the default.

use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, Global, SharedString};

use crate::settings::Settings;

/// The fonts used when settings don't pick one, found once at start-up (before any pick is
/// applied, so they stay the defaults).
#[derive(Clone, Debug)]
pub struct DefaultFonts {
    pub ui: SharedString,
    pub mono: SharedString,
}

impl Global for DefaultFonts {}

/// Remember the defaults: the desktop's UI font (else the theme's), and the theme's
/// monospace font.
pub fn init(cx: &mut App) {
    let theme = cx.theme();
    let defaults = DefaultFonts {
        ui: desktop_ui_font().map(SharedString::from).unwrap_or_else(|| theme.font_family.clone()),
        mono: theme.mono_font_family.clone(),
    };
    cx.set_global(defaults);
}

/// The fonts used when settings don't pick one.
pub fn defaults(cx: &mut App) -> DefaultFonts {
    if !cx.has_global::<DefaultFonts>() {
        // Tests, which don't run `init`: the theme's fonts, without asking the desktop.
        let theme = cx.theme();
        let defaults = DefaultFonts { ui: theme.font_family.clone(), mono: theme.mono_font_family.clone() };
        cx.set_global(defaults);
    }
    cx.global::<DefaultFonts>().clone()
}

/// The UI and monospace fonts to draw with now: the settings' picks while they're installed,
/// else the defaults.
pub fn chosen(cx: &mut App) -> (SharedString, SharedString) {
    let defaults = defaults(cx);
    let settings = cx.try_global::<Settings>().cloned().unwrap_or_default();
    let installed = installed(cx);
    let usable = |pick: Option<String>| pick.filter(|f| installed.iter().any(|name| name == f)).map(SharedString::from);
    (usable(settings.ui_font).unwrap_or(defaults.ui), usable(settings.mono_font).unwrap_or(defaults.mono))
}

/// Every family gpui can draw, listed the first time a pick is checked.
#[derive(Clone, Default)]
struct Families(Rc<[String]>);

impl Global for Families {}

fn installed(cx: &mut App) -> Rc<[String]> {
    if !cx.has_global::<Families>() {
        let names = cx.text_system().all_font_names();
        cx.set_global(Families(names.into()));
    }
    cx.global::<Families>().0.clone()
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8(out.stdout).ok()).flatten()
}

/// Whether `family` has a bold face of its own. gpui on Linux ignores the weight axis of
/// variable fonts, so a variable-only family (Adwaita Sans, say) draws **bold** as regular.
/// A static bold face lives in its own file; a variable font's "Bold" instance shares the
/// regular file. fontconfig reports both as style Bold, so compare files instead.
pub fn has_static_bold(family: &str) -> bool {
    let matched = |pattern: String| run("fc-match", &["-f", "%{family}|%{file}", &pattern]);
    match (matched(family.to_string()), matched(format!("{family}:bold"))) {
        (Some(regular), Some(bold)) => bold.starts_with(family) && regular != bold,
        _ => false,
    }
}

/// The UI font when settings don't pick one: `KISTA_UI_FONT`, else the desktop font from GNOME
/// settings if it has a real bold face, else Noto Sans. gpui-kit's default `.SystemUIFont`
/// has the bold problem too (see [`has_static_bold`]).
fn desktop_ui_font() -> Option<String> {
    if let Ok(family) = std::env::var("KISTA_UI_FONT") {
        return Some(family);
    }
    let desktop = run("gsettings", &["get", "org.gnome.desktop.interface", "font-name"]).and_then(|value| {
        let value = value.trim().trim_matches('\'').to_string();
        // "Adwaita Sans 11" -> "Adwaita Sans"
        let family = match value.rsplit_once(' ') {
            Some((family, size)) if size.parse::<f32>().is_ok() => family.to_string(),
            _ => value,
        };
        (!family.is_empty()).then_some(family)
    });
    desktop
        .filter(|family| has_static_bold(family))
        .or_else(|| has_static_bold("Noto Sans").then(|| "Noto Sans".to_string()))
}
