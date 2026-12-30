//! Quick Look: what a file's preview shows. Pictures (and anything with a thumbnailer: videos,
//! PDFs, fonts) are drawn large, text shows its beginning, and the rest gets its icon.
//!
//! `Pane` owns the popup; this reads the file, off the UI thread.

use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::{RenderImage, SharedString};

/// The longest side of a picture, in pixels: enough for most windows, without holding a camera
/// photo's full size in video memory.
const PICTURE: u32 = 2048;
/// How much of a text file is shown.
const TEXT: usize = 64 * 1024;

#[derive(Clone)]
pub enum Content {
    Loading,
    /// The picture and its size in pixels.
    Picture(Arc<RenderImage>, (f32, f32)),
    /// The text, and whether the file goes on after it.
    Text(SharedString, bool),
    /// Nothing to show but the icon.
    Icon,
}

/// Reads what to show for a file. Slow: run it off the UI thread.
pub fn load(path: &Path, mime: &str) -> Content {
    // Reading a pipe or a device could wait forever.
    if !fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Content::Icon;
    }
    // An SVG is text too, but it's the picture people want.
    if !mime.starts_with("image/")
        && gio::content_type_is_a(mime, "text/plain")
        && let Some((text, more)) = read_text(path)
    {
        return Content::Text(text.into(), more);
    }
    match crate::thumbs::picture(path, mime, PICTURE) {
        Some(image) => {
            let size = (image.width() as f32, image.height() as f32);
            Content::Picture(Arc::new(RenderImage::new(vec![image::Frame::new(bgra(image))])), size)
        }
        None => Content::Icon,
    }
}

/// gpui draws BGRA.
fn bgra(mut image: image::RgbaImage) -> image::RgbaImage {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    image
}

fn read_text(path: &Path) -> Option<(String, bool)> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(TEXT as u64 + 1).read_to_end(&mut bytes).ok()?;
    let more = bytes.len() > TEXT;
    bytes.truncate(TEXT);
    text_of(&bytes, more).map(|text| (text, more))
}

/// The bytes as text to draw; `None` when they're empty or aren't text after all.
fn text_of(bytes: &[u8], cut: bool) -> Option<String> {
    if bytes.is_empty() || bytes.contains(&0) {
        return None;
    }
    let bytes = match std::str::from_utf8(bytes) {
        // Cut in the middle of a character: leave that character out.
        Err(e) if cut && e.error_len().is_none() => &bytes[..e.valid_up_to()],
        _ => bytes,
    };
    let text = String::from_utf8_lossy(bytes);
    Some(text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\t', "    "))
}

/// The size to draw a picture at: its own, or smaller to fit the room there is.
pub fn fit(picture: (f32, f32), room: (f32, f32)) -> (f32, f32) {
    let (w, h) = (picture.0.max(1.), picture.1.max(1.));
    let scale = (room.0 / w).min(room.1 / h).clamp(0., 1.);
    (w * scale, h * scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cleaned_up() {
        assert_eq!(text_of(b"a\tb\r\nc", false).as_deref(), Some("a    b\nc"));
        assert_eq!(text_of("\u{feff}hi".as_bytes(), false).as_deref(), Some("hi"));
        assert_eq!(text_of(b"", false), None);
        assert_eq!(text_of(b"PK\0\x01", false), None);
    }

    #[test]
    fn a_cut_character_is_left_out() {
        let bytes = "aé".as_bytes();
        assert_eq!(text_of(&bytes[..2], true).as_deref(), Some("a"));
        // Not cut, so the bad byte is the file's own.
        assert_eq!(text_of(&bytes[..2], false).as_deref(), Some("a\u{fffd}"));
    }

    #[test]
    fn pictures_shrink_but_dont_grow() {
        assert_eq!(fit((1000., 500.), (500., 500.)), (500., 250.));
        assert_eq!(fit((500., 1000.), (500., 500.)), (250., 500.));
        assert_eq!(fit((16., 16.), (500., 500.)), (16., 16.));
    }

    #[test]
    fn files_load_as_what_they_are() {
        let dir = std::env::temp_dir().join(format!("kista-quicklook-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (txt, png) = (dir.join("a.txt"), dir.join("a.png"));
        fs::write(&txt, "x".repeat(TEXT + 5)).unwrap();
        image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255])).save(&png).unwrap();
        assert!(matches!(load(&txt, "text/plain"), Content::Text(t, true) if t.len() == TEXT));
        match load(&png, "image/png") {
            Content::Picture(image, size) => {
                assert_eq!(size, (3., 2.));
                assert_eq!(&image.as_bytes(0).unwrap()[..4], &[3, 2, 1, 255]);
            }
            _ => panic!("not a picture"),
        }
        assert!(matches!(load(&dir, "inode/directory"), Content::Icon));
        fs::remove_dir_all(&dir).unwrap();
    }
}
