//! Thumbnails, per the freedesktop thumbnail spec, so they are shared with Nautilus and every
//! other app: `~/.cache/thumbnails/{normal,large,x-large}/<md5 of the URI>.png`, each marked
//! with the file's URI and modification time so a changed file gets a new one.
//!
//! Images the `image` crate reads are scaled here; everything else (videos, PDFs, office
//! files, fonts) goes through the system's `.thumbnailer` entries, as GNOME does. Work happens
//! on a few background threads, only for the files the view is showing.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::{App, Global, Image, ImageFormat};
use md5::{Digest as _, Md5};

use crate::util::{cache_home, file_uri};

/// The spec's sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Normal,
    Large,
    XLarge,
}

impl Class {
    fn pixels(self) -> u32 {
        match self {
            Class::Normal => 128,
            Class::Large => 256,
            Class::XLarge => 512,
        }
    }

    fn dir(self) -> &'static str {
        match self {
            Class::Normal => "normal",
            Class::Large => "large",
            Class::XLarge => "x-large",
        }
    }

    /// The smallest size that stays sharp for an icon `shown` device pixels across.
    pub fn for_pixels(shown: f32) -> Class {
        if shown <= 128. {
            Class::Normal
        } else if shown <= 256. {
            Class::Large
        } else {
            Class::XLarge
        }
    }
}

#[derive(Clone)]
enum State {
    Pending,
    Ready(Arc<Image>),
    Failed,
}

type Key = (PathBuf, Class, Option<SystemTime>);

/// The thumbnails made or found so far, and the queue to the workers.
pub struct Thumbs {
    cache: HashMap<Key, (State, u64)>,
    tick: u64,
    tx: smol::channel::Sender<Request>,
}

impl Global for Thumbs {}

struct Request {
    key: Key,
    mime: String,
    remote: bool,
}

const KEEP: usize = 1500;

