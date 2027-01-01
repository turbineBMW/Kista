//! A Kista window: the sidebar of places on the left, and on the right a header (back and
//! forward, the location bar or the search box, the view switch, the menu), tabs when there is
//! more than one, and the file view of the current tab.
//!
//! The sidebar is drawn see-through over the blurred desktop, like the Nautilus fork it
//! replaces, and turns opaque while the system is in power-saver.

use std::cmp::Ordering;
use std::path::PathBuf;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{Escape as InputEscape, Input},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    popover::Popover,
    progress::Progress,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::actions::*;
use crate::chooser::Chooser;
use crate::devices::{DeviceKind, DevicesEvent};
use crate::jobs::JobEvent;
use crate::pane::{DraggedFiles, Pane, PaneEvent, tag_dot};
use crate::pathbar::{PathBar, PathBarEvent};
use crate::places::{Bookmark as SavedBookmark, Location, UserDir};
use crate::portal::Request;
use crate::settings::{Settings, ViewMode};
use crate::tags::Tag;
use crate::util::home_dir;

const HEADER_HEIGHT: f32 = 46.;

/// Open a window with a tab for each target (a location, and a file in it to select).
pub fn open(targets: Vec<(Location, Option<PathBuf>)>, cx: &mut App) {
    open_window(targets, cx);
}

/// `open`, returning the new window.
pub fn open_window(targets: Vec<(Location, Option<PathBuf>)>, cx: &mut App) -> Option<AnyWindowHandle> {
    create(targets, None, cx)
}

/// Open a file dialog for another app. If it can't open, the request is dropped, which cancels it.
pub fn open_chooser(request: Request, cx: &mut App) {
    create(vec![crate::chooser::start(&request.ask)], Some(request), cx);
}

fn create(
    targets: Vec<(Location, Option<PathBuf>)>,
    request: Option<Request>,
    cx: &mut App,
) -> Option<AnyWindowHandle> {
    let dialog = request.is_some();
    let room = if dialog { size(px(900.), px(620.)) } else { size(px(1180.), px(760.)) };
    let transparent = cx.global::<Settings>().draws_transparent(crate::power_profile::power_saver(cx));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, room, cx))),
        // A class of their own lets a window rule float the dialogs.
        app_id: Some(if dialog { "dev.turbinebmw.Kista.Dialog" } else { "dev.turbinebmw.Kista" }.into()),
        kind: if dialog { WindowKind::Dialog } else { WindowKind::Normal },
        titlebar: None,
        window_decorations: Some(WindowDecorations::Client),
        window_min_size: Some(size(px(520.), px(360.))),
        // Opaque unless the sidebar is see-through, so the compositor can skip blending.
        window_background: if transparent {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        },
        ..Default::default()
    };
    let Ok((window, _)) =
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Browser::new(targets, request, window, cx)))
    else {
        eprintln!("kista: couldn't open a window");
        return None;
    };
    // gpui-kit's root paints the theme background over the whole window; clear it so the
    // sidebar can be see-through (the file view paints its own background).
    if let Some(root) = window.downcast::<gpui_kit::base::Root>() {
        let _ = root.update(cx, |root, _, _| {
            root.style().background = Some(transparent_black().into());
        });
    }
    Some(window)
}

struct Tab {
    pane: Entity<Pane>,
    _sub: Subscription,
}

/// The running file operations, shown in the header's popover.
struct JobsPanel {
    _sub: Subscription,
}

impl JobsPanel {
    fn new(cx: &mut Context<Self>) -> Self {
        let jobs = crate::jobs::entity(cx);
        Self { _sub: cx.observe(&jobs, |_, _, cx| cx.notify()) }
    }
}

impl Render for JobsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted, danger) = (theme.foreground, theme.muted_foreground, theme.danger);
        let jobs = crate::jobs::entity(cx).read(cx);
        let running: Vec<_> = jobs.running.clone();
        let recent: Vec<_> = jobs.recent.iter().map(|(j, _)| j.clone()).collect();
        let undo = crate::jobs::undo_label(cx);
        v_flex()
            .w(px(340.))
            .gap_3()
            .when(running.is_empty() && recent.is_empty(), |el| {
                el.child(div().text_sm().text_color(muted).child("Nothing running."))
            })
            .children(running.into_iter().chain(recent).map(|job| {
                let s = job.snapshot();
                let id = job.id;
                let detail = if let Some(e) = &s.error {
                    e.clone()
                } else if s.finished {
                    "Done".into()
                } else if s.total_bytes > 0 {
                    format!(
                        "{} of {}{}",
                        crate::util::format_size(s.done_bytes),
                        crate::util::format_size(s.total_bytes),
                        if s.current.is_empty() { String::new() } else { format!(" — {}", s.current) }
                    )
                } else {
                    if s.current.is_empty() { "Preparing…".into() } else { s.current.clone() }
                };
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(fg)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(job.title.clone()),
                            )
                            .when(!s.finished, |el| {
                                el.child(
                                    Button::new(("cancel-job", id as usize))
                                        .xsmall()
                                        .ghost()
                                        .icon(Icon::empty().path("icons/x.svg"))
                                        .tooltip("Stop")
                                        .on_click(move |_, _, cx| crate::jobs::cancel(id, cx)),
                                )
                            }),
                    )
                    .child(Progress::new(("job-progress", id as usize)).value(if s.finished {
                        100.
                    } else {
                        s.fraction().unwrap_or(0.) * 100.
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(if s.error.is_some() { danger } else { muted })
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(detail),
                    )
            }))
            .when_some(undo, |el, label| {
                el.child(Button::new("undo-last").small().ghost().label(label).on_click(|_, _, cx| {
                    crate::jobs::undo(cx);
                }))
            })
    }
}

