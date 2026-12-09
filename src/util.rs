//! Small helpers shared across Kista: home and `~`, sizes and dates the way Nautilus shows
//! them, free names for copies, and running helper programs detached.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use std::process::{Command, Stdio};
use std::time::SystemTime;

use chrono::{DateTime, Datelike as _, Local};

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => PathBuf::from(path),
    }
}

/// A path for people: the home folder as `~`.
pub fn display_path(path: &Path) -> String {
    let home = home_dir();
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The login name for `uid`, or the number when `/etc/passwd` doesn't list it.
pub fn user_name(uid: u32) -> String {
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.split(':').nth(2) == Some(&uid.to_string()))
                .and_then(|l| l.split(':').next().map(String::from))
        })
        .unwrap_or_else(|| uid.to_string())
}

/// `XDG_CONFIG_HOME/kista`.
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("kista")
}

/// `XDG_DATA_HOME/kista`.
pub fn data_dir() -> PathBuf {
    xdg_data_home().join("kista")
}

pub fn xdg_data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home_dir().join(".local/share"))
}

pub fn cache_home() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home_dir().join(".cache"))
}

/// A size as GLib's `g_format_size` writes it (decimal units): "980 bytes", "1.2 kB", "3.4 GB".
pub fn format_size(bytes: u64) -> String {
    if bytes < 1000 {
        return if bytes == 1 { "1 byte".into() } else { format!("{bytes} bytes") };
    }
    let units = ["kB", "MB", "GB", "TB", "PB", "EB"];
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < units.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", units[unit])
}

/// "3 items", "1 item", "Empty".
pub fn format_count(n: usize) -> String {
    match n {
        0 => "Empty".into(),
        1 => "1 item".into(),
        n => format!("{n} items"),
    }
}

/// A modification time the way Nautilus's list shows it: the time for today, "Yesterday",
/// the weekday within a week, the day and month this year, and the full date before that.
pub fn format_date(time: SystemTime, now: SystemTime) -> String {
    let t: DateTime<Local> = time.into();
    let n: DateTime<Local> = now.into();
    let days = n.date_naive().signed_duration_since(t.date_naive()).num_days();
    if days == 0 {
        t.format("%H:%M").to_string()
    } else if days == 1 {
        format!("Yesterday {}", t.format("%H:%M"))
    } else if (2..7).contains(&days) {
        t.format("%a %H:%M").to_string()
    } else if t.year() == n.year() {
        t.format("%-d %b").to_string()
    } else {
        t.format("%-d %b %Y").to_string()
    }
}

/// A full timestamp, for the properties dialog.
pub fn format_date_full(time: SystemTime) -> String {
    let t: DateTime<Local> = time.into();
    t.format("%A %-d %B %Y, %H:%M:%S").to_string()
}

/// `name` split into stem and extension the way people read it: `archive.tar.gz` keeps
/// `.tar.gz` together, a dotfile has no extension.
pub fn split_extension(name: &str) -> (&str, &str) {
    for double in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tar.lz", ".tar.Z"] {
        if name.len() > double.len() && name.to_ascii_lowercase().ends_with(double) {
            let cut = name.len() - double.len();
            return (&name[..cut], &name[cut..]);
        }
    }
    match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(ix) => (&name[..ix], &name[ix..]),
    }
}

/// A name in `dir` that doesn't exist yet: `name` itself, else "stem (copy).ext", then
/// "stem (copy 2).ext" and on.
pub fn free_copy_name(dir: &Path, name: &str) -> String {
    free_name_with(dir, name, |stem, ext, n| match n {
        1 => format!("{stem} (copy){ext}"),
        n => format!("{stem} (copy {n}){ext}"),
    })
}

/// A name in `dir` that doesn't exist yet: `name`, else "stem (2).ext", "stem (3).ext"…
pub fn free_name(dir: &Path, name: &str) -> String {
    free_name_with(dir, name, |stem, ext, n| format!("{stem} ({}){ext}", n + 1))
}

