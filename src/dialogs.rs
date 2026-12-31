//! Kista's dialogs: rename (one item, or many with find-and-replace or a numbered pattern),
//! new folder and new file, properties, Open With, compress, confirmations, the
//! name-already-taken question, mount passwords and questions, a folder picker built on the
//! location bar's opener, Preferences and the shortcuts list.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    slider::{Slider, SliderEvent, SliderState},
    switch::Switch,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::listing::Entry;
use crate::ops::{Resolution, Undo};
use crate::pane::Pane;
use crate::settings::{ClickMode, Settings, ViewMode};
use crate::util::{
    display_path, format_count, format_date_full, format_size, name_problem, split_extension, user_name,
};

fn notice(window: &mut Window, cx: &mut App, text: impl Into<SharedString>) {
    window.push_notification(gpui_kit::component::notification::Notification::new().message(text), cx);
}

fn buttons(children: Vec<AnyElement>) -> impl IntoElement {
    h_flex().pt_2().gap_2().justify_end().children(children)
}

// ---------- confirm ----------

pub fn confirm(
    title: String,
    body: String,
    ok: &'static str,
    run: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let run = Rc::new(run);
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let run = run.clone();
        dialog.w(px(440.)).title(title.clone()).child(
            v_flex().gap_3().child(div().text_sm().text_color(muted).child(body.clone())).child(buttons(vec![
                Button::new("cancel")
                    .label("Cancel")
                    .outline()
                    .on_click(|_, w, cx| w.close_dialog(cx))
                    .into_any_element(),
                Button::new("ok")
                    .label(ok)
                    .danger()
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        run(cx);
                    })
                    .into_any_element(),
            ])),
        )
    });
}

// ---------- a one-line name ----------

/// What's wrong with a typed name, if anything.
type Check = Rc<dyn Fn(&str) -> Option<String>>;
/// Act on an accepted name; an error is shown under the box.
type Commit = Rc<dyn Fn(&str, &mut Window, &mut App) -> Result<(), String>>;

/// A view with one text box, a problem line, and OK/Cancel; Enter confirms.
struct NameView {
    input: Entity<InputState>,
    hint: String,
    ok: &'static str,
    problem: Option<String>,
    check: Check,
    commit: Commit,
    _sub: Subscription,
}

impl NameView {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if let Some(p) = (self.check)(&text) {
            self.problem = Some(p);
            cx.notify();
            return;
        }
        match (self.commit)(&text, window, cx) {
            Ok(()) => window.close_dialog(cx),
            Err(e) => {
                self.problem = Some(e);
                cx.notify();
            }
        }
    }
}

impl Render for NameView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text = self.input.read(cx).value().to_string();
        let live = (self.check)(&text);
        let ok = self.ok;
        v_flex()
            .gap_2()
            .when(!self.hint.is_empty(), |el| {
                el.child(div().text_sm().text_color(theme.muted_foreground).child(self.hint.clone()))
            })
            .child(Input::new(&self.input))
            .children(self.problem.clone().or(live.clone()).map(|p| div().text_xs().text_color(theme.danger).child(p)))
            .child(buttons(vec![
                Button::new("cancel")
                    .label("Cancel")
                    .outline()
                    .on_click(|_, w, cx| w.close_dialog(cx))
                    .into_any_element(),
                Button::new("ok")
                    .label(ok)
                    .primary()
                    .disabled(live.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)))
                    .into_any_element(),
            ]))
    }
}

#[allow(clippy::too_many_arguments)]
fn name_dialog(
    title: String,
    hint: String,
    initial: String,
    select: std::ops::Range<usize>,
    ok: &'static str,
    check: Check,
    commit: Commit,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| InputState::new(window, cx));
    input.update(cx, |i, cx| {
        i.set_value(initial, window, cx);
        i.set_selected_range(select, cx);
    });
    let view = cx.new(|cx| {
        let sub = cx.subscribe_in(&input, window, |this: &mut NameView, _, e: &InputEvent, w, cx| match e {
            InputEvent::PressEnter { .. } => this.submit(w, cx),
            InputEvent::Change => {
                this.problem = None;
                cx.notify();
            }
            _ => {}
        });
        NameView { input: input.clone(), hint, ok, problem: None, check, commit, _sub: sub }
    });
    let focus = Rc::new(std::cell::Cell::new(true));
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus.replace(false) {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        dialog.w(px(460.)).title(title.clone()).child(view.clone())
    });
}

// ---------- rename a bookmark ----------

pub fn rename_bookmark(
    uri: String,
    label: String,
    done: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let check: Check = Rc::new(|text: &str| text.trim().is_empty().then(|| "The name can't be empty.".to_string()));
    let commit: Commit = Rc::new(move |text, _, cx| {
        crate::places::rename_bookmark(&uri, text.trim()).map_err(|e| format!("Couldn't rename it: {e}"))?;
        done(cx);
        Ok(())
    });
    let len = label.len();
    name_dialog("Rename Bookmark".into(), String::new(), label, 0..len, "Rename", check, commit, window, cx);
}

// ---------- rename ----------

pub fn rename(entries: Vec<Entry>, pane: WeakEntity<Pane>, window: &mut Window, cx: &mut App) {
    if entries.len() > 1 {
        return batch_rename(entries, pane, window, cx);
    }
    let entry = entries.into_iter().next().expect("one entry");
    let dir = entry.path.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = entry.name.to_string();
    let stem_len = if entry.is_dir { name.len() } else { split_extension(&name).0.len() };
    let (dir2, original) = (dir.clone(), name.clone());
    let check: Check = Rc::new(move |text: &str| {
        if let Some(p) = name_problem(text) {
            return Some(p.into());
        }
        (text != original && dir2.join(text).symlink_metadata().is_ok()).then(|| format!("“{text}” is already here."))
    });
    let from = entry.path.clone();
    let commit: Commit = Rc::new(move |text, _, cx| {
        let to = dir.join(text);
        if to == from {
            return Ok(());
        }
        std::fs::rename(&from, &to).map_err(|e| format!("Couldn't rename it: {e}"))?;
        crate::places::follow_moves(&[(from.clone(), to.clone())]);
        crate::jobs::push_undo(Undo::Moved { moves: vec![(from.clone(), to.clone())] }, cx);
        let _ = pane.update(cx, |p, cx| p.select_paths(vec![to.clone()], cx));
        Ok(())
    });
    let title = if entry.is_dir { "Rename Folder" } else { "Rename File" };
    name_dialog(title.into(), String::new(), name, 0..stem_len, "Rename", check, commit, window, cx);
}