pub struct Browser {
    tabs: Vec<Tab>,
    active: usize,
    /// Closed tabs' locations, newest last, for Ctrl+Shift+T.
    closed: Vec<Location>,
    pathbar: Entity<PathBar>,
    jobs_panel: Entity<JobsPanel>,
    show_sidebar: bool,
    bookmarks: Vec<SavedBookmark>,
    user_dirs: Vec<UserDir>,
    trash_full: bool,
    window_transparent: bool,
    /// Set when this window is another app's file dialog.
    pub chooser: Option<Chooser>,
    _subscriptions: Vec<Subscription>,
}

impl Browser {
    pub fn new(
        targets: Vec<(Location, Option<PathBuf>)>,
        request: Option<Request>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pathbar = cx.new(|cx| PathBar::new(window, cx));
        let jobs = crate::jobs::entity(cx);
        let devices = crate::devices::entity(cx);
        let subscriptions = vec![
            cx.subscribe_in(&pathbar, window, |this, _, event: &PathBarEvent, window, cx| {
                this.on_pathbar(event, window, cx)
            }),
            cx.subscribe_in(&jobs, window, |this, _, event: &JobEvent, window, cx| this.on_job(event, window, cx)),
            cx.subscribe_in(&devices, window, |this, _, event: &DevicesEvent, window, cx| {
                let DevicesEvent::Ask(ask) = event;
                if this.speaks_for_app(window, cx) {
                    crate::dialogs::ask(ask.clone(), window, cx);
                }
            }),
            cx.observe(&jobs, |_, _, cx| cx.notify()),
            cx.observe(&devices, |_, _, cx| cx.notify()),
            cx.observe_global::<Settings>(|_, cx| cx.notify()),
            cx.observe_global::<crate::power_profile::PowerSaver>(|_, cx| cx.notify()),
            cx.observe_global::<crate::omarchy::ThemeSidebarOpacity>(|_, cx| cx.notify()),
            cx.observe_global::<crate::omarchy::IconColors>(|_, cx| cx.notify()),
            cx.observe_global::<crate::tags::Tags>(|_, cx| cx.notify()),
            // Bookmarks and the user folders may change elsewhere; look again on coming back.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.refresh_places(cx);
                }
            }),
        ];
        let window_transparent = cx.global::<Settings>().draws_transparent(crate::power_profile::power_saver(cx));
        let chooser = request.map(|r| Chooser::new(r, window, cx));
        let mut this = Self {
            tabs: Vec::new(),
            active: 0,
            closed: Vec::new(),
            pathbar,
            jobs_panel: cx.new(JobsPanel::new),
            show_sidebar: true,
            bookmarks: Vec::new(),
            user_dirs: Vec::new(),
            trash_full: false,
            window_transparent,
            chooser,
            _subscriptions: subscriptions,
        };
        this.refresh_places(cx);
        let targets = if targets.is_empty() { vec![(Location::Dir(home_dir()), None)] } else { targets };
        for (location, select) in targets {
            this.add_tab(location, select, true, window, cx);
        }
        this.active = 0;
        this.activated(window, cx);
        this.focus_name(window, cx);
        this
    }

    fn refresh_places(&mut self, cx: &mut Context<Self>) {
        self.bookmarks = crate::places::bookmarks();
        self.user_dirs = crate::places::user_dirs();
        self.trash_full = !crate::trash::is_empty();
        crate::tags::refresh(cx);
        cx.notify();
    }

    pub fn pane(&self) -> Entity<Pane> {
        self.tabs[self.active].pane.clone()
    }

    /// Whether this window should show app-wide questions and errors: the focused Kista
    /// window, or the first one when none is focused.
    fn speaks_for_app(&self, window: &Window, cx: &App) -> bool {
        if window.is_window_active() {
            return true;
        }
        let active = cx.active_window();
        let kista = cx.windows().into_iter().find(|w| w.downcast::<gpui_kit::base::Root>().is_some());
        active.is_none() && kista.is_some_and(|w| w.window_id() == window.window_handle().window_id())
    }

    // ---------- tabs ----------

    fn add_tab(
        &mut self,
        location: Location,
        select: Option<PathBuf>,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = self.chooser.as_ref().map(Chooser::picker);
        if picker.is_some() && !self.tabs.is_empty() {
            // A dialog has one tab.
            self.go(location, window, cx);
            return;
        }
        let pane = cx.new(|cx| {
            let mut pane = Pane::new(location, window, cx);
            if let Some(picker) = picker {
                pane.set_picker(picker, cx);
            }
            if let Some(select) = select {
                pane.select_when_loaded(vec![select]);
            }
            pane
        });
        let sub = cx.subscribe_in(&pane, window, |this, pane, event: &PaneEvent, window, cx| {
            this.on_pane(pane, event, window, cx)
        });
        let at = if self.tabs.is_empty() { 0 } else { self.active + 1 };
        self.tabs.insert(at, Tab { pane, _sub: sub });
        if activate {
            self.active = at;
            self.activated(window, cx);
        } else if at <= self.active && self.tabs.len() > 1 {
            // Inserted before the active tab: keep pointing at the same one.
        }
        cx.notify();
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.active = ix;
            self.activated(window, cx);
        }
    }

    fn activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane();
        let location = pane.read(cx).location.clone();
        self.pathbar.update(cx, |b, cx| {
            if b.editing {
                b.stop(cx);
            }
            b.set_location(location, cx);
        });
        self.set_title(&pane.read(cx).title(), window);
        Pane::focus_view(&pane, window, cx);
        cx.notify();
    }

    fn set_title(&self, title: &str, window: &mut Window) {
        match &self.chooser {
            Some(chooser) => window.set_window_title(&chooser.ask.title),
            None => window.set_window_title(&format!("{title} — Kista")),
        }
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            window.remove_window();
            return;
        }
        let tab = self.tabs.remove(ix);
        self.closed.push(tab.pane.read(cx).location.clone());
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.activated(window, cx);
    }

    // ---------- events ----------

    fn on_pane(&mut self, pane: &Entity<Pane>, event: &PaneEvent, window: &mut Window, cx: &mut Context<Self>) {
        let is_active = self.tabs.get(self.active).is_some_and(|t| &t.pane == pane);
        match event {
            PaneEvent::Changed => {
                if is_active {
                    let (location, title) = {
                        let p = pane.read(cx);
                        (p.location.clone(), p.title())
                    };
                    self.pathbar.update(cx, |b, cx| b.set_location(location, cx));
                    self.set_title(&title, window);
                    self.follow_selection(window, cx);
                }
                cx.notify();
            }
            PaneEvent::OpenInNewTab(dir) => self.add_tab(Location::Dir(dir.clone()), None, false, window, cx),
            PaneEvent::OpenInNewWindow(_) if self.chooser.is_some() => {}
            PaneEvent::OpenInNewWindow(dir) => {
                let dir = dir.clone();
                cx.defer(move |cx| open(vec![(Location::Dir(dir), None)], cx));
            }
            PaneEvent::EditLocation(seed) => {
                let seed = seed.clone();
                self.pathbar.update(cx, |b, cx| b.edit(Some(&seed), window, cx));
            }
            PaneEvent::Picked => {
                self.follow_selection(window, cx);
                self.accept(window, cx);
            }
            PaneEvent::Dismiss => window.remove_window(),
            PaneEvent::Notice(text) => window.push_notification(Notification::error(text.clone()), cx),
        }
    }

    fn on_pathbar(&mut self, event: &PathBarEvent, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane();
        match event {
            PathBarEvent::Go { dir, select } => {
                let (dir, select) = (dir.clone(), select.clone());
                pane.update(cx, |p, cx| p.reveal(dir, select, window, cx));
            }
            PathBarEvent::Connect(uri) => {
                let uri = uri.clone();
                pane.update(cx, |p, cx| p.connect(uri, window, cx));
                Pane::focus_view(&pane, window, cx);
            }
            PathBarEvent::OpenInNewTab(dir) => self.add_tab(Location::Dir(dir.clone()), None, false, window, cx),
            PathBarEvent::Done => {
                // Escape gives the keys back to the files (a click elsewhere keeps its focus).
                if !window.focused(cx).is_some_and(|f| f != pane.read(cx).focus) {
                    Pane::focus_view(&pane, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn on_job(&mut self, event: &JobEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            JobEvent::Conflict(job) => {
                if self.speaks_for_app(window, cx) {
                    crate::dialogs::conflict(job.clone(), window, cx);
                }
            }
            JobEvent::Finished { title, error, .. } => {
                self.trash_full = !crate::trash::is_empty();
                crate::tags::refresh(cx);
                if let Some(error) = error
                    && self.speaks_for_app(window, cx)
                {
                    window.push_notification(Notification::error(format!("{title}: {error}")), cx);
                }
                cx.notify();
            }
        }
    }

    // ---------- actions ----------

    pub fn go(&mut self, location: Location, window: &mut Window, cx: &mut Context<Self>) {
        self.pane().update(cx, |p, cx| p.navigate(location, window, cx));
    }

    fn go_device(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pane().update(cx, |p, cx| p.open_device(id, window, cx));
    }

    fn eject(&mut self, id: String, eject: bool, window: &mut Window, cx: &mut Context<Self>) {
        let devices = crate::devices::entity(cx);
        let mount = devices.read(cx).list.iter().find(|d| d.id == id).and_then(|d| d.mount.clone());
        // Step out of the drive first, so the file view doesn't hold it open.
        if let Some(mount) = &mount {
            for tab in &self.tabs {
                let inside = tab.pane.read(cx).location.path().is_some_and(|p| p.starts_with(mount));
                if inside {
                    tab.pane.update(cx, |p, cx| p.navigate(Location::Dir(home_dir()), window, cx));
                }
            }
        }
        let rx = devices.read(cx).unmount(&id, eject);
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Err(e)) = rx.recv().await
                && e != "Cancelled"
            {
                let _ = cx.update(|window, cx| {
                    window.push_notification(Notification::error(format!("Couldn't remove it: {e}")), cx)
                });
            }
        })
        .detach();
    }

    fn drop_on(&mut self, paths: Vec<PathBuf>, dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.pane().update(cx, |p, cx| p.drop_paths(paths, dest, window, cx));
    }

    fn trash_on(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !paths.is_empty() {
            crate::jobs::start(crate::ops::JobSpec::Trash { paths }, cx);
        }
    }

    /// Files dropped on a tag in the sidebar get it.
    fn tag_on(&mut self, paths: &[PathBuf], tag: Tag, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = crate::tags::set(paths, tag, true, cx) {
            window.push_notification(Notification::error(format!("Couldn't save the tags: {e}")), cx);
        }
    }

    fn bookmark_here(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.pane().read(cx).dir() else { return };
        if crate::places::is_bookmarked(&dir) {
            let uri = crate::util::file_uri(&dir);
            let _ = crate::places::remove_bookmark(&uri);
        } else {
            let _ = crate::places::add_bookmark(&dir);
        }
        self.refresh_places(cx);
    }

    fn zoom(&mut self, step: i32, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| match (step, s.view) {
            (0, ViewMode::Grid) => s.grid_icon = 96.,
            (0, ViewMode::List) => s.list_icon = 24.,
            (step, ViewMode::Grid) => s.grid_icon = Settings::zoom(&Settings::GRID_ICON_SIZES, s.grid_icon, step),
            (step, ViewMode::List) => s.list_icon = Settings::zoom(&Settings::LIST_ICON_SIZES, s.list_icon, step),
        });
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane();
        if pane.read(cx).search.is_some() {
            pane.update(cx, |p, cx| p.close_search(cx));
            Pane::focus_view(&pane, window, cx);
        } else {
            pane.update(cx, |p, cx| p.start_search(None, window, cx));
        }
        cx.notify();
    }

    // ---------- drawing ----------

    fn sidebar(&mut self, alpha: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let line = theme.primary;
        let (fg, muted, hover, active_bg, drop, border) = (
            theme.sidebar_foreground,
            theme.muted_foreground,
            theme.sidebar_accent,
            theme.sidebar_accent,
            theme.drop_target,
            theme.sidebar_border,
        );
        let here = self.pane().read(cx).location.clone();
        let width = cx.global::<Settings>().sidebar_width;
        let devices = crate::devices::entity(cx).read(cx).list.clone();

        // One row: icon, label, optional trailing button; a drop target when `dest` is set.
        let row_with = |id: ElementId, icon: AnyElement, label: String, active: bool| {
            h_flex()
                .id(id)
                .h(px(34.))
                .mx_2()
                .px_2()
                .gap_3()
                .rounded_md()
                .cursor_pointer()
                .text_sm()
                .text_color(fg)
                .when(active, |el| el.bg(active_bg.opacity(0.9)).font_weight(FontWeight::MEDIUM))
                .when(!active, |el| el.hover(|s| s.bg(hover.opacity(0.6))))
                .child(icon)
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
        };
        let row = |id: ElementId, icon: &str, label: String, active: bool| {
            let color = if active { fg } else { muted };
            let icon = Icon::empty().path(format!("icons/{icon}.svg")).size(px(17.)).text_color(color);
            row_with(id, icon.into_any_element(), label, active)
        };
        let droppable = |el: Stateful<Div>, dest: PathBuf, cx: &mut Context<Self>| {
            let (d1, d2) = (dest.clone(), dest);
            el.drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop.opacity(0.5)))
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop.opacity(0.5)))
                .on_drop(cx.listener(move |this, drag: &DraggedFiles, w, cx| {
                    this.drop_on(drag.paths.clone(), d1.clone(), w, cx)
                }))
                .on_drop(cx.listener(move |this, drag: &ExternalPaths, w, cx| {
                    this.drop_on(drag.paths().to_vec(), d2.clone(), w, cx)
                }))
        };
        // A bookmark lands on the far side of the one it's dropped on, where the line shows: below it
        // on the way down, above it on the way up.
        let reorderable = |el: Stateful<Div>, bookmark: DraggedBookmark, cx: &mut Context<Self>| {
            let (ix, target) = (bookmark.ix, bookmark.uri.clone());
            el.on_drag(bookmark, |drag, _, _, cx| cx.new(|_| drag.clone()))
                .drag_over::<DraggedBookmark>(move |s, drag, _, _| {
                    let s = s.border_color(line).rounded_none();
                    match drag.ix.cmp(&ix) {
                        Ordering::Less => s.border_b_2(),
                        Ordering::Equal => s,
                        Ordering::Greater => s.border_t_2(),
                    }
                })
                .on_drop(cx.listener(move |this, drag: &DraggedBookmark, window, cx| {
                    if let Err(e) = crate::places::move_bookmark(&drag.uri, &target, drag.ix < ix) {
                        window.push_notification(Notification::error(format!("Couldn't move the bookmark: {e}")), cx);
                    }
                    this.refresh_places(cx);
                }))
        };
        let section = |label: &str| {
            div()
                .pt_3()
                .pb_1()
                .px_4()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(label.to_string())
        };

        let mut list = v_flex().id("places").flex_1().min_h_0().overflow_y_scroll().pb_3().gap_px();

        let (dialog, saving) = (self.chooser.is_some(), self.chooser.as_ref().is_some_and(Chooser::saving));
        // Recent and Starred aren't folders to save in.
        let list_places = |list: Stateful<Div>, cx: &mut Context<Self>| {
            list.child(
                row("recent".into(), "clock", "Recent".into(), here == Location::Recent)
                    .on_click(cx.listener(|t, _, w, cx| t.go(Location::Recent, w, cx))),
            )
            .child(
                row("starred".into(), "star", "Starred".into(), here == Location::Starred)
                    .on_click(cx.listener(|t, _, w, cx| t.go(Location::Starred, w, cx))),
            )
        };
        if !saving {
            list = list_places(list, cx);
        }
        let home = home_dir();
        let home_row = row("home".into(), "house", "Home".into(), here == Location::Dir(home.clone()))
            .on_click(cx.listener(|t, _, w, cx| t.go(Location::Dir(home_dir()), w, cx)));
        list = list.child(droppable(home_row, home, cx));
        for (ix, d) in self.user_dirs.clone().into_iter().enumerate() {
            let path = d.path.clone();
            let el = row(("xdg", ix).into(), d.lucide, d.label.clone(), here == Location::Dir(path.clone()))
                .on_click(cx.listener(move |t, _, w, cx| t.go(Location::Dir(path.clone()), w, cx)));
            let el = droppable(el, d.path.clone(), cx);
            list = list.child(if dialog { el.into_any_element() } else { sidebar_menu(el, d.path, None, cx) });
        }
        let trash_icon = "trash";
        let trash_row = row("trash".into(), trash_icon, "Trash".into(), here == Location::Trash)
            .on_click(cx.listener(|t, _, w, cx| t.go(Location::Trash, w, cx)))
            .when(self.trash_full, |el| el.child(div().size(px(6.)).rounded_full().bg(muted)))
            .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop.opacity(0.5)))
            .on_drop(cx.listener(|t, drag: &DraggedFiles, _, cx| t.trash_on(drag.paths.clone(), cx)))
            .context_menu(|menu, _, _| {
                menu.item(PopupMenuItem::new("Empty Trash…").on_click(|_, w, cx| Pane::empty_trash(w, cx)))
            });
        if !dialog {
            list = list.child(trash_row);
        }

        // GTK seeds the bookmarks with the user folders, which are listed above already.
        let bookmarks: Vec<SavedBookmark> = self
            .bookmarks
            .iter()
            .filter(|b| {
                b.path.as_ref().is_none_or(|p| *p != home_dir() && !self.user_dirs.iter().any(|d| &d.path == p))
            })
            .cloned()
            .collect();
        if !bookmarks.is_empty() {
            list = list.child(div().h(px(1.)).mx_4().my_2().bg(border.opacity(0.6)));
            for (ix, b) in bookmarks.into_iter().enumerate() {
                let active = b.path.as_ref().is_some_and(|p| here == Location::Dir(p.clone()));
                let icon = if b.path.is_some() { "folder" } else { "globe" };
                let mut el = row(("bm", ix).into(), icon, b.label.clone(), active);
                if !dialog {
                    el = reorderable(el, DraggedBookmark { ix, icon, uri: b.uri.clone(), label: b.label.clone() }, cx);
                }
                match b.path.clone() {
                    Some(path) => {
                        let p2 = path.clone();
                        el = el.on_click(cx.listener(move |t, _, w, cx| t.go(Location::Dir(p2.clone()), w, cx)));
                        let el = droppable(el, path.clone(), cx);
                        list = list.child(if dialog {
                            el.into_any_element()
                        } else {
                            sidebar_menu(el, path, Some((b.uri.clone(), b.label.clone())), cx)
                        });
                    }
                    None => {
                        let uri = b.uri.clone();
                        el = el.on_click(cx.listener(move |t, _, w, cx| {
                            let uri = uri.clone();
                            t.pane().update(cx, |p, cx| p.connect(uri, w, cx));
                        }));
                        let uri = b.uri.clone();
                        let label = b.label.clone();
                        let weak = cx.entity().downgrade();
                        let el = el.context_menu(move |menu, _, _| {
                            let (uri, weak) = (uri.clone(), weak.clone());
                            menu.item(rename_item(uri.clone(), label.clone(), weak.clone())).item(
                                PopupMenuItem::new("Remove Bookmark").on_click(move |_, _, cx| {
                                    let _ = crate::places::remove_bookmark(&uri);
                                    let _ = weak.update(cx, |t, cx| t.refresh_places(cx));
                                }),
                            )
                        });
                        list = list.child(el);
                    }
                }
            }
        }

        // Like Recent and Starred, a tag isn't a folder to save in.
        let tags = if saving { Vec::new() } else { crate::tags::current(cx).in_use() };
        if !tags.is_empty() {
            list = list.child(section("Tags"));
            let colors = cx.global::<crate::omarchy::IconColors>().clone();
            for tag in tags {
                let active = here == Location::Tag(tag);
                // As wide as the other rows' icons.
                let dot = h_flex().w(px(17.)).flex_none().justify_center().child(tag_dot(tag, 11., &colors));
                let el = row_with(("tag", tag as usize).into(), dot.into_any_element(), tag.name().into(), active)
                    .on_click(cx.listener(move |t, _, w, cx| t.go(Location::Tag(tag), w, cx)))
                    .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(drop.opacity(0.5)))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop.opacity(0.5)))
                    .on_drop(cx.listener(move |t, drag: &DraggedFiles, w, cx| t.tag_on(&drag.paths, tag, w, cx)))
                    .on_drop(cx.listener(move |t, drag: &ExternalPaths, w, cx| t.tag_on(drag.paths(), tag, w, cx)));
                list = list.child(el);
            }
        }

        if !devices.is_empty() {
            list = list.child(section("Devices"));
            for d in devices {
                let active = d.mount.as_ref().is_some_and(|m| here == Location::Dir(m.clone()));
                let id = d.id.clone();
                let icon = d.kind.lucide();
                let mut el = row(SharedString::from(format!("dev-{}", d.id)).into(), icon, d.name.clone(), active)
                    .when(d.mount.is_none(), |el| el.opacity(0.75))
                    .on_click(cx.listener(move |t, _, w, cx| t.go_device(id.clone(), w, cx)));
                if d.can_unmount || d.can_eject {
                    let (id, eject) = (d.id.clone(), d.can_eject);
                    let tip = if d.kind == DeviceKind::Network {
                        "Disconnect"
                    } else if eject {
                        "Eject"
                    } else {
                        "Unmount"
                    };
                    el = el.child(
                        Button::new(SharedString::from(format!("eject-{}", d.id)))
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path("icons/arrow-up-from-line.svg"))
                            .tooltip(tip)
                            .on_click(cx.listener(move |t, _, w, cx| {
                                cx.stop_propagation();
                                t.eject(id.clone(), eject, w, cx)
                            })),
                    );
                }
                list = match d.mount.clone() {
                    Some(m) => list.child(droppable(el, m, cx)),
                    None => list.child(el),
                };
            }
        }

        list = list.child(div().h(px(1.)).mx_4().my_2().bg(border.opacity(0.6))).child(
            row("other".into(), "plus", "Other Locations".into(), here == Location::Other)
                .on_click(cx.listener(|t, _, w, cx| t.go(Location::Other, w, cx))),
        );

        let title = self.chooser.as_ref().map_or_else(|| "Kista".to_string(), |c| c.ask.title.clone());
        v_flex()
            .w(px(width))
            .flex_none()
            .h_full()
            .bg(cx.theme().sidebar.opacity(alpha))
            .border_r_1()
            .border_color(border.opacity(alpha.max(0.4)))
            .child(
                h_flex()
                    .h(px(HEADER_HEIGHT))
                    .flex_none()
                    .pl_4()
                    .pr_2()
                    .child(
                        drag_area().child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(title),
                        ),
                    )
                    .when(!dialog, |el| el.child(main_menu("sidebar-menu", Anchor::TopLeft, true))),
            )
            .child(list)
    }

    fn header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = self.pane();
        let (can_back, can_forward, search_input, recursive, busy) = {
            let p = pane.read(cx);
            (
                p.can_back(),
                p.can_forward(),
                p.search.as_ref().map(|s| s.input.clone()),
                p.search.as_ref().map(|s| s.recursive),
                p.search.as_ref().is_some_and(|s| s.busy),
            )
        };
        let settings = cx.global::<Settings>().clone();
        let jobs = crate::jobs::entity(cx).read(cx);
        let (jobs_busy, progress, any_jobs) = (jobs.busy(), jobs.progress(), jobs.busy() || !jobs.recent.is_empty());
        let theme = cx.theme();
        let (bg, border) = (theme.background, theme.border);
        let icon = |name: &str| Icon::empty().path(format!("icons/{name}.svg"));
        let _ = window;

        // Right-click Back or Forward for the history that way.
        let history_menu = |forward: bool| {
            let weak = pane.downgrade();
            move |menu: gpui_kit::component::menu::PopupMenu,
                  _: &mut Window,
                  cx: &mut Context<gpui_kit::component::menu::PopupMenu>| {
                let Some(p) = weak.upgrade() else { return menu };
                let list = if forward { p.read(cx).forward_list() } else { p.read(cx).back_list() };
                let list: Vec<Location> = list.iter().rev().take(12).cloned().collect();
                list.into_iter().enumerate().fold(menu, |m, (ix, loc)| {
                    let weak = weak.clone();
                    m.item(PopupMenuItem::new(loc.title()).on_click(move |_, w, cx| {
                        let _ = weak.update(cx, |p, cx| {
                            if forward { p.go_forward(ix + 1, w, cx) } else { p.go_back(ix + 1, w, cx) }
                        });
                    }))
                })
            }
        };

        let middle: AnyElement = match search_input {
            Some(input) => h_flex()
                .flex_1()
                .gap_1()
                // The box is outside the pane, whose own Escape never hears this one.
                .capture_action(cx.listener(|t, _: &InputEscape, w, cx| {
                    t.search(w, cx);
                    cx.stop_propagation();
                }))
                .child(
                    div().flex_1().child(
                        Input::new(&input)
                            .prefix(icon("search").small())
                            .when(busy, |i| i.suffix(icon("loader-circle").small())),
                    ),
                )
                .child(
                    Button::new("recursive")
                        .small()
                        .when(recursive == Some(true), |b| b.primary())
                        .when(recursive != Some(true), |b| b.ghost())
                        .icon(icon("list-tree"))
                        .tooltip("Search inside folders too")
                        .on_click(cx.listener(|t, _, _, cx| t.pane().update(cx, |p, cx| p.toggle_recursive(cx)))),
                )
                .into_any_element(),
            None => div().flex_1().min_w_0().child(self.pathbar.clone()).into_any_element(),
        };

        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px_2()
            .gap_1()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .when(!self.show_sidebar, |el| {
                el.child(
                    Button::new("show-sidebar")
                        .small()
                        .ghost()
                        .icon(icon("panel-left"))
                        .tooltip("Show the sidebar (F9)")
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.show_sidebar = true;
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("back")
                    .small()
                    .ghost()
                    .icon(icon("chevron-left"))
                    .disabled(!can_back)
                    .tooltip("Back (Alt+←)")
                    .on_click(cx.listener(|t, _, w, cx| t.pane().update(cx, |p, cx| p.go_back(1, w, cx))))
                    .context_menu(history_menu(false)),
            )
            .child(
                Button::new("forward")
                    .small()
                    .ghost()
                    .icon(icon("chevron-right"))
                    .disabled(!can_forward)
                    .tooltip("Forward (Alt+→)")
                    .on_click(cx.listener(|t, _, w, cx| t.pane().update(cx, |p, cx| p.go_forward(1, w, cx))))
                    .context_menu(history_menu(true)),
            )
            .child(middle)
            .when(any_jobs, |el| {
                let panel = self.jobs_panel.clone();
                let label = progress.map(|f| format!("{:.0}%", f * 100.));
                el.child(
                    Popover::new("jobs")
                        .anchor(Anchor::TopRight)
                        .trigger(
                            Button::new("jobs-button")
                                .small()
                                .ghost()
                                .icon(icon(if jobs_busy { "loader-circle" } else { "circle-check" }))
                                .when_some(label, |b, l| b.label(l))
                                .tooltip("File operations"),
                        )
                        .content(move |_, _, _| panel.clone()),
                )
            })
            .child(
                Button::new("search")
                    .small()
                    .when(search_input_open(&pane, cx), |b| b.primary())
                    .when(!search_input_open(&pane, cx), |b| b.ghost())
                    .icon(icon("search"))
                    .tooltip("Search (Ctrl+F)")
                    .on_click(cx.listener(|t, _, w, cx| t.search(w, cx))),
            )
            .child(
                Button::new("view")
                    .small()
                    .ghost()
                    .icon(icon(if settings.view == ViewMode::List { "layout-grid" } else { "list" }))
                    .tooltip(if settings.view == ViewMode::List { "Grid (Ctrl+2)" } else { "List (Ctrl+1)" })
                    .on_click(|_, _, cx| {
                        crate::settings::update(cx, |s| {
                            s.view = if s.view == ViewMode::List { ViewMode::Grid } else { ViewMode::List }
                        });
                    }),
            )
            .when(!self.show_sidebar && self.chooser.is_none(), |el| {
                el.child(main_menu("menu", Anchor::TopRight, false))
            })
    }

    fn tab_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, muted, border, active_bg, hover) = (
            theme.background,
            theme.foreground,
            theme.muted_foreground,
            theme.border,
            theme.secondary,
            theme.list_hover,
        );
        h_flex()
            .h(px(36.))
            .flex_none()
            .px_2()
            .gap_1()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let active = ix == self.active;
                let title = tab.pane.read(cx).title();
                let loading = tab.pane.read(cx).loading;
                h_flex()
                    .id(("tab", ix))
                    .flex_1()
                    .min_w_0()
                    .max_w(px(260.))
                    .h(px(28.))
                    .px_2()
                    .gap_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .text_color(if active { fg } else { muted })
                    .when(active, |el| el.bg(active_bg))
                    .when(!active, |el| el.hover(|s| s.bg(hover)))
                    .on_click(cx.listener(move |t, _, w, cx| t.activate(ix, w, cx)))
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |t, _, w, cx| t.close_tab(ix, w, cx)))
                    .when(loading, |el| el.child(Icon::empty().path("icons/loader-circle.svg").xsmall()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_center()
                            .child(title),
                    )
                    .child(
                        Button::new(("close-tab", ix))
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path("icons/x.svg"))
                            .on_click(cx.listener(move |t, _, w, cx| {
                                cx.stop_propagation();
                                t.close_tab(ix, w, cx)
                            })),
                    )
            }))
            .child(
                Button::new("new-tab")
                    .xsmall()
                    .ghost()
                    .icon(Icon::empty().path("icons/plus.svg"))
                    .tooltip("New tab (Ctrl+T)")
                    .on_click(cx.listener(|t, _, w, cx| {
                        let location = t.pane().read(cx).location.clone();
                        t.add_tab(location, None, true, w, cx);
                    })),
            )
    }
}

