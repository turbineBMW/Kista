//! The places in the sidebar: the home folder and the XDG user folders, the GTK bookmarks
//! Nautilus shares (`~/.config/gtk-3.0/bookmarks`), Recent (the desktop's
//! `recently-used.xbel`) and Kista's own Starred list.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};
use std::time::SystemTime;

use crate::icons::FolderGlyph;
use crate::util::{data_dir, file_uri, home_dir, path_from_uri, xdg_data_home};

/// Where a tab is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    Dir(PathBuf),
    Recent,
    Starred,
    /// Everything with a colour tag.
    Tag(crate::tags::Tag),
    Trash,
    /// Drives, mounts, the network and Connect to Server.
    Other,
    /// A file server's shares, by its address (`smb://nas/`). A share is a `Dir` once connected.
    Server(String),
}

impl Location {
    pub fn title(&self) -> String {
        match self {
            Location::Dir(path) => dir_title(path),
            Location::Recent => "Recent".into(),
            Location::Starred => "Starred".into(),
            Location::Tag(tag) => tag.name().into(),
            Location::Trash => "Trash".into(),
            Location::Other => "Other Locations".into(),
            Location::Server(uri) => crate::network::server_name(uri),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Location::Dir(path) => Some(path),
            _ => None,
        }
    }

    /// Whether new files can be made here.
    pub fn is_dir(&self) -> bool {
        matches!(self, Location::Dir(_))
    }
}

/// A folder's name for a tab or a title: "Home" for the home folder, the name otherwise.
pub fn dir_title(path: &Path) -> String {
    if path == home_dir() {
        return "Home".into();
    }
    if path == Path::new("/") {
        return "Computer".into();
    }
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// An XDG user folder: its key (`DOWNLOAD`), the name the sidebar shows, and its glyph.
#[derive(Clone, Debug, PartialEq)]
pub struct UserDir {
    pub key: &'static str,
    pub label: String,
    pub path: PathBuf,
    pub glyph: FolderGlyph,
    pub lucide: &'static str,
}

const USER_DIRS: [(&str, &str, FolderGlyph, &str); 8] = [
    ("DESKTOP", "Desktop", FolderGlyph::Desktop, "monitor"),
    ("DOCUMENTS", "Documents", FolderGlyph::Documents, "file-text"),
    ("DOWNLOAD", "Downloads", FolderGlyph::Downloads, "arrow-down-to-line"),
    ("MUSIC", "Music", FolderGlyph::Music, "music"),
    ("PICTURES", "Pictures", FolderGlyph::Pictures, "image"),
    ("VIDEOS", "Videos", FolderGlyph::Videos, "film"),
    ("TEMPLATES", "Templates", FolderGlyph::Templates, "layout-template"),
    ("PUBLICSHARE", "Public", FolderGlyph::Public, "users"),
];

/// The XDG user folders that exist and aren't the home folder itself (Omarchy points
/// Desktop, Templates and Public at `~`), plus `XDG_PROJECTS_DIR` when it is set.
pub fn user_dirs() -> Vec<UserDir> {
    let home = home_dir();
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    let text = fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    let parsed = parse_user_dirs(&text, &home);
    let mut dirs: Vec<UserDir> = USER_DIRS
        .iter()
        .filter_map(|(key, label, glyph, lucide)| {
            let path = parsed.get(*key).cloned().unwrap_or_else(|| home.join(label));
            (path != home && path.is_dir()).then(|| UserDir {
                key,
                label: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(label.to_string()),
                path,
                glyph: *glyph,
                lucide,
            })
        })
        .collect();
    if let Some(path) = parsed.get("PROJECTS").filter(|p| **p != home && p.is_dir()) {
        dirs.push(UserDir {
            key: "PROJECTS",
            label: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("Projects".into()),
            path: path.clone(),
            glyph: FolderGlyph::Projects,
            lucide: "code",
        });
    }
    dirs
}

/// `XDG_<KEY>_DIR="$HOME/…"` lines into paths.
fn parse_user_dirs(text: &str, home: &Path) -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("XDG_") else { continue };
        let Some((key, value)) = rest.split_once("_DIR=") else { continue };
        let value = value.trim().trim_matches('"');
        let path = match value.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(value),
        };
        map.insert(key.to_string(), path);
    }
    map
}

static SPECIAL: LazyLock<RwLock<HashMap<PathBuf, FolderGlyph>>> = LazyLock::new(|| RwLock::new(special_map()));

fn special_map() -> HashMap<PathBuf, FolderGlyph> {
    let mut map: HashMap<PathBuf, FolderGlyph> = user_dirs().into_iter().map(|d| (d.path, d.glyph)).collect();
    map.insert(home_dir(), FolderGlyph::Home);
    map
}

