//! Copying and pasting files with other apps, through the Wayland clipboard.
//!
//! Copied files are offered the ways other apps look for them: `x-special/gnome-copied-files`
//! (Nautilus and GTK apps, and the only one that says "cut"), `text/uri-list` (most others),
//! and plain text paths (editors and terminals). Pasting reads whichever of those is there.
//! The clipboard is served from a thread in Kista, as gpui's own clipboard only offers text.

use std::io::Read as _;
use std::path::PathBuf;

use wl_clipboard_rs::{copy, paste};

use crate::util::{file_uri, path_from_uri};

const GNOME: &str = "x-special/gnome-copied-files";
const URI_LIST: &str = "text/uri-list";

/// Files on the clipboard, and whether they were cut (to be moved on paste).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clip {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

/// Put files on the clipboard.
pub fn set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let uris: Vec<String> = paths.iter().map(|p| file_uri(p)).collect();
    let gnome = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
    let uri_list = format!("{}\r\n", uris.join("\r\n"));
    let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
    let bytes = |s: String| copy::Source::Bytes(s.into_bytes().into_boxed_slice());
    let sources = vec![
        copy::MimeSource { source: bytes(gnome), mime_type: copy::MimeType::Specific(GNOME.into()) },
        copy::MimeSource { source: bytes(uri_list), mime_type: copy::MimeType::Specific(URI_LIST.into()) },
        copy::MimeSource { source: bytes(text), mime_type: copy::MimeType::Text },
    ];
    copy::Options::new().copy_multi(sources).map_err(|e| e.to_string())
}

/// Copy text (a path, say) to the clipboard.
pub fn set_text(text: &str) -> Result<(), String> {
    copy::Options::new()
        .copy(copy::Source::Bytes(text.as_bytes().to_vec().into_boxed_slice()), copy::MimeType::Text)
        .map_err(|e| e.to_string())
}

/// The files on the clipboard now, if any.
pub fn get() -> Option<Clip> {
    let types = paste::get_mime_types(paste::ClipboardType::Regular, paste::Seat::Unspecified).ok()?;
    let read = |mime: &str| -> Option<String> {
        let (mut pipe, _) = paste::get_contents(
            paste::ClipboardType::Regular,
            paste::Seat::Unspecified,
            paste::MimeType::Specific(mime),
        )
        .ok()?;
        let mut text = String::new();
        pipe.read_to_string(&mut text).ok()?;
        Some(text)
    };
    if types.contains(GNOME) {
        return read(GNOME).and_then(|text| parse_gnome(&text));
    }
    if types.contains(URI_LIST) {
        return read(URI_LIST)
            .map(|text| Clip { paths: parse_uri_list(&text), cut: false })
            .filter(|c| !c.paths.is_empty());
    }
    // Plain text that is one absolute path per line, all of them existing.
    let text = read("text/plain;charset=utf-8").or_else(|| read("text/plain"))?;
    let paths: Vec<PathBuf> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect();
    (!paths.is_empty() && paths.iter().all(|p| p.is_absolute() && p.exists())).then_some(Clip { paths, cut: false })
}

/// Whether the clipboard holds files (for enabling Paste); cheap enough to call per menu.
fn parse_gnome(text: &str) -> Option<Clip> {
    let mut lines = text.lines();
    let cut = match lines.next()?.trim() {
        "cut" => true,
        "copy" => false,
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines.filter_map(|l| path_from_uri(l.trim())).collect();
    (!paths.is_empty()).then_some(Clip { paths, cut })
}

fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| if l.starts_with('/') { Some(PathBuf::from(l)) } else { path_from_uri(l) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_lists_say_cut_or_copy() {
        let clip = parse_gnome("cut\nfile:///tmp/a%20b\nfile:///tmp/c").unwrap();
        assert!(clip.cut);
        assert_eq!(clip.paths, vec![PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c")]);
        assert!(parse_gnome("hello\nfile:///x").is_none());
    }

    #[test]
    fn uri_lists_skip_comments() {
        assert_eq!(parse_uri_list("# c\r\nfile:///tmp/x\r\n"), vec![PathBuf::from("/tmp/x")]);
    }
}
