//! One tab: a location, its history, its files and the selection, drawn as a list or a grid.
//!
//! The folder is read off the UI thread and watched, so changes made anywhere show up. Folders
//! count their items and files get thumbnails in the background, only for what's on screen.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    input::{InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::actions::*;
use crate::icons::{self, IconKind};
use crate::listing::{self, Entry};
use crate::omarchy::IconColors;
use crate::places::Location;
use crate::portal::Picker;
use crate::quicklook::{self, Content};
use crate::settings::{ClickMode, Settings, SortKey, ViewMode};
use crate::share;
use crate::util::{format_count, format_date, format_size};

pub enum PaneEvent {
    /// The location, title or selection changed.
    Changed,
    OpenInNewTab(PathBuf),
    OpenInNewWindow(PathBuf),
    /// Start typing a location, with this text.
    EditLocation(String),
    /// Something went wrong that the user should hear about.
    Notice(String),
    /// In a file dialog: the selection is the answer.
    Picked,
    /// In a file dialog: Escape, with nothing left to close first.
    Dismiss,
}

impl EventEmitter<PaneEvent> for Pane {}

/// Files being dragged from a Kista view.
#[derive(Clone, Debug)]
pub struct DraggedFiles {
    pub paths: Vec<PathBuf>,
    pub dirs: Vec<bool>,
    pub icon: Arc<Image>,
}

impl Render for DraggedFiles {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let label = match self.paths.len() {
            1 => self.paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            n => format!("{n} items"),
        };
        h_flex()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_lg()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .text_sm()
            .text_color(theme.foreground)
            .child(img(self.icon.clone()).size(px(24.)))
            .child(label)
    }
}

pub struct SearchUi {
    pub input: Entity<InputState>,
    query: String,
    running: Option<crate::search::Search>,
    task: Option<Task<()>>,
    pub busy: bool,
    pub recursive: bool,
}

/// A rubber band: where it started (content space), where the mouse is now (window space), and
/// what was selected before it, which it adds to.
struct Band {
    start: (f32, f32),
    pointer: Point<Pixels>,
    base: HashSet<PathBuf>,
    /// The mouse has moved far enough to be a band rather than a click.
    moved: bool,
}

/// The Quick Look popup: the file it shows, and what's been read of it.
struct QuickLook {
    path: PathBuf,
    modified: Option<SystemTime>,
    content: Content,
    _load: Task<()>,
}