fn search_input_open(pane: &Entity<Pane>, cx: &App) -> bool {
    pane.read(cx).search.is_some()
}

/// The right-click menu of a sidebar folder; `bookmark` is its URI and name when it is one.
/// The main menu button: in the sidebar's header, or in the window's header while the
/// sidebar is hidden.
fn main_menu(id: &'static str, anchor: Anchor, sidebar_shown: bool) -> impl IntoElement {
    Button::new(id)
        .small()
        .ghost()
        .icon(Icon::empty().path("icons/menu.svg"))
        .tooltip("Main menu")
        .dropdown_menu_with_anchor(anchor, move |menu, _, cx| {
            let show_hidden = cx.global::<Settings>().show_hidden;
            let undo = crate::jobs::undo_label(cx);
            let redo = crate::jobs::redo_label(cx);
            menu.item(PopupMenuItem::new("New Window").action(Box::new(NewWindow)))
                .item(PopupMenuItem::new("New Tab").action(Box::new(NewTab)))
                .separator()
                .item(PopupMenuItem::new("New Folder…").action(Box::new(NewFolder)))
                .item(PopupMenuItem::new("New Empty File…").action(Box::new(NewFile)))
                .item(PopupMenuItem::new("Bookmark This Folder").action(Box::new(Bookmark)))
                .item(PopupMenuItem::new("Open in Terminal").action(Box::new(OpenTerminal)))
                .separator()
                .item(
                    PopupMenuItem::new(undo.unwrap_or_else(|| "Undo".into()))
                        .action(Box::new(Undo))
                        .disabled(crate::jobs::undo_label(cx).is_none()),
                )
                .item(
                    PopupMenuItem::new(redo.unwrap_or_else(|| "Redo".into()))
                        .action(Box::new(Redo))
                        .disabled(crate::jobs::redo_label(cx).is_none()),
                )
                .separator()
                .item(PopupMenuItem::new("Show Hidden Files").checked(show_hidden).action(Box::new(ToggleHidden)))
                .item(PopupMenuItem::new("Show Sidebar").checked(sidebar_shown).action(Box::new(ToggleSidebar)))
                .item(PopupMenuItem::new("Zoom In").action(Box::new(ZoomIn)))
                .item(PopupMenuItem::new("Zoom Out").action(Box::new(ZoomOut)))
                .separator()
                .item(PopupMenuItem::new("Connect to Server…").action(Box::new(ConnectToServer)))
                .item(PopupMenuItem::new("Preferences").action(Box::new(Preferences)))
                .item(PopupMenuItem::new("Keyboard Shortcuts").action(Box::new(Shortcuts)))
        })
}

