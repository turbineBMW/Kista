//! The bar above the files: the path as breadcrumbs, and, when you type (Ctrl+L, a click on
//! the bar, or `/` or `~` in the file view), TJ's folder opener.
//!
//! The opener lists the folders under what's typed, narrowing as you type. Up and Down pick
//! one; Right (or Tab) at the end of the text fills the picked folder in (the first one when
//! none is picked); `/` steps into it and lists its folders; Enter goes there. A path to a file
//! opens its folder with the file selected. `smb://`, `sftp://` and other GVfs addresses
//! connect first. Escape puts the breadcrumbs back.

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    input::{Escape as InputEscape, Input, InputEvent, InputState, MoveDown, MoveRight, MoveUp},
    menu::{ContextMenuExt as _, PopupMenuItem},
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::places::Location;
use crate::util::{expand_tilde, home_dir};

const ROW_HEIGHT: f32 = 30.;
const MAX_ROWS: usize = 10;

pub enum PathBarEvent {
    /// Go to a folder; `select` is a file in it to select.
    Go {
        dir: PathBuf,
        select: Option<PathBuf>,
    },
    /// Connect to a GVfs address, then go there.
    Connect(String),
    OpenInNewTab(PathBuf),
    /// Editing ended without going anywhere.
    Done,
}

