//! Colour tags on files and folders, kept in Kista's own list (`~/.local/share/kista/tags`) like
//! the stars, so they work on any file system. Each line is the tags, a space and the file's URI.
//! A file in the trash keeps its line, marked `~`, so restoring it brings its tags back.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;

use gpui_kit::{App, Global};

use crate::omarchy::IconColors;
use crate::util::{data_dir, file_uri, path_from_uri};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tag {
    Red,
    Orange,
    Yellow,
    Green,
    Cyan,
    Blue,
    Purple,
}

impl Tag {
    /// In the order of their keys, Alt+1 to Alt+7.
    pub const ALL: [Tag; 7] = [Tag::Red, Tag::Orange, Tag::Yellow, Tag::Green, Tag::Cyan, Tag::Blue, Tag::Purple];

    pub fn name(self) -> &'static str {
        match self {
            Tag::Red => "Red",
            Tag::Orange => "Orange",
            Tag::Yellow => "Yellow",
            Tag::Green => "Green",
            Tag::Cyan => "Cyan",
            Tag::Blue => "Blue",
            Tag::Purple => "Purple",
        }
    }

    /// What the list and `tag:///red` addresses call it.
    fn key(self) -> String {
        self.name().to_lowercase()
    }

    fn from_key(key: &str) -> Option<Tag> {
        Tag::ALL.into_iter().find(|t| t.name().eq_ignore_ascii_case(key))
    }

    pub fn uri(self) -> String {
        format!("tag:///{}", self.key())
    }

    pub fn from_uri(uri: &str) -> Option<Tag> {
        Tag::from_key(uri.strip_prefix("tag:///")?)
    }

    /// The theme's colour for it.
    pub fn color(self, colors: &IconColors) -> &str {
        match self {
            Tag::Red => &colors.red,
            Tag::Orange => &colors.orange,
            Tag::Yellow => &colors.yellow,
            Tag::Green => &colors.green,
            Tag::Cyan => &colors.cyan,
            Tag::Blue => &colors.blue,
            Tag::Purple => &colors.magenta,
        }
    }
}

/// The tags on one file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TagSet(u8);

impl TagSet {
    pub fn has(self, tag: Tag) -> bool {
        self.0 & (1 << tag as u8) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = Tag> {
        Tag::ALL.into_iter().filter(move |t| self.has(*t))
    }

    fn set(&mut self, tag: Tag, on: bool) {
        let bit = 1 << tag as u8;
        if on { self.0 |= bit } else { self.0 &= !bit }
    }
}

/// Every tagged file, as the windows see them.
#[derive(Clone, Default, PartialEq)]
pub struct Tags(Rc<HashMap<PathBuf, TagSet>>);

impl Global for Tags {}

impl Tags {
    pub fn of(&self, path: &Path) -> TagSet {
        self.0.get(path).copied().unwrap_or_default()
    }

    pub fn tagged(&self, tag: Tag) -> Vec<PathBuf> {
        self.0.iter().filter(|(_, tags)| tags.has(tag)).map(|(path, _)| path.clone()).collect()
    }

