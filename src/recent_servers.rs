//! Servers connected to from Other Locations or the location bar, newest first, so they can be
//! reached again with a click.

use std::fs;
use std::path::PathBuf;

const KEEP: usize = 10;

fn file() -> PathBuf {
    crate::util::data_dir().join("servers")
}

pub fn list() -> Vec<String> {
    fs::read_to_string(file())
        .map(|t| t.lines().filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

pub fn remember(uri: &str) {
    let uri = uri.trim();
    if uri.is_empty() || uri.starts_with("file://") {
        return;
    }
    let mut all = list();
    all.retain(|u| u != uri);
    all.insert(0, uri.to_string());
    all.truncate(KEEP);
    let f = file();
    if let Some(dir) = f.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(f, all.join("\n") + "\n");
}
