//! A folder's entries: read off the UI thread, classified, and sorted the way Nautilus sorts
//! them (folders first, then names in natural order, so "file 2" comes before "file 10").

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::io::Read as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gpui_kit::SharedString;

use crate::icons::{FileKind, FolderGlyph, IconKind};
use crate::settings::SortKey;

/// One file or folder.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: SharedString,
    pub path: PathBuf,
    /// A folder, or a link to one.
    pub is_dir: bool,
    pub is_symlink: bool,
    /// A link whose target is gone.
    pub broken: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// The content type, as GIO names it (`inode/directory` for folders).
    pub mime: SharedString,
    pub kind: IconKind,
    pub hidden: bool,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// For folders: how many entries it holds, once counted.
    pub items: Option<usize>,
    /// Shown under the name in search results and Recent: the folder it is in.
    pub location: Option<SharedString>,
    /// For items in the trash: where it came from and when it was trashed.
    pub trash: Option<crate::trash::TrashInfo>,
}

impl Entry {
    pub fn readable(&self) -> bool {
        access(&self.path, 4)
    }

    pub fn type_description(&self) -> String {
        if self.is_dir {
            return "Folder".into();
        }
        if self.broken {
            return "Broken link".into();
        }
        gio::content_type_get_description(&self.mime).to_string()
    }
}

/// Whether the current user may read (4) or write (2) `path`.
pub fn access(path: &Path, mode: i32) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    unsafe extern "C" {
        fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
    }
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    unsafe { access(c.as_ptr(), mode) == 0 }
}

/// Read one path into an entry; `None` if it vanished.
pub fn entry(path: &Path) -> Option<Entry> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    entry_named(path, name, &HashSet::new())
}

fn entry_named(path: &Path, name: String, dot_hidden: &HashSet<String>) -> Option<Entry> {
    let link_meta = fs::symlink_metadata(path).ok()?;
    let is_symlink = link_meta.file_type().is_symlink();
    let target = if is_symlink { fs::metadata(path).ok() } else { None };
    let broken = is_symlink && target.is_none();
    let meta = target.as_ref().unwrap_or(&link_meta);
    let is_dir = meta.is_dir();
    let hidden = name.starts_with('.') || name.ends_with('~') || dot_hidden.contains(&name);
    let mime = if is_dir {
        "inode/directory".to_string()
    } else if broken {
        "inode/symlink".to_string()
    } else {
        content_type(path, &name, meta)
    };
    let kind = if is_dir {
        IconKind::Folder(folder_glyph(path))
    } else {
        IconKind::File(FileKind::from_content_type(&mime, &name))
    };
    Some(Entry {
        name: name.into(),
        path: path.to_path_buf(),
        is_dir,
        is_symlink,
        broken,
        size: if is_dir { 0 } else { meta.len() },
        modified: meta.modified().ok(),
        accessed: meta.accessed().ok(),
        created: meta.created().ok(),
        mime: mime.into(),
        kind,
        hidden,
        mode: meta.permissions().mode(),
        uid: meta.uid(),
        gid: meta.gid(),
        items: None,
        location: None,
        trash: None,
    })
}

/// The content type from the name, and from the first bytes when the name can't tell
/// (no extension, or an extension shared by several types).
fn content_type(path: &Path, name: &str, meta: &fs::Metadata) -> String {
    let (guess, uncertain) = gio::content_type_guess(Some(name), None::<&[u8]>);
    if !uncertain || !meta.is_file() || meta.len() == 0 {
        return if meta.len() == 0 && uncertain { "application/x-zerosize".into() } else { guess.to_string() };
    }
    let mut head = [0u8; 1024];
    let read = fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let (sniffed, _) = gio::content_type_guess(Some(name), Some(&head[..read]));
    sniffed.to_string()
}

/// The glyph for a folder with a job (home, the XDG folders, Projects).
pub fn folder_glyph(path: &Path) -> FolderGlyph {
    // A share or phone mounted by GVfs (`/run/user/<uid>/gvfs/<mount>`).
    let gvfs_root =
        path.parent().and_then(Path::file_name).is_some_and(|n| n == "gvfs") && path.starts_with("/run/user");
    if gvfs_root {
        return FolderGlyph::Remote;
    }
    crate::places::special_folder(path).unwrap_or(FolderGlyph::Plain)
}

