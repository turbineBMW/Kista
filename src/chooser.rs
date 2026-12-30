//! The open and save dialogs other apps get (see `portal`): a Kista window with a bar at the
//! bottom, for the file's name, the kinds of files to show, the app's own questions, and the
//! buttons.

use std::path::{Path, PathBuf};

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{Escape as InputEscape, Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    switch::Switch,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::places::Location;
use crate::portal::{Answer, Ask, Mode, Picker, Request};
use crate::window::Browser;

pub struct Chooser {
    pub ask: Ask,
    reply: smol::channel::Sender<Answer>,
    /// The name to save under.
    pub name: Option<Entity<InputState>>,
    /// The file whose name was last put in the box, so typing isn't overwritten.
    named: Option<PathBuf>,
    _closed: Task<()>,
    _parent: Option<crate::foreign::Parent>,
    _sub: Option<Subscription>,
}

/// The folder to start in, and the item to select there.
pub fn start(ask: &Ask) -> (Location, Option<PathBuf>) {
    let folder = ask
        .folder
        .clone()
        .or_else(last_folder)
        .filter(|f| f.is_absolute() && f.is_dir())
        .unwrap_or_else(crate::util::home_dir);
    let select = match &ask.mode {
        Mode::Save { name } if !name.is_empty() => Some(folder.join(name)),
        _ => None,
    };
    (Location::Dir(folder), select)
}

fn last_folder_file() -> PathBuf {
    crate::util::data_dir().join("last-folder")
}

/// The folder of the last pick, for apps that don't say where to start.
fn last_folder() -> Option<PathBuf> {
    crate::util::path_from_uri(std::fs::read_to_string(last_folder_file()).ok()?.trim())
}

fn remember_folder(folder: &Path) {
    let file = last_folder_file();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, crate::util::file_uri(folder));
}

/// Where each of the names goes in `dir`: never on a file that's there, nor on each other.
fn free_paths(dir: &Path, names: &[String]) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for name in names {
        let mut path = dir.join(crate::util::free_name(dir, name));
        let (stem, ext) = crate::util::split_extension(name);
        let mut n = 2;
        while paths.contains(&path) {
            path = dir.join(crate::util::free_name(dir, &format!("{stem} ({n}){ext}")));
            n += 1;
        }
        paths.push(path);
    }
    paths
}

impl Chooser {
    pub fn new(request: Request, window: &mut Window, cx: &mut Context<Browser>) -> Self {
        let Request { ask, reply, closed } = request;
        let name = match &ask.mode {
            Mode::Save { name } => {
                let name = name.clone();
                Some(cx.new(|cx| InputState::new(window, cx).placeholder("File name").default_value(name)))
            }
            _ => None,
        };
        let sub = name.as_ref().map(|input| {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.accept(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            })
        });
        // The app may take its question back (it quit, or its page closed).
        let closed = cx.spawn_in(window, async move |_, cx| {
            let _ = closed.recv().await;
            let _ = cx.update(|window, _| window.remove_window());
        });
        let parent = ask.parent.as_deref().and_then(|handle| crate::foreign::set_parent(window, handle));
        Self { ask, reply, name, named: None, _closed: closed, _parent: parent, _sub: sub }
    }

    pub fn picker(&self) -> Picker {
        Picker {
            multiple: matches!(self.ask.mode, Mode::Open { multiple: true } | Mode::Folder { multiple: true }),
            dirs_only: matches!(self.ask.mode, Mode::Folder { .. } | Mode::SaveFiles { .. }),
            filter: self.ask.filter.and_then(|ix| self.ask.filters.get(ix)).cloned(),
        }
    }

    /// Whether it picks a place for new files, so only real folders will do.
    pub fn saving(&self) -> bool {
        matches!(self.ask.mode, Mode::Save { .. } | Mode::SaveFiles { .. })
    }
}