    pub fn in_use(&self) -> Vec<Tag> {
        Tag::ALL.into_iter().filter(|t| self.0.values().any(|tags| tags.has(*t))).collect()
    }
}

pub fn current(cx: &App) -> Tags {
    cx.try_global::<Tags>().cloned().unwrap_or_default()
}

/// Read the list again, and tell the windows if it changed.
pub fn refresh(cx: &mut App) {
    let Ok(list) = read() else { return };
    let tags = Tags(Rc::new(list.0.into_iter().filter(|i| !i.trashed).map(|i| (i.path, i.tags)).collect()));
    if cx.try_global::<Tags>() != Some(&tags) {
        cx.set_global(tags);
    }
}

/// Put a tag on files, or take it off.
pub fn set(paths: &[PathBuf], tag: Tag, on: bool, cx: &mut App) -> io::Result<()> {
    edit(|list| list.set(paths, tag, on))?;
    refresh(cx);
    Ok(())
}

/// Take every tag off files.
pub fn clear(paths: &[PathBuf], cx: &mut App) -> io::Result<()> {
    edit(|list| list.0.retain(|i| i.trashed || !paths.contains(&i.path)))?;
    refresh(cx);
    Ok(())
}

// What file operations do to tags. They run off the UI thread; windows catch up when the job ends.

/// Keep tags on files that were renamed or moved.
pub fn follow_moves(moves: &[(PathBuf, PathBuf)]) {
    let _ = edit(|list| list.follow(moves));
}

pub fn trashed(paths: &[PathBuf]) {
    let _ = edit(|list| paths.iter().for_each(|p| list.trash(p)));
}

/// `original` came back from the trash, as `path`.
pub fn restored(original: &Path, path: &Path) {
    let _ = edit(|list| list.restore(original, path));
}

/// Files are gone for good; `in_trash` when these are the places they had before the trash.
pub fn forget(paths: &[PathBuf], in_trash: bool) {
    let _ = edit(|list| list.0.retain(|i| i.trashed != in_trash || !paths.iter().any(|p| i.path.starts_with(p))));
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    path: PathBuf,
    tags: TagSet,
    trashed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct List(Vec<Item>);

fn file() -> PathBuf {
    data_dir().join("tags")
}

fn read() -> io::Result<List> {
    match fs::read_to_string(file()) {
        Ok(text) => Ok(List::parse(&text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(List::default()),
        Err(e) => Err(e),
    }
}

/// Change the list and save it, when that changed anything.
fn edit(change: impl FnOnce(&mut List)) -> io::Result<()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let before = read()?;
    let mut list = before.clone();
    change(&mut list);
    if list == before {
        return Ok(());
    }
    let file = file();
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    // Written beside it and swapped in, so a crash can't leave half a list.
    let new = file.with_extension("new");
    fs::write(&new, list.text())?;
    fs::rename(new, file)
}

/// `path` with `from` at its start replaced by `to`.
fn rebase(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })
}

impl List {
    fn parse(text: &str) -> Self {
        let item = |line: &str| {
            let (keys, uri) = line.split_once(' ')?;
            let (keys, trashed) = keys.strip_prefix('~').map_or((keys, false), |k| (k, true));
            let mut tags = TagSet::default();
            keys.split(',').filter_map(Tag::from_key).for_each(|t| tags.set(t, true));
            (!tags.is_empty()).then_some(Item { path: path_from_uri(uri)?, tags, trashed })
        };
        Self(text.lines().filter_map(item).collect())
    }

    fn text(&self) -> String {
        let line = |i: &Item| {
            let keys: Vec<String> = i.tags.iter().map(Tag::key).collect();
            format!("{}{} {}\n", if i.trashed { "~" } else { "" }, keys.join(","), file_uri(&i.path))
        };
        self.0.iter().map(line).collect()
    }

    fn set(&mut self, paths: &[PathBuf], tag: Tag, on: bool) {
        for path in paths {
            match self.0.iter_mut().find(|i| !i.trashed && i.path == *path) {
                Some(item) => item.tags.set(tag, on),
                None => {
                    let mut tags = TagSet::default();
                    tags.set(tag, on);
                    self.0.push(Item { path: path.clone(), tags, trashed: false });
                }
            }
        }
        self.0.retain(|i| !i.tags.is_empty());
    }

    /// Each file's own move, once: a batch rename may swap names.
    fn follow(&mut self, moves: &[(PathBuf, PathBuf)]) {
        self.change(|i| {
            let to = (!i.trashed).then(|| moves.iter().find_map(|(from, to)| rebase(&i.path, from, to))).flatten()?;
            Some(Item { path: to, ..i.clone() })
        });
    }