/// Every entry in `dir`, hidden ones included (the view filters them), not sorted.
pub fn list(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let dot_hidden = read_dot_hidden(dir);
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        if let Some(entry) = entry_named(&item.path(), name, &dot_hidden) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// The names a folder's `.hidden` file hides (one per line), as Nautilus honours it.
fn read_dot_hidden(dir: &Path) -> HashSet<String> {
    fs::read_to_string(dir.join(".hidden"))
        .map(|text| text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// How many entries a folder holds (`None` if it can't be read). Hidden ones count only
/// when they are shown.
pub fn count_items(dir: &Path, with_hidden: bool) -> Option<usize> {
    let read = fs::read_dir(dir).ok()?;
    Some(
        read.filter_map(Result::ok)
            .filter(|e| with_hidden || !e.file_name().to_string_lossy().starts_with('.'))
            .count(),
    )
}

/// Sort entries in place.
pub fn sort(entries: &mut [Entry], key: SortKey, descending: bool, folders_first: bool) {
    entries.sort_by(|a, b| {
        if folders_first && a.is_dir != b.is_dir {
            return if a.is_dir { Ordering::Less } else { Ordering::Greater };
        }
        let by_name = || natural_cmp(&a.name, &b.name);
        let ord = match key {
            SortKey::Name => by_name(),
            SortKey::Size => {
                let size = |e: &Entry| if e.is_dir { e.items.unwrap_or(0) as u64 } else { e.size };
                size(a).cmp(&size(b)).then_with(by_name)
            }
            SortKey::Modified => {
                let time = |e: &Entry| e.trash.as_ref().and_then(|t| t.deleted).or(e.modified);
                time(a).cmp(&time(b)).then_with(by_name)
            }
            SortKey::Type => a.type_description().cmp(&b.type_description()).then_with(by_name),
        };
        if descending { ord.reverse() } else { ord }
    });
}

/// Compare names the way people count: case folded, with runs of digits compared as numbers,
/// and a leading dot ignored.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a = a.strip_prefix('.').unwrap_or(a);
    let b = b.strip_prefix('.').unwrap_or(b);
    let mut x = a.chars().peekable();
    let mut y = b.chars().peekable();
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let mut n = String::new();
                while let Some(c) = x.peek().copied().filter(char::is_ascii_digit) {
                    n.push(c);
                    x.next();
                }
                let mut m = String::new();
                while let Some(d) = y.peek().copied().filter(char::is_ascii_digit) {
                    m.push(d);
                    y.next();
                }
                let (n2, m2) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let ord = n2.len().cmp(&m2.len()).then_with(|| n2.cmp(m2)).then_with(|| n.len().cmp(&m.len()));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = c.to_lowercase().cmp(d.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_sort_as_numbers() {
        let mut names = vec!["file 10", "file 2", "File 1", ".config", "apple", "Banana"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["apple", "Banana", ".config", "File 1", "file 2", "file 10"]);
    }

    #[test]
    fn a_folder_lists_with_types() {
        let dir = std::env::temp_dir().join(format!("kista-list-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.png"), [0x89, b'P', b'N', b'G']).unwrap();
        fs::write(dir.join(".secret"), "x").unwrap();
        fs::write(dir.join(".hidden"), "a.png\n").unwrap();
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("dangling")).unwrap();
        let mut entries = list(&dir).unwrap();
        sort(&mut entries, SortKey::Name, false, true);
        let names: Vec<_> = entries.iter().map(|e| e.name.to_string()).collect();
        assert_eq!(names[0], "sub", "folders first");
        let png = entries.iter().find(|e| e.name == "a.png").unwrap();
        assert_eq!(png.mime.as_ref(), "image/png");
        assert!(png.hidden, ".hidden hides it");
        assert!(entries.iter().find(|e| e.name == ".secret").unwrap().hidden);
        assert!(entries.iter().find(|e| e.name == "dangling").unwrap().broken);
        assert_eq!(count_items(&dir, false), Some(3));
        fs::remove_dir_all(&dir).unwrap();
    }
}