/// Many items: find and replace in their names, or a pattern with `{name}`, `{n}` and `{ext}`.
struct BatchRename {
    entries: Vec<Entry>,
    mode_replace: bool,
    find: Entity<InputState>,
    replace: Entity<InputState>,
    pattern: Entity<InputState>,
    pane: WeakEntity<Pane>,
    _subs: Vec<Subscription>,
}

impl BatchRename {
    fn new_names(&self, cx: &App) -> Vec<String> {
        let find = self.find.read(cx).value().to_string();
        let replace = self.replace.read(cx).value().to_string();
        let pattern = self.pattern.read(cx).value().to_string();
        let width = self.entries.len().to_string().len().max(2);
        self.entries
            .iter()
            .enumerate()
            .map(|(ix, e)| {
                let name = e.name.to_string();
                if self.mode_replace {
                    if find.is_empty() { name } else { name.replace(&find, &replace) }
                } else {
                    let (stem, ext) = if e.is_dir { (name.as_str(), "") } else { split_extension(&name) };
                    let n = format!("{:0width$}", ix + 1, width = width);
                    let out = pattern
                        .replace("{name}", stem)
                        .replace("{n}", &n)
                        .replace("{ext}", ext.trim_start_matches('.'));
                    // A pattern without {ext} keeps the extension.
                    if !pattern.contains("{ext}") && !ext.is_empty() { format!("{out}{ext}") } else { out }
                }
            })
            .collect()
    }

    fn problem(&self, names: &[String]) -> Option<String> {
        let mut seen = std::collections::HashSet::new();
        for (e, new) in self.entries.iter().zip(names) {
            if let Some(p) = name_problem(new) {
                return Some(format!("“{new}”: {p}"));
            }
            let dir = e.path.parent().unwrap_or(Path::new("/"));
            if !seen.insert(dir.join(new)) {
                return Some(format!("Two items would be named “{new}”."));
            }
            let renamed_away = self.entries.iter().any(|o| o.path == dir.join(new));
            if new != &e.name.to_string() && dir.join(new).symlink_metadata().is_ok() && !renamed_away {
                return Some(format!("“{new}” is already here."));
            }
        }
        None
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names = self.new_names(cx);
        if self.problem(&names).is_some() {
            return;
        }
        let pairs: Vec<(PathBuf, PathBuf)> = self
            .entries
            .iter()
            .zip(&names)
            .filter(|(e, n)| e.name.as_ref() != n.as_str())
            .map(|(e, n)| (e.path.clone(), e.path.parent().unwrap_or(Path::new("/")).join(n)))
            .collect();
        if pairs.is_empty() {
            window.close_dialog(cx);
            return;
        }
        // Through temporary names first, so swapping two names works.
        let mut staged = Vec::new();
        for (ix, (from, _)) in pairs.iter().enumerate() {
            let tmp = from.with_file_name(format!(".kista-rename-{}-{ix}", std::process::id()));
            if let Err(e) = std::fs::rename(from, &tmp) {
                for (back, tmp) in staged.iter().rev() {
                    let _ = std::fs::rename(tmp, back);
                }
                notice(window, cx, format!("Couldn't rename: {e}"));
                return;
            }
            staged.push((from.clone(), tmp));
        }
        for ((_, tmp), (_, to)) in staged.iter().zip(&pairs) {
            let _ = std::fs::rename(tmp, to);
        }
        crate::places::follow_moves(&pairs);
        crate::jobs::push_undo(Undo::Moved { moves: pairs.clone() }, cx);
        let _ = self.pane.update(cx, |p, cx| p.select_paths(pairs.iter().map(|(_, t)| t.clone()).collect(), cx));
        window.close_dialog(cx);
    }
}

impl Render for BatchRename {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, fg, border, danger) = (theme.muted_foreground, theme.foreground, theme.border, theme.danger);
        let names = self.new_names(cx);
        let problem = self.problem(&names);
        let replace = self.mode_replace;
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("m-pattern")
                            .small()
                            .label("Pattern")
                            .when(!replace, |b| b.primary())
                            .when(replace, |b| b.ghost())
                            .on_click(cx.listener(|t, _, _, cx| {
                                t.mode_replace = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("m-replace")
                            .small()
                            .label("Find and Replace")
                            .when(replace, |b| b.primary())
                            .when(!replace, |b| b.ghost())
                            .on_click(cx.listener(|t, _, _, cx| {
                                t.mode_replace = true;
                                cx.notify();
                            })),
                    ),
            )
            .when(!replace, |el| {
                el.child(Input::new(&self.pattern)).child(
                    div().text_xs().text_color(muted).child(
                        "{name} the old name · {n} a number (01, 02…) · {ext} the extension (kept when left out)",
                    ),
                )
            })
            .when(replace, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.find)))
                        .child(div().flex_1().child(Input::new(&self.replace))),
                )
            })
            .child(
                v_flex()
                    .id("preview")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .p_2()
                    .gap_1()
                    .children(self.entries.iter().zip(&names).map(|(e, new)| {
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(muted)
                                    .child(e.name.clone()),
                            )
                            .child(Icon::empty().path("icons/arrow-right.svg").xsmall().text_color(muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(fg)
                                    .child(new.clone()),
                            )
                    })),
            )
            .children(problem.clone().map(|p| div().text_xs().text_color(danger).child(p)))
            .child(buttons(vec![
                Button::new("cancel")
                    .label("Cancel")
                    .outline()
                    .on_click(|_, w, cx| w.close_dialog(cx))
                    .into_any_element(),
                Button::new("ok")
                    .label(format!("Rename {} Items", self.entries.len()))
                    .primary()
                    .disabled(problem.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.apply(w, cx)))
                    .into_any_element(),
            ]))
    }
}