    fn trash(&mut self, path: &Path) {
        // An older file from the same place is a different one.
        self.0.retain(|i| !(i.trashed && i.path.starts_with(path)));
        self.change(|i| (!i.trashed && i.path.starts_with(path)).then(|| Item { trashed: true, ..i.clone() }));
    }

    fn restore(&mut self, original: &Path, path: &Path) {
        self.change(|i| {
            let to = i.trashed.then(|| rebase(&i.path, original, path)).flatten()?;
            Some(Item { path: to, trashed: false, ..i.clone() })
        });
    }

    /// Replace the items `new` gives a new version of, which win over what was at their new place.
    fn change(&mut self, new: impl Fn(&Item) -> Option<Item>) {
        let (mut changed, mut kept) = (Vec::new(), Vec::new());
        for item in self.0.drain(..) {
            match new(&item) {
                Some(item) => changed.push(item),
                None => kept.push(item),
            }
        }
        kept.retain(|k| !changed.iter().any(|c| c.trashed == k.trashed && c.path == k.path));
        kept.extend(changed);
        self.0 = kept;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(text: &str) -> List {
        List::parse(text)
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn the_list_reads_back() {
        let text = "red,blue file:///home/u/a%20b%0Ac\n~green file:///tmp/gone\n";
        let l = list(text);
        assert_eq!(l.0[0].path, PathBuf::from("/home/u/a b\nc"));
        assert!(l.0[0].tags.has(Tag::Red) && l.0[0].tags.has(Tag::Blue) && !l.0[0].tags.has(Tag::Green));
        assert!(l.0[1].trashed);
        assert_eq!(l.text(), text);
        assert_eq!(list("nonsense\nmauve file:///a\n\n"), List::default());
    }

    #[test]
    fn tags_go_on_and_off() {
        let mut l = List::default();
        l.set(&paths(&["/a", "/b"]), Tag::Red, true);
        l.set(&paths(&["/a"]), Tag::Purple, true);
        assert_eq!(l.text(), "red,purple file:///a\nred file:///b\n");
        l.set(&paths(&["/a", "/b"]), Tag::Red, false);
        assert_eq!(l.text(), "purple file:///a\n");
        l.set(&paths(&["/c"]), Tag::Red, false);
        assert_eq!(l.text(), "purple file:///a\n");
    }

    #[test]
    fn tags_follow_moves() {
        let mut l = list("red file:///d/x\nblue file:///e\ngreen file:///dd\n");
        l.follow(&[("/d".into(), "/new".into()), ("/e".into(), "/f".into())]);
        assert_eq!(l, list("green file:///dd\nred file:///new/x\nblue file:///f\n"));
        // Swapped names, and a file moved over another.
        let mut l = list("red file:///a\nblue file:///b\ngreen file:///c\n");
        l.follow(&[("/a".into(), "/b".into()), ("/b".into(), "/a".into())]);
        assert_eq!(l, list("green file:///c\nred file:///b\nblue file:///a\n"));
        l.follow(&[("/a".into(), "/c".into())]);
        assert_eq!(l, list("red file:///b\nblue file:///c\n"));
    }

    #[test]
    fn tags_come_back_from_the_trash() {
        let mut l = list("~green file:///d\nred file:///d/x\n");
        l.trash(Path::new("/d"));
        assert_eq!(l, list("~red file:///d/x\n"));
        // A new file with the old name has no tags, and keeps its own.
        l.set(&paths(&["/d/x"]), Tag::Blue, true);
        l.restore(Path::new("/d"), Path::new("/d 2"));
        assert_eq!(l, list("blue file:///d/x\nred file:///d%202/x\n"));
    }

    #[test]
    fn addresses_name_tags() {
        for tag in Tag::ALL {
            assert_eq!(Tag::from_uri(&tag.uri()), Some(tag));
        }
        assert_eq!(Tag::from_uri("tag:///mauve"), None);
    }
}
