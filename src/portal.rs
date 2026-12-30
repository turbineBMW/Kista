//! Kista as the desktop's file chooser: a backend for xdg-desktop-portal, so other apps' open and
//! save dialogs are Kista windows.
//!
//! It runs as its own process, `kista --portal`, which D-Bus starts for the first dialog and which
//! exits when none has been open for a while. Quitting Kista therefore never takes another app's
//! dialog with it. This is the D-Bus side; `chooser` is the dialog.
//!
//! <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.impl.portal.FileChooser.html>

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};

use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::listing::Entry;

const NAME: &str = "org.freedesktop.impl.portal.desktop.kista";
const PATH: &str = "/org/freedesktop/portal/desktop";

type Options = HashMap<String, OwnedValue>;
/// A filter as D-Bus carries it: its name, then (0, glob) and (1, content type) rules.
type RawFilter = (String, Vec<(u32, String)>);
type RawChoice = (String, String, Vec<(String, String)>, String);

/// What the dialog is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Open {
        multiple: bool,
    },
    Folder {
        multiple: bool,
    },
    Save {
        name: String,
    },
    /// Pick a folder for these files.
    SaveFiles {
        names: Vec<String>,
    },
}

/// Which files to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Filter(RawFilter);

impl Filter {
    pub fn name(&self) -> &str {
        &self.0.0
    }

    pub fn matches(&self, name: &str, mime: &str) -> bool {
        self.0.1.iter().any(|(kind, rule)| match kind {
            0 => glob(rule, name),
            1 => is_type(mime, rule),
            _ => false,
        })
    }
}

/// An extra question the app asks in the dialog: a switch when it has no options, else a list.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// (id, label)
    pub options: Vec<(String, String)>,
    /// The picked option's id; "true" or "false" for a switch.
    pub picked: String,
}

/// One dialog an app asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub title: String,
    pub accept: String,
    pub mode: Mode,
    pub folder: Option<PathBuf>,
    pub filters: Vec<Filter>,
    /// Index into `filters`.
    pub filter: Option<usize>,
    pub choices: Vec<Choice>,
    /// The app's window, as xdg-foreign names it.
    pub parent: Option<String>,
}

/// What the user picked.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub paths: Vec<PathBuf>,
    pub filter: Option<Filter>,
    pub choices: Vec<Choice>,
}

/// A dialog to show. Dropping `reply` unanswered cancels it.
pub struct Request {
    pub ask: Ask,
    pub reply: smol::channel::Sender<Answer>,
    /// Gets a message (or closes) when the app takes the dialog back.
    pub closed: smol::channel::Receiver<()>,
}

struct FileChooser {
    requests: smol::channel::Sender<Request>,
}