fn batch_rename(entries: Vec<Entry>, pane: WeakEntity<Pane>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
        let replace = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with"));
        let pattern = cx.new(|cx| InputState::new(window, cx).default_value("{name}"));
        let subs = [&find, &replace, &pattern]
            .into_iter()
            .map(|i| cx.subscribe(i, |_: &mut BatchRename, _, _: &InputEvent, cx| cx.notify()))
            .collect();
        BatchRename { entries, mode_replace: false, find, replace, pattern, pane, _subs: subs }
    });
    window.open_dialog(cx, move |dialog, _, _| dialog.w(px(560.)).title("Rename Items").child(view.clone()));
}

// ---------- new folder / new file ----------

pub fn new_item(
    dir: PathBuf,
    folder: bool,
    template: Option<PathBuf>,
    pane: WeakEntity<Pane>,
    window: &mut Window,
    cx: &mut App,
) {
    let suggested = match &template {
        Some(t) => t.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        None if folder => "Untitled Folder".into(),
        None => "Untitled".into(),
    };
    let initial = crate::util::free_name(&dir, &suggested);
    let stem_len = if folder { initial.len() } else { split_extension(&initial).0.len() };
    let dir2 = dir.clone();
    let check: Check = Rc::new(move |text: &str| {
        if let Some(p) = name_problem(text) {
            return Some(p.into());
        }
        dir2.join(text).symlink_metadata().is_ok().then(|| format!("“{text}” is already here."))
    });
    let commit: Commit = Rc::new(move |text, _, cx| {
        let path = dir.join(text);
        let made = if folder {
            std::fs::create_dir(&path)
        } else if let Some(t) = &template {
            std::fs::copy(t, &path).map(|_| ())
        } else {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map(|_| ())
        };
        made.map_err(|e| format!("Couldn't create it: {e}"))?;
        crate::jobs::push_undo(Undo::Created { paths: vec![path.clone()] }, cx);
        let _ = pane.update(cx, |p, cx| p.select_paths(vec![path.clone()], cx));
        Ok(())
    });
    let title = if folder { "New Folder" } else { "New File" };
    name_dialog(title.into(), String::new(), initial, 0..stem_len, "Create", check, commit, window, cx);
}

// ---------- compress ----------

const FORMATS: [(&str, &str); 5] = [
    (".zip", "Works everywhere"),
    (".tar.xz", "Smallest, Linux and macOS"),
    (".tar.gz", "Fast, Linux and macOS"),
    (".tar.zst", "Fast and small"),
    (".7z", "Small, needs 7-Zip on Windows"),
];

struct CompressView {
    input: Entity<InputState>,
    format: usize,
    sources: Vec<PathBuf>,
    dir: PathBuf,
    _sub: Subscription,
}

impl CompressView {
    fn target(&self, cx: &App) -> PathBuf {
        let stem = self.input.read(cx).value().trim().to_string();
        self.dir.join(format!("{stem}{}", FORMATS[self.format].0))
    }

    fn problem(&self, cx: &App) -> Option<String> {
        let stem = self.input.read(cx).value().to_string();
        if let Some(p) = name_problem(&stem) {
            return Some(p.into());
        }
        let t = self.target(cx);
        t.exists().then(|| {
            format!(
                "“{}” is already here.",
                t.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            )
        })
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.problem(cx).is_some() {
            return;
        }
        let archive = self.target(cx);
        crate::jobs::start(crate::ops::JobSpec::Compress { sources: self.sources.clone(), archive }, cx);
        window.close_dialog(cx);
    }
}

impl Render for CompressView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger, list_active, hover) =
            (theme.muted_foreground, theme.danger, theme.list_active, theme.list_hover);
        let problem = self.problem(cx);
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.input)))
                    .child(div().text_sm().text_color(muted).child(FORMATS[self.format].0)),
            )
            .child(v_flex().gap_1().children(FORMATS.iter().enumerate().map(|(ix, (ext, what))| {
                let on = ix == self.format;
                h_flex()
                    .id(("fmt", ix))
                    .px_2()
                    .py_1()
                    .gap_3()
                    .rounded_md()
                    .cursor_pointer()
                    .when(on, |el| el.bg(list_active))
                    .when(!on, |el| el.hover(|s| s.bg(hover)))
                    .child(div().w(px(70.)).text_sm().child(*ext))
                    .child(div().text_sm().text_color(muted).child(*what))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.format = ix;
                        cx.notify();
                    }))
            })))
            .children(problem.clone().map(|p| div().text_xs().text_color(danger).child(p)))
            .child(buttons(vec![
                Button::new("cancel")
                    .label("Cancel")
                    .outline()
                    .on_click(|_, w, cx| w.close_dialog(cx))
                    .into_any_element(),
                Button::new("ok")
                    .label("Create")
                    .primary()
                    .disabled(problem.is_some())
                    .on_click(cx.listener(|t, _, w, cx| t.submit(w, cx)))
                    .into_any_element(),
            ]))
    }
}