pub struct Pane {
    pub location: Location,
    back: Vec<Location>,
    forward: Vec<Location>,
    /// Everything loaded for the location (or the search), sorted.
    entries: Rc<Vec<Entry>>,
    /// Indices into `entries` that are shown.
    shown: Rc<Vec<usize>>,
    selected: HashSet<PathBuf>,
    /// Position in `shown` of the keyboard cursor, and of the start of a shift-selection.
    cursor: Option<usize>,
    anchor: Option<usize>,
    pub loading: bool,
    error: Option<String>,
    pub focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The view's size, for grid columns and paging.
    size: Rc<Cell<(f32, f32)>>,
    pub search: Option<SearchUi>,
    watcher: Option<notify::RecommendedWatcher>,
    generation: u64,
    _load: Option<Task<()>>,
    _watch: Option<Task<()>>,
    _count: Option<Task<()>>,
    select_after_load: Vec<PathBuf>,
    type_ahead: (String, Instant),
    /// A row took the last mouse press (so the background doesn't clear the selection).
    row_pressed: bool,
    /// The last left press was on a row or tile, so its release may act on it.
    press_on_row: bool,
    /// A rubber band being dragged from the view's background.
    band: Option<Band>,
    _autoscroll: Option<Task<()>>,
    quick_look: Option<QuickLook>,
    /// In a file dialog: what can be picked.
    picker: Option<Picker>,
    /// The folder is on a network share or a phone: no counting or thumbnails.
    remote: bool,
    starred: Rc<HashSet<PathBuf>>,
    view_mode: ViewMode,
    grid_icon: f32,
    list_icon: f32,
    pub connect_input: Entity<InputState>,
    /// Computers in Other Locations, or a server's shares.
    network: crate::network::Listing,
    _browse: Option<Task<()>>,
    /// The address being connected to.
    connecting: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Pane {
    pub fn new(location: Location, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let jobs = crate::jobs::entity(cx);
        let connect_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("smb://server/share, sftp://user@host/path…"));
        let subscriptions = vec![
            cx.subscribe(&jobs, |this, _, event: &crate::jobs::JobEvent, cx| {
                if let crate::jobs::JobEvent::Finished { created, touched, .. } = event {
                    let here = this.location.path().map(Path::to_path_buf);
                    let mine = here.as_ref().is_some_and(|h| touched.iter().any(|t| t == h));
                    if mine || matches!(this.location, Location::Trash | Location::Starred | Location::Tag(_)) {
                        this.select_after_load =
                            created.iter().filter(|c| c.parent() == here.as_deref()).cloned().collect();
                        this.reload(cx);
                    }
                }
            }),
            cx.subscribe_in(&connect_input, window, |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let uri = input.read(cx).value().trim().to_string();
                    if !uri.is_empty() {
                        this.connect(uri, window, cx);
                    }
                }
            }),
            cx.observe_global::<Settings>(|this, cx| this.refilter(cx)),
            cx.observe_global::<crate::tags::Tags>(|this, cx| {
                if matches!(this.location, Location::Tag(_)) {
                    this.reload(cx);
                }
                cx.notify();
            }),
        ];
        let settings = cx.global::<Settings>().clone();
        let mut pane = Self {
            location: location.clone(),
            back: Vec::new(),
            forward: Vec::new(),
            entries: Rc::new(Vec::new()),
            shown: Rc::new(Vec::new()),
            selected: HashSet::new(),
            cursor: None,
            anchor: None,
            loading: false,
            error: None,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            size: Rc::new(Cell::new((800., 600.))),
            search: None,
            watcher: None,
            generation: 0,
            _load: None,
            _watch: None,
            _count: None,
            select_after_load: Vec::new(),
            type_ahead: (String::new(), Instant::now()),
            row_pressed: false,
            press_on_row: false,
            band: None,
            _autoscroll: None,
            quick_look: None,
            picker: None,
            remote: false,
            starred: Rc::new(crate::places::starred().into_iter().collect()),
            view_mode: ViewMode::List,
            grid_icon: 96.,
            list_icon: 24.,
            connect_input,
            network: Default::default(),
            _browse: None,
            connecting: None,
            _subscriptions: subscriptions,
        };
        pane.sync_view(&settings);
        pane.load(cx);
        pane
    }

    pub fn title(&self) -> String {
        match &self.search {
            Some(s) if !s.query.is_empty() => format!("Search: {}", s.query),
            _ => self.location.title(),
        }
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn back_list(&self) -> &[Location] {
        &self.back
    }

    pub fn forward_list(&self) -> &[Location] {
        &self.forward
    }

    // ---------- going places ----------

    pub fn navigate(&mut self, location: Location, window: &mut Window, cx: &mut Context<Self>) {
        self.close_search(cx);
        if location == self.location {
            self.reload(cx);
            return;
        }
        let from = std::mem::replace(&mut self.location, location);
        self.back.push(from.clone());
        self.forward.clear();
        // Going up selects the folder you came from, as Nautilus does.
        if let (Location::Dir(old), Location::Dir(new)) = (&from, &self.location)
            && old.parent() == Some(new.as_path())
        {
            self.select_after_load = vec![old.clone()];
        }
        self.went(window, cx);
    }

    /// Go to a folder and select a file in it.
    pub fn reveal(&mut self, dir: PathBuf, select: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Location::Dir(dir), window, cx);
        if let Some(select) = select {
            self.select_after_load = vec![select];
        }
    }

    fn went(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
        self.entries = Rc::new(Vec::new());
        self.shown = Rc::new(Vec::new());
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.load(cx);
        window.focus(&self.focus, cx);
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub fn go_back(&mut self, steps: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_search(cx);
        for _ in 0..steps.max(1) {
            let Some(prev) = self.back.pop() else { break };
            let now = std::mem::replace(&mut self.location, prev);
            if let Location::Dir(p) = &now {
                self.select_after_load = vec![p.clone()];
            }
            self.forward.push(now);
        }
        self.went(window, cx);
    }

    pub fn go_forward(&mut self, steps: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_search(cx);
        for _ in 0..steps.max(1) {
            let Some(next) = self.forward.pop() else { break };
            let now = std::mem::replace(&mut self.location, next);
            self.back.push(now);
        }
        self.went(window, cx);
    }

    pub fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.location, Location::Server(_)) {
            self.navigate(Location::Other, window, cx);
            return;
        }
        if let Some(parent) = self.location.path().and_then(Path::parent).map(Path::to_path_buf) {
            self.navigate(Location::Dir(parent), window, cx);
        }
    }

    // ---------- loading ----------

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.search.as_ref().is_some_and(|s| !s.query.is_empty()) {
            let query = self.search.as_ref().map(|s| s.query.clone()).unwrap_or_default();
            self.run_search(query, cx);
            return;
        }
        if self.select_after_load.is_empty() {
            self.select_after_load = self.selected.iter().cloned().collect();
        }
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.error = None;
        let location = self.location.clone();
        self.watch(cx);
        self.browse(cx);
        self.starred = Rc::new(crate::places::starred().into_iter().collect());
        crate::tags::refresh(cx);
        let tagged = match &self.location {
            Location::Tag(tag) => crate::tags::current(cx).tagged(*tag),
            _ => Vec::new(),
        };
        self._load = Some(cx.spawn(async move |this, cx| {
            let task_location = location.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let remote = task_location.path().is_some_and(crate::devices::is_remote);
                    let entries = match &task_location {
                        Location::Dir(path) => listing::list(path).map_err(|e| e.to_string()),
                        Location::Recent => Ok(crate::places::recent()
                            .into_iter()
                            .filter_map(|(path, _)| {
                                let mut e = listing::entry(&path)?;
                                e.location = path.parent().map(|p| crate::util::display_path(p).into());
                                e.hidden = false;
                                Some(e)
                            })
                            .collect()),
                        Location::Starred => Ok(gathered(crate::places::starred())),
                        Location::Tag(_) => Ok(gathered(tagged)),
                        Location::Trash => Ok(crate::trash::list()),
                        Location::Other | Location::Server(_) => Ok(Vec::new()),
                    };
                    (entries, remote)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                this.remote = result.1;
                match result.0 {
                    Ok(entries) => this.set_entries(entries, cx),
                    Err(e) => {
                        this.error = Some(e);
                        this.set_entries(Vec::new(), cx);
                    }
                }
                this.count_items(cx);
            });
        }));
        cx.notify();
    }

    fn set_entries(&mut self, mut entries: Vec<Entry>, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>().clone();
        if self.location != Location::Recent || self.search.is_some() {
            listing::sort(&mut entries, settings.sort, settings.sort_descending, settings.folders_first);
        }
        // Keep counts already made for folders that are still here.
        for e in entries.iter_mut().filter(|e| e.is_dir) {
            if let Some(old) = self.entries.iter().find(|o| o.path == e.path) {
                e.items = old.items;
            }
        }
        self.entries = Rc::new(entries);
        self.refilter_with(&settings, cx);
        if !self.select_after_load.is_empty() {
            let wanted: HashSet<PathBuf> = std::mem::take(&mut self.select_after_load).into_iter().collect();
            self.selected = wanted.iter().filter(|p| self.entries.iter().any(|e| &e.path == *p)).cloned().collect();
            let first = self.shown.iter().position(|&ix| self.selected.contains(&self.entries[ix].path));
            self.cursor = first;
            self.anchor = first;
            if let Some(pos) = first {
                self.scroll_to(pos);
            }
        } else {
            self.selected.retain(|p| self.entries.iter().any(|e| &e.path == p));
        }
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>().clone();
        let mut entries = (*self.entries).clone();
        if self.location != Location::Recent || self.search.is_some() {
            listing::sort(&mut entries, settings.sort, settings.sort_descending, settings.folders_first);
        }
        self.entries = Rc::new(entries);
        self.refilter_with(&settings, cx);
        cx.notify();
    }

    fn refilter_with(&mut self, settings: &Settings, _cx: &mut Context<Self>) {
        let cursor_path = self.cursor.and_then(|c| self.shown.get(c)).map(|&ix| self.entries[ix].path.clone());
        let shown: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| settings.show_hidden || !e.hidden)
            .filter(|(_, e)| self.picker.as_ref().is_none_or(|p| p.shows(e)))
            .map(|(ix, _)| ix)
            .collect();
        self.shown = Rc::new(shown);
        self.selected.retain(|p| self.shown.iter().any(|&ix| &self.entries[ix].path == p));
        self.cursor = cursor_path.and_then(|p| self.shown.iter().position(|&ix| self.entries[ix].path == p));
    }

    /// Count the items in the folders shown, off the UI thread.
    fn count_items(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>().clone();
        if !settings.count_folder_items || self.remote {
            return;
        }
        let dirs: Vec<PathBuf> =
            self.entries.iter().filter(|e| e.is_dir && e.items.is_none()).map(|e| e.path.clone()).take(5000).collect();
        if dirs.is_empty() {
            return;
        }
        let generation = self.generation;
        let hidden = settings.show_hidden;
        self._count = Some(cx.spawn(async move |this, cx| {
            let counts = cx
                .background_executor()
                .spawn(async move {
                    dirs.into_iter()
                        .map(|d| {
                            let n = listing::count_items(&d, hidden);
                            (d, n)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let entries = Rc::make_mut(&mut this.entries);
                for (path, n) in counts {
                    if let Some(e) = entries.iter_mut().find(|e| e.path == path) {
                        e.items = n;
                    }
                }
                cx.notify();
            });
        }));
    }

    /// List the network in Other Locations, or a server's shares. GVfs finds computers over several
    /// seconds, so Other Locations keeps asking while it is open.
    fn browse(&mut self, cx: &mut Context<Self>) {
        self._browse = None;
        self.network = Default::default();
        let (uri, keep_looking) = match &self.location {
            Location::Other => (crate::network::NETWORK.to_string(), true),
            Location::Server(uri) => (uri.clone(), false),
            _ => return,
        };
        if cfg!(test) {
            return;
        }
        self.network.busy = true;
        let devices = crate::devices::entity(cx);
        self._browse = Some(cx.spawn(async move |this, cx| {
            for round in 0u32.. {
                let rx = devices.read_with(cx, |d, _| d.browse(&uri));
                let result = rx.recv().await.unwrap_or_else(|_| Err("GVfs didn't answer.".into()));
                let settled = !keep_looking || round >= 5;
                let alive = this.update(cx, |this, cx| {
                    let before = (this.network.busy, this.network.error.is_some(), this.network.found.len());
                    this.network.busy = !settled;
                    match result {
                        Ok(found) => {
                            let same = this.network.found == found;
                            this.network.found = found;
                            this.network.error = None;
                            if same && before == (this.network.busy, false, this.network.found.len()) {
                                return;
                            }
                        }
                        Err(e) => this.network.error = Some(e),
                    }
                    cx.notify();
                });
                if alive.is_err() || !keep_looking {
                    break;
                }
                let pause = if settled { 10 } else { 2 };
                cx.background_executor().timer(Duration::from_secs(pause)).await;
            }
        }));
    }

    /// Watch the folder (or the trash, or the recent list) and reload when it changes.
    fn watch(&mut self, cx: &mut Context<Self>) {
        use notify::{RecursiveMode, Watcher as _};
        self.watcher = None;
        self._watch = None;
        let targets: Vec<PathBuf> = match &self.location {
            Location::Dir(path) => vec![path.clone()],
            Location::Trash => crate::trash::trash_dirs().into_iter().flat_map(|d| [d.join("files")]).collect(),
            Location::Recent => vec![crate::util::xdg_data_home()],
            Location::Starred => vec![crate::util::data_dir()],
            // The tags are watched for, through their global.
            Location::Tag(_) => Vec::new(),
            Location::Other | Location::Server(_) => Vec::new(),
        };
        if targets.is_empty() || cfg!(test) {
            return;
        }
        let (tx, rx) = smol::channel::bounded::<()>(1);
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && !matches!(event.kind, notify::EventKind::Access(_))
            {
                let _ = tx.try_send(());
            }
        });
        let Ok(mut watcher) = watcher else { return };
        for t in &targets {
            let _ = watcher.watch(t, RecursiveMode::NonRecursive);
        }
        self.watcher = Some(watcher);
        self._watch = Some(cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                // Settle: a copy of many files is one reload, not hundreds.
                cx.background_executor().timer(Duration::from_millis(250)).await;
                while rx.try_recv().is_ok() {}
                if this.update(cx, |this, cx| this.reload(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    // ---------- search ----------

    pub fn start_search(&mut self, seed: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.location.is_dir() {
            return;
        }
        self.close_quick_look(cx);
        if self.search.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search this folder and below"));
            let sub = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    this.queue_search(query, cx);
                }
                InputEvent::PressEnter { .. } => {
                    if this.cursor.is_none() && !this.shown.is_empty() {
                        this.set_cursor(0, false, false, cx);
                    }
                    window.focus(&this.focus, cx);
                }
                _ => {}
            });
            self._subscriptions.push(sub);
            self.search =
                Some(SearchUi { input, query: String::new(), running: None, task: None, busy: false, recursive: true });
        }
        if let Some(search) = &self.search {
            let input = search.input.clone();
            input.update(cx, |i, cx| {
                if let Some(seed) = seed {
                    i.set_value(seed.to_string(), window, cx);
                }
                i.focus(window, cx);
            });
        }
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            self.load(cx);
            cx.emit(PaneEvent::Changed);
        }
    }

    pub fn toggle_recursive(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.search {
            s.recursive = !s.recursive;
            let query = s.query.clone();
            self.run_search(query, cx);
        }
    }

    fn queue_search(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else { return };
        search.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(140)).await;
            let _ = this.update(cx, |this, cx| this.run_search(query, cx));
        }));
    }

    fn run_search(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(root) = self.location.path().map(Path::to_path_buf) else { return };
        let hidden = cx.global::<Settings>().show_hidden;
        let Some(search) = &mut self.search else { return };
        search.query = query.clone();
        if query.trim().is_empty() {
            search.running = None;
            search.busy = false;
            self.load(cx);
            cx.emit(PaneEvent::Changed);
            return;
        }
        let running = crate::search::start(root, &query, search.recursive, hidden);
        let results = running.results.clone();
        search.running = Some(running);
        search.busy = true;
        self.generation += 1;
        let generation = self.generation;
        self.entries = Rc::new(Vec::new());
        self.shown = Rc::new(Vec::new());
        self.selected.clear();
        self.cursor = None;
        self._load = Some(cx.spawn(async move |this, cx| {
            while let Ok(batch) = results.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return false;
                    }
                    let mut all = (*this.entries).clone();
                    all.extend(batch);
                    this.set_entries(all, cx);
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if let Some(s) = &mut this.search {
                    s.busy = false;
                }
                cx.notify();
            });
        }));
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    // ---------- selection ----------

    pub fn has_selection(&self) -> bool {
        !self.selected.is_empty()
    }

    /// Make this the file view of a dialog.
    pub fn set_picker(&mut self, picker: Picker, cx: &mut Context<Self>) {
        self.picker = Some(picker);
        self.refilter(cx);
    }

    /// Only one item may be selected.
    fn picks_one(&self) -> bool {
        self.picker.as_ref().is_some_and(|p| !p.multiple)
    }

    pub fn selection(&self) -> Vec<Entry> {
        self.shown.iter().map(|&ix| &self.entries[ix]).filter(|e| self.selected.contains(&e.path)).cloned().collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selection().into_iter().map(|e| e.path).collect()
    }

    fn entry_at(&self, pos: usize) -> Option<&Entry> {
        self.shown.get(pos).map(|&ix| &self.entries[ix])
    }

    fn set_cursor(&mut self, pos: usize, extend: bool, toggle: bool, cx: &mut Context<Self>) {
        let Some(path) = self.entry_at(pos).map(|e| e.path.clone()) else { return };
        let (extend, toggle) = if self.picks_one() { (false, false) } else { (extend, toggle) };
        if extend {
            let anchor = self.anchor.unwrap_or(pos);
            let (a, b) = if anchor <= pos { (anchor, pos) } else { (pos, anchor) };
            if !toggle {
                self.selected.clear();
            }
            for p in a..=b {
                if let Some(e) = self.entry_at(p) {
                    self.selected.insert(e.path.clone());
                }
            }
        } else if toggle {
            if !self.selected.remove(&path) {
                self.selected.insert(path);
            }
            self.anchor = Some(pos);
        } else {
            self.selected.clear();
            self.selected.insert(path);
            self.anchor = Some(pos);
        }
        self.cursor = Some(pos);
        self.scroll_to(pos);
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn scroll_to(&self, pos: usize) {
        let row = if self.is_grid_now() { pos / self.columns().max(1) } else { pos };
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.picks_one() {
            return;
        }
        self.selected = self.shown.iter().map(|&ix| self.entries[ix].path.clone()).collect();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub fn invert_selection(&mut self, cx: &mut Context<Self>) {
        if self.picks_one() {
            return;
        }
        self.selected =
            self.shown.iter().map(|&ix| self.entries[ix].path.clone()).filter(|p| !self.selected.contains(p)).collect();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.anchor = None;
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub fn select_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.select_after_load = paths.clone();
        self.selected = paths.into_iter().collect();
        cx.notify();
    }

    fn step(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        let count = self.shown.len();
        if count == 0 {
            return;
        }
        let pos = match self.cursor {
            Some(c) => (c as isize + delta).clamp(0, count as isize - 1) as usize,
            None if delta < 0 => count - 1,
            None => 0,
        };
        if extend && self.anchor.is_none() {
            self.anchor = self.cursor.or(Some(pos));
        }
        self.set_cursor(pos, extend, false, cx);
    }

    fn is_grid_now(&self) -> bool {
        self.view_mode == ViewMode::Grid
    }

    // ---------- grid geometry ----------

    fn tile_size(icon: f32) -> (f32, f32) {
        let w = (icon + 36.).max(104.);
        (w, icon + 58.)
    }

    fn columns(&self) -> usize {
        let icon = self.grid_icon;
        let (w, _) = Self::tile_size(icon);
        (((self.size.get().0 - 16.) / (w + 8.)).floor() as usize).max(1)
    }
}

// The view mode and zoom are read from the settings on each render and kept here so that
// keyboard steps (which happen between renders) know the layout.
impl Pane {
    fn sync_view(&mut self, settings: &Settings) {
        self.view_mode = settings.view;
        self.grid_icon = settings.grid_icon;
        self.list_icon = settings.list_icon;
    }
}

/// Files Kista last cut, drawn faded until they're pasted or something else is copied.
#[derive(Default)]
pub struct CutPaths(pub HashSet<PathBuf>);

impl Global for CutPaths {}

// ---------- doing things ----------
impl Pane {
    /// The folder new files go in: the location, when it is one.
    pub fn dir(&self) -> Option<PathBuf> {
        self.location.path().map(Path::to_path_buf)
    }

    pub fn open_selected(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.selection();
        if entries.is_empty() {
            return;
        }
        self.close_quick_look(cx);
        if self.picker.is_some() {
            match entries.as_slice() {
                [one] if one.is_dir => self.navigate(Location::Dir(one.path.clone()), window, cx),
                _ => cx.emit(PaneEvent::Picked),
            }
            return;
        }
        if new_tab {
            for e in entries.iter().filter(|e| e.is_dir) {
                cx.emit(PaneEvent::OpenInNewTab(e.path.clone()));
            }
            return;
        }
        self.open_entries(entries, window, cx);
    }

    /// Open entries: one folder opens here, more open in tabs, files open in their apps.
    pub fn open_entries(&mut self, entries: Vec<Entry>, window: &mut Window, cx: &mut Context<Self>) {
        let (dirs, files): (Vec<Entry>, Vec<Entry>) = entries.into_iter().partition(|e| e.is_dir);
        if self.location == Location::Trash && !files.is_empty() {
            // Trashed files can't be opened in place; Nautilus refuses too.
            cx.emit(PaneEvent::Notice("Restore it from the trash to open it.".into()));
            return;
        }
        match dirs.len() {
            0 => {}
            1 if files.is_empty() => self.navigate(Location::Dir(dirs[0].path.clone()), window, cx),
            _ => {
                for d in dirs {
                    cx.emit(PaneEvent::OpenInNewTab(d.path));
                }
            }
        }
        if !files.is_empty() {
            let list: Vec<(PathBuf, String)> = files.iter().map(|e| (e.path.clone(), e.mime.to_string())).collect();
            if let Err(e) = crate::apps::open_default(&list) {
                cx.emit(PaneEvent::Notice(e));
            }
        }
    }

    pub fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() || self.location == Location::Trash {
            return;
        }
        match crate::clipboard::set(&paths, cut) {
            Ok(()) => {
                cx.set_global(CutPaths(if cut { paths.into_iter().collect() } else { HashSet::new() }));
                cx.refresh_windows();
            }
            Err(e) => cx.emit(PaneEvent::Notice(format!("Couldn't use the clipboard: {e}"))),
        }
    }

    /// Paste the clipboard's files here, or into `into`.
    pub fn paste(&mut self, into: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(dest) = into.or_else(|| self.dir()) else { return };
        cx.spawn(async move |this, cx| {
            let clip = cx.background_executor().spawn(async { crate::clipboard::get() }).await;
            let _ = this.update(cx, |_, cx| match clip {
                Some(clip) if !clip.paths.is_empty() => {
                    let spec = if clip.cut {
                        cx.set_global(CutPaths::default());
                        crate::ops::JobSpec::Move { sources: clip.paths, dest }
                    } else {
                        crate::ops::JobSpec::Copy { sources: clip.paths, dest }
                    };
                    crate::jobs::start(spec, cx);
                }
                _ => cx.emit(PaneEvent::Notice("There are no files on the clipboard.".into())),
            });
        })
        .detach();
    }

    pub fn trash_selected(&mut self, cx: &mut Context<Self>) {
        if self.location == Location::Trash {
            return;
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        crate::jobs::start(crate::ops::JobSpec::Trash { paths }, cx);
    }

    pub fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let what = match paths.len() {
            1 => format!("“{}”", paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            n => format!("these {n} items"),
        };
        let run = move |cx: &mut App| {
            crate::jobs::start(crate::ops::JobSpec::Delete { paths: paths.clone() }, cx);
        };
        if cx.global::<Settings>().confirm_delete {
            crate::dialogs::confirm(
                format!("Delete {what} for good?"),
                "It won't go to the trash, and can't be brought back.".into(),
                "Delete",
                run,
                window,
                cx,
            );
        } else {
            run(cx);
        }
    }

    pub fn restore_selected(&mut self, cx: &mut Context<Self>) {
        let originals: Vec<PathBuf> =
            self.selection().into_iter().filter_map(|e| e.trash.map(|t| t.original)).collect();
        if !originals.is_empty() {
            crate::jobs::start(crate::ops::JobSpec::Restore { originals }, cx);
        }
    }

    pub fn empty_trash(window: &mut Window, cx: &mut App) {
        let run = |cx: &mut App| {
            crate::jobs::start(crate::ops::JobSpec::EmptyTrash, cx);
        };
        if cx.global::<Settings>().confirm_delete {
            crate::dialogs::confirm(
                "Empty the trash?".into(),
                "Everything in it is deleted for good.".into(),
                "Empty Trash",
                run,
                window,
                cx,
            );
        } else {
            run(cx);
        }
    }

    pub fn new_item(&mut self, folder: bool, template: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.dir() else { return };
        crate::dialogs::new_item(dir, folder, template, cx.entity().downgrade(), window, cx);
    }

    pub fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.selection();
        if entries.is_empty() || self.location == Location::Trash {
            return;
        }
        crate::dialogs::rename(entries, cx.entity().downgrade(), window, cx);
    }

    pub fn duplicate(&mut self, cx: &mut Context<Self>) {
        let sources = self.selected_paths();
        if let (Some(dest), false) = (self.dir(), sources.is_empty()) {
            crate::jobs::start(crate::ops::JobSpec::Copy { sources, dest }, cx);
        }
    }

    pub fn create_link(&mut self, cx: &mut Context<Self>) {
        let sources = self.selected_paths();
        let Some(dest) = self.dir() else { return };
        if sources.is_empty() {
            return;
        }
        // A link beside its target needs its own name.
        for src in sources {
            let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let target = dest.join(crate::util::free_name(&dest, &format!("Link to {name}")));
            match std::os::unix::fs::symlink(&src, &target) {
                Ok(()) => crate::jobs::push_undo(crate::ops::Undo::Created { paths: vec![target] }, cx),
                Err(e) => cx.emit(PaneEvent::Notice(format!("Couldn't make the link: {e}"))),
            }
        }
    }

    pub fn compress(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sources = self.selected_paths();
        if let (Some(dir), false) = (self.dir(), sources.is_empty()) {
            crate::dialogs::compress(sources, dir, window, cx);
        }
    }

    pub fn extract(&mut self, to: Option<PathBuf>, cx: &mut Context<Self>) {
        let archives: Vec<PathBuf> = self.selection().into_iter().filter(is_archive).map(|e| e.path).collect();
        let Some(dest) = to.or_else(|| self.dir()) else { return };
        if !archives.is_empty() {
            crate::jobs::start(crate::ops::JobSpec::Extract { archives, dest }, cx);
        }
    }

    /// Move or copy the selection to a folder picked with the opener.
    pub fn send_to(&mut self, copy: bool, window: &mut Window, cx: &mut Context<Self>) {
        let sources = self.selected_paths();
        if sources.is_empty() {
            return;
        }
        let start = self.dir().unwrap_or_else(crate::util::home_dir);
        let title = if copy { "Copy to…" } else { "Move to…" };
        crate::dialogs::pick_folder(
            title,
            start,
            move |dest, _, cx| {
                let spec = if copy {
                    crate::ops::JobSpec::Copy { sources: sources.clone(), dest }
                } else {
                    crate::ops::JobSpec::Move { sources: sources.clone(), dest }
                };
                crate::jobs::start(spec, cx);
            },
            window,
            cx,
        );
    }

    pub fn toggle_star(&mut self, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let star = !paths.iter().all(|p| self.starred.contains(p));
        if let Err(e) = crate::places::set_starred(&paths, star) {
            cx.emit(PaneEvent::Notice(format!("Couldn't save the stars: {e}")));
        }
        self.starred = Rc::new(crate::places::starred().into_iter().collect());
        if self.location == Location::Starred {
            self.reload(cx);
        }
        cx.notify();
    }

    /// Put a tag on the selection, or take it off when everything has it.
    pub fn toggle_tag(&mut self, tag: crate::tags::Tag, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() || self.location == Location::Trash {
            return;
        }
        let tags = crate::tags::current(cx);
        let on = !paths.iter().all(|p| tags.of(p).has(tag));
        if let Err(e) = crate::tags::set(&paths, tag, on, cx) {
            cx.emit(PaneEvent::Notice(format!("Couldn't save the tags: {e}")));
        }
    }

    fn clear_tags(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = crate::tags::clear(&self.selected_paths(), cx) {
            cx.emit(PaneEvent::Notice(format!("Couldn't save the tags: {e}")));
        }
    }

    pub fn copy_path(&mut self, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        let text = if paths.is_empty() {
            self.dir().map(|p| p.display().to_string()).unwrap_or_default()
        } else {
            paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
        };
        if let Err(e) = crate::clipboard::set_text(&text) {
            cx.emit(PaneEvent::Notice(e));
        }
    }

    pub fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let selected = self.selection();
        let dir = match selected.as_slice() {
            [one] if one.is_dir => Some(one.path.clone()),
            _ => self.dir(),
        };
        let Some(dir) = dir else { return };
        let picked = cx.global::<Settings>().terminal.clone();
        if let Err(e) = crate::apps::open_terminal(&dir, &picked) {
            cx.emit(PaneEvent::Notice(e));
        }
    }

    pub fn properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut entries = self.selection();
        if entries.is_empty() {
            match self.dir().and_then(|d| listing::entry(&d)) {
                Some(e) => entries.push(e),
                None => return,
            }
        }
        crate::dialogs::properties(entries, window, cx);
    }

    /// Files dropped on a folder (or the view): move within a drive, copy across drives, as
    /// Nautilus does. Ctrl copies, Shift moves, Ctrl+Shift links.
    pub fn drop_paths(&mut self, paths: Vec<PathBuf>, dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            // A file dropped on a dialog is being shown to it, not moved.
            if let Some((dir, path)) = paths.first().and_then(|p| Some((p.parent()?.to_path_buf(), p.clone()))) {
                self.reveal(dir, Some(path), window, cx);
            }
            return;
        }
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| {
                *p != dest && p.parent() != Some(dest.as_path()) || {
                    // Dropped back where it came from: nothing to do unless copying.
                    window.modifiers().control
                }
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        if self.location == Location::Trash || dest == Path::new("trash:") {
            crate::jobs::start(crate::ops::JobSpec::Trash { paths }, cx);
            return;
        }
        let m = window.modifiers();
        let spec = if m.control && m.shift {
            crate::ops::JobSpec::Link { sources: paths, dest }
        } else if m.control {
            crate::ops::JobSpec::Copy { sources: paths, dest }
        } else if m.shift {
            crate::ops::JobSpec::Move { sources: paths, dest }
        } else {
            use std::os::unix::fs::MetadataExt as _;
            let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
            let same = paths.iter().all(|p| dev(p) == dev(&dest));
            if same {
                crate::ops::JobSpec::Move { sources: paths, dest }
            } else {
                crate::ops::JobSpec::Copy { sources: paths, dest }
            }
        };
        crate::jobs::start(spec, cx);
    }

    /// Connect to a GVfs address (`smb://`, `sftp://`…) and go there.
    pub fn connect(&mut self, uri: String, window: &mut Window, cx: &mut Context<Self>) {
        crate::recent_servers::remember(&uri);
        if crate::network::is_server(&uri) {
            // A server has shares and no folder: its page connects and lists them.
            self.navigate(Location::Server(uri), window, cx);
            return;
        }
        let devices = crate::devices::entity(cx);
        let rx = devices.read(cx).mount_uri(&uri);
        let from = self.location.clone();
        self.connecting = Some(uri.clone());
        self.loading = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.recv().await.unwrap_or_else(|_| Err("Couldn't connect.".into()));
            let _ = this.update_in(cx, |this, window, cx| {
                // A slow server doesn't pull you away from where you went meanwhile.
                let current = this.connecting.as_ref() == Some(&uri);
                if current {
                    this.connecting = None;
                    this.loading = false;
                    cx.notify();
                }
                match result {
                    Ok(path) if current && this.location == from => this.navigate(Location::Dir(path), window, cx),
                    Ok(_) => {}
                    Err(e) if e == "Cancelled" => {}
                    Err(e) => cx.emit(PaneEvent::Notice(format!("Couldn't connect to {uri}: {e}"))),
                }
            });
        })
        .detach();
    }

    /// Mount a drive from the sidebar or Other Locations, then open it.
    pub fn open_device(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let devices = crate::devices::entity(cx);
        let device = devices.read(cx).list.iter().find(|d| d.id == id).cloned();
        let Some(device) = device else { return };
        if let Some(path) = device.mount {
            self.navigate(Location::Dir(path), window, cx);
            return;
        }
        let rx = devices.read(cx).mount(&id);
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.recv().await.unwrap_or_else(|_| Err("Couldn't mount it.".into()));
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(path) => this.navigate(Location::Dir(path), window, cx),
                Err(e) if e == "Cancelled" => {}
                Err(e) => cx.emit(PaneEvent::Notice(format!("Couldn't mount {}: {e}", device.name))),
            });
        })
        .detach();
    }
}