fn free_name_with(dir: &Path, name: &str, make: impl Fn(&str, &str, usize) -> String) -> String {
    if !dir.join(name).exists() && dir.join(name).symlink_metadata().is_err() {
        return name.to_string();
    }
    let is_dir = dir.join(name).is_dir();
    let (stem, ext) = if is_dir { (name, "") } else { split_extension(name) };
    // A name that is already "x (copy)" counts on from there instead of nesting.
    let stem = stem.strip_suffix(" (copy)").unwrap_or(stem);
    (1..)
        .map(|n| make(stem, ext, n))
        .find(|candidate| dir.join(candidate).symlink_metadata().is_err())
        .expect("some name is free")
}

/// Whether `name` can be a file name: not empty, not `.`/`..`, no `/`.
pub fn name_problem(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        Some("A name can't be empty.")
    } else if name.contains('/') {
        Some("A name can't contain “/”.")
    } else if name == "." || name == ".." {
        Some("“.” and “..” are taken.")
    } else if name.len() > 255 {
        Some("That name is too long.")
    } else {
        None
    }
}

/// Run a program without waiting, cut loose from Kista so it outlives it.
pub fn spawn_detached<I, S>(program: &str, args: I, dir: Option<&Path>) -> std::io::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    use std::os::unix::process::CommandExt as _;
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    // A new session: closing Kista (or its terminal) doesn't take the program with it.
    unsafe {
        cmd.pre_exec(|| {
            libc_setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    // Reap it in the background so it never lingers as a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

unsafe extern "C" {
    fn setsid() -> i32;
}

fn libc_setsid() {
    unsafe {
        setsid();
    }
}

/// Whether `program` is on `PATH`.
pub fn have(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

/// A `file://` URI for a local path, percent-encoded the way GLib does.
pub fn file_uri(path: &Path) -> String {
    gio::File::for_path(path).uri().to_string()
}

/// The local path a `file://` URI names.
pub fn path_from_uri(uri: &str) -> Option<PathBuf> {
    gio::File::for_uri(uri).path()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn sizes_read_like_glib() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1), "1 byte");
        assert_eq!(format_size(999), "999 bytes");
        assert_eq!(format_size(1000), "1.0 kB");
        assert_eq!(format_size(1_234_567), "1.2 MB");
        assert_eq!(format_size(999_999_999), "1.0 GB");
    }

    #[test]
    fn extensions_keep_double_ones_together() {
        assert_eq!(split_extension("a.txt"), ("a", ".txt"));
        assert_eq!(split_extension("x.tar.gz"), ("x", ".tar.gz"));
        assert_eq!(split_extension(".bashrc"), (".bashrc", ""));
        assert_eq!(split_extension("Makefile"), ("Makefile", ""));
    }

    #[test]
    fn copy_names_count_up() {
        let dir = std::env::temp_dir().join(format!("kista-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_copy_name(&dir, "a.txt"), "a.txt");
        std::fs::write(dir.join("a.txt"), "").unwrap();
        assert_eq!(free_copy_name(&dir, "a.txt"), "a (copy).txt");
        std::fs::write(dir.join("a (copy).txt"), "").unwrap();
        assert_eq!(free_copy_name(&dir, "a.txt"), "a (copy 2).txt");
        assert_eq!(free_copy_name(&dir, "a (copy).txt"), "a (copy 2).txt");
        assert_eq!(free_name(&dir, "a.txt"), "a (2).txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dates_get_shorter_when_recent() {
        let now = SystemTime::now();
        assert!(format_date(now, now).contains(':'));
        assert!(format_date(now - Duration::from_secs(400 * 86400), now).len() >= 10);
    }

    #[test]
    fn names_are_checked() {
        assert!(name_problem("").is_some());
        assert!(name_problem("a/b").is_some());
        assert!(name_problem("..").is_some());
        assert!(name_problem("ok.txt").is_none());
    }
}