/// The glyph for a folder with a job, if `path` is one.
pub fn special_folder(path: &Path) -> Option<FolderGlyph> {
    SPECIAL.read().ok()?.get(path).copied()
}

/// A GTK bookmark: a folder (or a remote URI) and the name it is shown with.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub label: String,
}

pub fn bookmarks_file() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".config"));
    config.join("gtk-3.0/bookmarks")
}

pub fn bookmarks() -> Vec<Bookmark> {
    parse_bookmarks(&fs::read_to_string(bookmarks_file()).unwrap_or_default())
}

fn parse_bookmarks(text: &str) -> Vec<Bookmark> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let (uri, label) = match line.split_once(' ') {
                Some((uri, label)) => (uri.to_string(), Some(label.trim().to_string())),
                None => (line.trim().to_string(), None),
            };
            let path = uri.starts_with("file://").then(|| path_from_uri(&uri)).flatten();
            let label = label.filter(|l| !l.is_empty()).unwrap_or_else(|| match &path {
                Some(p) => dir_title(p),
                None => uri.clone(),
            });
            Bookmark { uri, path, label }
        })
        .collect()
}

fn write_bookmarks(list: &[Bookmark]) -> std::io::Result<()> {
    let file = bookmarks_file();
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let text: String = list
        .iter()
        .map(|b| {
            let default = b.path.as_ref().map_or_else(|| b.uri.clone(), |p| dir_title(p));
            if default == b.label { format!("{}\n", b.uri) } else { format!("{} {}\n", b.uri, b.label) }
        })
        .collect();
    fs::write(file, text)
}

pub fn add_bookmark(path: &Path) -> std::io::Result<()> {
    let mut list = bookmarks();
    let uri = file_uri(path);
    if list.iter().any(|b| b.uri == uri) {
        return Ok(());
    }
    list.push(Bookmark { uri, path: Some(path.to_path_buf()), label: dir_title(path) });
    write_bookmarks(&list)
}

pub fn remove_bookmark(uri: &str) -> std::io::Result<()> {
    let mut list = bookmarks();
    list.retain(|b| b.uri != uri);
    write_bookmarks(&list)
}

pub fn rename_bookmark(uri: &str, label: &str) -> std::io::Result<()> {
    let mut list = bookmarks();
    for b in list.iter_mut().filter(|b| b.uri == uri) {
        b.label = label.trim().to_string();
    }
    write_bookmarks(&list)
}

/// Move a bookmark next to another one: after it, or before it.
pub fn move_bookmark(uri: &str, target: &str, after: bool) -> std::io::Result<()> {
    let mut list = bookmarks();
    if reorder(&mut list, uri, target, after) { write_bookmarks(&list) } else { Ok(()) }
}

/// Whether the order changed.
fn reorder(list: &mut Vec<Bookmark>, uri: &str, target: &str, after: bool) -> bool {
    let at = |list: &[Bookmark], uri: &str| list.iter().position(|b| b.uri == uri);
    let (Some(from), Some(_)) = (at(list, uri), at(list, target)) else { return false };
    if uri == target {
        return false;
    }
    let moved = list.remove(from);
    let to = at(list, target).map_or(from, |ix| ix + usize::from(after));
    list.insert(to, moved);
    to != from
}

pub fn is_bookmarked(path: &Path) -> bool {
    let uri = file_uri(path);
    bookmarks().iter().any(|b| b.uri == uri)
}

/// Recently used local files, newest first, from the desktop's shared list.
pub fn recent() -> Vec<(PathBuf, SystemTime)> {
    let file = xdg_data_home().join("recently-used.xbel");
    let mut bookmark = glib::BookmarkFile::new();
    if bookmark.load_from_file(&file).is_err() {
        return Vec::new();
    }
    let mut items: Vec<(PathBuf, SystemTime)> = bookmark
        .uris()
        .iter()
        .filter_map(|uri| {
            let path = path_from_uri(uri)?;
            let when = bookmark
                .visited_date_time(uri)
                .or_else(|_| bookmark.modified_date_time(uri))
                .ok()
                .map(|t| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(t.to_unix().max(0) as u64))
                .unwrap_or(SystemTime::UNIX_EPOCH);
            path.exists().then_some((path, when))
        })
        .collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.1));
    items.dedup_by(|a, b| a.0 == b.0);
    items.truncate(500);
    items
}