pub fn compress(sources: Vec<PathBuf>, dir: PathBuf, window: &mut Window, cx: &mut App) {
    let suggested = match sources.as_slice() {
        [one] => {
            let name = one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if one.is_dir() { name } else { split_extension(&name).0.to_string() }
        }
        _ => "Archive".into(),
    };
    let input = cx.new(|cx| InputState::new(window, cx));
    input.update(cx, |i, cx| i.set_value(suggested, window, cx));
    let view = cx.new(|cx| {
        let sub = cx.subscribe_in(&input, window, |this: &mut CompressView, _, e: &InputEvent, w, cx| match e {
            InputEvent::PressEnter { .. } => this.submit(w, cx),
            _ => cx.notify(),
        });
        CompressView { input: input.clone(), format: 0, sources, dir, _sub: sub }
    });
    let focus = Rc::new(std::cell::Cell::new(true));
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus.replace(false) {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        dialog.w(px(460.)).title("Compress").child(view.clone())
    });
}

// ---------- open with ----------

struct OpenWithView {
    apps: Vec<crate::apps::AppChoice>,
    picked: Option<usize>,
    make_default: bool,
    paths: Vec<PathBuf>,
    mime: String,
    kind: String,
}

impl OpenWithView {
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(app) = self.picked.and_then(|ix| self.apps.get(ix)).cloned() else { return };
        if self.make_default
            && let Err(e) = crate::apps::set_default(&app.id, &self.mime)
        {
            notice(window, cx, e);
        }
        if let Err(e) = crate::apps::open_with(&app.id, &self.paths) {
            notice(window, cx, e);
        }
        window.close_dialog(cx);
    }
}

impl Render for OpenWithView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, active, hover, fg) =
            (theme.muted_foreground, theme.list_active, theme.list_hover, theme.foreground);
        let apps = self.apps.clone();
        let picked = self.picked;
        let first_other = apps.iter().position(|a| !a.recommended);
        v_flex()
            .gap_3()
            .child(v_flex().id("apps").h(px(320.)).overflow_y_scroll().gap_px().children(
                apps.into_iter().enumerate().flat_map(|(ix, app)| {
                    let header = (Some(ix) == first_other).then(|| {
                        div().pt_3().pb_1().px_2().text_xs().text_color(muted).child("Other Apps").into_any_element()
                    });
                    let row = h_flex()
                        .id(("app", ix))
                        .px_2()
                        .h(px(38.))
                        .gap_3()
                        .rounded_md()
                        .cursor_pointer()
                        .when(picked == Some(ix), |el| el.bg(active))
                        .when(picked != Some(ix), |el| el.hover(|s| s.bg(hover)))
                        .child(match &app.icon {
                            Some(p) => img(p.clone()).size(px(24.)).into_any_element(),
                            None => Icon::empty()
                                .path("icons/app-window.svg")
                                .size(px(22.))
                                .text_color(muted)
                                .into_any_element(),
                        })
                        .child(div().flex_1().text_sm().text_color(fg).child(app.name.clone()))
                        .when(app.is_default, |el| el.child(div().text_xs().text_color(muted).child("Default")))
                        .on_click(cx.listener(move |t, ev: &ClickEvent, w, cx| {
                            t.picked = Some(ix);
                            if ev.click_count() >= 2 {
                                t.open(w, cx);
                            }
                            cx.notify();
                        }))
                        .into_any_element();
                    header.into_iter().chain(std::iter::once(row))
                }),
            ))
            .child(
                Checkbox::new("default")
                    .label(format!("Always open {} files with it", self.kind))
                    .checked(self.make_default)
                    .on_click(cx.listener(|t, checked: &bool, _, cx| {
                        t.make_default = *checked;
                        cx.notify();
                    })),
            )
            .child(buttons(vec![
                Button::new("cancel")
                    .label("Cancel")
                    .outline()
                    .on_click(|_, w, cx| w.close_dialog(cx))
                    .into_any_element(),
                Button::new("ok")
                    .label("Open")
                    .primary()
                    .disabled(self.picked.is_none())
                    .on_click(cx.listener(|t, _, w, cx| t.open(w, cx)))
                    .into_any_element(),
            ]))
    }
}

pub fn open_with(entries: Vec<Entry>, window: &mut Window, cx: &mut App) {
    let Some(first) = entries.first() else { return };
    let mime = first.mime.to_string();
    let apps = crate::apps::apps_for(&mime);
    let picked = apps.iter().position(|a| a.is_default).or((!apps.is_empty()).then_some(0));
    let kind = gio::content_type_get_description(&mime).to_string();
    let view = cx.new(|_| OpenWithView {
        apps,
        picked,
        make_default: false,
        paths: entries.iter().map(|e| e.path.clone()).collect(),
        mime,
        kind,
    });
    let title = match entries.as_slice() {
        [one] => format!("Open “{}” With", one.name),
        many => format!("Open {} Items With", many.len()),
    };
    window.open_dialog(cx, move |dialog, _, _| dialog.w(px(460.)).title(title.clone()).child(view.clone()));
}

// ---------- properties ----------

struct PropertiesView {
    entries: Vec<Entry>,
    /// Bytes, files, folders, counted in the background for folders.
    totals: Option<(u64, u64, u64)>,
    stop: Arc<AtomicBool>,
    default_app: Option<crate::apps::AppChoice>,
    _task: Task<()>,
}

impl Drop for PropertiesView {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn perm_text(mode: u32, shift: u32, dir: bool) -> &'static str {
    let bits = (mode >> shift) & 0o7;
    let r = bits & 4 != 0;
    let w = bits & 2 != 0;
    let x = bits & 1 != 0;
    match (dir, r, w, x) {
        (true, true, true, true) => "Create and delete files",
        (true, true, false, true) => "Access files",
        (true, true, _, false) => "List files only",
        (true, false, _, _) => "None",
        (false, true, true, _) => "Read and write",
        (false, true, false, _) => "Read-only",
        (false, false, true, _) => "Write-only",
        (false, false, false, _) => "None",
    }
}

