//! The trash, per the freedesktop trash spec, shared with Nautilus, `gio trash` and every
//! other desktop app: the home trash in `~/.local/share/Trash`, and each mounted drive's
//! `.Trash/$uid` or `.Trash-$uid`. Moving to the trash goes through GIO (which picks the
//! right one per drive); listing, restoring and emptying read the folders directly, so the
//! items are real paths that open and thumbnail like any other file.

use std::fs;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use std::time::SystemTime;

use crate::listing::{self, Entry};
use crate::util::xdg_data_home;

#[derive(Clone, Debug, PartialEq)]
pub struct TrashInfo {
    pub original: PathBuf,
    pub deleted: Option<SystemTime>,
    /// The `.trashinfo` file beside it.
    pub info_file: PathBuf,
}

/// Every trash folder (the one holding `files/` and `info/`) that exists now.
pub fn trash_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![xdg_data_home().join("Trash")];
    let uid = unsafe_uid();
    for top in mount_points() {
        for candidate in [top.join(".Trash").join(uid.to_string()), top.join(format!(".Trash-{uid}"))] {
            if candidate.join("files").is_dir() && !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    dirs.retain(|d| d.join("files").is_dir());
    dirs
}

fn unsafe_uid() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// Mount points of real file systems from `/proc/self/mounts`.
pub fn mount_points() -> Vec<PathBuf> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let device = parts.next()?;
            let point = parts.next()?;
            let fstype = parts.next()?;
            let virtual_fs = matches!(
                fstype,
                "proc"
                    | "sysfs"
                    | "devtmpfs"
                    | "devpts"
                    | "tmpfs"
                    | "cgroup"
                    | "cgroup2"
                    | "securityfs"
                    | "pstore"
                    | "bpf"
                    | "tracefs"
                    | "debugfs"
                    | "configfs"
                    | "fusectl"
                    | "mqueue"
                    | "hugetlbfs"
                    | "efivarfs"
                    | "autofs"
                    | "binfmt_misc"
                    | "ramfs"
                    | "nsfs"
                    | "overlay"
                    | "squashfs"
            );
            (!virtual_fs && device.starts_with('/') || fstype.starts_with("fuse."))
                .then(|| PathBuf::from(unescape_mount(point)))
        })
        .collect()
}