impl Browser {
    /// Start typing the name straight away, with all but its extension selected.
    pub fn focus_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.chooser.as_ref().and_then(|c| c.name.clone()) else { return };
        input.update(cx, |i, cx| {
            let stem = crate::util::split_extension(&i.value()).0.len();
            i.focus(window, cx);
            i.set_selected_range(0..stem, cx);
        });
    }

    /// The selection changed: when saving, a picked file's name goes in the box.
    pub fn follow_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.pane().read(cx).selection();
        let Some(chooser) = &mut self.chooser else { return };
        let Some(input) = &chooser.name else { return };
        let file = match selection.as_slice() {
            [one] if !one.is_dir => Some(one.path.clone()),
            _ => None,
        };
        if file.is_some() && file != chooser.named {
            let name = selection[0].name.clone();
            input.update(cx, |i, cx| {
                // The name it opened with stays as it is, selected for typing over.
                if i.value() != name {
                    i.set_value(name, window, cx);
                }
            });
        }
        chooser.named = file;
    }

    /// What the accept button would do can be done.
    fn can_accept(&self, cx: &App) -> bool {
        let Some(chooser) = &self.chooser else { return false };
        let pane = self.pane();
        let pane = pane.read(cx);
        match &chooser.ask.mode {
            Mode::Open { .. } => pane.has_selection(),
            Mode::Folder { .. } | Mode::SaveFiles { .. } => pane.has_selection() || pane.dir().is_some(),
            Mode::Save { .. } => {
                let name = chooser.name.as_ref().map(|i| i.read(cx).value().to_string()).unwrap_or_default();
                pane.dir().is_some() && crate::util::name_problem(&name).is_none()
            }
        }
    }

    pub fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_accept(cx) {
            return;
        }
        let pane = self.pane();
        let (selection, dir) = {
            let p = pane.read(cx);
            (p.selection(), p.dir())
        };
        let Some(chooser) = &self.chooser else { return };
        match chooser.ask.mode.clone() {
            Mode::Open { .. } => {
                let files: Vec<PathBuf> = selection.iter().filter(|e| !e.is_dir).map(|e| e.path.clone()).collect();
                match (files.is_empty(), selection.first()) {
                    (false, _) => self.answer(files, window, cx),
                    // A folder isn't an answer here: go into it.
                    (true, Some(folder)) => self.go(Location::Dir(folder.path.clone()), window, cx),
                    (true, None) => {}
                }
            }
            Mode::Folder { .. } => {
                let mut folders: Vec<PathBuf> = selection.into_iter().map(|e| e.path).collect();
                if folders.is_empty() {
                    folders.extend(dir);
                }
                self.answer(folders, window, cx);
            }
            Mode::SaveFiles { names } => {
                let Some(folder) = selection.first().map(|e| e.path.clone()).or(dir) else { return };
                if self.writable(&folder, window, cx) {
                    self.answer(free_paths(&folder, &names), window, cx);
                }
            }
            Mode::Save { .. } => {
                let (Some(dir), Some(input)) = (dir, &chooser.name) else { return };
                let name = input.read(cx).value().to_string();
                let path = dir.join(&name);
                if path.is_dir() {
                    self.go(Location::Dir(path), window, cx);
                } else if !self.writable(&dir, window, cx) {
                } else if path.symlink_metadata().is_ok() {
                    let (this, handle) = (cx.entity().downgrade(), window.window_handle());
                    crate::dialogs::confirm(
                        format!("Replace “{name}”?"),
                        format!("There's already a file with that name in “{}”.", Location::Dir(dir).title()),
                        "Replace",
                        move |cx| {
                            let (this, path) = (this.clone(), path.clone());
                            cx.defer(move |cx| {
                                let _ = handle.update(cx, |_, window, cx| {
                                    this.update(cx, |t, cx| t.answer(vec![path], window, cx))
                                });
                            });
                        },
                        window,
                        cx,
                    );
                } else {
                    self.answer(vec![path], window, cx);
                }
            }
        }
    }

    fn writable(&self, dir: &Path, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let ok = crate::listing::access(dir, 2);
        if !ok {
            let text = format!("You can't save in {}.", Location::Dir(dir.to_path_buf()).title());
            window.push_notification(Notification::error(text), cx);
        }
        ok
    }

    fn answer(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chooser) = &self.chooser else { return };
        if let Some(folder) = self.pane().read(cx).dir() {
            remember_folder(&folder);
        }
        let _ = chooser.reply.try_send(Answer {
            paths,
            filter: chooser.picker().filter,
            choices: chooser.ask.choices.clone(),
        });
        window.remove_window();
    }

    fn set_filter(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(chooser) = &mut self.chooser else { return };
        chooser.ask.filter = Some(ix);
        let picker = chooser.picker();
        self.pane().update(cx, |p, cx| p.set_picker(picker, cx));
        cx.notify();
    }

    fn set_choice(&mut self, ix: usize, picked: String, cx: &mut Context<Self>) {
        if let Some(choice) = self.chooser.as_mut().and_then(|c| c.ask.choices.get_mut(ix)) {
            choice.picked = picked;
            cx.notify();
        }
    }

    /// The bar under the files.
    pub fn chooser_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let chooser = self.chooser.as_ref()?;
        let theme = cx.theme();
        let (bg, border, muted) = (theme.background, theme.border, theme.muted_foreground);
        let ask = &chooser.ask;
        let ready = self.can_accept(cx);
        let weak = cx.entity().downgrade();

        // A button that opens a list, one item checked.
        let list = |id: ElementId,
                    items: Vec<String>,
                    picked: usize,
                    set: fn(&mut Browser, usize, usize, &mut Context<Browser>),
                    which: usize| {
            let weak = weak.clone();
            Button::new(id)
                .small()
                .outline()
                .label(items.get(picked).cloned().unwrap_or_default())
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    items.iter().enumerate().fold(menu.max_h(px(320.)).scrollable(true), |menu, (ix, label)| {
                        let weak = weak.clone();
                        menu.item(PopupMenuItem::new(label.clone()).checked(ix == picked).on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |t, cx| set(t, which, ix, cx));
                        }))
                    })
                })
                .into_any_element()
        };
        let choices: Vec<AnyElement> = ask
            .choices
            .iter()
            .enumerate()
            .map(|(which, choice)| {
                if choice.options.is_empty() {
                    let weak = weak.clone();
                    return Switch::new(("choice", which))
                        .small()
                        .label(choice.label.clone())
                        .checked(choice.picked == "true")
                        .on_click(move |on: &bool, _, cx| {
                            let on = on.to_string();
                            let _ = weak.update(cx, |t, cx| t.set_choice(which, on, cx));
                        })
                        .into_any_element();
                }
                let picked = choice.options.iter().position(|(id, _)| *id == choice.picked).unwrap_or(0);
                let labels = choice.options.iter().map(|(_, label)| label.clone()).collect();
                let set = |t: &mut Browser, which: usize, ix: usize, cx: &mut Context<Browser>| {
                    let id =
                        t.chooser.as_ref().and_then(|c| Some(c.ask.choices.get(which)?.options.get(ix)?.0.clone()));
                    if let Some(id) = id {
                        t.set_choice(which, id, cx);
                    }
                };
                h_flex()
                    .gap_2()
                    .child(div().text_sm().text_color(muted).child(choice.label.clone()))
                    .child(list(("choice", which).into(), labels, picked, set, which))
                    .into_any_element()
            })
            .collect();
        let filter = ask.filter.filter(|_| ask.filters.len() > 1).map(|picked| {
            let names = ask.filters.iter().map(|f| f.name().to_string()).collect();
            list("filter".into(), names, picked, |t, _, ix, cx| t.set_filter(ix, cx), 0)
        });

        Some(
            v_flex()
                .flex_none()
                .gap_3()
                .px_4()
                .py_3()
                .bg(bg)
                .border_t_1()
                .border_color(border)
                .when_some(chooser.name.clone(), |el, input| {
                    el.child(
                        h_flex()
                            .gap_3()
                            .capture_action(|_: &InputEscape, w, cx| {
                                cx.stop_propagation();
                                w.remove_window();
                            })
                            .child(div().text_sm().text_color(muted).child("Name"))
                            .child(div().flex_1().child(Input::new(&input))),
                    )
                })
                .when(!choices.is_empty(), |el| el.child(h_flex().flex_wrap().gap_4().children(choices)))
                .child(
                    h_flex()
                        .gap_2()
                        .children(filter)
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel")
                                .small()
                                .outline()
                                .label("Cancel")
                                .on_click(|_, w, _| w.remove_window()),
                        )
                        .child(
                            Button::new("accept")
                                .small()
                                .primary()
                                .label(ask.accept.clone())
                                .disabled(!ready)
                                .on_click(cx.listener(|t, _, w, cx| t.accept(w, cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::free_paths;

    #[test]
    fn saved_files_never_share_a_path() {
        let dir = std::env::temp_dir().join(format!("kista-chooser-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "").unwrap();
        let names: Vec<String> = ["a.txt", "a.txt", "b.txt", "b.txt"].map(String::from).to_vec();
        let paths = free_paths(&dir, &names);
        let unique: std::collections::HashSet<_> = paths.iter().collect();
        assert_eq!(unique.len(), 4, "{paths:?}");
        assert!(paths.iter().all(|p| !p.exists()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