/// Start the workers. Finished thumbnails redraw the windows (at most every 60 ms).
pub fn init(cx: &mut App) {
    let (tx, rx) = smol::channel::unbounded::<Request>();
    let (done_tx, done_rx) = smol::channel::unbounded::<(Key, Option<Arc<Image>>)>();
    let workers = std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(2).clamp(1, 4);
    for _ in 0..workers {
        let rx = rx.clone();
        let done = done_tx.clone();
        std::thread::Builder::new()
            .name("kista-thumbs".into())
            .spawn(move || {
                while let Ok(req) = rx.recv_blocking() {
                    let image = make(&req).map(|bytes| Arc::new(Image::from_bytes(ImageFormat::Png, bytes)));
                    if done.send_blocking((req.key, image)).is_err() {
                        break;
                    }
                }
            })
            .expect("start a thumbnail thread");
    }
    cx.set_global(Thumbs { cache: HashMap::new(), tick: 0, tx });
    cx.spawn(async move |cx| {
        while let Ok(first) = done_rx.recv().await {
            let mut batch = vec![first];
            cx.background_executor().timer(Duration::from_millis(60)).await;
            while let Ok(more) = done_rx.try_recv() {
                batch.push(more);
            }
            cx.update(|cx| {
                let thumbs = cx.global_mut::<Thumbs>();
                for (key, image) in batch {
                    thumbs.tick += 1;
                    let state = image.map(State::Ready).unwrap_or(State::Failed);
                    thumbs.cache.insert(key, (state, thumbs.tick));
                }
                thumbs.trim();
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

impl Thumbs {
    fn trim(&mut self) {
        if self.cache.len() <= KEEP {
            return;
        }
        let mut ticks: Vec<u64> = self.cache.values().map(|(_, t)| *t).collect();
        ticks.sort_unstable();
        let cut = ticks[self.cache.len() - KEEP];
        self.cache.retain(|_, (state, t)| *t >= cut || matches!(state, State::Pending));
    }
}

/// The thumbnail for a file, if it has one yet. Asks for it the first time.
pub fn get(
    cx: &mut App,
    path: &Path,
    mime: &str,
    modified: Option<SystemTime>,
    class: Class,
    remote: bool,
) -> Option<Arc<Image>> {
    let thumbs = cx.try_global::<Thumbs>()?;
    let key = (path.to_path_buf(), class, modified);
    match thumbs.cache.get(&key) {
        Some((State::Ready(image), _)) => return Some(image.clone()),
        Some(_) => return None,
        None => {}
    }
    let thumbs = cx.global_mut::<Thumbs>();
    thumbs.tick += 1;
    let tick = thumbs.tick;
    thumbs.cache.insert(key.clone(), (State::Pending, tick));
    let _ = thumbs.tx.try_send(Request { key, mime: mime.to_string(), remote });
    None
}

/// Whether a file of this type can have a thumbnail at all.
pub fn supported(mime: &str) -> bool {
    native_format(mime).is_some() || thumbnailer_for(mime).is_some()
}

fn native_format(mime: &str) -> Option<image::ImageFormat> {
    Some(match mime {
        "image/png" | "image/apng" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/gif" => image::ImageFormat::Gif,
        "image/webp" => image::ImageFormat::WebP,
        "image/bmp" | "image/x-bmp" => image::ImageFormat::Bmp,
        "image/x-icon" | "image/vnd.microsoft.icon" => image::ImageFormat::Ico,
        "image/x-tga" => image::ImageFormat::Tga,
        "image/qoi" => image::ImageFormat::Qoi,
        "image/x-portable-pixmap"
        | "image/x-portable-anymap"
        | "image/x-portable-graymap"
        | "image/x-portable-bitmap" => image::ImageFormat::Pnm,
        _ => return None,
    })
}

/// A `.thumbnailer` entry: the command line, and the types it handles.
#[derive(Clone, Debug)]
struct Thumbnailer {
    exec: String,
    mimes: Vec<String>,
}

static THUMBNAILERS: LazyLock<Vec<Thumbnailer>> = LazyLock::new(load_thumbnailers);

fn load_thumbnailers() -> Vec<Thumbnailer> {
    let mut dirs = vec![crate::util::xdg_data_home().join("thumbnailers")];
    let data = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(data.split(':').filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("thumbnailers")));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(read) = fs::read_dir(&dir) else { continue };
        let mut files: Vec<PathBuf> = read.filter_map(Result::ok).map(|e| e.path()).collect();
        files.sort();
        for file in files {
            let Some(name) = file.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            if !name.ends_with(".thumbnailer") || !seen.insert(name) {
                continue;
            }
            if let Some(t) = fs::read_to_string(&file).ok().and_then(|text| parse_thumbnailer(&text)) {
                out.push(t);
            }
        }
    }
    out
}

fn parse_thumbnailer(text: &str) -> Option<Thumbnailer> {
    let mut exec = None;
    let mut try_exec = None;
    let mut mimes = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("Exec=") {
            exec = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("TryExec=") {
            try_exec = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("MimeType=") {
            mimes = v.split(';').map(str::trim).filter(|m| !m.is_empty()).map(String::from).collect();
        }
    }
    if let Some(t) = try_exec {
        let found = if t.starts_with('/') { Path::new(&t).exists() } else { crate::util::have(&t) };
        if !found {
            return None;
        }
    }
    Some(Thumbnailer { exec: exec?, mimes })
}

fn thumbnailer_for(mime: &str) -> Option<&'static Thumbnailer> {
    let list: &'static Vec<Thumbnailer> = &THUMBNAILERS;
    list.iter()
        .find(|t| t.mimes.iter().any(|m| m == mime))
        .or_else(|| list.iter().find(|t| t.mimes.iter().any(|m| gio::content_type_is_a(mime, m))))
}

fn md5_hex(text: &str) -> String {
    let digest = Md5::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn cache_file(class: Class, uri: &str) -> PathBuf {
    cache_home().join("thumbnails").join(class.dir()).join(format!("{}.png", md5_hex(uri)))
}

fn fail_file(uri: &str) -> PathBuf {
    cache_home().join("thumbnails/fail/kista-1.0").join(format!("{}.png", md5_hex(uri)))
}

fn mtime_secs(t: Option<SystemTime>) -> u64 {
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// The PNG bytes of a thumbnail for the request: from the cache when it is current, else made
/// (and cached). `None` when the file can't have one.
fn make(req: &Request) -> Option<Vec<u8>> {
    let (path, class, modified) = &req.key;
    let uri = file_uri(path);
    let mtime = mtime_secs(*modified);
    let cached = cache_file(*class, &uri);
    if let Ok(bytes) = fs::read(&cached)
        && stamp_matches(&bytes, mtime)
    {
        return Some(bytes);
    }
    let failed = fail_file(&uri);
    if fs::read(&failed).is_ok_and(|b| stamp_matches(&b, mtime)) {
        return None;
    }
    if req.remote {
        return None;
    }
    let image = match native_format(&req.mime) {
        Some(format) => scale_native(path, format, class.pixels()),
        None => run_thumbnailer(path, &uri, &req.mime, class.pixels()),
    };
    let Some(image) = image else {
        let _ = write_png(&failed, &image::RgbaImage::new(1, 1), &uri, mtime);
        return None;
    };
    let _ = write_png(&cached, &image, &uri, mtime);
    fs::read(&cached).ok().or_else(|| encode(&image, &uri, mtime))
}

/// A picture of the file, at most `size` pixels a side, made afresh and not cached. Slow: run it
/// off the UI thread.
pub fn picture(path: &Path, mime: &str, size: u32) -> Option<image::RgbaImage> {
    match native_format(mime) {
        Some(format) => scale_native(path, format, size),
        None => run_thumbnailer(path, &file_uri(path), mime, size),
    }
}

fn stamp_matches(png_bytes: &[u8], mtime: u64) -> bool {
    let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    let Ok(reader) = decoder.read_info() else { return false };
    reader
        .info()
        .uncompressed_latin1_text
        .iter()
        .any(|chunk| chunk.keyword == "Thumb::MTime" && chunk.text.trim().parse::<u64>().ok() == Some(mtime))
}

fn scale_native(path: &Path, format: image::ImageFormat, size: u32) -> Option<image::RgbaImage> {
    use image::ImageDecoder as _;
    let file = std::io::BufReader::new(fs::File::open(path).ok()?);
    let mut reader = image::ImageReader::with_format(file, format);
    reader.limits(image::Limits::default());
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Some(shrink(img, size))
}

fn shrink(img: image::DynamicImage, size: u32) -> image::RgbaImage {
    if img.width() <= size && img.height() <= size { img.to_rgba8() } else { img.thumbnail(size, size).to_rgba8() }
}

/// Run the `.thumbnailer` for this type into a scratch file, and read it back.
fn run_thumbnailer(path: &Path, uri: &str, mime: &str, size: u32) -> Option<image::RgbaImage> {
    let t = thumbnailer_for(mime)?;
    let out = std::env::temp_dir().join(format!(
        "kista-thumb-{}-{}.png",
        std::process::id(),
        md5_hex(&format!("{uri}{size}{:?}", std::thread::current().id()))
    ));
    let args = expand_exec(&t.exec, path, uri, &out, size)?;
    let (program, rest) = args.split_first()?;
    let mut child = std::process::Command::new(program)
        .args(rest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let started = std::time::Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() > Duration::from_secs(20) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break false,
        }
    };
    let image = ok.then(|| image::open(&out).ok()).flatten().map(|img| shrink(img, size));
    let _ = fs::remove_file(&out);
    image
}

/// The Exec line with its `%i %u %o %s %%` codes filled in, split into arguments.
fn expand_exec(exec: &str, path: &Path, uri: &str, out: &Path, size: u32) -> Option<Vec<String>> {
    let words = glib::shell_parse_argv(exec).ok()?;
    Some(
        words
            .iter()
            .map(|w| {
                let w = w.to_string_lossy();
                let mut s = String::new();
                let mut chars = w.chars();
                while let Some(c) = chars.next() {
                    if c != '%' {
                        s.push(c);
                        continue;
                    }
                    match chars.next() {
                        Some('i') => s.push_str(&path.to_string_lossy()),
                        Some('u') => s.push_str(uri),
                        Some('o') => s.push_str(&out.to_string_lossy()),
                        Some('s') => s.push_str(&size.to_string()),
                        Some('%') => s.push('%'),
                        Some(other) => {
                            s.push('%');
                            s.push(other);
                        }
                        None => s.push('%'),
                    }
                }
                s
            })
            .collect(),
    )
}

fn encode(image: &image::RgbaImage, uri: &str, mtime: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, image.width(), image.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.add_text_chunk("Thumb::URI".into(), uri.into()).ok()?;
        encoder.add_text_chunk("Thumb::MTime".into(), mtime.to_string()).ok()?;
        encoder.add_text_chunk("Software".into(), "Kista".into()).ok()?;
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(image.as_raw()).ok()?;
    }
    Some(bytes)
}

/// Write a thumbnail atomically with 0600 permissions, as the spec asks.
fn write_png(file: &Path, image: &image::RgbaImage, uri: &str, mtime: u64) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let dir = file.parent().ok_or_else(|| std::io::Error::other("no folder"))?;
    fs::create_dir_all(dir)?;
    let bytes = encode(image, uri, mtime).ok_or_else(|| std::io::Error::other("encode"))?;
    let tmp = dir.join(format!(".kista-{}.png", std::process::id()));
    {
        let f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        let mut w = BufWriter::new(f);
        w.write_all(&bytes)?;
        w.flush()?;
    }
    fs::rename(&tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_names_follow_the_spec() {
        // The spec's own example.
        assert_eq!(md5_hex("file:///home/jens/photos/me.png"), "c6ee772d9e49320e97ec29a7eb5b1697");
    }

    #[test]
    fn exec_codes_expand() {
        let args = expand_exec(
            "thumb -s %s %u %o --i=%i 100%%",
            Path::new("/a b.pdf"),
            "file:///a%20b.pdf",
            Path::new("/t.png"),
            256,
        )
        .unwrap();
        assert_eq!(args, vec!["thumb", "-s", "256", "file:///a%20b.pdf", "/t.png", "--i=/a b.pdf", "100%"]);
    }

    #[test]
    fn a_made_thumbnail_carries_its_stamp() {
        let img = image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 255]));
        let bytes = encode(&img, "file:///x", 42).unwrap();
        assert!(stamp_matches(&bytes, 42));
        assert!(!stamp_matches(&bytes, 43));
    }
}