/// A bookmark being dragged to another place in the sidebar.
#[derive(Clone)]
struct DraggedBookmark {
    /// Its place among the bookmarks shown.
    ix: usize,
    icon: &'static str,
    uri: String,
    label: String,
}

impl Render for DraggedBookmark {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .gap_3()
            .px_2()
            .h(px(34.))
            .rounded_md()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .text_sm()
            .text_color(theme.foreground)
            .child(
                Icon::empty().path(format!("icons/{}.svg", self.icon)).size(px(17.)).text_color(theme.muted_foreground),
            )
            .child(self.label.clone())
    }
}

fn sidebar_menu(
    el: Stateful<Div>,
    path: PathBuf,
    bookmark: Option<(String, String)>,
    cx: &mut Context<Browser>,
) -> AnyElement {
    let weak = cx.entity().downgrade();
    el.context_menu(move |menu, _, _| {
        let (p1, p2, p3) = (path.clone(), path.clone(), path.clone());
        let (w1, w2, w3) = (weak.clone(), weak.clone(), weak.clone());
        let menu = menu
            .item(PopupMenuItem::new("Open in New Tab").on_click(move |_, w, cx| {
                let _ = w1.update(cx, |t, cx| t.add_tab(Location::Dir(p1.clone()), None, false, w, cx));
            }))
            .item(
                PopupMenuItem::new("Open in New Window")
                    .on_click(move |_, _, cx| open(vec![(Location::Dir(p2.clone()), None)], cx)),
            )
            .item(PopupMenuItem::new("Open in Terminal").on_click(move |_, w, cx| {
                let terminal = cx.global::<Settings>().terminal.clone();
                if let Err(e) = crate::apps::open_terminal(&p3, &terminal) {
                    w.push_notification(Notification::error(e), cx);
                }
            }));
        match bookmark.clone() {
            Some((uri, label)) => menu.separator().item(rename_item(uri.clone(), label, w2.clone())).item(
                PopupMenuItem::new("Remove Bookmark").on_click(move |_, _, cx| {
                    let _ = crate::places::remove_bookmark(&uri);
                    let _ = w2.update(cx, |t, cx| t.refresh_places(cx));
                }),
            ),
            None => {
                let path = path.clone();
                menu.separator().item(PopupMenuItem::new("Copy Path").on_click(move |_, _, _| {
                    let _ = crate::clipboard::set_text(&path.display().to_string());
                    let _ = &w3;
                }))
            }
        }
    })
    .into_any_element()
}

