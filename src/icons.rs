//! Folder and file icons painted in the active theme's own colours.
//!
//! Omarchy's icon theme is a Yaru variant picked to sit near the theme's accent, so folders are
//! only ever roughly the right colour. Kista draws its own instead: a folder in the exact accent,
//! and a page for each kind of file in one of the theme's named colours, each with a Lucide
//! glyph (the set gpui-kit already ships) on it. They are SVGs built per colour and size, so
//! a theme change repaints every icon at once.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use gpui_kit::{AssetSource as _, Image, ImageFormat};

use crate::omarchy::IconColors;

/// The glyph on a folder that has a job: the home folder, the XDG user folders and the like.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FolderGlyph {
    Plain,
    Home,
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Templates,
    Public,
    Projects,
    Remote,
}

impl FolderGlyph {
    fn lucide(self) -> Option<&'static str> {
        Some(match self {
            FolderGlyph::Plain => return None,
            FolderGlyph::Home => "house",
            FolderGlyph::Desktop => "monitor",
            FolderGlyph::Documents => "file-text",
            FolderGlyph::Downloads => "arrow-down",
            FolderGlyph::Music => "music",
            FolderGlyph::Pictures => "image",
            FolderGlyph::Videos => "film",
            FolderGlyph::Templates => "layout-template",
            FolderGlyph::Public => "users",
            FolderGlyph::Projects => "code",
            FolderGlyph::Remote => "globe",
        })
    }
}

/// What kind of file a page icon stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Generic,
    Text,
    Code,
    Image,
    Video,
    Audio,
    Archive,
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Executable,
    Font,
    DiskImage,
    Package,
    Ebook,
    Web,
    Database,
    App,
}

impl FileKind {
    #[cfg(test)]
    pub const ALL: [FileKind; 19] = [
        FileKind::Generic,
        FileKind::Text,
        FileKind::Code,
        FileKind::Image,
        FileKind::Video,
        FileKind::Audio,
        FileKind::Archive,
        FileKind::Pdf,
        FileKind::Document,
        FileKind::Spreadsheet,
        FileKind::Presentation,
        FileKind::Executable,
        FileKind::Font,
        FileKind::DiskImage,
        FileKind::Package,
        FileKind::Ebook,
        FileKind::Web,
        FileKind::Database,
        FileKind::App,
    ];