fn group_name(gid: u32) -> String {
    std::fs::read_to_string("/etc/group")
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.split(':').nth(2) == Some(&gid.to_string()))
                .and_then(|l| l.split(':').next().map(String::from))
        })
        .unwrap_or_else(|| gid.to_string())
}

impl Render for PropertiesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let theme = cx.theme();
        let (muted, fg, border) = (theme.muted_foreground, theme.foreground, theme.border);
        let colors = cx.try_global::<crate::omarchy::IconColors>().cloned().unwrap_or_default();
        let row = |label: &str, value: String| {
            h_flex()
                .gap_3()
                .items_start()
                .child(div().w(px(110.)).flex_none().text_sm().text_color(muted).child(label.to_string()))
                .child(div().flex_1().min_w_0().text_sm().text_color(fg).child(value))
        };
        let one = self.entries.len() == 1;
        let e = self.entries[0].clone();
        let size = match (&self.totals, one && !e.is_dir) {
            (_, true) => format!("{} ({} bytes)", format_size(e.size), e.size),
            (Some((bytes, files, dirs)), _) => {
                let dirs = if self.entries.iter().all(|e| e.is_dir) {
                    dirs.saturating_sub(self.entries.len() as u64)
                } else {
                    *dirs
                };
                format!("{} — {} files, {} folders", format_size(*bytes), files, dirs)
            }
            (None, _) => "Counting…".into(),
        };
        let mut body = v_flex().gap_2();
        if one {
            body = body
                .child(
                    h_flex().gap_3().pb_2().child(img(crate::icons::icon(e.kind, 64., &colors)).size(px(64.))).child(
                        v_flex()
                            .min_w_0()
                            .child(
                                div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(fg).child(e.name.clone()),
                            )
                            .child(div().text_sm().text_color(muted).child(e.type_description())),
                    ),
                )
                .child(row("Size", size))
                .child(row(
                    "Location",
                    e.trash
                        .as_ref()
                        .map(|t| display_path(t.original.parent().unwrap_or(Path::new("/"))))
                        .unwrap_or_else(|| display_path(e.path.parent().unwrap_or(Path::new("/")))),
                ))
                .when(e.is_symlink, |el| {
                    el.child(row(
                        "Link to",
                        std::fs::read_link(&e.path).map(|p| p.display().to_string()).unwrap_or_default(),
                    ))
                })
                .when(!e.is_dir, |el| el.child(row("Content type", e.mime.to_string())))
                .when_some(e.modified, |el, t| el.child(row("Modified", format_date_full(t))))
                .when_some(e.accessed, |el, t| el.child(row("Accessed", format_date_full(t))))
                .when_some(e.created, |el, t| el.child(row("Created", format_date_full(t))))
                .when_some(e.trash.as_ref().and_then(|t| t.deleted), |el, t| {
                    el.child(row("Trashed", format_date_full(t)))
                })
                .when(e.is_dir, |el| {
                    el.children(crate::devices::space(&e.path).map(|(free, total)| {
                        row("Free space", format!("{} of {}", format_size(free), format_size(total)))
                    }))
                    .children(
                        crate::devices::filesystem(&e.path).map(|(fs, remote)| {
                            row("File system", if remote { format!("{fs} (network)") } else { fs })
                        }),
                    )
                });
            body = body
                .child(div().h(px(1.)).bg(border).my_2())
                .child(row("Owner", format!("{} — {}", user_name(e.uid), perm_text(e.mode, 6, e.is_dir))))
                .child(row("Group", format!("{} — {}", group_name(e.gid), perm_text(e.mode, 3, e.is_dir))))
                .child(row("Others", perm_text(e.mode, 0, e.is_dir).to_string()))
                .child(row("Mode", format!("{:o}", e.mode & 0o7777)));
            if !e.is_dir && e.trash.is_none() {
                let path = e.path.clone();
                let exec = e.mode & 0o100 != 0;
                body = body.child(Switch::new("exec").label("Allow running as a program").checked(exec).on_click(
                    cx.listener(move |t, on: &bool, w, cx| {
                        use std::os::unix::fs::PermissionsExt as _;
                        let Ok(meta) = std::fs::metadata(&path) else { return };
                        let mut mode = meta.permissions().mode();
                        // Executable for whoever may read it, as chmod +x does by default.
                        if *on {
                            mode |= (mode & 0o444) >> 2
                        } else {
                            mode &= !0o111
                        }
                        match std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)) {
                            Ok(()) => {
                                if let Some(e) = crate::listing::entry(&path) {
                                    t.entries[0] = e;
                                }
                            }
                            Err(err) => notice(w, cx, format!("Couldn't change it: {err}")),
                        }
                        cx.notify();
                    }),
                ));
                if let Some(app) = &self.default_app {
                    body = body.child(row("Opens with", app.name.clone()));
                }
            }
        } else {
            let names: Vec<String> = self.entries.iter().take(4).map(|e| e.name.to_string()).collect();
            let more = self.entries.len().saturating_sub(4);
            body = body
                .child(row(
                    "Items",
                    format!(
                        "{}{}",
                        names.join(", "),
                        if more > 0 { format!(" and {more} more") } else { String::new() }
                    ),
                ))
                .child(row("Size", size))
                .child(row("Location", display_path(e.path.parent().unwrap_or(Path::new("/")))));
        }
        body.child(buttons(vec![
            Button::new("close").label("Close").outline().on_click(|_, w, cx| w.close_dialog(cx)).into_any_element(),
        ]))
    }
}