/// `/proc/mounts` writes spaces and the like as octal escapes (`\040`).
fn unescape_mount(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 4 <= bytes.len()
            && let Ok(n) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 4]).unwrap_or("x"), 8)
        {
            out.push(n);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Everything in every trash, as entries whose path is the trashed file itself.
pub fn list() -> Vec<Entry> {
    let mut out = Vec::new();
    for dir in trash_dirs() {
        let Ok(read) = fs::read_dir(dir.join("files")) else { continue };
        let top = dir.parent().and_then(Path::parent).map(Path::to_path_buf);
        for item in read.filter_map(Result::ok) {
            let name = item.file_name().to_string_lossy().into_owned();
            let info_file = dir.join("info").join(format!("{name}.trashinfo"));
            let info = fs::read_to_string(&info_file).ok().and_then(|text| parse_info(&text, &dir, top.as_deref()));
            let Some(mut entry) = listing::entry(&item.path()) else { continue };
            let (original, deleted) = info.unwrap_or_else(|| (PathBuf::from(&name), None));
            if let Some(name) = original.file_name() {
                entry.name = name.to_string_lossy().into_owned().into();
            }
            entry.hidden = false;
            entry.location = original.parent().map(|p| crate::util::display_path(p).into());
            entry.trash = Some(TrashInfo { original, deleted, info_file });
            out.push(entry);
        }
    }
    out
}

/// Whether there is anything in the trash.
pub fn is_empty() -> bool {
    trash_dirs().iter().all(|d| fs::read_dir(d.join("files")).map(|mut r| r.next().is_none()).unwrap_or(true))
}

/// `Path=` (percent-encoded, relative to the drive for a drive's trash) and
/// `DeletionDate=` from a `.trashinfo`.
fn parse_info(text: &str, trash_dir: &Path, top: Option<&Path>) -> Option<(PathBuf, Option<SystemTime>)> {
    let mut path = None;
    let mut date = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("Path=") {
            path = Some(percent_decode(v));
        } else if let Some(v) = line.strip_prefix("DeletionDate=") {
            date = chrono::NaiveDateTime::parse_from_str(v.trim(), "%Y-%m-%dT%H:%M:%S")
                .ok()
                .and_then(|t| t.and_local_timezone(chrono::Local).single())
                .map(SystemTime::from);
        }
    }
    let path = PathBuf::from(path?);
    let path = if path.is_absolute() {
        path
    } else {
        // A drive's trash stores paths relative to the drive.
        let home_trash = trash_dir == xdg_data_home().join("Trash");
        match (home_trash, top) {
            (false, Some(top)) => top.join(path),
            _ => path,
        }
    };
    Some((path, date))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(n) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("x"), 16)
        {
            out.push(n);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Move `path` to the trash (GIO picks the home trash or the drive's own).
pub fn trash(path: &Path) -> Result<(), String> {
    gio::File::for_path(path).trash(gio::Cancellable::NONE).map_err(|e| {
        // GIO won't trash a folder holding things you couldn't delete later (it would leave
        // the trash impossible to empty), and names only one deep file. Say whose they are.
        match path.is_dir().then(|| foreign_items(path, unsafe_uid())).flatten() {
            Some(found) => found.describe(),
            None => e.message().to_string(),
        }
    })
}

/// Items inside a folder that belong to another user.
#[derive(Debug, PartialEq)]
struct Foreign {
    count: usize,
    /// The topmost ones, relative to the folder (their contents are counted, not listed).
    roots: Vec<PathBuf>,
    owner: u32,
}

impl Foreign {
    fn describe(&self) -> String {
        let owner = crate::util::user_name(self.owner);
        let items = if self.count == 1 { "1 item".to_string() } else { format!("{} items", self.count) };
        let verb = if self.count == 1 { "belongs" } else { "belong" };
        let pronoun = if self.count == 1 { "it" } else { "them" };
        let mut places: Vec<String> = self.roots.iter().take(2).map(|p| p.display().to_string()).collect();
        if self.roots.len() > 2 {
            places.push(format!("{} more places", self.roots.len() - 2));
        }
        let places = match places.as_slice() {
            [one] => one.clone(),
            [first @ .., last] => format!("{} and {last}", first.join(", ")),
            [] => String::new(),
        };
        format!("{items} inside {verb} to {owner}, so you couldn't empty {pronoun} from the trash: {places}")
    }
}

/// Walk `dir` (not following links) for items not owned by `me`.
fn foreign_items(dir: &Path, me: u32) -> Option<Foreign> {
    use std::os::unix::fs::MetadataExt;
    let mut found = Foreign { count: 0, roots: Vec::new(), owner: 0 };
    // (path, whether an ancestor below `dir` is already foreign)
    let mut stack = vec![(dir.to_path_buf(), false)];
    while let Some((folder, inside_foreign)) = stack.pop() {
        let Ok(read) = fs::read_dir(&folder) else { continue };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            let foreign = meta.uid() != me;
            if foreign {
                if found.count == 0 {
                    found.owner = meta.uid();
                }
                found.count += 1;
                if !inside_foreign {
                    found.roots.push(path.strip_prefix(dir).unwrap_or(&path).to_path_buf());
                }
            }
            if meta.is_dir() {
                stack.push((path, inside_foreign || foreign));
            }
        }
    }
    found.roots.sort();
    (found.count > 0).then_some(found)
}

/// Find the trashed item that came from `original`, newest first (for undoing a trash).
pub fn find(original: &Path) -> Option<Entry> {
    let mut found: Vec<Entry> =
        list().into_iter().filter(|e| e.trash.as_ref().is_some_and(|t| t.original == original)).collect();
    found.sort_by_key(|e| std::cmp::Reverse(e.trash.as_ref().and_then(|t| t.deleted)));
    found.into_iter().next()
}

/// Put a trashed item back where it came from. Fails if something is there now.
pub fn restore(entry: &Entry) -> Result<PathBuf, String> {
    let info = entry.trash.as_ref().ok_or("Not in the trash")?;
    let target = info.original.clone();
    if target.symlink_metadata().is_ok() {
        return Err(format!("“{}” already exists.", crate::util::display_path(&target)));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    match fs::rename(&entry.path, &target) {
        Ok(()) => {}
        // Another drive (a drive's trash restored to home, say): copy, then remove.
        Err(e) if e.raw_os_error() == Some(18) => {
            crate::ops::copy_tree(&entry.path, &target, &mut |_| true).map_err(|e| e.to_string())?;
            crate::ops::remove_tree(&entry.path).map_err(|e| e.to_string())?;
        }
        Err(e) => return Err(e.to_string()),
    }
    let _ = fs::remove_file(&info.info_file);
    Ok(target)
}

/// Delete one trashed item for good.
pub fn delete(entry: &Entry) -> Result<(), String> {
    crate::ops::remove_tree(&entry.path).map_err(|e| e.to_string())?;
    if let Some(info) = &entry.trash {
        let _ = fs::remove_file(&info.info_file);
    }
    Ok(())
}

/// Empty every trash.
pub fn empty() -> Result<(), String> {
    let mut first_error = None;
    for dir in trash_dirs() {
        for sub in ["files", "info"] {
            let Ok(read) = fs::read_dir(dir.join(sub)) else { continue };
            for item in read.filter_map(Result::ok) {
                if let Err(e) = crate::ops::remove_tree(&item.path()) {
                    first_error.get_or_insert(e.to_string());
                }
            }
        }
        let _ = fs::remove_file(dir.join("directorysizes"));
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_files_decode() {
        let text = "[Trash Info]\nPath=/home/u/My%20File.txt\nDeletionDate=2026-12-01T10:30:00\n";
        let (path, date) = parse_info(text, Path::new("/x/Trash"), None).unwrap();
        assert_eq!(path, PathBuf::from("/home/u/My File.txt"));
        assert!(date.is_some());
        let (relative, _) =
            parse_info("Path=docs/a.txt\n", Path::new("/mnt/usb/.Trash-1000"), Some(Path::new("/mnt/usb"))).unwrap();
        assert_eq!(relative, PathBuf::from("/mnt/usb/docs/a.txt"));
    }

    #[test]
    fn foreign_items_found_and_described() {
        let dir = std::env::temp_dir().join(format!("kista-foreign-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache/0.17")).unwrap();
        fs::write(dir.join("cache/0.17/a"), "").unwrap();
        fs::write(dir.join("top"), "").unwrap();
        // Everything here is ours.
        assert_eq!(foreign_items(&dir, unsafe_uid()), None);
        // Pretend to be someone else: only the topmost items are named, everything is counted.
        let found = foreign_items(&dir, unsafe_uid().wrapping_add(1)).unwrap();
        assert_eq!(found.count, 4);
        assert_eq!(found.roots, vec![PathBuf::from("cache"), PathBuf::from("top")]);
        fs::remove_dir_all(&dir).unwrap();

        let one = Foreign { count: 1, roots: vec!["b/.ruff_cache".into()], owner: 0 };
        assert_eq!(
            one.describe(),
            "1 item inside belongs to root, so you couldn't empty it from the trash: b/.ruff_cache"
        );
        let many = Foreign { count: 9, roots: vec!["a".into(), "b".into(), "c".into(), "d".into()], owner: 0 };
        assert_eq!(
            many.describe(),
            "9 items inside belong to root, so you couldn't empty them from the trash: a, b and 2 more places"
        );
    }

    #[test]
    fn mount_points_unescape() {
        assert_eq!(unescape_mount("/run/media/u/My\\040Drive"), "/run/media/u/My Drive");
    }
}