impl EventEmitter<PathBarEvent> for PathBar {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Suggestions {
    /// The text before the last part: what a picked name is appended to.
    prefix: String,
    names: Vec<String>,
    picked: Option<usize>,
}

impl Suggestions {
    fn text_for(&self, ix: usize) -> Option<String> {
        self.names.get(ix).map(|name| format!("{}{name}", self.prefix))
    }
}

pub struct PathBar {
    location: Location,
    pub editing: bool,
    input: Entity<InputState>,
    suggestions: Suggestions,
    show_hidden: bool,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl PathBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type a path, or smb://server/share"));
        let subscriptions =
            vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.relist(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.accept(window, cx),
                InputEvent::Blur => {
                    // Clicking elsewhere puts the breadcrumbs back.
                    if this.editing {
                        this.stop(cx);
                    }
                }
                _ => {}
            })];
        Self {
            location: Location::Dir(home_dir()),
            editing: false,
            input,
            suggestions: Suggestions::default(),
            show_hidden: false,
            error: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn set_location(&mut self, location: Location, cx: &mut Context<Self>) {
        if self.location != location {
            self.location = location;
            cx.notify();
        }
    }

    fn base(&self) -> PathBuf {
        self.location.path().map(Path::to_path_buf).unwrap_or_else(home_dir)
    }

    /// Start typing a location, with `seed` as the text (the current folder when `None`).
    pub fn edit(&mut self, seed: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.show_hidden = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.show_hidden);
        let text = match seed {
            Some(seed) => seed.to_string(),
            None => display_dir(&self.base()),
        };
        self.editing = true;
        self.error = None;
        self.input.update(cx, |i, cx| {
            i.set_value(text.clone(), window, cx);
            i.focus(window, cx);
        });
        self.relist(cx);
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.editing = false;
        self.error = None;
        self.suggestions = Suggestions::default();
        cx.emit(PathBarEvent::Done);
        cx.notify();
    }

    fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn relist(&mut self, cx: &App) {
        let text = self.text(cx);
        self.suggestions =
            if is_uri(&text) { Suggestions::default() } else { suggest(&text, &self.base(), self.show_hidden) };
        self.error = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| {
            i.set_value(text.to_string(), window, cx);
            i.focus(window, cx);
        });
    }

    fn move_pick(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.suggestions.names.len() as isize;
        if count == 0 {
            return;
        }
        let next = match self.suggestions.picked {
            Some(ix) => (ix as isize + step).rem_euclid(count),
            None if step < 0 => count - 1,
            None => 0,
        };
        self.pick(next as usize, window, cx);
    }

    /// Pick the folder at `ix` and fill it in.
    fn pick(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.suggestions.text_for(ix) else { return };
        self.suggestions.picked = Some(ix);
        self.set_text(&text, window, cx);
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Right or Tab with the caret at the end: fill in the picked folder, or the first.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let at_end = {
            let input = self.input.read(cx);
            input.cursor() == input.value().len() && input.selected_range().is_empty()
        };
        if !at_end || self.suggestions.names.is_empty() {
            return false;
        }
        let ix = self.suggestions.picked.unwrap_or(0);
        let Some(text) = self.suggestions.text_for(ix) else { return false };
        if text == self.text(cx) {
            // Already filled in: Right steps in, as `/` would.
            return self.descend(window, cx);
        }
        // Keep the one filled in listed alone (and picked), so `/` steps into it.
        let name = self.suggestions.names[ix].clone();
        self.set_text(&text, window, cx);
        self.suggestions.names = vec![name];
        self.suggestions.picked = Some(0);
        cx.notify();
        true
    }

    /// `/` with a folder picked: step into it and list its folders.
    fn descend(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.suggestions.picked.and_then(|ix| self.suggestions.text_for(ix)) else { return false };
        let text = if text.ends_with('/') { text } else { format!("{text}/") };
        self.set_text(&text, window, cx);
        self.relist(cx);
        cx.notify();
        true
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        let text = self.text(cx).trim().to_string();
        if text.is_empty() {
            return;
        }
        if is_uri(&text) {
            match text.strip_prefix("file://") {
                Some(_) => match crate::util::path_from_uri(&text) {
                    Some(path) => return self.go(path, cx),
                    None => self.error = Some("That isn't a local path.".into()),
                },
                None => {
                    self.editing = false;
                    cx.emit(PathBarEvent::Connect(text));
                    cx.notify();
                    return;
                }
            }
            cx.notify();
            return;
        }
        let resolved = resolve(&text, &self.base());
        if resolved.exists() {
            return self.go(resolved, cx);
        }
        // Nothing there: the picked (or only) folder listed, if any.
        let fallback = self
            .suggestions
            .picked
            .or((self.suggestions.names.len() == 1).then_some(0))
            .and_then(|ix| self.suggestions.text_for(ix))
            .map(|t| resolve(&t, &self.base()))
            .filter(|p| p.is_dir());
        match fallback {
            Some(path) => self.go(path, cx),
            None => {
                self.error = Some(format!("“{}” doesn't exist.", crate::util::display_path(&resolved)));
                cx.notify();
            }
        }
    }

    fn go(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let (dir, select) = if path.is_dir() {
            (path, None)
        } else {
            (path.parent().map(Path::to_path_buf).unwrap_or_else(home_dir), Some(path))
        };
        self.editing = false;
        self.suggestions = Suggestions::default();
        cx.emit(PathBarEvent::Go { dir, select });
        cx.notify();
    }

    fn render_crumbs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (fg, muted, hover) = (theme.foreground, theme.muted_foreground, theme.secondary_hover);
        let mut crumbs: Vec<(String, Option<PathBuf>, Option<&'static str>)> = Vec::new();
        match &self.location {
            Location::Dir(path) => {
                let home = home_dir();
                let (start, rest) = match path.strip_prefix(&home) {
                    Ok(rest) => ((String::from("Home"), home.clone(), "house"), rest.to_path_buf()),
                    Err(_) => (
                        (String::from("Computer"), PathBuf::from("/"), "hard-drive"),
                        path.strip_prefix("/").map(Path::to_path_buf).unwrap_or_default(),
                    ),
                };
                let mut at = start.1.clone();
                crumbs.push((start.0, Some(start.1), Some(start.2)));
                for part in rest.components() {
                    at = at.join(part);
                    crumbs.push((part.as_os_str().to_string_lossy().into_owned(), Some(at.clone()), None));
                }
            }
            other => {
                let icon = match other {
                    Location::Recent => "clock",
                    Location::Starred => "star",
                    Location::Tag(_) => "tag",
                    Location::Trash => "trash",
                    Location::Server(_) => "server",
                    _ => "hard-drive",
                };
                crumbs.push((other.title(), None, Some(icon)));
            }
        }
        // Deep paths keep the start and the last few folders, like Nautilus.
        if crumbs.len() > 6 {
            let tail = crumbs.split_off(crumbs.len() - 4);
            crumbs.truncate(1);
            crumbs.push(("…".into(), None, None));
            crumbs.extend(tail);
        }
        let count = crumbs.len();
        let this = cx.entity().downgrade();
        h_flex()
            .id("crumbs")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .children(crumbs.into_iter().enumerate().flat_map(|(ix, (label, path, icon))| {
                let last = ix + 1 == count;
                let sep = (ix > 0).then(|| {
                    Icon::empty()
                        .path("icons/chevron-right.svg")
                        .xsmall()
                        .text_color(muted)
                        .flex_none()
                        .into_any_element()
                });
                let crumb_path = path.clone();
                let this = this.clone();
                let crumb = h_flex()
                    .id(SharedString::from(format!("crumb-{ix}")))
                    .flex_none()
                    .gap_1()
                    .px_2()
                    .h(px(26.))
                    .rounded_md()
                    .text_sm()
                    .text_color(if last { fg } else { muted })
                    .when(last, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .hover(|el| el.bg(hover))
                    .cursor_pointer()
                    .when_some(icon, |el, icon| el.child(Icon::empty().path(format!("icons/{icon}.svg")).small()))
                    .child(label)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click({
                        let this = this.clone();
                        let path = crumb_path.clone();
                        move |event, _, cx| {
                            let Some(path) = path.clone() else { return };
                            let _ = this.update(cx, |_, cx| {
                                if event.modifiers().control || event.is_middle_click() {
                                    cx.emit(PathBarEvent::OpenInNewTab(path));
                                } else {
                                    cx.emit(PathBarEvent::Go { dir: path, select: None });
                                }
                            });
                        }
                    })
                    .map(|el| match crumb_path {
                        None => el.into_any_element(),
                        Some(path) => el
                            .context_menu(move |menu, _, _| {
                                let (a, b) = (path.clone(), path.clone());
                                let this = this.clone();
                                menu.item(PopupMenuItem::new("Open in New Tab").on_click(move |_, _, cx| {
                                    let _ = this.update(cx, |_, cx| cx.emit(PathBarEvent::OpenInNewTab(a.clone())));
                                }))
                                .item(PopupMenuItem::new("Copy Path").on_click(
                                    move |_, _, _| {
                                        let _ = crate::clipboard::set_text(&b.display().to_string());
                                    },
                                ))
                            })
                            .into_any_element(),
                    });
                sep.into_iter().chain(std::iter::once(crumb))
            }))
            .into_any_element()
    }
}