pub fn properties(entries: Vec<Entry>, window: &mut Window, cx: &mut App) {
    let stop = Arc::new(AtomicBool::new(false));
    let paths: Vec<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
    let needs_count = entries.iter().any(|e| e.is_dir) || entries.len() > 1;
    let default_app =
        (entries.len() == 1 && !entries[0].is_dir).then(|| crate::apps::default_for(&entries[0].mime)).flatten();
    let title = match entries.as_slice() {
        [one] => format!("“{}” Properties", one.name),
        many => format!("{} Items", many.len()),
    };
    let view = cx.new(|cx: &mut Context<PropertiesView>| {
        let flag = stop.clone();
        let task = cx.spawn(async move |this, cx| {
            if !needs_count {
                return;
            }
            let totals = cx
                .background_executor()
                .spawn(async move {
                    paths.iter().fold((0, 0, 0), |acc, p| {
                        let (b, f, d) = crate::ops::tree_stats(p, &flag);
                        (acc.0 + b, acc.1 + f, acc.2 + d)
                    })
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.totals = Some(totals);
                cx.notify();
            });
        });
        PropertiesView { entries, totals: None, stop, default_app, _task: task }
    });
    window.open_dialog(cx, move |dialog, _, _| dialog.w(px(500.)).title(title.clone()).child(view.clone()));
}

// ---------- a taken name ----------

pub fn conflict(job: Arc<crate::ops::Job>, window: &mut Window, cx: &mut App) {
    let Some(c) = job.snapshot().conflict else { return };
    let all = Rc::new(std::cell::Cell::new(false));
    let reply = c.reply.clone();
    let source = c.source.clone();
    let target = c.target.clone();
    let both_dirs = c.both_dirs;
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let answered = Rc::new(std::cell::Cell::new(false));
    let answered2 = answered.clone();
    let reply2 = reply.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let (muted, fg) = (theme.muted_foreground, theme.foreground);
        let describe = |p: &Path| {
            let m = std::fs::metadata(p).ok();
            let size = m
                .as_ref()
                .map(|m| {
                    if m.is_dir() {
                        crate::listing::count_items(p, true).map(format_count).unwrap_or_default()
                    } else {
                        format_size(m.len())
                    }
                })
                .unwrap_or_default();
            let when = m.and_then(|m| m.modified().ok()).map(format_date_full).unwrap_or_default();
            format!("{size}, modified {when}")
        };
        let answer = |label: &'static str, res: Resolution, primary: bool| {
            let reply = reply.clone();
            let all = all.clone();
            let answered = answered.clone();
            Button::new(label)
                .label(label)
                .when(primary, |b| b.primary())
                .when(!primary, |b| b.outline())
                .on_click(move |_, w, cx| {
                    answered.set(true);
                    let _ = reply.try_send((res, all.get()));
                    w.close_dialog(cx);
                })
                .into_any_element()
        };
        let all2 = all.clone();
        let mut row = vec![
            answer("Cancel", Resolution::Cancel, false),
            answer("Skip", Resolution::Skip, false),
            answer("Keep Both", Resolution::KeepBoth, false),
        ];
        row.push(if both_dirs {
            answer("Merge", Resolution::Merge, true)
        } else {
            answer("Replace", Resolution::Replace, true)
        });
        let answered = answered2.clone();
        let reply = reply2.clone();
        dialog
            .w(px(520.))
            .title(if both_dirs { format!("Merge folder “{name}”?") } else { format!("Replace “{name}”?") })
            .on_close(move |_, _, _| {
                if !answered.get() {
                    let _ = reply.try_send((Resolution::Cancel, false));
                }
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().text_color(fg).child(format!(
                        "“{name}” is already in “{}”.",
                        crate::places::dir_title(target.parent().unwrap_or(Path::new("/")))
                    )))
                    .child(div().text_sm().text_color(muted).child(format!("Already there: {}", describe(&target))))
                    .child(div().text_sm().text_color(muted).child(format!("Coming in: {}", describe(&source))))
                    .child(if both_dirs {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Merging asks again about each file that's in both.")
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(Checkbox::new("all").label("Do this for the rest").checked(all2.get()).on_click({
                        let all = all2.clone();
                        move |checked: &bool, _, _| all.set(*checked)
                    }))
                    .child(buttons(row)),
            )
    });
}

// ---------- mount questions ----------