pub fn is_archive(e: &Entry) -> bool {
    !e.is_dir
        && matches!(e.kind, IconKind::File(crate::icons::FileKind::Archive))
        && !e.name.to_lowercase().ends_with(".pkg.tar.zst")
        || e.mime.as_ref() == "application/x-iso9660-image"
}

pub fn is_image(e: &Entry) -> bool {
    e.mime.starts_with("image/") && !e.is_dir
}

// ---------- mouse ----------
impl Pane {
    fn press(&mut self, pos: usize, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.row_pressed = true;
        self.press_on_row = true;
        window.focus(&self.focus, cx);
        let Some(path) = self.entry_at(pos).map(|e| e.path.clone()) else { return };
        let m = event.modifiers;
        let single = cx.global::<Settings>().click == ClickMode::Single && self.picker.is_none();
        if event.click_count >= 2 && !m.control && !m.shift && !single {
            self.selected = HashSet::from([path]);
            self.cursor = Some(pos);
            self.open_selected(false, window, cx);
            return;
        }
        if m.shift {
            if self.anchor.is_none() {
                self.anchor = self.cursor.or(Some(pos));
            }
            self.set_cursor(pos, true, m.control, cx);
        } else if m.control {
            self.set_cursor(pos, false, true, cx);
        } else if !self.selected.contains(&path) {
            self.set_cursor(pos, false, false, cx);
        } else {
            // Already selected: wait for the release, so several can be dragged together.
            self.cursor = Some(pos);
            self.anchor = Some(pos);
        }
    }

    fn release(&mut self, pos: usize, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.modifiers;
        // A rubber band (or anything else that started off the rows) ends here: not a click.
        if m.control || m.shift || !std::mem::take(&mut self.press_on_row) || self.band.is_some() {
            return;
        }
        let Some(path) = self.entry_at(pos).map(|e| e.path.clone()) else { return };
        if cx.global::<Settings>().click == ClickMode::Single && self.picker.is_none() {
            self.selected = HashSet::from([path]);
            self.open_selected(false, window, cx);
            return;
        }
        if self.selected.len() > 1 && self.selected.contains(&path) {
            self.set_cursor(pos, false, false, cx);
        }
    }

    fn press_right(&mut self, pos: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.row_pressed = true;
        window.focus(&self.focus, cx);
        let Some(path) = self.entry_at(pos).map(|e| e.path.clone()) else { return };
        if !self.selected.contains(&path) {
            self.set_cursor(pos, false, false, cx);
        }
    }