impl Render for PathBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let theme = cx.theme();
        let (bg, border, fg, muted, picked_bg, hover, danger, popover) = (
            theme.secondary,
            theme.border,
            theme.foreground,
            theme.muted_foreground,
            theme.accent,
            theme.secondary_hover,
            theme.danger,
            theme.popover,
        );
        if !self.editing {
            let crumbs = self.render_crumbs(cx);
            return h_flex()
                .id("pathbar")
                .flex_1()
                .min_w_0()
                .h(px(32.))
                .px_1()
                .rounded_lg()
                .bg(bg)
                .cursor_text()
                .child(crumbs)
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.location.is_dir() {
                        this.edit(None, window, cx);
                    }
                }))
                .into_any_element();
        }

        let names = Rc::new(self.suggestions.names.clone());
        let current = self.suggestions.picked;
        let shown = names.len();
        let view = cx.entity().downgrade();
        let list = (shown > 0).then(|| {
            let names = names.clone();
            v_flex()
                .absolute()
                .top(px(36.))
                .left_0()
                .right_0()
                .p_1()
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(popover)
                .shadow_lg()
                .h(px(ROW_HEIGHT * shown.min(MAX_ROWS) as f32 + 8.))
                .child(
                    uniform_list("pathbar-list", names.len(), move |range, _, _| {
                        range
                            .map(|ix| {
                                let view = view.clone();
                                let is_picked = current == Some(ix) || current.is_none() && ix == 0;
                                h_flex()
                                    .id(ix)
                                    .w_full()
                                    .h(px(ROW_HEIGHT))
                                    .px_2()
                                    .gap_2()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .when(is_picked, |el| el.bg(picked_bg))
                                    .hover(|el| el.bg(hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                                    .on_click(move |_, window, cx| {
                                        let _ = view.update(cx, |v, cx| {
                                            v.pick(ix, window, cx);
                                            v.descend(window, cx);
                                        });
                                    })
                                    .child(Icon::empty().path("icons/folder.svg").small().text_color(muted))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_sm()
                                            .text_color(fg)
                                            .child(names[ix].clone()),
                                    )
                                    .when(is_picked, |el| {
                                        el.child(
                                            div().flex_none().text_xs().text_color(muted).child(if current.is_none() {
                                                "→ fills"
                                            } else {
                                                "/ opens"
                                            }),
                                        )
                                    })
                            })
                            .collect()
                    })
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
        });

        div()
            .relative()
            .flex_1()
            .min_w_0()
            // The input keeps the keyboard; these keys steer the list instead.
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if !this.suggestions.names.is_empty() {
                    this.move_pick(-1, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if !this.suggestions.names.is_empty() {
                    this.move_pick(1, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                if this.fill(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &InputEscape, _, cx| {
                this.stop(cx);
                cx.stop_propagation();
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if k.modifiers.modified() {
                    return;
                }
                if (k.key == "/" && this.descend(window, cx)) || (k.key == "tab" && this.fill(window, cx)) {
                    cx.stop_propagation();
                } else if k.key == "escape" {
                    this.stop(cx);
                    cx.stop_propagation();
                }
            }))
            .child(Input::new(&self.input).small().h(px(32.)))
            .children(list)
            .when_some(self.error.clone(), |el, error| {
                el.child(
                    div()
                        .absolute()
                        .top(px(36.))
                        .left_0()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(popover)
                        .border_1()
                        .border_color(border)
                        .text_sm()
                        .text_color(danger)
                        .child(error),
                )
            })
            .into_any_element()
    }
}

fn is_uri(text: &str) -> bool {
    let t = text.trim();
    match t.find("://") {
        Some(ix) => t[..ix].chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') && ix > 0,
        None => false,
    }
}

/// `~/…` for a folder under home, with a trailing `/` so its folders are listed.
pub fn display_dir(path: &Path) -> String {
    let shown = crate::util::display_path(path);
    if shown.ends_with('/') { shown } else { format!("{shown}/") }
}

fn resolve(input: &str, base: &Path) -> PathBuf {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return base.to_path_buf();
    }
    let expanded = expand_tilde(trimmed, &home_dir());
    if expanded.is_absolute() { expanded } else { base.join(expanded) }
}

fn suggest(input: &str, base: &Path, hidden: bool) -> Suggestions {
    let Some((dir, prefix, part)) = split_input(input, base) else { return Suggestions::default() };
    Suggestions { names: matching_folders(&dir, &part, hidden), prefix, picked: None }
}

/// The folder to list, the text before the last part, and the last part.
fn split_input(input: &str, base: &Path) -> Option<(PathBuf, String, String)> {
    let trimmed = input.trim_start();
    if trimmed == "~" {
        return None;
    }
    if trimmed.ends_with('/') {
        return Some((resolve(trimmed, base), trimmed.to_string(), String::new()));
    }
    let cut = trimmed.rfind('/').map_or(0, |ix| ix + 1);
    let (prefix, part) = trimmed.split_at(cut);
    let dir = if prefix.is_empty() { base.to_path_buf() } else { resolve(prefix, base) };
    Some((dir, prefix.to_string(), part.to_string()))
}

/// The folders in `dir` whose names start with `part` (ignoring case), sorted; then those that
/// only contain it. Hidden ones when they're shown, or once `part` starts with a dot.
fn matching_folders(dir: &Path, part: &str, hidden: bool) -> Vec<String> {
    let hidden = hidden || part.starts_with('.');
    let lower = part.to_lowercase();
    let mut starts = Vec::new();
    let mut contains = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok) {
        // Follows links, so a link to a folder is listed too.
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        let folded = name.to_lowercase();
        if folded.starts_with(&lower) {
            starts.push(name);
        } else if !lower.is_empty() && folded.contains(&lower) {
            contains.push(name);
        }
    }
    starts.sort_by(|a, b| crate::listing::natural_cmp(a, b));
    contains.sort_by(|a, b| crate::listing::natural_cmp(a, b));
    starts.extend(contains);
    starts
}

#[cfg(test)]
mod tests {
    use super::*;
    // gpui's `test` attribute comes in with the glob; the standard one is meant.
    use core::prelude::v1::test;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kista-path-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_last_part_filters_the_folders() {
        let dir = temp("filter");
        for name in ["Projects", "pictures", "Public", ".config", "my-projects"] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        fs::write(dir.join("plain.txt"), "").unwrap();
        assert_eq!(matching_folders(&dir, "p", false), vec!["pictures", "Projects", "Public", "my-projects"]);
        assert_eq!(
            matching_folders(&dir, "proj", false),
            vec!["Projects", "my-projects"],
            "starts first, then contains"
        );
        assert_eq!(matching_folders(&dir, ".", false), vec![".config"]);
        let s = suggest(&format!("{}/Pro", dir.display()), Path::new("/"), false);
        assert_eq!(s.text_for(0), Some(format!("{}/Projects", dir.display())));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn splitting_handles_relative_and_home() {
        let base = Path::new("/base");
        assert_eq!(split_input("sub/pa", base), Some((PathBuf::from("/base/sub/"), "sub/".into(), "pa".into())));
        assert_eq!(split_input("/etc/", base), Some((PathBuf::from("/etc/"), "/etc/".into(), String::new())));
        assert_eq!(split_input("~", base), None);
    }

    #[test]
    fn uris_are_told_apart() {
        assert!(is_uri("smb://nas/share"));
        assert!(is_uri("sftp://me@host/"));
        assert!(!is_uri("~/Projects"));
        assert!(!is_uri("://x"));
    }
}