fn rename_item(uri: String, label: String, weak: WeakEntity<Browser>) -> PopupMenuItem {
    PopupMenuItem::new("Rename…").on_click(move |_, w, cx| {
        let weak = weak.clone();
        crate::dialogs::rename_bookmark(
            uri.clone(),
            label.clone(),
            move |cx| {
                let _ = weak.update(cx, |t, cx| t.refresh_places(cx));
            },
            w,
            cx,
        );
    })
}

/// An empty stretch of header that moves the window when dragged and maximizes it on
/// double-click.
fn drag_area() -> Stateful<Div> {
    div().id("drag").flex_1().h_full().flex().items_center().on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            window.zoom_window();
        } else {
            window.start_window_move();
        }
    })
}

fn clear_stale_client_inset(window: &mut Window) {
    if matches!(window.window_decorations(), Decorations::Server) && window.client_inset().is_some_and(|i| i > px(0.)) {
        window.set_client_inset(px(0.));
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        clear_stale_client_inset(window);
        let power_saver = crate::power_profile::power_saver(cx);
        let settings = cx.global::<Settings>().clone();
        let transparent = settings.draws_transparent(power_saver);
        if transparent != self.window_transparent {
            self.window_transparent = transparent;
            window.set_background_appearance(if transparent {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Opaque
            });
        }
        let theme_opacity = cx.try_global::<crate::omarchy::ThemeSidebarOpacity>().and_then(|t| t.0);
        let alpha = settings.sidebar_alpha(power_saver, theme_opacity);
        let pane = self.pane();
        let (fg, bg) = (cx.theme().foreground, cx.theme().background);
        let show_tabs = self.tabs.len() > 1;

        h_flex()
            .id("kista")
            .key_context(WINDOW)
            .size_full()
            .text_color(fg)
            .on_action(cx.listener(|t, _: &Back, w, cx| t.pane().update(cx, |p, cx| p.go_back(1, w, cx))))
            .on_action(cx.listener(|t, _: &Forward, w, cx| t.pane().update(cx, |p, cx| p.go_forward(1, w, cx))))
            .on_action(cx.listener(|t, _: &Up, w, cx| t.pane().update(cx, |p, cx| p.go_up(w, cx))))
            .on_action(cx.listener(|t, _: &Home, w, cx| t.go(Location::Dir(home_dir()), w, cx)))
            .on_action(cx.listener(|t, _: &Reload, _, cx| {
                t.refresh_places(cx);
                t.pane().update(cx, |p, cx| p.reload(cx));
            }))
            .on_action(cx.listener(|t, _: &NewTab, w, cx| {
                let location = t.pane().read(cx).location.clone();
                t.add_tab(location, None, true, w, cx);
            }))
            .on_action(cx.listener(|t, _: &CloseTab, w, cx| t.close_tab(t.active, w, cx)))
            .on_action(cx.listener(|t, _: &NextTab, w, cx| {
                let n = t.tabs.len();
                t.activate((t.active + 1) % n, w, cx);
            }))
            .on_action(cx.listener(|t, _: &PrevTab, w, cx| {
                let n = t.tabs.len();
                t.activate((t.active + n - 1) % n, w, cx);
            }))
            .on_action(cx.listener(|t, _: &RestoreTab, w, cx| {
                if let Some(location) = t.closed.pop() {
                    t.add_tab(location, None, true, w, cx);
                }
            }))
            .on_action(cx.listener(|t, _: &NewWindow, _, cx| {
                if t.chooser.is_some() {
                    return;
                }
                let location = t.pane().read(cx).location.clone();
                cx.defer(move |cx| open(vec![(location, None)], cx));
            }))
            .on_action(|_: &CloseWindow, w, _| w.remove_window())
            .on_action(cx.listener(|t, _: &Quit, w, cx| match t.chooser {
                // Other apps' dialogs may be open too.
                Some(_) => w.remove_window(),
                None => cx.quit(),
            }))
            .on_action(
                cx.listener(|t, _: &NewFolder, w, cx| t.pane().update(cx, |p, cx| p.new_item(true, None, w, cx))),
            )
            .on_action(cx.listener(|t, _: &NewFile, w, cx| t.pane().update(cx, |p, cx| p.new_item(false, None, w, cx))))
            .on_action(|_: &Undo, _, cx| {
                crate::jobs::undo(cx);
            })
            .on_action(|_: &Redo, _, cx| {
                crate::jobs::redo(cx);
            })
            .on_action(|_: &ToggleHidden, _, cx| crate::settings::update(cx, |s| s.show_hidden = !s.show_hidden))
            .on_action(|_: &ListView, _, cx| crate::settings::update(cx, |s| s.view = ViewMode::List))
            .on_action(|_: &GridView, _, cx| crate::settings::update(cx, |s| s.view = ViewMode::Grid))
            .on_action(cx.listener(|t, _: &ZoomIn, _, cx| t.zoom(1, cx)))
            .on_action(cx.listener(|t, _: &ZoomOut, _, cx| t.zoom(-1, cx)))
            .on_action(cx.listener(|t, _: &ZoomReset, _, cx| t.zoom(0, cx)))
            .on_action(cx.listener(|t, _: &EditLocation, w, cx| {
                let pane = t.pane();
                if pane.read(cx).search.is_some() {
                    pane.update(cx, |p, cx| p.close_search(cx));
                }
                t.pathbar.update(cx, |b, cx| b.edit(None, w, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|t, _: &Search, w, cx| t.search(w, cx)))
            .on_action(cx.listener(|t, _: &Bookmark, _, cx| t.bookmark_here(cx)))
            .on_action(cx.listener(|t, _: &ToggleSidebar, _, cx| {
                t.show_sidebar = !t.show_sidebar;
                cx.notify();
            }))
            .on_action(|_: &Preferences, w, cx| crate::dialogs::preferences(w, cx))
            .on_action(|_: &Shortcuts, w, cx| crate::dialogs::shortcuts(w, cx))
            .on_action(cx.listener(|t, _: &OpenTerminal, _, cx| t.pane().update(cx, |p, cx| p.open_terminal(cx))))
            .on_action(cx.listener(|t, _: &ConnectToServer, w, cx| t.go(Location::Other, w, cx)))
            .on_action(cx.listener(|t, _: &FocusView, w, cx| Pane::focus_view(&t.pane(), w, cx)))
            .when(self.show_sidebar, |el| el.child(self.sidebar(alpha, cx)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(bg)
                    .child(self.header(window, cx))
                    .when(show_tabs, |el| el.child(self.tab_bar(cx)))
                    .child(div().flex_1().min_h_0().child(pane))
                    .children(self.chooser_bar(cx)),
            )
    }
}