    /// A press on the view outside any row or tile. A left press (`at` is where) also starts a
    /// rubber band; with Ctrl or Shift the band adds to the selection instead of replacing it.
    fn press_background(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.row_pressed) {
            return;
        }
        self.press_on_row = false;
        window.focus(&self.focus, cx);
        let m = window.modifiers();
        let keep = m.control || m.shift;
        if let Some(at) = at
            && !self.shown.is_empty()
            && !self.picks_one()
        {
            self.band = Some(Band {
                start: self.content_point(at),
                pointer: at,
                base: if keep { self.selected.clone() } else { HashSet::new() },
                moved: false,
            });
            self.autoscroll(cx);
        }
        if !keep && !self.selected.is_empty() {
            self.clear_selection(cx);
        }
    }

    // ---------- rubber band ----------

    /// A window position in the view's content space (unscrolled, 0,0 at the first row).
    fn content_point(&self, at: Point<Pixels>) -> (f32, f32) {
        let scroll = self.scroll.0.borrow();
        let (bounds, offset) = (scroll.base_handle.bounds(), scroll.base_handle.offset());
        (f32::from(at.x - bounds.origin.x - offset.x), f32::from(at.y - bounds.origin.y - offset.y))
    }

    fn band_layout(&self) -> crate::band::Layout {
        if self.is_grid_now() {
            let (w, h) = Self::tile_size(self.grid_icon);
            crate::band::Layout::Grid { cols: self.columns(), w, h }
        } else {
            crate::band::Layout::List { row: (self.list_icon + 12.).max(32.), width: self.size.get().0 }
        }
    }

    fn drag_band(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(band) = &mut self.band else { return };
        band.pointer = at;
        self.update_band(cx);
    }

    /// Selects what's under the band (plus what was selected before, with Ctrl or Shift).
    fn update_band(&mut self, cx: &mut Context<Self>) {
        let layout = self.band_layout();
        let end = self.band.as_ref().map(|b| self.content_point(b.pointer));
        let (Some(band), Some(end)) = (&mut self.band, end) else { return };
        if !band.moved {
            // A click that wobbles a little isn't a band.
            if (end.0 - band.start.0).abs() < 4. && (end.1 - band.start.1).abs() < 4. {
                return;
            }
            band.moved = true;
        }
        let mut selected = band.base.clone();
        for pos in crate::band::hits(layout, self.shown.len(), band.start, end) {
            selected.insert(self.entries[self.shown[pos]].path.clone());
        }
        if selected != self.selected {
            self.selected = selected;
            cx.emit(PaneEvent::Changed);
        }
        cx.notify();
    }

    fn end_band(&mut self, cx: &mut Context<Self>) {
        let Some(band) = self.band.take() else { return };
        self._autoscroll = None;
        if band.moved {
            // The keyboard carries on from the first item the band took.
            let first = self.shown.iter().position(|&ix| {
                let path = &self.entries[ix].path;
                self.selected.contains(path) && !band.base.contains(path)
            });
            if first.is_some() {
                self.cursor = first;
                self.anchor = first;
            }
        }
        cx.notify();
    }

    /// While the band is held above or below the view, scroll towards it (faster the further out
    /// it is), and follow the wheel too.
    fn autoscroll(&mut self, cx: &mut Context<Self>) {
        let mut last = None;
        self._autoscroll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let alive = this.update(cx, |this, cx| {
                    let Some(band) = &this.band else { return false };
                    if !band.moved {
                        return true;
                    }
                    let handle = this.scroll.0.borrow().base_handle.clone();
                    let bounds = handle.bounds();
                    let y = band.pointer.y;
                    let out = if y < bounds.top() {
                        f32::from(y - bounds.top())
                    } else if y > bounds.bottom() {
                        f32::from(y - bounds.bottom())
                    } else {
                        0.
                    };
                    let mut offset = handle.offset();
                    if out != 0. {
                        let rows = if this.is_grid_now() {
                            this.shown.len().div_ceil(this.columns()) as f32 * (Self::tile_size(this.grid_icon).1 + 8.)
                        } else {
                            this.shown.len() as f32 * (this.list_icon + 12.).max(32.)
                        };
                        let lowest = (f32::from(bounds.size.height) - rows).min(0.);
                        let y = (f32::from(offset.y) - (out / 3.).clamp(-40., 40.)).clamp(lowest, 0.);
                        offset.y = px(y);
                        handle.set_offset(offset);
                    }
                    if last != Some(offset) {
                        last = Some(offset);
                        this.update_band(cx);
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// The band's rectangle in the view, and the mouse listeners that drag and end it (they're
    /// window-wide, so the band follows the mouse out of the view).
    fn render_band(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let band = self.band.as_ref()?;
        let weak = cx.entity().downgrade();
        let listeners = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let w = weak.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = w.update(cx, |this, cx| match ev.pressed_button {
                            Some(MouseButton::Left) => this.drag_band(ev.position, cx),
                            _ => this.end_band(cx),
                        });
                    }
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                        let _ = weak.update(cx, |this, cx| this.end_band(cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let mut el = div().absolute().size_full().child(listeners);
        if band.moved {
            // Back from content space to the view's, clipped to the view.
            let offset = self.scroll.0.borrow().base_handle.offset();
            let (ox, oy) = (f32::from(offset.x), f32::from(offset.y));
            let end = self.content_point(band.pointer);
            let (w, h) = self.size.get();
            let x0 = (band.start.0.min(end.0) + ox).clamp(0., w);
            let x1 = (band.start.0.max(end.0) + ox).clamp(0., w);
            let y0 = (band.start.1.min(end.1) + oy).clamp(0., h);
            let y1 = (band.start.1.max(end.1) + oy).clamp(0., h);
            let accent = cx.theme().primary;
            el = el.child(
                div()
                    .absolute()
                    .left(px(x0))
                    .top(px(y0))
                    .w(px(x1 - x0))
                    .h(px(y1 - y0))
                    .rounded_sm()
                    .border_1()
                    .border_color(accent.opacity(0.8))
                    .bg(accent.opacity(0.15)),
            );
        }
        Some(el.into_any_element())
    }

    // ---------- Quick Look ----------

    /// The file Quick Look shows: the one the keyboard is on, else the first selected.
    fn looked_at(&self) -> Option<&Entry> {
        self.cursor
            .and_then(|pos| self.entry_at(pos))
            .filter(|e| self.selected.contains(&e.path))
            .or_else(|| self.shown.iter().map(|&ix| &self.entries[ix]).find(|e| self.selected.contains(&e.path)))
    }

    pub fn toggle_quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_look.is_some() {
            self.close_quick_look(cx);
        } else if let Some(entry) = self.looked_at().cloned() {
            self.show_quick_look(entry, window, cx);
        }
    }

    fn close_quick_look(&mut self, cx: &mut Context<Self>) {
        let Some(look) = self.quick_look.take() else { return };
        if let Content::Picture(image, _) = look.content {
            // Deferred, so the window being updated now frees its copy too.
            cx.defer(move |cx| cx.drop_image(image, None));
        }
        cx.notify();
    }

    fn show_quick_look(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        // Holding an arrow key down passes files by without reading each one.
        let wait = if self.quick_look.is_some() { 80 } else { 0 };
        self.close_quick_look(cx);
        let (path, mime, is_dir) = (entry.path.clone(), entry.mime.clone(), entry.is_dir);
        let load = cx.spawn_in(window, async move |this, cx| {
            if is_dir {
                return;
            }
            cx.background_executor().timer(Duration::from_millis(wait)).await;
            let read = path.clone();
            let content = cx.background_spawn(async move { quicklook::load(&read, &mime) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(look) = this.quick_look.as_mut().filter(|l| l.path == path) {
                    look.content = content;
                    cx.notify();
                }
            });
        });
        self.quick_look = Some(QuickLook {
            path: entry.path,
            modified: entry.modified,
            content: if is_dir { Content::Icon } else { Content::Loading },
            _load: load,
        });
        cx.notify();
    }

    /// Follows the selection while Quick Look is open, and closes with it.
    fn sync_quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(look) = &self.quick_look else { return };
        match self.looked_at() {
            Some(e) if e.path == look.path && e.modified == look.modified => {}
            Some(e) => {
                let entry = e.clone();
                self.show_quick_look(entry, window, cx);
            }
            None => self.close_quick_look(cx),
        }
    }

    fn render_quick_look(
        &self,
        colors: &IconColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let look = self.quick_look.as_ref()?;
        let entry = self.looked_at()?;
        let theme = cx.theme();
        let (w, h) = self.size.get();
        // What's left for the preview, inside the margins, title and details.
        let room = ((w - 64.).max(120.), (h - 120.).max(80.));
        let icon = || {
            let size = room.1.min(128.);
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(room.0.min(360.)))
                .h(px(room.1.min(200.)))
                .child(img(icons::icon(entry.kind, size, colors)).size(px(size)))
                .into_any_element()
        };
        let mut more = false;
        let body = match &look.content {
            Content::Picture(image, size) => {
                let scale = window.scale_factor();
                let (iw, ih) = quicklook::fit((size.0 / scale, size.1 / scale), room);
                div()
                    .flex()
                    .justify_center()
                    .min_w(px(room.0.min(360.)))
                    .child(img(image.clone()).w(px(iw)).h(px(ih)))
                    .into_any_element()
            }
            Content::Text(text, cut) => {
                more = *cut;
                div()
                    .id(SharedString::from(look.path.to_string_lossy().into_owned()))
                    .w(px(room.0.min(820.)))
                    .max_h(px(room.1))
                    .overflow_y_scroll()
                    .px_4()
                    .py_2()
                    .font_family(theme.mono_font_family.clone())
                    .text_sm()
                    .child(text.clone())
                    .into_any_element()
            }
            Content::Loading | Content::Icon => icon(),
        };
        let mut details = vec![entry.type_description()];
        match (entry.is_dir, entry.items) {
            (true, Some(n)) => details.push(format_count(n)),
            (true, None) => {}
            _ => details.push(format_size(entry.size)),
        }
        details.extend(entry.modified.map(|t| format_date(t, SystemTime::now())));
        if more {
            details.push("Only the beginning is shown".into());
        }
        let line = || div().max_w(px(room.0)).px_4().overflow_hidden().whitespace_nowrap().text_ellipsis();
        Some(
            div()
                .id("quick-look")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.background.opacity(0.6))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_quick_look(cx)))
                .child(
                    v_flex()
                        .id("quick-look-card")
                        .occlude()
                        .items_center()
                        .overflow_hidden()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .text_color(theme.popover_foreground)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(line().py_2().child(entry.name.clone()))
                        .child(body)
                        .child(line().py_2().text_xs().text_color(theme.muted_foreground).child(details.join("  ·  "))),
                )
                .into_any_element(),
        )
    }

    fn sort_by(key: SortKey, cx: &mut App) {
        crate::settings::update(cx, |s| {
            if s.sort == key {
                s.sort_descending = !s.sort_descending;
            } else {
                s.sort = key;
                s.sort_descending = matches!(key, SortKey::Modified | SortKey::Size);
            }
        });
    }

    /// Typing in the view: `/` and `~` type a location; other letters search (or jump to the
    /// first name that starts with them, if type-to-search is off).
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform || k.modifiers.function {
            return;
        }
        let Some(ch) = k.key_char.clone().filter(|c| !c.is_empty() && c.chars().all(|ch| !ch.is_control())) else {
            return;
        };
        // Space is Quick Look, unless it's part of a name being typed.
        if ch == " " && (self.type_ahead.0.is_empty() || self.type_ahead.1.elapsed() > Duration::from_millis(900)) {
            if !event.is_held {
                self.toggle_quick_look(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if (ch == "/" || ch == "~") && self.search.is_none() {
            cx.emit(PaneEvent::EditLocation(if ch == "~" { "~/".into() } else { "/".into() }));
            cx.stop_propagation();
            return;
        }
        if cx.global::<Settings>().type_to_search && self.location.is_dir() {
            self.start_search(Some(&ch), window, cx);
            cx.stop_propagation();
            return;
        }
        if self.type_ahead.1.elapsed() > Duration::from_millis(900) {
            self.type_ahead.0.clear();
        }
        self.type_ahead.0.push_str(&ch.to_lowercase());
        self.type_ahead.1 = Instant::now();
        let prefix = self.type_ahead.0.clone();
        if let Some(pos) = self.shown.iter().position(|&ix| self.entries[ix].name.to_lowercase().starts_with(&prefix)) {
            self.set_cursor(pos, false, false, cx);
        }
        cx.stop_propagation();
    }
}

/// What every row needs to draw itself, shared across the rows of one frame.
struct RowCtx {
    pane: WeakEntity<Pane>,
    entries: Rc<Vec<Entry>>,
    shown: Rc<Vec<usize>>,
    selected: Rc<HashSet<PathBuf>>,
    cut: Rc<HashSet<PathBuf>>,
    starred: Rc<HashSet<PathBuf>>,
    tags: crate::tags::Tags,
    cursor: Option<usize>,
    focused: bool,
    colors: IconColors,
    now: SystemTime,
    scale: f32,
    remote: bool,
    remote_thumbs: bool,
    thumb_limit: u64,
    fg: Hsla,
    muted: Hsla,
    hover: Hsla,
    active: Hsla,
    active_border: Hsla,
    drop: Hsla,
    location_column: bool,
    list_columns: ListColumns,
    trash: bool,
    accent: Hsla,
}

/// The list's columns beside Name and Size: those there's room for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ListColumns {
    /// Its width.
    location: Option<f32>,
    kind: bool,
    modified: bool,
}

impl ListColumns {
    /// Keeps Name readable in a narrow window: Location shrinks, then Type goes, then Modified. Name
    /// and Location share what's left over.
    fn fit(width: f32, icon: f32, location: bool, kind: bool) -> Self {
        const GAP: f32 = 12.;
        const LOCATION: (f32, f32) = (80., 220.);
        // The padding, icon, shortest Name, Size and star.
        let mut spare = width - 46. - icon - (GAP + 80.) - (GAP + 92.) - (GAP + 22.);
        let mut take = |wanted: bool, column: f32| {
            let fits = wanted && spare >= GAP + column;
            if fits {
                spare -= GAP + column;
            }
            fits
        };
        let location = take(location, LOCATION.0);
        let modified = take(true, 130.);
        let kind = take(kind, 150.);
        let location = location.then(|| (LOCATION.0 + spare.max(0.) / 2.).min(LOCATION.1));
        Self { location, kind, modified }
    }
}