/// Note that a file was opened, so Recent (here and in other apps) lists it.
pub fn add_recent(path: &Path, mime: &str, app_name: Option<&str>, app_exec: Option<&str>) {
    let file = xdg_data_home().join("recently-used.xbel");
    let mut bookmark = glib::BookmarkFile::new();
    let _ = bookmark.load_from_file(&file);
    let uri = file_uri(path);
    bookmark.set_mime_type(&uri, mime);
    let now = glib::DateTime::now_utc().ok();
    if let Some(now) = &now {
        bookmark.set_visited_date_time(&uri, now);
        bookmark.set_modified_date_time(&uri, now);
    }
    if let (Some(name), Some(exec)) = (app_name, app_exec) {
        bookmark.add_application(&uri, Some(name), Some(exec));
    }
    let _ = bookmark.to_file(&file);
}

/// Forget every recent file.
pub fn clear_recent() {
    let file = xdg_data_home().join("recently-used.xbel");
    let bookmark = glib::BookmarkFile::new();
    let _ = bookmark.to_file(&file);
}

pub fn remove_recent(path: &Path) {
    let file = xdg_data_home().join("recently-used.xbel");
    let mut bookmark = glib::BookmarkFile::new();
    if bookmark.load_from_file(&file).is_ok() {
        let _ = bookmark.remove_item(&file_uri(path));
        let _ = bookmark.to_file(&file);
    }
}

fn starred_file() -> PathBuf {
    data_dir().join("starred")
}

/// Starred files and folders, in the order they were starred.
pub fn starred() -> Vec<PathBuf> {
    fs::read_to_string(starred_file())
        .map(|text| text.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default()
}

pub fn set_starred(paths: &[PathBuf], star: bool) -> std::io::Result<()> {
    let mut list = starred();
    for path in paths {
        let there = list.iter().position(|p| p == path);
        match (star, there) {
            (true, None) => list.push(path.clone()),
            (false, Some(ix)) => {
                list.remove(ix);
            }
            _ => {}
        }
    }
    let file = starred_file();
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let text: String = list.iter().map(|p| format!("{}\n", p.display())).collect();
    fs::write(file, text)
}

/// Keep stars and tags on files that were renamed or moved.
pub fn follow_moves(moves: &[(PathBuf, PathBuf)]) {
    crate::tags::follow_moves(moves);
    let mut list = starred();
    let mut changed = false;
    for item in list.iter_mut() {
        for (from, to) in moves {
            if let Ok(rest) = item.strip_prefix(from) {
                *item = if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) };
                changed = true;
            }
        }
    }
    if changed {
        let text: String = list.iter().map(|p| format!("{}\n", p.display())).collect();
        let _ = fs::write(starred_file(), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dirs_expand_home() {
        let home = Path::new("/home/u");
        let map = parse_user_dirs(
            "# c\nXDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\nXDG_DESKTOP_DIR=\"$HOME/\"\nXDG_MUSIC_DIR=\"/mnt/m\"",
            home,
        );
        assert_eq!(map["DOWNLOAD"], PathBuf::from("/home/u/Downloads"));
        assert_eq!(map["DESKTOP"], PathBuf::from("/home/u/"));
        assert_eq!(map["MUSIC"], PathBuf::from("/mnt/m"));
    }

    #[test]
    fn bookmarks_take_their_labels() {
        let list = parse_bookmarks("file:///home/u/Projects Code\nfile:///tmp\nsftp://host/path Server\n");
        assert_eq!(list[0].label, "Code");
        assert_eq!(list[0].path.as_deref(), Some(Path::new("/home/u/Projects")));
        assert_eq!(list[1].label, "tmp");
        assert_eq!(list[2].path, None);
        assert_eq!(list[2].label, "Server");
    }

    #[test]
    fn bookmarks_move_beside_each_other() {
        let moved = |uri: &str, target: &str, after: bool| {
            let mut list = parse_bookmarks("a\nb\nc\nd\n");
            let changed = reorder(&mut list, uri, target, after);
            (list.into_iter().map(|b| b.uri).collect::<String>(), changed)
        };
        assert_eq!(moved("a", "c", true), ("bcad".into(), true));
        assert_eq!(moved("a", "d", true), ("bcda".into(), true));
        assert_eq!(moved("d", "a", false), ("dabc".into(), true));
        assert_eq!(moved("c", "b", false), ("acbd".into(), true));
        assert_eq!(moved("b", "b", true), ("abcd".into(), false));
        assert_eq!(moved("a", "b", false), ("abcd".into(), false));
        // Removed meanwhile, by another app.
        assert_eq!(moved("x", "a", false), ("abcd".into(), false));
        assert_eq!(moved("a", "x", true), ("abcd".into(), false));
    }
}