    fn lucide(self) -> Option<&'static str> {
        Some(match self {
            FileKind::Generic => return None,
            FileKind::Text => "text-align-start",
            FileKind::Code => "code",
            FileKind::Image => "image",
            FileKind::Video => "clapperboard",
            FileKind::Audio => "music",
            FileKind::Archive => "archive",
            FileKind::Pdf => "book-open-text",
            FileKind::Document => "pilcrow",
            FileKind::Spreadsheet => "sheet",
            FileKind::Presentation => "presentation",
            FileKind::Executable => "square-terminal",
            FileKind::Font => "type",
            FileKind::DiskImage => "disc",
            FileKind::Package => "package",
            FileKind::Ebook => "book",
            FileKind::Web => "globe",
            FileKind::Database => "database",
            FileKind::App => "app-window",
        })
    }

    /// The theme colour a page of this kind is painted in.
    fn color(self, c: &IconColors) -> String {
        match self {
            FileKind::Generic | FileKind::Text => c.muted.clone(),
            FileKind::Code | FileKind::Spreadsheet => c.green.clone(),
            FileKind::Image | FileKind::Font => c.magenta.clone(),
            FileKind::Video | FileKind::Pdf => c.red.clone(),
            FileKind::Audio | FileKind::Web => c.cyan.clone(),
            FileKind::Archive | FileKind::Package => c.yellow.clone(),
            FileKind::Document | FileKind::Ebook => c.blue.clone(),
            FileKind::Presentation => c.orange.clone(),
            FileKind::Executable | FileKind::App | FileKind::DiskImage | FileKind::Database => c.accent.clone(),
        }
    }

    /// Classify a content type (as GIO names it), falling back on the file name.
    pub fn from_content_type(mime: &str, name: &str) -> FileKind {
        let lower = name.to_ascii_lowercase();
        let (major, minor) = mime.split_once('/').unwrap_or((mime, ""));
        let has = |needle: &str| minor.contains(needle);
        match major {
            "image" if minor == "vnd.djvu" => FileKind::Ebook,
            "image" => FileKind::Image,
            "video" => FileKind::Video,
            "audio" => FileKind::Audio,
            "font" => FileKind::Font,
            "text" => match minor {
                "plain" | "markdown" | "x-readme" | "x-log" => {
                    if lower.ends_with(".md") || minor == "markdown" || minor == "plain" || minor == "x-log" {
                        FileKind::Text
                    } else {
                        FileKind::Code
                    }
                }
                "html" | "xml" => FileKind::Web,
                "csv" | "tab-separated-values" => FileKind::Spreadsheet,
                "calendar" | "vcard" | "x-vcard" => FileKind::Text,
                _ => FileKind::Code,
            },
            "application" => {
                if minor == "pdf" || minor == "postscript" {
                    FileKind::Pdf
                } else if has("epub") || has("mobipocket") || has("fictionbook") || minor == "vnd.comicbook+zip" {
                    FileKind::Ebook
                } else if has("spreadsheet") || has("ms-excel") || has("sheet") {
                    FileKind::Spreadsheet
                } else if has("presentation") || has("powerpoint") {
                    FileKind::Presentation
                } else if has("wordprocessing") || has("opendocument.text") || minor == "msword" || minor == "rtf" {
                    FileKind::Document
                } else if has("iso9660")
                    || has("disk-image")
                    || has("cd-image")
                    || has("raw-disk")
                    || has("apple-diskimage")
                {
                    FileKind::DiskImage
                } else if has("alpm-package")
                    || has("debian") && has("package")
                    || minor == "x-rpm"
                    || has("flatpak")
                    || has("appimage")
                    || has("vnd.android.package")
                {
                    FileKind::Package
                } else if has("zip")
                    || has("tar")
                    || has("rar")
                    || has("7z")
                    || has("gzip")
                    || has("bzip")
                    || has("xz")
                    || has("zstd")
                    || has("lzma")
                    || has("lz4")
                    || has("compress")
                    || has("archive")
                    || has("cpio")
                    || has("java-archive")
                {
                    FileKind::Archive
                } else if has("executable") || has("sharedlib") || minor == "x-shellscript" && lower.ends_with(".run") {
                    FileKind::Executable
                } else if minor == "x-desktop" {
                    FileKind::App
                } else if has("sqlite") || has("x-sql") {
                    FileKind::Database
                } else if has("font") {
                    FileKind::Font
                } else if has("json")
                    || has("javascript")
                    || has("typescript")
                    || has("x-shellscript")
                    || has("toml")
                    || has("yaml")
                    || has("x-perl")
                    || has("x-python")
                    || has("x-ruby")
                    || has("x-php")
                    || has("xml")
                    || has("x-wine-extension")
                    || has("sql")
                {
                    FileKind::Code
                } else if has("xhtml") {
                    FileKind::Web
                } else {
                    FileKind::Generic
                }
            }
            _ => FileKind::Generic,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconKind {
    Folder(FolderGlyph),
    File(FileKind),
}

/// The icon for `kind`, `size` pixels across. Built once per kind, size and theme, so every
/// frame hands gpui the same image (and gpui keeps the rasterized copy).
pub fn icon(kind: IconKind, size: f32, colors: &IconColors) -> Arc<Image> {
    let size = bucket(size);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .entry((kind, size))
        .or_insert_with(|| Arc::new(Image::from_bytes(ImageFormat::Svg, svg(kind, size, colors).into_bytes())))
        .clone()
}

/// Forget every icon, for a theme change.
pub fn clear_cache() {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

type Cache = Mutex<HashMap<(IconKind, u32), Arc<Image>>>;
static CACHE: LazyLock<Cache> = LazyLock::new(Default::default);

/// gpui rasterizes an SVG image at twice its own size, so the SVG's size is the largest it
/// will be shown at, rounded up to a few steps so zooming doesn't build a new image per pixel.
fn bucket(size: f32) -> u32 {
    [16, 24, 32, 48, 64, 96, 128, 192, 256].into_iter().find(|b| *b as f32 >= size).unwrap_or(256)
}

/// A Lucide icon's shapes (the inside of its `<svg>`), for drawing on a folder or page.
fn glyph(name: &str) -> Option<String> {
    let bytes: Cow<'static, [u8]> = gpui_kit::assets::AllAssets.load(&format!("icons/{name}.svg")).ok()??;
    let text = String::from_utf8(bytes.into_owned()).ok()?;
    let open = text.find("<svg")?;
    let start = open + text[open..].find('>')? + 1;
    let end = text.rfind("</svg>")?;
    Some(text[start..end].to_string())
}

/// The SVG for `kind` at `size` pixels, on a 64-unit grid.
pub fn svg(kind: IconKind, size: u32, c: &IconColors) -> String {
    let body = match kind {
        IconKind::Folder(glyph_kind) => folder(glyph_kind, c),
        IconKind::File(file_kind) => page(file_kind, c),
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 64 64">{body}</svg>"#
    )
}

fn folder(glyph_kind: FolderGlyph, c: &IconColors) -> String {
    let accent = &c.accent;
    let back = mix(accent, "#000000", 0.28);
    let top = mix(accent, "#ffffff", 0.14);
    let paper = mix(&c.background, "#ffffff", if c.light { 0.9 } else { 0.82 });
    let emblem = mix(accent, "#000000", 0.5);
    let glyph_svg = glyph_kind.lucide().and_then(glyph).map(|shapes| {
        format!(
            r#"<g transform="translate(22 27) scale(0.8333)" fill="none" stroke="{emblem}" stroke-opacity="0.75" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">{shapes}</g>"#
        )
    });
    format!(
        r##"<defs><linearGradient id="f" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{top}"/><stop offset="1" stop-color="{accent}"/></linearGradient></defs>
<path d="M6 13a4 4 0 0 1 4-4h13.2a4 4 0 0 1 2.9 1.2L30 14h24a4 4 0 0 1 4 4v32a4 4 0 0 1-4 4H10a4 4 0 0 1-4-4Z" fill="{back}"/>
<rect x="10" y="17" width="44" height="22" rx="2" fill="{paper}"/>
<path d="M6 25a4 4 0 0 1 4-4h44a4 4 0 0 1 4 4v25a4 4 0 0 1-4 4H10a4 4 0 0 1-4-4Z" fill="url(#f)"/>
<path d="M6 25a4 4 0 0 1 4-4h44a4 4 0 0 1 4 4" fill="none" stroke="#ffffff" stroke-opacity="0.25" stroke-width="1"/>
{}"##,
        glyph_svg.unwrap_or_default()
    )
}

fn page(kind: FileKind, c: &IconColors) -> String {
    let color = kind.color(c);
    let raised = if c.light { mix(&c.background, "#ffffff", 0.85) } else { mix(&c.background, &c.foreground, 0.14) };
    let fill = mix(&raised, &color, 0.12);
    let edge = mix(&color, &c.background, 0.35);
    let fold = mix(&color, &raised, 0.35);
    let glyph_svg = kind.lucide().and_then(glyph).map(|shapes| {
        format!(
            r#"<g transform="translate(19.5 25) scale(1.0417)" fill="none" stroke="{color}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{shapes}</g>"#
        )
    });
    // A plain page gets a few lines of "text" instead of a glyph.
    let lines = if glyph_svg.is_none() {
        let line = mix(&color, &raised, 0.4);
        format!(
            r#"<g stroke="{line}" stroke-width="2.5" stroke-linecap="round"><path d="M21 30h22M21 37h22M21 44h14"/></g>"#
        )
    } else {
        String::new()
    };
    format!(
        r#"<path d="M16 5h22l14 14v37a3 3 0 0 1-3 3H16a3 3 0 0 1-3-3V8a3 3 0 0 1 3-3Z" fill="{fill}" stroke="{edge}" stroke-width="1.5" stroke-linejoin="round"/>
<path d="M38 5v11a3 3 0 0 0 3 3h11Z" fill="{fold}" stroke="{edge}" stroke-width="1.5" stroke-linejoin="round"/>
{lines}{}"#,
        glyph_svg.unwrap_or_default()
    )
}

fn rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() < 6 {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some((p(0)?, p(2)?, p(4)?))
}

/// `a` moved `amount` of the way to `b`, as `#rrggbb` (`a` itself if either doesn't parse).
pub fn mix(a: &str, b: &str, amount: f64) -> String {
    match (rgb(a), rgb(b)) {
        (Some((r1, g1, b1)), Some((r2, g2, b2))) => {
            let m = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * amount).round().clamp(0.0, 255.0) as u8;
            format!("#{:02x}{:02x}{:02x}", m(r1, r2), m(g1, g2), m(b1, b2))
        }
        _ => a.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOLDERS: [FolderGlyph; 12] = [
        FolderGlyph::Plain,
        FolderGlyph::Home,
        FolderGlyph::Desktop,
        FolderGlyph::Documents,
        FolderGlyph::Downloads,
        FolderGlyph::Music,
        FolderGlyph::Pictures,
        FolderGlyph::Videos,
        FolderGlyph::Templates,
        FolderGlyph::Public,
        FolderGlyph::Projects,
        FolderGlyph::Remote,
    ];

    /// Every icon parses and draws, and every glyph it names exists.
    #[test]
    fn every_icon_draws() {
        let colors = IconColors::default();
        let kinds =
            FOLDERS.iter().map(|g| IconKind::Folder(*g)).chain(FileKind::ALL.iter().map(|k| IconKind::File(*k)));
        for kind in kinds {
            match kind {
                IconKind::Folder(g) => assert!(g.lucide().is_none_or(|n| glyph(n).is_some()), "{g:?}"),
                IconKind::File(k) => assert!(k.lucide().is_none_or(|n| glyph(n).is_some()), "{k:?}"),
            }
            let text = svg(kind, 48, &colors);
            let tree =
                resvg::usvg::Tree::from_str(&text, &Default::default()).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
            let mut pixmap = resvg::tiny_skia::Pixmap::new(48, 48).unwrap();
            resvg::render(&tree, Default::default(), &mut pixmap.as_mut());
            assert!(pixmap.pixels().iter().any(|p| p.alpha() > 0), "{kind:?} draws nothing");
        }
    }

    #[test]
    fn content_types_sort_into_kinds() {
        let k = FileKind::from_content_type;
        assert_eq!(k("image/png", "a.png"), FileKind::Image);
        assert_eq!(k("application/pdf", "a.pdf"), FileKind::Pdf);
        assert_eq!(k("text/x-rust", "a.rs"), FileKind::Code);
        assert_eq!(k("text/plain", "a.txt"), FileKind::Text);
        assert_eq!(k("text/markdown", "README.md"), FileKind::Text);
        assert_eq!(k("application/zip", "a.zip"), FileKind::Archive);
        assert_eq!(k("application/x-compressed-tar", "a.tar.gz"), FileKind::Archive);
        assert_eq!(
            k("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "a.xlsx"),
            FileKind::Spreadsheet
        );
        assert_eq!(
            k("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "a.docx"),
            FileKind::Document
        );
        assert_eq!(k("application/x-iso9660-image", "a.iso"), FileKind::DiskImage);
        assert_eq!(k("application/x-alpm-package", "a.pkg.tar.zst"), FileKind::Package);
        assert_eq!(k("application/json", "a.json"), FileKind::Code);
        assert_eq!(k("application/x-desktop", "a.desktop"), FileKind::App);
        assert_eq!(k("application/octet-stream", "a.bin"), FileKind::Generic);
    }

    #[test]
    fn sizes_round_up_to_a_bucket() {
        assert_eq!(bucket(20.), 24);
        assert_eq!(bucket(96.), 96);
        assert_eq!(bucket(500.), 256);
    }
}