impl RowCtx {
    /// A thumbnail when the file has (or can have) one, else its icon.
    fn picture(&self, e: &Entry, size: f32, cx: &mut App) -> AnyElement {
        let thumb = (!e.is_dir
            && (!self.remote || self.remote_thumbs)
            && e.size <= self.thumb_limit
            && crate::thumbs::supported(&e.mime))
        .then(|| {
            let class = crate::thumbs::Class::for_pixels(size * self.scale);
            crate::thumbs::get(cx, &e.path, &e.mime, e.modified, class, false)
        })
        .flatten();
        let base = match thumb {
            Some(image) => div()
                .size(px(size))
                .flex()
                .items_center()
                .justify_center()
                // The type's icon stands in while the thumbnail is decoded.
                .child({
                    let (kind, colors) = (e.kind, self.colors.clone());
                    img(image)
                        .max_w(px(size))
                        .max_h(px(size))
                        .object_fit(ObjectFit::Contain)
                        .rounded(px(3.))
                        .with_loading(move || img(icons::icon(kind, size, &colors)).size(px(size)).into_any_element())
                })
                .into_any_element(),
            None => img(icons::icon(e.kind, size, &self.colors)).size(px(size)).into_any_element(),
        };
        let badge = if e.is_symlink {
            Some(if e.broken { "unlink" } else { "link" })
        } else if !e.readable() && e.trash.is_none() {
            Some("lock")
        } else {
            None
        };
        let star = self.starred.contains(&e.path);
        if badge.is_none() && !star {
            return base;
        }
        let b = (size * 0.42).clamp(10., 22.);
        div()
            .relative()
            .size(px(size))
            .flex_none()
            .child(base)
            .when_some(badge, |el, name| {
                el.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .right_0()
                        .size(px(b))
                        .rounded_full()
                        .bg(self.fg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::empty()
                                .path(format!("icons/{name}.svg"))
                                .size(px(b * 0.62))
                                .text_color(rgb_hsla(&self.colors.background)),
                        ),
                )
            })
            .when(star && size >= 32., |el| {
                el.child(
                    div().absolute().top_0().right_0().child(
                        Icon::empty()
                            .path("icons/star-fill.svg")
                            .size(px(b * 0.8))
                            .text_color(rgb_hsla(&self.colors.yellow)),
                    ),
                )
            })
            .into_any_element()
    }

    /// A tile's dots, side by side, if its file has tags.
    fn tag_dots(&self, e: &Entry, size: f32) -> Option<Div> {
        let tags = self.tags.of(&e.path);
        (!tags.is_empty())
            .then(|| h_flex().flex_none().gap(px(2.)).children(tags.iter().map(|t| tag_dot(t, size, &self.colors))))
    }

    /// A list row's dots, stacked in the margin left of its icon: names stay in line, and the dots
    /// stay near them however wide the window is. Many dots overlap.
    fn tag_margin(&self, e: &Entry, row_height: f32) -> Option<Div> {
        let tags = self.tags.of(&e.path);
        let count = tags.iter().count();
        let size = match count {
            0 => return None,
            1 | 2 => 10.,
            _ => 8.,
        };
        let between = (count - 1) as f32;
        let step = ((row_height - 6. - size) / between.max(1.)).min(size + 2.);
        // Inside the row's one-pixel border.
        let top = (row_height - 2. - size - step * between) / 2.;
        Some(
            div().absolute().top_0().left(px(9. - size / 2.)).children(
                tags.iter()
                    .enumerate()
                    .map(|(ix, t)| tag_dot(t, size, &self.colors).absolute().top(px(top + step * ix as f32))),
            ),
        )
    }

    fn drag_value(&self, e: &Entry, icon: &Arc<Image>) -> DraggedFiles {
        let paths: Vec<Entry> = if self.selected.contains(&e.path) {
            self.shown
                .iter()
                .map(|&ix| &self.entries[ix])
                .filter(|x| self.selected.contains(&x.path))
                .cloned()
                .collect()
        } else {
            vec![e.clone()]
        };
        DraggedFiles {
            dirs: paths.iter().map(|p| p.is_dir).collect(),
            paths: paths.into_iter().map(|p| p.path).collect(),
            icon: icon.clone(),
        }
    }

    /// Mouse, drag and drop for a row or a tile.
    fn wire<E: InteractiveElement + StatefulInteractiveElement + Styled + 'static>(
        &self,
        el: E,
        pos: usize,
        e: &Entry,
    ) -> E {
        let pane = self.pane.clone();
        let (p1, p2, p3, p4, p5) = (pane.clone(), pane.clone(), pane.clone(), pane.clone(), pane);
        let icon = icons::icon(e.kind, 24., &self.colors);
        let value = self.drag_value(e, &icon);
        let mut el = el
            .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                let _ = p1.update(cx, |this, cx| this.press(pos, ev, window, cx));
            })
            .on_mouse_up(MouseButton::Left, move |ev, window, cx| {
                let _ = p2.update(cx, |this, cx| this.release(pos, ev, window, cx));
            })
            .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                let _ = p3.update(cx, |this, cx| this.press_right(pos, window, cx));
            })
            .on_mouse_down(MouseButton::Middle, {
                let path = e.path.clone();
                let is_dir = e.is_dir;
                move |_, _, cx| {
                    if is_dir {
                        let _ = p4.update(cx, |_, cx| cx.emit(PaneEvent::OpenInNewTab(path.clone())));
                    }
                }
            })
            .on_drag(value, |drag, _, _, cx| cx.new(|_| drag.clone()))
            .external_drag_payload(|drag: &DraggedFiles, _, _| {
                Some(ExternalDragPayload::Files(FileDragPaths::new(
                    drag.paths.iter().cloned().zip(drag.dirs.iter().copied()),
                )))
            });
        if e.is_dir && !self.trash {
            let drop = self.drop;
            let target = e.path.clone();
            let target2 = e.path.clone();
            let p6 = p5.clone();
            el = el
                .drag_over::<DraggedFiles>(move |style, _, _, _| style.bg(drop))
                .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop))
                .on_drop(move |drag: &DraggedFiles, window, cx| {
                    let paths = drag.paths.clone();
                    let dest = target.clone();
                    let _ = p5.update(cx, |this, cx| this.drop_paths(paths, dest, window, cx));
                    cx.stop_propagation();
                })
                .on_drop(move |drop: &ExternalPaths, window, cx| {
                    let paths = drop.paths().to_vec();
                    let dest = target2.clone();
                    let _ = p6.update(cx, |this, cx| this.drop_paths(paths, dest, window, cx));
                    cx.stop_propagation();
                });
        }
        el
    }

    fn list_row(&self, pos: usize, row_height: f32, icon: f32, cx: &mut App) -> AnyElement {
        let ix = self.shown[pos];
        let e = &self.entries[ix];
        let selected = self.selected.contains(&e.path);
        let is_cursor = self.focused && self.cursor == Some(pos);
        let faded = self.cut.contains(&e.path) || e.hidden;
        let picture = self.picture(e, icon, cx);
        let size_text =
            if e.is_dir { e.items.map(format_count).unwrap_or_else(|| "—".into()) } else { format_size(e.size) };
        let when = if self.trash { e.trash.as_ref().and_then(|t| t.deleted) } else { e.modified };
        let date_text = when.map(|t| format_date(t, self.now)).unwrap_or_default();
        let star = self.starred.contains(&e.path);
        let muted = self.muted;
        let pane = self.pane.clone();
        let path = e.path.clone();
        let row = h_flex()
            .id(("row", pos))
            .w_full()
            .h(px(row_height))
            .relative()
            .pl(px(18.))
            .pr_3()
            .gap_3()
            .rounded_md()
            .text_sm()
            .text_color(self.fg)
            .when(faded, |el| el.opacity(0.55))
            .when(selected, |el| el.bg(self.active))
            .when(!selected, |el| el.hover(|s| s.bg(self.hover)))
            .when(is_cursor, |el| el.border_1().border_color(self.active_border))
            .when(!is_cursor, |el| el.border_1().border_color(transparent_black()))
            .children(self.tag_margin(e, row_height))
            .child(picture)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(e.name.clone()))
                    .when(self.location_column && icon >= 32., |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(e.location.clone().unwrap_or_default()),
                        )
                    }),
            )
            .when_some(self.list_columns.location, |el, width| {
                el.child(
                    div()
                        .w(px(width))
                        .flex_none()
                        .text_color(muted)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis_start()
                        .child(e.location.clone().unwrap_or_default()),
                )
            })
            .child(div().w(px(92.)).flex_none().text_right().text_color(muted).child(size_text))
            .when(self.list_columns.kind, |el| {
                el.child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .text_color(muted)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(e.type_description()),
                )
            })
            .when(self.list_columns.modified, |el| {
                el.child(div().w(px(130.)).flex_none().text_color(muted).child(date_text))
            })
            .child(div().id(("star", pos)).w(px(22.)).flex_none().flex().justify_center().cursor_pointer().when(
                !self.trash,
                |el| {
                    el.child(
                        Icon::empty()
                            .path(if star { "icons/star-fill.svg" } else { "icons/star.svg" })
                            .small()
                            .text_color(if star {
                                rgb_hsla(&self.colors.yellow)
                            } else {
                                muted.opacity(if selected { 0.6 } else { 0.0 })
                            }),
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let path = path.clone();
                        let _ = pane.update(cx, |this, cx| {
                            let _ =
                                crate::places::set_starred(std::slice::from_ref(&path), !this.starred.contains(&path));
                            this.starred = Rc::new(crate::places::starred().into_iter().collect());
                            cx.notify();
                        });
                        cx.stop_propagation();
                    })
                },
            ));
        self.wire(row, pos, e).into_any_element()
    }

    fn tile(&self, pos: usize, icon: f32, cx: &mut App) -> AnyElement {
        let ix = self.shown[pos];
        let e = &self.entries[ix];
        let selected = self.selected.contains(&e.path);
        let is_cursor = self.focused && self.cursor == Some(pos);
        let faded = self.cut.contains(&e.path) || e.hidden;
        let (w, h) = Pane::tile_size(icon);
        let picture = self.picture(e, icon, cx);
        let accent = self.accent;
        let tile = v_flex()
            .id(("tile", pos))
            .w(px(w))
            .h(px(h))
            .flex_none()
            .items_center()
            .gap_1()
            .pt_1()
            .px_1()
            .rounded_lg()
            .when(faded, |el| el.opacity(0.55))
            .when(!selected, |el| el.hover(|s| s.bg(self.hover)))
            .when(is_cursor, |el| el.border_1().border_color(self.active_border))
            .when(!is_cursor, |el| el.border_1().border_color(transparent_black()))
            .child(div().relative().size(px(icon)).flex().items_center().justify_center().child(picture).children(
                self.tag_dots(e, 9.).map(|dots| {
                    // On a pill, so the dots show on any picture.
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .p(px(3.))
                        .rounded_full()
                        .bg(rgb_hsla(&self.colors.background).opacity(0.8))
                        .child(dots)
                }),
            ))
            .child(
                div()
                    .max_w_full()
                    .px_1()
                    .rounded_md()
                    .text_sm()
                    .text_center()
                    .line_clamp(2)
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(self.fg)
                    .when(selected, |el| el.bg(accent).text_color(rgb_hsla(&readable(&self.colors.accent))))
                    .child(e.name.clone()),
            );
        self.wire(tile, pos, e).into_any_element()
    }
}

/// What a list of files from all over shows: each with the folder it's in.
fn gathered(paths: Vec<PathBuf>) -> Vec<Entry> {
    let entry = |path: PathBuf| {
        let mut e = listing::entry(&path)?;
        e.location = path.parent().map(|p| crate::util::display_path(p).into());
        e.hidden = false;
        Some(e)
    };
    paths.into_iter().filter_map(entry).collect()
}

/// A tag's dot, in the theme's colour for it.
pub fn tag_dot(tag: crate::tags::Tag, size: f32, colors: &IconColors) -> Div {
    div().size(px(size)).flex_none().rounded_full().bg(rgb_hsla(tag.color(colors)))
}

fn rgb_hsla(hex: &str) -> Hsla {
    let h = hex.trim_start_matches('#');
    let v = u32::from_str_radix(h.get(..6).unwrap_or("888888"), 16).unwrap_or(0x888888);
    rgb(v).into()
}

/// Black or white, whichever reads better on `hex`.
fn readable(hex: &str) -> String {
    let h = hex.trim_start_matches('#');
    let p = |i: usize| u8::from_str_radix(h.get(i..i + 2).unwrap_or("80"), 16).unwrap_or(128) as f64 / 255.0;
    let lum = 0.2126 * p(0) + 0.7152 * p(2) + 0.0722 * p(4);
    if lum > 0.55 { "#111111".into() } else { "#ffffff".into() }
}

