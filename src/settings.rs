//! Kista's preferences, in `~/.config/kista/settings.toml`. Every key is optional, so a file
//! from an older Kista (or one written by hand) still loads.
//!
//! The see-through sidebar belongs to the user, not to the theme: a switch (off by default)
//! and an opacity. Until the opacity is set, the theme decides with
//! `:root { --kista-sidebar-opacity: 0.8; }` in its `kista.css`, and failing that it is 80%.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    #[default]
    List,
    Grid,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    Type,
}

impl SortKey {
    pub const ALL: [SortKey; 4] = [SortKey::Name, SortKey::Size, SortKey::Modified, SortKey::Type];

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "Name",
            SortKey::Size => "Size",
            SortKey::Modified => "Modified",
            SortKey::Type => "Type",
        }
    }
}

/// What a click on a file does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClickMode {
    /// Click selects, double-click opens (Nautilus's default).
    #[default]
    Double,
    Single,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub follow_omarchy_theme: bool,
    pub transparent_sidebar: bool,
    /// 0.3 to 1.0. `None`: the theme's `kista.css`, else 0.8.
    pub sidebar_opacity: Option<f32>,
    pub show_hidden: bool,
    pub view: ViewMode,
    pub sort: SortKey,
    pub sort_descending: bool,
    pub folders_first: bool,
    /// Icon size in the list, in pixels.
    pub list_icon: f32,
    /// Icon size in the grid, in pixels.
    pub grid_icon: f32,
    pub click: ClickMode,
    pub show_type_column: bool,
    /// Offer Delete Permanently next to Move to Trash.
    pub show_delete_permanently: bool,
    pub show_create_link: bool,
    /// Ask before emptying the trash or deleting permanently.
    pub confirm_delete: bool,
    /// Count the items in folders for the Size column.
    pub count_folder_items: bool,
    /// Make thumbnails for files on other file systems (network, phones) too.
    pub remote_thumbnails: bool,
    /// Largest file a thumbnail is made for, in MB.
    pub thumbnail_limit_mb: u64,
    /// Typing in the file view searches (Nautilus) instead of jumping to the first match.
    pub type_to_search: bool,
    /// Width of the sidebar, in pixels.
    pub sidebar_width: f32,
    /// Picked in Preferences; `None` follows the desktop.
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    /// The terminal "Open in Terminal" starts; empty picks one (xdg-terminal-exec, then the
    /// Omarchy default, then common terminals).
    pub terminal: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            follow_omarchy_theme: true,
            transparent_sidebar: true,
            sidebar_opacity: None,
            show_hidden: false,
            view: ViewMode::List,
            sort: SortKey::Name,
            sort_descending: false,
            folders_first: true,
            list_icon: 24.,
            grid_icon: 96.,
            click: ClickMode::Double,
            show_type_column: false,
            show_delete_permanently: false,
            show_create_link: false,
            confirm_delete: true,
            count_folder_items: true,
            remote_thumbnails: false,
            thumbnail_limit_mb: 200,
            type_to_search: true,
            sidebar_width: 220.,
            ui_font: None,
            mono_font: None,
            terminal: String::new(),
        }
    }
}

impl gpui_kit::Global for Settings {}

impl Settings {
    pub const MIN_OPACITY: f32 = 0.3;
    pub const LIST_ICON_SIZES: [f32; 4] = [16., 24., 32., 48.];
    pub const GRID_ICON_SIZES: [f32; 5] = [48., 64., 96., 128., 192.];

    pub fn path() -> PathBuf {
        crate::util::config_dir().join("settings.toml")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path()).ok().and_then(|text| toml::from_str(&text).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Ok(text) = toml::to_string_pretty(self) {
            let tmp = path.with_extension("toml.tmp");
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }

    /// Whether the sidebar is drawn see-through now: the switch is on and the desktop isn't
    /// in power-saver (which turns the compositor's blur off).
    pub fn draws_transparent(&self, power_saver: bool) -> bool {
        self.transparent_sidebar && !power_saver
    }

    /// The opacity the sidebar is painted at.
    pub fn sidebar_alpha(&self, power_saver: bool, theme: Option<f32>) -> f32 {
        if self.draws_transparent(power_saver) {
            self.sidebar_opacity.or(theme).unwrap_or(0.8).clamp(Self::MIN_OPACITY, 1.0)
        } else {
            1.0
        }
    }

    /// The next icon size up or down from `now` (`step` +1 or -1).
    pub fn zoom(sizes: &[f32], now: f32, step: i32) -> f32 {
        let ix = sizes.iter().position(|s| *s >= now).unwrap_or(sizes.len() - 1) as i32;
        sizes[(ix + step).clamp(0, sizes.len() as i32 - 1) as usize]
    }
}

/// Change the settings, save them, and redraw.
pub fn update(cx: &mut gpui_kit::App, f: impl FnOnce(&mut Settings)) {
    let mut settings = cx.try_global::<Settings>().cloned().unwrap_or_default();
    f(&mut settings);
    settings.save();
    cx.set_global(settings);
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_file_loads_the_defaults() {
        let settings: Settings = toml::from_str("").unwrap();
        assert_eq!(settings, Settings::default());
        let partial: Settings = toml::from_str("show_hidden = true\nview = \"grid\"").unwrap();
        assert!(partial.show_hidden);
        assert_eq!(partial.view, ViewMode::Grid);
        assert!(partial.folders_first);
    }

    #[test]
    fn power_saver_and_the_theme_decide_the_sidebar() {
        let on = Settings { transparent_sidebar: true, ..Default::default() };
        assert_eq!(on.sidebar_alpha(false, None), 0.8);
        assert_eq!(on.sidebar_alpha(false, Some(0.6)), 0.6, "the theme's when unset");
        assert_eq!(on.sidebar_alpha(true, Some(0.6)), 1.0, "power-saver draws it opaque");
        let mine = Settings { sidebar_opacity: Some(0.5), ..on };
        assert_eq!(mine.sidebar_alpha(false, Some(0.6)), 0.5, "the user's wins");
        assert_eq!(Settings { transparent_sidebar: false, ..Default::default() }.sidebar_alpha(false, Some(0.6)), 1.0);
    }

    #[test]
    fn zoom_steps_through_the_sizes() {
        let sizes = Settings::GRID_ICON_SIZES;
        assert_eq!(Settings::zoom(&sizes, 96., 1), 128.);
        assert_eq!(Settings::zoom(&sizes, 96., -1), 64.);
        assert_eq!(Settings::zoom(&sizes, 192., 1), 192.);
        assert_eq!(Settings::zoom(&sizes, 48., -1), 48.);
    }
}