pub fn ask(ask: crate::devices::Ask, window: &mut Window, cx: &mut App) {
    match ask {
        crate::devices::Ask::Password {
            message,
            username,
            domain,
            need_username,
            need_domain,
            anonymous_ok,
            can_save,
            reply,
        } => {
            // GVfs starts its message with the dialog's title.
            let message = message.strip_prefix("Authentication Required\n").unwrap_or(&message).to_string();
            let user = cx.new(|cx| {
                InputState::new(window, cx).placeholder("User name").default_value(username.unwrap_or_default())
            });
            let dom = cx
                .new(|cx| InputState::new(window, cx).placeholder("Domain").default_value(domain.unwrap_or_default()));
            let pass = cx.new(|cx| InputState::new(window, cx).placeholder("Password").masked(true));
            let remember = Rc::new(std::cell::Cell::new(false));
            let answered = Rc::new(std::cell::Cell::new(false));
            let focus = Rc::new(std::cell::Cell::new(true));
            window.open_dialog(cx, move |dialog, window, cx| {
                if focus.replace(false) {
                    let target = if need_username && user.read(cx).value().is_empty() { &user } else { &pass };
                    target.update(cx, |i, cx| i.focus(window, cx));
                }
                let muted = cx.theme().muted_foreground;
                let send = {
                    let (user, dom, pass, remember, reply, answered) =
                        (user.clone(), dom.clone(), pass.clone(), remember.clone(), reply.clone(), answered.clone());
                    move |anonymous: bool, w: &mut Window, cx: &mut App| {
                        answered.set(true);
                        let _ = reply.try_send(Some(crate::devices::Credentials {
                            username: user.read(cx).value().to_string(),
                            password: pass.read(cx).value().to_string(),
                            domain: dom.read(cx).value().to_string(),
                            anonymous,
                            remember: remember.get(),
                        }));
                        w.close_dialog(cx);
                    }
                };
                let send = Rc::new(send);
                let (s1, s2, s3) = (send.clone(), send.clone(), send.clone());
                let (reply_close, answered_close) = (reply.clone(), answered.clone());
                let remember2 = remember.clone();
                dialog
                    .w(px(440.))
                    .title("Authentication Required")
                    // Enter in a field connects.
                    .on_ok(move |_, w, cx| {
                        s3(false, w, cx);
                        false
                    })
                    .on_close(move |_, _, _| {
                        if !answered_close.get() {
                            let _ = reply_close.try_send(None);
                        }
                    })
                    .child(
                        v_flex()
                            .gap_2()
                            .child(div().text_sm().text_color(muted).child(message.clone()))
                            .when(need_username, |el| el.child(Input::new(&user)))
                            .when(need_domain, |el| el.child(Input::new(&dom)))
                            .child(Input::new(&pass))
                            .when(can_save, |el| {
                                el.child(
                                    Checkbox::new("remember")
                                        .label("Remember the password")
                                        .checked(remember2.get())
                                        .on_click({
                                            let r = remember2.clone();
                                            move |c: &bool, _, _| r.set(*c)
                                        }),
                                )
                            })
                            .child(buttons(
                                [
                                    anonymous_ok.then(|| {
                                        Button::new("anon")
                                            .label("Connect Anonymously")
                                            .ghost()
                                            .on_click(move |_, w, cx| s1(true, w, cx))
                                            .into_any_element()
                                    }),
                                    Some(
                                        Button::new("cancel")
                                            .label("Cancel")
                                            .outline()
                                            .on_click(|_, w, cx| w.close_dialog(cx))
                                            .into_any_element(),
                                    ),
                                    Some(
                                        Button::new("ok")
                                            .label("Connect")
                                            .primary()
                                            .on_click(move |_, w, cx| s2(false, w, cx))
                                            .into_any_element(),
                                    ),
                                ]
                                .into_iter()
                                .flatten()
                                .collect(),
                            )),
                    )
            });
        }
        crate::devices::Ask::Question { message, choices, reply } => {
            let answered = Rc::new(std::cell::Cell::new(false));
            window.open_dialog(cx, move |dialog, _, cx| {
                let muted = cx.theme().muted_foreground;
                let (title, body) = message
                    .split_once('\n')
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .unwrap_or((message.clone(), String::new()));
                let (reply_close, answered_close) = (reply.clone(), answered.clone());
                dialog
                    .w(px(480.))
                    .title(title)
                    .on_close(move |_, _, _| {
                        if !answered_close.get() {
                            let _ = reply_close.try_send(None);
                        }
                    })
                    .child(
                        v_flex().gap_2().child(div().text_sm().text_color(muted).child(body)).child(buttons(
                            choices
                                .iter()
                                .enumerate()
                                .map(|(ix, label)| {
                                    let reply = reply.clone();
                                    let answered = answered.clone();
                                    Button::new(("choice", ix))
                                        .label(label.clone())
                                        .when(ix + 1 == choices.len(), |b| b.primary())
                                        .when(ix + 1 != choices.len(), |b| b.outline())
                                        .on_click(move |_, w, cx| {
                                            answered.set(true);
                                            let _ = reply.try_send(Some(ix));
                                            w.close_dialog(cx);
                                        })
                                        .into_any_element()
                                })
                                .collect(),
                        )),
                    )
            });
        }
    }
}

// ---------- pick a folder ----------

/// Pick a folder by typing, with the location bar's opener (→ fills, / goes in, Enter picks).
pub fn pick_folder(
    title: &'static str,
    start: PathBuf,
    on_pick: impl Fn(PathBuf, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let bar = cx.new(|cx| crate::pathbar::PathBar::new(window, cx));
    bar.update(cx, |b, cx| {
        b.set_location(crate::places::Location::Dir(start), cx);
        b.edit(None, window, cx);
    });
    let on_pick = Rc::new(on_pick);
    let sub = window.subscribe(&bar, cx, move |bar, event: &crate::pathbar::PathBarEvent, window, cx| match event {
        crate::pathbar::PathBarEvent::Go { dir, .. } => {
            window.close_dialog(cx);
            on_pick(dir.clone(), window, cx);
        }
        crate::pathbar::PathBarEvent::Done => {
            // Escape in the box closes the dialog; a blur just keeps editing.
            if !bar.read(cx).editing {
                window.close_dialog(cx);
            }
        }
        _ => {}
    });
    let sub = Rc::new(std::cell::RefCell::new(Some(sub)));
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let sub = sub.clone();
        dialog
            .w(px(560.))
            .margin_top(px(90.))
            .title(title)
            .on_close(move |_, _, _| {
                sub.borrow_mut().take();
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child("Type a folder: → fills it in, / goes into it, Enter picks it."),
                    )
                    .child(div().h(px(340.)).child(bar.clone())),
            )
    });
}

// ---------- preferences ----------