/// The handle an app closes its dialog with.
struct Handle {
    close: smol::channel::Sender<()>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Handle {
    async fn close(&self) {
        let _ = self.close.try_send(());
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    #[allow(clippy::too_many_arguments)]
    async fn open_file(
        &self,
        #[zbus(object_server)] server: &zbus::ObjectServer,
        handle: ObjectPath<'_>,
        _app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, HashMap<&'static str, Value<'static>>) {
        let multiple = option(&options, "multiple").unwrap_or(false);
        let folder = option(&options, "directory").unwrap_or(false);
        let mode = if folder { Mode::Folder { multiple } } else { Mode::Open { multiple } };
        self.show(server, handle, ask(mode, parent_window, title, &options)).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn save_file(
        &self,
        #[zbus(object_server)] server: &zbus::ObjectServer,
        handle: ObjectPath<'_>,
        _app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, HashMap<&'static str, Value<'static>>) {
        // Saving over a file starts on that file; `current_name` is for a new one.
        let file = option(&options, "current_file").and_then(path);
        let name = file
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| option(&options, "current_name"))
            .unwrap_or_default();
        let mut ask = ask(Mode::Save { name }, parent_window, title, &options);
        ask.folder = file.as_deref().and_then(Path::parent).map(Path::to_path_buf).or(ask.folder);
        self.show(server, handle, ask).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn save_files(
        &self,
        #[zbus(object_server)] server: &zbus::ObjectServer,
        handle: ObjectPath<'_>,
        _app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, HashMap<&'static str, Value<'static>>) {
        let files: Vec<Vec<u8>> = option(&options, "files").unwrap_or_default();
        // Only the name counts: an app can't reach outside the picked folder.
        let names = files
            .into_iter()
            .filter_map(path)
            .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .collect();
        self.show(server, handle, ask(Mode::SaveFiles { names }, parent_window, title, &options)).await
    }
}

impl FileChooser {
    /// Show the dialog and wait for its answer. The portal's response codes: 0 picked, 1
    /// cancelled, 2 ended some other way.
    async fn show(
        &self,
        server: &zbus::ObjectServer,
        handle: ObjectPath<'_>,
        ask: Ask,
    ) -> (u32, HashMap<&'static str, Value<'static>>) {
        let (reply, answer) = smol::channel::bounded(1);
        let (close, closed) = smol::channel::bounded(1);
        if let Err(err) = server.at(&handle, Handle { close }).await {
            eprintln!("kista: portal request {handle}: {err}");
        }
        let mode = ask.mode.clone();
        let shown = self.requests.send(Request { ask, reply, closed }).await;
        let answer = answer.recv().await;
        let _ = server.remove::<Handle, _>(&handle).await;
        match (shown, answer) {
            (Err(_), _) => (2, HashMap::new()),
            (_, Err(_)) => (1, HashMap::new()),
            (_, Ok(answer)) => (0, results(&mode, answer)),
        }
    }
}

fn results(mode: &Mode, answer: Answer) -> HashMap<&'static str, Value<'static>> {
    let uris: Vec<String> = answer.paths.iter().map(|p| crate::util::file_uri(p)).collect();
    let choices: Vec<(String, String)> = answer.choices.into_iter().map(|c| (c.id, c.picked)).collect();
    let mut results = HashMap::from([("uris", Value::from(uris)), ("choices", Value::from(choices))]);
    if let Some(filter) = answer.filter {
        results.insert("current_filter", Value::from(filter.0));
    }
    if matches!(mode, Mode::Open { .. } | Mode::Folder { .. }) {
        results.insert("writable", Value::from(true));
    }
    results
}

/// One of the options, when it's there and has the right type.
fn option<T: TryFrom<OwnedValue>>(options: &Options, key: &str) -> Option<T> {
    T::try_from(options.get(key)?.try_clone().ok()?).ok()
}

/// A path from D-Bus bytes, which end with a NUL.
fn path(mut bytes: Vec<u8>) -> Option<PathBuf> {
    if let Some(end) = bytes.iter().position(|b| *b == 0) {
        bytes.truncate(end);
    }
    (!bytes.is_empty()).then(|| PathBuf::from(OsString::from_vec(bytes)))
}

fn ask(mode: Mode, parent: String, title: String, options: &Options) -> Ask {
    let mut filters: Vec<Filter> =
        option::<Vec<RawFilter>>(options, "filters").unwrap_or_default().into_iter().map(Filter).collect();
    let current = option::<RawFilter>(options, "current_filter").map(Filter);
    let filter = match current {
        Some(current) => Some(filters.iter().position(|f| *f == current).unwrap_or_else(|| {
            filters.push(current);
            filters.len() - 1
        })),
        None if filters.is_empty() => None,
        None => Some(0),
    };
    let choices = option::<Vec<RawChoice>>(options, "choices")
        .unwrap_or_default()
        .into_iter()
        .map(|(id, label, options, picked)| {
            let picked = match options.first() {
                None => (picked == "true").to_string(),
                Some(first) if !options.iter().any(|(id, _)| *id == picked) => first.0.clone(),
                Some(_) => picked,
            };
            Choice { id, label, options, picked }
        })
        .collect();
    let (default_title, default_accept) = match &mode {
        Mode::Open { multiple: false } => ("Open File", "Open"),
        Mode::Open { multiple: true } => ("Open Files", "Open"),
        Mode::Folder { .. } => ("Choose a Folder", "Select"),
        Mode::Save { .. } => ("Save File", "Save"),
        Mode::SaveFiles { .. } => ("Save Files", "Save"),
    };
    let or = |text: String, default: &str| if text.trim().is_empty() { default.to_string() } else { text };
    Ask {
        title: or(title, default_title),
        accept: or(plain_label(&option::<String>(options, "accept_label").unwrap_or_default()), default_accept),
        mode,
        folder: option(options, "current_folder").and_then(path),
        filters,
        filter,
        choices,
        parent: parent.strip_prefix("wayland:").filter(|h| !h.is_empty()).map(String::from),
    }
}

/// A label without its mnemonic underline: "_Open" is Open, and "__" is an underscore.
fn plain_label(label: &str) -> String {
    label.replace("__", "\0").replace('_', "").replace('\0', "_")
}

/// Whether `name` matches a shell glob (`*`, `?`, `[a-z]`), whatever the letters' case: apps send
/// `*.jpg` and mean `IMG_1.JPG` too.
fn glob(pattern: &str, name: &str) -> bool {
    let lower = |s: &str| s.to_lowercase().chars().collect::<Vec<char>>();
    glob_chars(&lower(pattern), &lower(name))
}

fn glob_chars(pattern: &[char], name: &[char]) -> bool {
    // Where to go back to when a `*` took too little: after the star, and in the name.
    let (mut p, mut n, mut retry) = (0, 0, None);
    while n < name.len() {
        if pattern.get(p) == Some(&'*') {
            retry = Some((p + 1, n));
            p += 1;
        } else if let Some(next) = pattern.get(p..).and_then(|rest| one(rest, name[n])) {
            p += next;
            n += 1;
        } else if let Some((star, taken)) = retry {
            retry = Some((star, taken + 1));
            (p, n) = (star, taken + 1);
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// How much of the pattern's start one character uses up, if it fits.
fn one(pattern: &[char], c: char) -> Option<usize> {
    match pattern.first()? {
        '?' => Some(1),
        '[' => {
            let not = matches!(pattern.get(1), Some('!' | '^'));
            let start = if not { 2 } else { 1 };
            // A `]` right at the start is one of the set.
            let end = pattern.iter().skip(start + 1).position(|c| *c == ']').map(|ix| ix + start + 1);
            let Some(end) = end else { return (c == '[').then_some(1) };
            let set = &pattern[start..end];
            let (mut ix, mut hit) = (0, false);
            while ix < set.len() {
                if set.get(ix + 1) == Some(&'-') && ix + 2 < set.len() {
                    hit |= (set[ix]..=set[ix + 2]).contains(&c);
                    ix += 3;
                } else {
                    hit |= set[ix] == c;
                    ix += 1;
                }
            }
            (hit != not).then_some(end + 1)
        }
        '\\' if pattern.len() > 1 => (pattern[1] == c).then_some(2),
        p => (*p == c).then_some(1),
    }
}

/// Whether a file of type `mime` is a `rule`: the type, a parent of it, or a family (`image/*`).
fn is_type(mime: &str, rule: &str) -> bool {
    if rule == "*/*" || rule == "application/octet-stream" {
        return true;
    }
    match rule.strip_suffix("/*") {
        Some(family) => mime.split('/').next() == Some(family),
        None => gio::content_type_is_a(mime, &gio::content_type_from_mime_type(rule).unwrap_or(rule.into())),
    }
}

/// Which entries a dialog shows, and how it picks among them.
#[derive(Clone, Debug)]
pub struct Picker {
    pub multiple: bool,
    pub dirs_only: bool,
    pub filter: Option<Filter>,
}

impl Picker {
    pub fn shows(&self, e: &Entry) -> bool {
        e.is_dir || (!self.dirs_only && self.filter.as_ref().is_none_or(|f| f.matches(&e.name, &e.mime)))
    }
}

/// Take the portal's name on the session bus. `None` when another one runs already.
pub fn start() -> zbus::Result<Option<(zbus::Connection, smol::channel::Receiver<Request>)>> {
    smol::block_on(async {
        let (tx, requests) = smol::channel::unbounded();
        let bus = zbus::connection::Builder::session()?.serve_at(PATH, FileChooser { requests: tx })?.build().await?;
        match bus.request_name_with_flags(NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into()).await {
            Ok(_) => Ok(Some((bus, requests))),
            Err(zbus::Error::NameTaken) => Ok(None),
            Err(err) => Err(err),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(list: Vec<(&str, Value<'static>)>) -> Options {
        list.into_iter().map(|(k, v)| (k.to_string(), OwnedValue::try_from(v).unwrap())).collect()
    }

    #[test]
    fn globs_match_like_a_shell_but_ignore_case() {
        for (pattern, name, hit) in [
            ("*", "anything", true),
            ("*.jpg", "IMG_1.JPG", true),
            ("*.[jJ][pP][gG]", "a.jpg", true),
            ("*.jpg", "a.jpg.txt", false),
            ("*.tar.*", "a.b.tar.gz", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("[a-c]*", "beta", true),
            ("[!a-c]*", "beta", false),
            ("[]x]", "]", true),
            ("[x", "[x", true),
            ("\\*", "*", true),
            ("\\*", "a", false),
            ("", "", true),
            ("", "a", false),
        ] {
            assert_eq!(glob(pattern, name), hit, "{pattern} {name}");
        }
    }

    #[test]
    fn types_match_themselves_their_parents_and_families() {
        assert!(is_type("image/png", "image/png"));
        assert!(is_type("image/png", "image/*"));
        assert!(!is_type("text/plain", "image/*"));
        assert!(is_type("text/x-csrc", "text/plain"));
        assert!(is_type("image/png", "*/*"));
    }

    #[test]
    fn options_make_the_dialog() {
        let images: RawFilter = ("Images".into(), vec![(1, "image/*".into())]);
        let text: RawFilter = ("Text".into(), vec![(0, "*.txt".into())]);
        let choices: Vec<RawChoice> = vec![
            ("ro".into(), "Read only".into(), vec![], "true".into()),
            ("enc".into(), "Encoding".into(), vec![("u8".into(), "UTF-8".into())], "gone".into()),
        ];
        let options = options(vec![
            ("accept_label", Value::from("_Import")),
            ("current_folder", Value::from(b"/tmp\0".to_vec())),
            ("filters", Value::from(vec![images.clone(), text.clone()])),
            ("current_filter", Value::from(text)),
            ("choices", Value::from(choices)),
        ]);
        let ask = ask(Mode::Open { multiple: true }, "wayland:abc".into(), "".into(), &options);
        assert_eq!((ask.title.as_str(), ask.accept.as_str()), ("Open Files", "Import"));
        assert_eq!(ask.folder, Some("/tmp".into()));
        assert_eq!((ask.filters.len(), ask.filter), (2, Some(1)));
        assert_eq!(ask.choices[0].picked, "true");
        assert_eq!(ask.choices[1].picked, "u8", "a default that isn't an option is the first one");
        assert_eq!(ask.parent.as_deref(), Some("abc"));
    }

    #[test]
    fn a_missing_or_mistyped_option_is_left_out() {
        let options = options(vec![("multiple", Value::from("yes")), ("current_folder", Value::from(7u32))]);
        assert_eq!(option::<bool>(&options, "multiple"), None);
        let ask = ask(Mode::Save { name: "a".into() }, "x11:1".into(), "Title".into(), &options);
        assert_eq!((ask.folder, ask.parent, ask.filter), (None, None, None));
        assert_eq!((ask.title.as_str(), ask.accept.as_str()), ("Title", "Save"));
    }
}