// ---------- drawing ----------
impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = cx.global::<Settings>().clone();
        self.sync_view(&settings);
        self.sync_quick_look(window, cx);
        let theme = cx.theme();
        let (bg, fg, muted, border) = (theme.background, theme.foreground, theme.muted_foreground, theme.border);
        let colors = cx.try_global::<IconColors>().cloned().unwrap_or_default();

        let root = div()
            .id("pane")
            .relative()
            .key_context(VIEW)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(bg)
            .on_action(cx.listener(|this, _: &Open, w, cx| this.open_selected(false, w, cx)))
            .on_action(cx.listener(|this, _: &OpenInNewTab, w, cx| this.open_selected(true, w, cx)))
            .on_action(cx.listener(|this, _: &Rename, w, cx| this.rename_selected(w, cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(false, cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.copy(true, cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(None, cx)))
            .on_action(cx.listener(|this, _: &PasteInto, _, cx| {
                let into = match this.selection().as_slice() {
                    [one] if one.is_dir => Some(one.path.clone()),
                    _ => None,
                };
                this.paste(into, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &InvertSelection, _, cx| this.invert_selection(cx)))
            .on_action(cx.listener(|this, _: &Trash, _, cx| this.trash_selected(cx)))
            .on_action(cx.listener(|this, _: &DeletePermanently, w, cx| this.delete_selected(w, cx)))
            .on_action(cx.listener(|this, _: &Properties, w, cx| this.properties(w, cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(cx)))
            .on_action(cx.listener(|this, _: &CreateLink, _, cx| this.create_link(cx)))
            .on_action(cx.listener(|this, _: &Duplicate, _, cx| this.duplicate(cx)))
            .on_action(cx.listener(|this, _: &Compress, w, cx| this.compress(w, cx)))
            .on_action(cx.listener(|this, _: &Extract, _, cx| this.extract(None, cx)))
            .on_action(cx.listener(|this, _: &ToggleStar, _, cx| this.toggle_star(cx)))
            .on_action(cx.listener(|this, _: &Tag1, _, cx| this.toggle_tag(crate::tags::Tag::ALL[0], cx)))
            .on_action(cx.listener(|this, _: &Tag2, _, cx| this.toggle_tag(crate::tags::Tag::ALL[1], cx)))
            .on_action(cx.listener(|this, _: &Tag3, _, cx| this.toggle_tag(crate::tags::Tag::ALL[2], cx)))
            .on_action(cx.listener(|this, _: &Tag4, _, cx| this.toggle_tag(crate::tags::Tag::ALL[3], cx)))
            .on_action(cx.listener(|this, _: &Tag5, _, cx| this.toggle_tag(crate::tags::Tag::ALL[4], cx)))
            .on_action(cx.listener(|this, _: &Tag6, _, cx| this.toggle_tag(crate::tags::Tag::ALL[5], cx)))
            .on_action(cx.listener(|this, _: &Tag7, _, cx| this.toggle_tag(crate::tags::Tag::ALL[6], cx)))
            .on_action(cx.listener(|this, _: &OpenWith, w, cx| {
                let entries = this.selection();
                if !entries.is_empty() {
                    crate::dialogs::open_with(entries, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.quick_look.is_some() {
                    this.close_quick_look(cx);
                } else if this.search.is_some() {
                    this.close_search(cx);
                } else if this.picker.is_some() {
                    cx.emit(PaneEvent::Dismiss);
                } else {
                    this.clear_selection(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| {
                let d = if this.is_grid_now() { -(this.columns() as isize) } else { -1 };
                this.step(d, false, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| {
                let d = if this.is_grid_now() { this.columns() as isize } else { 1 };
                this.step(d, false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| {
                let d = if this.is_grid_now() { -(this.columns() as isize) } else { -1 };
                this.step(d, true, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| {
                let d = if this.is_grid_now() { this.columns() as isize } else { 1 };
                this.step(d, true, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                if this.is_grid_now() {
                    this.step(-1, false, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &MoveRight, _, cx| {
                if this.is_grid_now() {
                    this.step(1, false, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| {
                if this.is_grid_now() {
                    this.step(-1, true, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| {
                if this.is_grid_now() {
                    this.step(1, true, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &First, _, cx| this.step(-(this.shown.len() as isize), false, cx)))
            .on_action(cx.listener(|this, _: &Last, _, cx| this.step(this.shown.len() as isize, false, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.step(-(this.shown.len() as isize), true, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.step(this.shown.len() as isize, true, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                let rows = this.page_rows();
                let d = if this.is_grid_now() { rows * this.columns() } else { rows };
                this.step(-(d as isize), false, cx)
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                let rows = this.page_rows();
                let d = if this.is_grid_now() { rows * this.columns() } else { rows };
                this.step(d as isize, false, cx)
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| this.key_down(ev, w, cx)));

        if self.location == Location::Other {
            return root.child(self.render_other(window, cx)).into_any_element();
        }
        if let Location::Server(uri) = self.location.clone() {
            return root.child(self.render_server(&uri, cx)).into_any_element();
        }

        let trash = self.location == Location::Trash;
        let location_column = self.search.is_some()
            || matches!(self.location, Location::Recent | Location::Starred | Location::Tag(_) | Location::Trash);
        let grid = settings.view == ViewMode::Grid;
        let icon = if grid { settings.grid_icon } else { settings.list_icon };
        let row_height = (icon + 12.).max(32.);
        let list_columns =
            ListColumns::fit(self.size.get().0, icon, location_column && icon < 32., settings.show_type_column);
        let focused = self.focus.contains_focused(window, cx) || self.focus.is_focused(window);
        let theme = cx.theme();
        let drop = theme.drop_target;
        let ctx = Rc::new(RowCtx {
            pane: cx.entity().downgrade(),
            entries: self.entries.clone(),
            shown: self.shown.clone(),
            selected: Rc::new(self.selected.clone()),
            cut: Rc::new(cx.try_global::<CutPaths>().map(|c| c.0.clone()).unwrap_or_default()),
            starred: self.starred.clone(),
            tags: crate::tags::current(cx),
            cursor: self.cursor,
            focused,
            colors: colors.clone(),
            now: SystemTime::now(),
            scale: window.scale_factor(),
            remote: self.remote,
            remote_thumbs: settings.remote_thumbnails,
            thumb_limit: settings.thumbnail_limit_mb * 1_000_000,
            fg,
            muted,
            hover: theme.list_hover,
            active: theme.list_active,
            active_border: theme.list_active_border,
            drop: theme.drop_target,
            location_column,
            list_columns,
            trash,
            accent: theme.primary,
        });

        let count = self.shown.len();
        let columns = self.columns();
        let body: AnyElement = if count == 0 {
            self.render_empty(&colors, muted, fg).into_any_element()
        } else if grid {
            let rows = count.div_ceil(columns);
            let ctx = ctx.clone();
            uniform_list("grid", rows, move |range, _, cx| {
                range
                    .map(|row| {
                        let start = row * columns;
                        let end = (start + columns).min(count);
                        h_flex()
                            .w_full()
                            .px_2()
                            .pt_2()
                            .gap_2()
                            .children((start..end).map(|pos| ctx.tile(pos, icon, cx)))
                    })
                    .collect()
            })
            .track_scroll(&self.scroll)
            .flex_1()
            .into_any_element()
        } else {
            let ctx = ctx.clone();
            uniform_list("list", count, move |range, _, cx| {
                range.map(|pos| div().px_2().child(ctx.list_row(pos, row_height, icon, cx))).collect()
            })
            .track_scroll(&self.scroll)
            .flex_1()
            .into_any_element()
        };

        let size_cell = self.size.clone();
        let header =
            (!grid && count > 0).then(|| self.render_header(&settings, list_columns, trash, muted, border, cx));
        let banner = self.render_banner(muted, border, cx);
        let status = self.render_status(cx);
        let band = self.render_band(cx);
        let quick_look = self.render_quick_look(&colors, window, cx);
        let dir = self.dir();
        let (dir1, dir2) = (dir.clone(), dir.clone());
        let weak = cx.entity().downgrade();

        root.child(banner)
            .children(header)
            .child(
                div()
                    .id("files")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, w, cx| this.press_background(Some(ev.position), w, cx)),
                    )
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _, w, cx| this.press_background(None, w, cx)))
                    .when(dir.is_some(), |el| {
                        el.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop.opacity(0.4)))
                            .on_drop(cx.listener(move |this, drag: &DraggedFiles, w, cx| {
                                if let Some(dest) = dir1.clone() {
                                    this.drop_paths(drag.paths.clone(), dest, w, cx);
                                }
                            }))
                            .on_drop(cx.listener(move |this, drop: &ExternalPaths, w, cx| {
                                if let Some(dest) = dir2.clone() {
                                    this.drop_paths(drop.paths().to_vec(), dest, w, cx);
                                }
                            }))
                    })
                    .child(body)
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                let now = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                                let before = size_cell.get();
                                if (now.0 - before.0).abs() > 1. || (now.1 - before.1).abs() > 1. {
                                    size_cell.set(now);
                                    window.refresh();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(band)
                    .children(status)
                    .context_menu(move |menu, window, cx| file_menu(weak.clone(), menu, window, cx)),
            )
            .children(quick_look)
            .into_any_element()
    }
}

impl Pane {
    fn page_rows(&self) -> usize {
        let icon =
            if self.is_grid_now() { Self::tile_size(self.grid_icon).1 + 8. } else { (self.list_icon + 12.).max(32.) };
        ((self.size.get().1 / icon).floor() as usize).max(1)
    }

    fn render_header(
        &self,
        settings: &Settings,
        columns: ListColumns,
        trash: bool,
        muted: Hsla,
        border: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sort = settings.sort;
        let desc = settings.sort_descending;
        let head = |id: &'static str, label: &'static str, key: Option<SortKey>| {
            let arrow = key
                .filter(|k| *k == sort)
                .map(|_| if desc { "icons/chevron-down.svg" } else { "icons/chevron-up.svg" });
            h_flex()
                .id(id)
                .gap_1()
                .cursor_pointer()
                .child(label)
                .when_some(arrow, |el, a| el.child(Icon::empty().path(a).xsmall()))
                .when_some(key, |el, key| el.on_click(move |_, _, cx| Pane::sort_by(key, cx)))
        };
        let icon = settings.list_icon;
        h_flex()
            .flex_none()
            .h(px(30.))
            .pl(px(26.))
            .pr_5()
            .gap_3()
            .text_xs()
            .text_color(muted)
            .border_b_1()
            .border_color(border)
            .child(div().w(px(icon)).flex_none())
            .child(div().flex_1().min_w_0().child(head("h-name", "Name", Some(SortKey::Name))))
            .when_some(columns.location, |el, width| {
                el.child(div().w(px(width)).flex_none().child(head(
                    "h-loc",
                    if trash { "Original Location" } else { "Location" },
                    None,
                )))
            })
            .child(div().w(px(92.)).flex_none().flex().justify_end().child(head("h-size", "Size", Some(SortKey::Size))))
            .when(columns.kind, |el| {
                el.child(div().w(px(150.)).flex_none().child(head("h-type", "Type", Some(SortKey::Type))))
            })
            .when(columns.modified, |el| {
                el.child(div().w(px(130.)).flex_none().child(head(
                    "h-mod",
                    if trash { "Deleted" } else { "Modified" },
                    Some(SortKey::Modified),
                )))
            })
            .child(div().w(px(22.)).flex_none())
            .into_any_element()
            .into_element()
            .pipe(|e| {
                let _ = cx;
                e
            })
            .into_any_element()
    }

    /// The bar over the trash and Recent, with their own buttons.
    fn render_banner(&self, muted: Hsla, border: Hsla, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        match &self.location {
            Location::Trash if !self.entries.is_empty() => h_flex()
                .flex_none()
                .h(px(40.))
                .px_4()
                .gap_2()
                .border_b_1()
                .border_color(border)
                .text_sm()
                .text_color(muted)
                .child(div().flex_1().child("Items in the trash are kept until you empty it."))
                .child(
                    Button::new("restore")
                        .small()
                        .ghost()
                        .label("Restore")
                        .disabled(self.selected.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.restore_selected(cx))),
                )
                .child(
                    Button::new("empty")
                        .small()
                        .danger()
                        .label("Empty Trash…")
                        .on_click(|_, w, cx| Pane::empty_trash(w, cx)),
                )
                .into_any_element(),
            Location::Recent if !self.entries.is_empty() => h_flex()
                .flex_none()
                .h(px(40.))
                .px_4()
                .border_b_1()
                .border_color(border)
                .text_sm()
                .text_color(muted)
                .child(div().flex_1().child("Files opened recently, in any app."))
                .child(Button::new("clear-recent").small().ghost().label("Clear History").on_click(cx.listener(
                    |this, _, _, cx| {
                        crate::places::clear_recent();
                        this.reload(cx);
                    },
                )))
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }

    fn render_empty(&self, colors: &IconColors, muted: Hsla, fg: Hsla) -> impl IntoElement {
        let (icon, title, body): (IconKind, String, String) =
            if self.loading || self.search.as_ref().is_some_and(|s| s.busy) {
                (IconKind::Folder(crate::icons::FolderGlyph::Plain), "Loading…".into(), String::new())
            } else if let Some(e) = &self.error {
                (IconKind::Folder(crate::icons::FolderGlyph::Plain), "Couldn't open this folder".into(), e.clone())
            } else if self.search.as_ref().is_some_and(|s| !s.query.is_empty()) {
                (
                    IconKind::File(crate::icons::FileKind::Generic),
                    "No Results Found".into(),
                    "Try a different search.".into(),
                )
            } else {
                match &self.location {
                    Location::Trash => {
                        (IconKind::File(crate::icons::FileKind::Generic), "Trash is Empty".into(), String::new())
                    }
                    Location::Starred => (
                        IconKind::File(crate::icons::FileKind::Generic),
                        "No Starred Files".into(),
                        "Star files and folders from their menu to find them here.".into(),
                    ),
                    Location::Tag(tag) => (
                        IconKind::File(crate::icons::FileKind::Generic),
                        format!("Nothing Tagged {}", tag.name()),
                        "Tag files and folders from their menu to find them here.".into(),
                    ),
                    Location::Recent => {
                        (IconKind::File(crate::icons::FileKind::Generic), "No Recent Files".into(), String::new())
                    }
                    // A dialog leaves out what the app didn't ask for.
                    _ if self.picker.is_some() && !self.entries.is_empty() => (
                        IconKind::Folder(crate::icons::FolderGlyph::Plain),
                        "Nothing to Pick Here".into(),
                        match self.picker.as_ref().and_then(|p| p.filter.as_ref()) {
                            Some(filter) => format!("Only {} are shown.", filter.name()),
                            None => String::new(),
                        },
                    ),
                    _ => (IconKind::Folder(crate::icons::FolderGlyph::Plain), "Folder is Empty".into(), String::new()),
                }
            };
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .child(img(icons::icon(icon, 96., colors)).size(px(96.)).opacity(0.55))
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(fg).child(title))
            .when(!body.is_empty(), |el| {
                el.child(div().text_sm().text_color(muted).max_w(px(420.)).text_center().child(body))
            })
    }

    /// A pill in the corner saying what's selected.
    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let selection = self.selection();
        let text = match selection.as_slice() {
            [] if self.search.as_ref().is_some_and(|s| s.busy) => "Searching…".to_string(),
            [] => return None,
            [one] if one.is_dir => {
                format!("“{}” selected ({})", one.name, one.items.map(format_count).unwrap_or_else(|| "folder".into()))
            }
            [one] => format!("“{}” selected ({})", one.name, format_size(one.size)),
            many => {
                let dirs = many.iter().filter(|e| e.is_dir).count();
                let bytes: u64 = many.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
                match dirs {
                    0 => format!("{} items selected ({})", many.len(), format_size(bytes)),
                    d if d == many.len() => format!("{d} folders selected"),
                    d => {
                        let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
                        let (dirs, files) = (count(d, "folder"), count(many.len() - d, "file"));
                        format!("{dirs} and {files} selected ({})", format_size(bytes))
                    }
                }
            }
        };
        Some(
            div()
                .absolute()
                .bottom(px(10.))
                .right(px(14.))
                .px_3()
                .py_1()
                .rounded_lg()
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .shadow_md()
                .text_xs()
                .text_color(theme.foreground)
                .child(text)
                .into_any_element(),
        )
    }

    /// Other Locations: this computer, drives, the network, and Connect to Server.
    fn render_other(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        use gpui_kit::component::input::Input;
        let _ = window;
        let theme = cx.theme();
        let (fg, muted, border, hover) = (theme.foreground, theme.muted_foreground, theme.border, theme.list_hover);
        let devices = crate::devices::entity(cx).read(cx).list.clone();
        // Icon, name, details, where it's mounted, the device's id, and the device.
        type Row = (String, String, String, Option<PathBuf>, Option<String>, Option<crate::devices::Device>);
        let mut rows: Vec<Row> = Vec::new();
        let root_space = crate::devices::space(Path::new("/"));
        rows.push((
            "hard-drive".into(),
            "Computer".into(),
            root_space
                .map(|(free, total)| format!("{} free of {}", format_size(free), format_size(total)))
                .unwrap_or_else(|| "/".into()),
            Some(PathBuf::from("/")),
            None,
            None,
        ));
        for d in &devices {
            let info = match &d.mount {
                Some(m) => crate::devices::space(m)
                    .filter(|(_, t)| *t > 0)
                    .map(|(free, total)| format!("{} free of {}", format_size(free), format_size(total)))
                    .unwrap_or_else(|| crate::util::display_path(m)),
                None => "Not mounted".into(),
            };
            rows.push((
                d.kind.lucide().into(),
                d.name.clone(),
                info,
                d.mount.clone(),
                Some(d.id.clone()),
                Some(d.clone()),
            ));
        }
        let servers = crate::recent_servers::list();
        let weak = cx.entity().downgrade();
        let section = |title: &str| {
            div()
                .pt_4()
                .pb_1()
                .px_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(title.to_string())
        };
        v_flex()
            .id("other")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .gap_1()
            .child(section("On This Computer and Attached"))
            .children(rows.into_iter().enumerate().map(|(ix, (icon, name, info, path, id, device))| {
                let weak = weak.clone();
                let action = device.as_ref().and_then(|d| {
                    let id = d.id.clone();
                    if d.can_eject || d.can_unmount {
                        let eject = d.can_eject;
                        Some(
                            Button::new(("unmount", ix))
                                .small()
                                .ghost()
                                .icon(Icon::empty().path(if eject { "icons/eject.svg" } else { "icons/circle-x.svg" }))
                                .tooltip(if eject { "Eject" } else { "Unmount" })
                                .on_click(move |_, _, cx| {
                                    let rx = crate::devices::entity(cx).read(cx).unmount(&id, eject);
                                    cx.spawn(async move |_| {
                                        let _ = rx.recv().await;
                                    })
                                    .detach();
                                })
                                .into_any_element(),
                        )
                    } else if d.can_mount {
                        Some(Button::new(("mount", ix)).small().outline().label("Mount").into_any_element())
                    } else {
                        None
                    }
                });
                h_flex()
                    .id(("place", ix))
                    .h(px(52.))
                    .flex_none()
                    .px_3()
                    .gap_3()
                    .rounded_lg()
                    .hover(|s| s.bg(hover))
                    .cursor_pointer()
                    .child(Icon::empty().path(format!("icons/{icon}.svg")).size(px(26.)).text_color(fg))
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().text_sm().text_color(fg).child(name))
                            .child(div().text_xs().text_color(muted).child(info)),
                    )
                    .children(action)
                    .on_click(move |_, window, cx| {
                        let path = path.clone();
                        let id = id.clone();
                        let _ = weak.update(cx, |this, cx| match (path, id) {
                            (Some(p), _) => this.navigate(Location::Dir(p), window, cx),
                            (None, Some(id)) => this.open_device(id, window, cx),
                            _ => {}
                        });
                    })
            }))
            .child(section("On the Network"))
            .children(self.network.found.iter().enumerate().map(|(ix, found)| {
                self.render_found(ix, "server", found, crate::network::describe(&found.uri), cx)
            }))
            .when(self.network.found.is_empty(), |el| {
                let text = match (&self.network.error, self.network.busy) {
                    (_, true) => "Looking for computers…".to_string(),
                    (Some(e), false) => format!("Couldn't look for computers: {e}"),
                    (None, false) => "No computers found. You can still connect by address below.".to_string(),
                };
                el.child(div().px_3().py_2().text_sm().text_color(muted).child(text))
            })
            .children(crate::network::missing_backends().into_iter().map(|(package, finds)| {
                div().px_3().text_xs().text_color(muted).child(format!("Install {package} to find {finds}."))
            }))
            .child(section("Connect to Server"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.connect_input)))
                    .child(Button::new("connect").primary().label("Connect").on_click(cx.listener(|this, _, w, cx| {
                        let uri = this.connect_input.read(cx).value().trim().to_string();
                        if !uri.is_empty() {
                            this.connect(uri, w, cx);
                        }
                    }))),
            )
            .child(div().text_xs().text_color(muted).px_1().child(
                "smb://server/share  ·  sftp://user@host/folder  ·  ftp://host  ·  dav://host/path  ·  nfs://host/export",
            ))
            .when(!servers.is_empty(), |el| {
                el.child(section("Recent Servers")).children(servers.into_iter().enumerate().map(|(ix, uri)| {
                    let weak = weak.clone();
                    let u = uri.clone();
                    h_flex()
                        .id(("server", ix))
                        .h(px(36.))
                    .flex_none()
                        .px_3()
                        .gap_3()
                        .rounded_lg()
                        .hover(|s| s.bg(hover))
                        .cursor_pointer()
                        .text_sm()
                        .text_color(fg)
                        .child(Icon::empty().path("icons/server.svg").small())
                        .child(uri)
                        .on_click(move |_, window, cx| {
                            let uri = u.clone();
                            let _ = weak.update(cx, |this, cx| this.connect(uri, window, cx));
                        })
                }))
            })
            .child(div().h(px(1.)).bg(border).my_4())
            .into_any_element()
    }

    /// A computer or a share, which connects when clicked.
    fn render_found(
        &self,
        ix: usize,
        icon: &str,
        found: &crate::network::Found,
        info: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (fg, muted, hover) = (theme.foreground, theme.muted_foreground, theme.list_hover);
        let info = if self.connecting.as_ref() == Some(&found.uri) { "Connecting…".to_string() } else { info };
        let uri = found.uri.clone();
        h_flex()
            .id(("found", ix))
            .h(px(52.))
            .flex_none()
            .px_3()
            .gap_3()
            .rounded_lg()
            .hover(|s| s.bg(hover))
            .cursor_pointer()
            .child(Icon::empty().path(format!("icons/{icon}.svg")).size(px(26.)).text_color(fg))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().text_color(fg).truncate().child(found.name.clone()))
                    .child(div().text_xs().text_color(muted).truncate().child(info)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.connecting.as_ref() != Some(&uri) {
                    this.connect(uri.clone(), window, cx);
                }
            }))
            .into_any_element()
    }

    /// A server's shares.
    fn render_server(&mut self, uri: &str, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::button::Button;
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let name = crate::network::server_name(uri);
        let listing = &self.network;
        let message = |title: String, body: Option<String>| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Icon::empty().path("icons/server.svg").size(px(64.)).text_color(muted))
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(fg).child(title))
                .children(body.map(|b| div().text_sm().text_color(muted).max_w(px(420.)).text_center().child(b)))
        };
        if listing.busy {
            return message(format!("Connecting to {name}…"), None).into_any_element();
        }
        if let Some(e) = &listing.error {
            let (title, body) = match e.as_str() {
                "Cancelled" => ("Not Connected".to_string(), None),
                e => (format!("Couldn't connect to {name}"), Some(e.to_string())),
            };
            return message(title, body)
                .child(
                    Button::new("retry")
                        .outline()
                        .label("Try Again")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .into_any_element();
        }
        if listing.found.is_empty() {
            return message("No Shared Folders".into(), Some(format!("{name} isn't sharing any folders with you.")))
                .into_any_element();
        }
        v_flex()
            .id("shares")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .gap_1()
            .child(
                div()
                    .pb_1()
                    .px_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(format!("Shared by {name}")),
            )
            .children(
                listing
                    .found
                    .iter()
                    .enumerate()
                    .map(|(ix, found)| self.render_found(ix, "folder", found, found.uri.clone(), cx)),
            )
            .into_any_element()
    }
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}

impl<T> Pipe for T {}

/// What a menu entry does to the pane.
type OnPane = Rc<dyn Fn(&mut Pane, &mut Window, &mut Context<Pane>)>;

/// The Tags submenu: a check on those the whole selection has.
fn tags_menu(
    menu: PopupMenu,
    selection: &[Entry],
    pane: WeakEntity<Pane>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let tags = crate::tags::current(cx);
    let sets: Vec<crate::tags::TagSet> = selection.iter().map(|e| tags.of(&e.path)).collect();
    menu.submenu("Tags", window, cx, move |mut m, _, _| {
        for (ix, tag) in crate::tags::Tag::ALL.into_iter().enumerate() {
            let pane = pane.clone();
            let item = PopupMenuItem::element(move |_, cx| {
                h_flex()
                    .flex_1()
                    .gap_2()
                    .child(tag_dot(tag, 11., cx.global::<IconColors>()))
                    .child(div().flex_1().child(tag.name()))
                    .child(
                        div().pl_6().text_xs().text_color(cx.theme().muted_foreground).child(format!("Alt+{}", ix + 1)),
                    )
            });
            m = m.item(item.checked(sets.iter().all(|s| s.has(tag))).on_click(move |_, _, cx| {
                let _ = pane.update(cx, |p, cx| p.toggle_tag(tag, cx));
            }));
        }
        if sets.iter().any(|s| !s.is_empty()) {
            let pane = pane.clone();
            m = m.separator().item(PopupMenuItem::new("Remove All Tags").on_click(move |_, _, cx| {
                let _ = pane.update(cx, |p, cx| p.clear_tags(cx));
            }));
        }
        m
    })
}

/// The right-click menu: for the selection, or for the folder when nothing is selected.
fn file_menu(pane: WeakEntity<Pane>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let Some(this) = pane.upgrade() else { return menu };
    let (selection, location, focus, starred, dir) = {
        let p = this.read(cx);
        (p.selection(), p.location.clone(), p.focus.clone(), p.starred.clone(), p.dir())
    };
    let settings = cx.global::<Settings>().clone();
    let menu = menu.action_context(focus);
    let act = |label: &str, action: Box<dyn Action>| PopupMenuItem::new(label.to_string()).action(action);
    let on = move |label: &str, f: OnPane| {
        let pane = pane.clone();
        PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
            let f = f.clone();
            let _ = pane.update(cx, |p, cx| f(p, window, cx));
        })
    };

    if location == Location::Trash {
        if selection.is_empty() {
            return menu.item(PopupMenuItem::new("Empty Trash…").on_click(|_, w, cx| Pane::empty_trash(w, cx)));
        }
        return menu
            .item(on("Quick Look", Rc::new(|p, w, cx| p.toggle_quick_look(w, cx))))
            .item(on("Restore From Trash", Rc::new(|p, _, cx| p.restore_selected(cx))))
            .separator()
            .item(act("Delete Permanently…", Box::new(DeletePermanently)))
            .separator()
            .item(act("Properties", Box::new(Properties)));
    }

    if this.read(cx).picker.is_some() {
        if selection.is_empty() {
            return menu
                .item(act("New Folder…", Box::new(NewFolder)))
                .separator()
                .item(act("Show Hidden Files", Box::new(ToggleHidden)).checked(settings.show_hidden))
                .item(act("List View", Box::new(ListView)).checked(settings.view == ViewMode::List))
                .item(act("Grid View", Box::new(GridView)).checked(settings.view == ViewMode::Grid));
        }
        return menu
            .item(on("Quick Look", Rc::new(|p, w, cx| p.toggle_quick_look(w, cx))))
            .separator()
            .item(act("Rename…", Box::new(Rename)))
            .item(act("Copy Path", Box::new(CopyPath)))
            .separator()
            .item(act("Properties", Box::new(Properties)));
    }

    if selection.is_empty() {
        let Some(dir) = dir else {
            if location == Location::Recent {
                return menu.item(on(
                    "Clear Recent History",
                    Rc::new(|p, _, cx| {
                        crate::places::clear_recent();
                        p.reload(cx);
                    }),
                ));
            }
            return menu;
        };
        let templates = templates();
        let bookmarked = crate::places::is_bookmarked(&dir);
        let mut menu = menu
            .item(act("New Folder…", Box::new(NewFolder)))
            .submenu("New Document", window, cx, {
                let on = on.clone();
                move |mut m, _, _| {
                    m = m.item(act("Empty File…", Box::new(NewFile)));
                    if !templates.is_empty() {
                        m = m.separator();
                    }
                    for t in templates.iter() {
                        let label = crate::util::split_extension(
                            &t.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        )
                        .0
                        .to_string();
                        let t2 = t.clone();
                        m = m.item(on(&label, Rc::new(move |p, w, cx| p.new_item(false, Some(t2.clone()), w, cx))));
                    }
                    m
                }
            })
            .separator()
            .item(act("Paste", Box::new(Paste)))
            .item(act("Select All", Box::new(SelectAll)))
            .separator()
            .item(act("Open in Terminal", Box::new(OpenTerminal)))
            .item(on(
                if bookmarked { "Remove Bookmark" } else { "Add to Bookmarks" },
                Rc::new(move |_, _, cx| {
                    let dir = dir.clone();
                    let _ = if crate::places::is_bookmarked(&dir) {
                        crate::places::remove_bookmark(&crate::util::file_uri(&dir))
                    } else {
                        crate::places::add_bookmark(&dir)
                    };
                    cx.refresh_windows();
                }),
            ))
            .separator()
            .item(act("Show Hidden Files", Box::new(ToggleHidden)).checked(settings.show_hidden))
            .submenu("Sort By", window, cx, move |mut m, _, _| {
                for key in SortKey::ALL {
                    m = m.item(PopupMenuItem::new(key.label()).checked(settings.sort == key).on_click(
                        move |_, _, cx| {
                            crate::settings::update(cx, |s| s.sort = key);
                        },
                    ));
                }
                m.separator()
                    .item(PopupMenuItem::new("Descending").checked(settings.sort_descending).on_click(|_, _, cx| {
                        crate::settings::update(cx, |s| s.sort_descending = !s.sort_descending);
                    }))
                    .item(PopupMenuItem::new("Folders First").checked(settings.folders_first).on_click(|_, _, cx| {
                        crate::settings::update(cx, |s| s.folders_first = !s.folders_first);
                    }))
            })
            .item(act("List View", Box::new(ListView)).checked(settings.view == ViewMode::List))
            .item(act("Grid View", Box::new(GridView)).checked(settings.view == ViewMode::Grid));
        menu = menu.separator().item(act("Properties", Box::new(Properties)));
        return menu;
    }

    let one = selection.len() == 1;
    let all_dirs = selection.iter().all(|e| e.is_dir);
    let any_dir = selection.iter().any(|e| e.is_dir);
    let first = selection[0].clone();
    let images = one && is_image(&first);
    let archives = selection.iter().any(is_archive);
    let all_starred = selection.iter().all(|e| starred.contains(&e.path));
    let in_dir = location.is_dir();

    let mut menu = menu.item(act("Open", Box::new(Open)));
    menu = menu.item(on("Quick Look", Rc::new(|p, w, cx| p.toggle_quick_look(w, cx))));
    if all_dirs {
        menu = menu.item(act("Open in New Tab", Box::new(OpenInNewTab))).item(on(
            "Open in New Window",
            Rc::new(|p, _, cx| {
                for e in p.selection().into_iter().filter(|e| e.is_dir) {
                    cx.emit(PaneEvent::OpenInNewWindow(e.path));
                }
            }),
        ));
    }
    if !all_dirs {
        let mime = first.mime.to_string();
        let apps: Vec<crate::apps::AppChoice> =
            crate::apps::apps_for(&mime).into_iter().filter(|a| a.recommended).take(8).collect();
        menu = menu.submenu("Open With", window, cx, {
            let on = on.clone();
            move |mut m, _, _| {
                for app in apps.iter().cloned() {
                    let id = app.id.clone();
                    let label = if app.is_default { format!("{} (default)", app.name) } else { app.name.clone() };
                    m = m.item(on(
                        &label,
                        Rc::new(move |p, _, cx| {
                            if let Err(e) = crate::apps::open_with(&id, &p.selected_paths()) {
                                cx.emit(PaneEvent::Notice(e));
                            }
                        }),
                    ));
                }
                m.separator().item(act("Other Application…", Box::new(OpenWith)))
            }
        });
    }
    if matches!(location, Location::Recent | Location::Starred | Location::Tag(_)) || self_is_search(&this, cx) {
        menu = menu.item(on(
            "Open Item Location",
            Rc::new(|p, w, cx| {
                if let Some(e) = p.selection().into_iter().next() {
                    let dir = e.path.parent().map(Path::to_path_buf).unwrap_or_else(crate::util::home_dir);
                    p.reveal(dir, Some(e.path), w, cx);
                }
            }),
        ));
    }
    if one && first.is_dir {
        menu = menu.item(act("Open in Terminal", Box::new(OpenTerminal)));
    }
    menu = menu
        .separator()
        .item(act("Cut", Box::new(Cut)))
        .item(act("Copy", Box::new(Copy)))
        .when(one && first.is_dir, |m| m.item(act("Paste Into Folder", Box::new(PasteInto))))
        .item(on("Move to…", Rc::new(|p, w, cx| p.send_to(false, w, cx))))
        .item(on("Copy to…", Rc::new(|p, w, cx| p.send_to(true, w, cx))))
        .separator()
        .item(act(if one { "Rename…" } else { "Rename Items…" }, Box::new(Rename)))
        .when(in_dir, |m| m.item(act("Duplicate", Box::new(Duplicate))))
        .when(in_dir && settings.show_create_link, |m| m.item(act("Make Link", Box::new(CreateLink))))
        .when(in_dir, |m| m.item(act("Compress…", Box::new(Compress))))
        .when(archives && in_dir, |m| {
            m.item(act("Extract Here", Box::new(Extract))).item(on(
                "Extract to…",
                Rc::new(|p, w, cx| {
                    let start = p.dir().unwrap_or_else(crate::util::home_dir);
                    let pane = cx.entity().downgrade();
                    crate::dialogs::pick_folder(
                        "Extract to…",
                        start,
                        move |dest, _, cx| {
                            let _ = pane.update(cx, |p, cx| p.extract(Some(dest), cx));
                        },
                        w,
                        cx,
                    );
                }),
            ))
        })
        .separator()
        .item(act(if all_starred { "Unstar" } else { "Star" }, Box::new(ToggleStar)));
    menu = tags_menu(menu, &selection, this.downgrade(), window, cx).item(act("Copy Path", Box::new(CopyPath)));
    if location == Location::Recent {
        menu = menu.item(on(
            "Remove From Recent",
            Rc::new(|p, _, cx| {
                for path in p.selected_paths() {
                    crate::places::remove_recent(&path);
                }
                p.reload(cx);
            }),
        ));
    }
    menu = share_menu(menu, &selection, on.clone(), window, cx);
    if images && crate::apps::can_set_wallpaper() {
        let path = first.path.clone();
        let path2 = first.path.clone();
        menu = menu
            .separator()
            .item(PopupMenuItem::new("Set as Background").on_click(move |_, _, _| {
                let _ = crate::apps::set_wallpaper(&path);
            }))
            .item(on(
                "Add to Theme Backgrounds",
                Rc::new(move |_, _, cx| match crate::apps::add_to_theme_backgrounds(&path2) {
                    Ok(_) => cx.emit(PaneEvent::Notice("Added to this theme's backgrounds.".into())),
                    Err(e) => cx.emit(PaneEvent::Notice(e)),
                }),
            ));
    }
    let _ = any_dir;
    menu = menu.separator().item(act("Move to Trash", Box::new(Trash)));
    if settings.show_delete_permanently {
        menu = menu.item(act("Delete Permanently…", Box::new(DeletePermanently)));
    }
    menu.separator().item(act("Properties", Box::new(Properties)))
}

/// The entries that hand the files to another program, for the programs there are.
fn share_menu(
    menu: PopupMenu,
    selection: &[Entry],
    on: impl Fn(&str, OnPane) -> PopupMenuItem + 'static,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let paths: Vec<PathBuf> = selection.iter().map(|e| e.path.clone()).collect();
    let media: Vec<PathBuf> =
        selection.iter().filter(|e| !e.is_dir && share::can_transcode(&e.mime)).map(|e| e.path.clone()).collect();
    // KDE Connect sends files, not folders.
    let devices = if selection.iter().any(|e| e.is_dir) { Vec::new() } else { share::devices() };
    let localsend = share::can_localsend();
    if media.is_empty() && devices.is_empty() && !localsend {
        return menu;
    }

    let mut menu = menu.separator();
    if localsend {
        let paths = paths.clone();
        menu = menu.item(on(
            "Send via LocalSend",
            Rc::new(move |_, _, cx| {
                if let Err(e) = share::localsend(&paths) {
                    cx.emit(PaneEvent::Notice(e));
                }
            }),
        ));
    }
    let transcode = (!media.is_empty()).then(|| {
        let label =
            if media.len() == 1 { "Transcode…".into() } else { format!("Transcode {} Items…", media.len()) };
        on(
            &label,
            Rc::new(move |_, _, cx| {
                if let Err(e) = share::transcode(&media) {
                    cx.emit(PaneEvent::Notice(e));
                }
            }),
        )
    });
    let to_device = move |label: &str, device: share::Device| {
        let paths = paths.clone();
        on(
            label,
            Rc::new(move |_, _, cx| {
                let (device, paths) = (device.clone(), paths.clone());
                let sent = cx.background_spawn(async move { share::send_to_device(&device, &paths) });
                cx.spawn(async move |this, cx| {
                    if let Err(e) = sent.await {
                        let _ = this.update(cx, |_, cx| cx.emit(PaneEvent::Notice(e)));
                    }
                })
                .detach();
            }),
        )
    };
    match devices.as_slice() {
        [] => {}
        [device] => menu = menu.item(to_device(&format!("Send to {}", device.name), device.clone())),
        _ => {
            menu = menu.submenu("Send to Device", window, cx, move |mut m, _, _| {
                for device in &devices {
                    m = m.item(to_device(&device.name, device.clone()));
                }
                m
            });
        }
    }
    menu.when_some(transcode, |m, item| m.item(item))
}

fn self_is_search(pane: &Entity<Pane>, cx: &App) -> bool {
    pane.read(cx).search.is_some()
}

/// The files in the XDG templates folder, offered under New Document (Omarchy points it at
/// home, which means none).
fn templates() -> Vec<PathBuf> {
    let home = crate::util::home_dir();
    let text = std::fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let dir = text
        .lines()
        .find_map(|l| l.strip_prefix("XDG_TEMPLATES_DIR="))
        .map(|v| v.trim().trim_matches('"').replace("$HOME", &home.display().to_string()))
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("Templates"));
    if dir.as_path() == home.as_path() || dir.as_path() == Path::new(&format!("{}/", home.display())) {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

impl Pane {
    /// Give the keys to this tab's files.
    pub fn focus_view(this: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let focus = this.read(cx).focus.clone();
        window.focus(&focus, cx);
    }

    /// Select these once the folder has been read.
    pub fn select_when_loaded(&mut self, paths: Vec<PathBuf>) {
        self.select_after_load = paths;
    }
}

#[cfg(test)]
mod tests {
    use super::ListColumns;

    #[test]
    fn list_columns_leave_room_for_the_name() {
        let all = ListColumns { location: Some(220.), kind: true, modified: true };
        assert_eq!(ListColumns::fit(1000., 24., true, true), all);
        // Location shrinks before Type goes, and Modified goes last.
        let fit = ListColumns::fit(750., 24., true, true);
        assert!(fit.kind && fit.modified && fit.location.unwrap() < 220.);
        let fit = ListColumns::fit(600., 24., true, true);
        assert!(!fit.kind && fit.modified && fit.location.is_some());
        let fit = ListColumns::fit(470., 24., true, true);
        assert!(!fit.kind && !fit.modified && fit.location.is_some());
        assert_eq!(
            ListColumns::fit(446., 24., false, true),
            ListColumns { location: None, kind: false, modified: true }
        );
        assert_eq!(ListColumns::fit(0., 24., true, true), ListColumns { location: None, kind: false, modified: false });
    }
}