struct PreferencesView {
    opacity: Entity<SliderState>,
    terminal: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl Render for PreferencesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let s = cx.global::<Settings>().clone();
        let theme = cx.theme();
        let (muted, fg, border) = (theme.muted_foreground, theme.foreground, theme.border);
        let theme_opacity = cx.try_global::<crate::omarchy::ThemeSidebarOpacity>().and_then(|t| t.0);
        let section =
            |t: &str| div().pt_3().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(t.to_string());
        let toggle = |id: &'static str, label: &'static str, on: bool, f: fn(&mut Settings, bool)| {
            Switch::new(id).label(label).checked(on).on_click(move |v: &bool, _, cx| {
                let v = *v;
                crate::settings::update(cx, |s| f(s, v));
            })
        };
        let choice = |id: &'static str, label: &'static str, on: bool, f: fn(&mut Settings)| {
            Button::new(id)
                .small()
                .label(label)
                .when(on, |b| b.primary())
                .when(!on, |b| b.outline())
                .on_click(move |_, _, cx| crate::settings::update(cx, f))
        };
        v_flex()
            .id("prefs")
            .gap_2()
            .max_h(px(560.))
            .overflow_y_scroll()
            .text_sm()
            .text_color(fg)
            .child(section("Opening"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(160.)).child("Open items with"))
                    .child(choice("dbl", "Double click", s.click == ClickMode::Double, |s| s.click = ClickMode::Double))
                    .child(choice("sgl", "Single click", s.click == ClickMode::Single, |s| {
                        s.click = ClickMode::Single
                    })),
            )
            .child(toggle("tts", "Typing in the view searches (off: jumps to the name)", s.type_to_search, |s, v| {
                s.type_to_search = v
            }))
            .child(section("View"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(160.)).child("Default view"))
                    .child(choice("vl", "List", s.view == ViewMode::List, |s| s.view = ViewMode::List))
                    .child(choice("vg", "Grid", s.view == ViewMode::Grid, |s| s.view = ViewMode::Grid)),
            )
            .child(toggle("ff", "Sort folders before files", s.folders_first, |s, v| s.folders_first = v))
            .child(toggle("hid", "Show hidden files", s.show_hidden, |s, v| s.show_hidden = v))
            .child(toggle("type", "Show the Type column", s.show_type_column, |s, v| s.show_type_column = v))
            .child(toggle("count", "Count the items in folders", s.count_folder_items, |s, v| s.count_folder_items = v))
            .child(toggle("rthumb", "Thumbnails on network shares and phones", s.remote_thumbnails, |s, v| {
                s.remote_thumbnails = v
            }))
            .child(section("Files"))
            .child(toggle(
                "delp",
                "Offer Delete Permanently beside Move to Trash",
                s.show_delete_permanently,
                |s, v| s.show_delete_permanently = v,
            ))
            .child(toggle("link", "Offer Make Link", s.show_create_link, |s, v| s.show_create_link = v))
            .child(toggle("conf", "Ask before deleting for good or emptying the trash", s.confirm_delete, |s, v| {
                s.confirm_delete = v
            }))
            .child(section("Appearance"))
            .child(toggle("theme", "Follow the Omarchy theme", s.follow_omarchy_theme, |s, v| {
                s.follow_omarchy_theme = v;
            }))
            .child(toggle("trans", "See-through sidebar (opaque in power-saver)", s.transparent_sidebar, |s, v| {
                s.transparent_sidebar = v
            }))
            .when(s.transparent_sidebar, |el| {
                el.child(
                    h_flex()
                        .gap_3()
                        .child(div().w(px(160.)).child("Sidebar opacity"))
                        .child(div().flex_1().child(Slider::new(&self.opacity)))
                        .child(
                            div()
                                .w(px(44.))
                                .text_right()
                                .child(format!("{:.0}%", s.sidebar_alpha(false, theme_opacity) * 100.)),
                        )
                        .when(s.sidebar_opacity.is_some(), |el| {
                            el.child(
                                Button::new("reset-op")
                                    .small()
                                    .ghost()
                                    .icon(Icon::empty().path("icons/undo-2.svg"))
                                    .tooltip("Let the theme decide")
                                    .on_click(|_, _, cx| crate::settings::update(cx, |s| s.sidebar_opacity = None)),
                            )
                        }),
                )
            })
            .child(section("Terminal"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(160.)).child("Open in Terminal runs"))
                    .child(div().flex_1().child(Input::new(&self.terminal))),
            )
            .child(div().text_xs().text_color(muted).child("Empty uses Omarchy's terminal, then xdg-terminal-exec."))
            .child(div().h(px(1.)).bg(border).my_2())
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("Settings are kept in {}", display_path(&Settings::path()))),
            )
    }
}

pub fn preferences(window: &mut Window, cx: &mut App) {
    let s = cx.global::<Settings>().clone();
    let theme_opacity = cx.try_global::<crate::omarchy::ThemeSidebarOpacity>().and_then(|t| t.0);
    let view = cx.new(|cx| {
        let opacity = cx.new(|_| {
            SliderState::new()
                .min(Settings::MIN_OPACITY)
                .max(1.0)
                .step(0.05)
                .default_value(s.sidebar_opacity.or(theme_opacity).unwrap_or(0.8))
        });
        let terminal = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. foot, or kitty --single-instance")
                .default_value(s.terminal.clone())
        });
        let subs = vec![
            cx.subscribe(&opacity, |_, _, e: &SliderEvent, cx| {
                if let SliderEvent::Change(v) = e {
                    let v = v.start();
                    crate::settings::update(cx, |s| s.sidebar_opacity = Some(v));
                }
            }),
            cx.subscribe(&terminal, |_, input, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    let v = input.read(cx).value().to_string();
                    crate::settings::update(cx, |s| s.terminal = v);
                }
            }),
            cx.observe_global::<Settings>(|_, cx| cx.notify()),
        ];
        PreferencesView { opacity, terminal, _subs: subs }
    });
    window.open_dialog(cx, move |dialog, _, _| dialog.w(px(620.)).title("Preferences").child(view.clone()));
}

// ---------- shortcuts ----------

pub fn shortcuts(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let (muted, fg) = (theme.muted_foreground, theme.foreground);
        dialog.w(px(720.)).title("Keyboard Shortcuts").child(
            div().id("keys").max_h(px(560.)).overflow_y_scroll().flex().flex_wrap().gap_6().children(
                crate::actions::SHORTCUTS.iter().map(|(section, keys)| {
                    v_flex()
                        .w(px(320.))
                        .gap_1()
                        .child(
                            div().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(*section),
                        )
                        .children(keys.iter().map(|(k, what)| {
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .child(
                                    div()
                                        .w(px(150.))
                                        .flex_none()
                                        .text_color(fg)
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(*k),
                                )
                                .child(div().flex_1().text_color(muted).child(*what))
                        }))
                }),
            ),
        )
    });
}
