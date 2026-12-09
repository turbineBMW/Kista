//! Searching a folder and everything under it by name, as you type. The walk runs on its own
//! thread and sends matches in batches; a newer search stops the older one.
//!
//! Every word typed must appear in the name (in any order, ignoring case and accents on
//! ASCII letters), so "inv 2024" finds "Invoice March 2024.pdf".

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::listing::{self, Entry};

/// The most results one search returns.
pub const LIMIT: usize = 5000;

pub struct Search {
    pub stop: Arc<AtomicBool>,
    pub results: smol::channel::Receiver<Vec<Entry>>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Start searching `root` (and below it, when `recursive`) for `query`.
pub fn start(root: PathBuf, query: &str, recursive: bool, hidden: bool) -> Search {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = smol::channel::unbounded();
    let words = words(query);
    let flag = stop.clone();
    std::thread::Builder::new()
        .name("kista-search".into())
        .spawn(move || {
            let mut batch = Vec::new();
            let mut sent = Instant::now();
            let mut found = 0;
            let mut queue = vec![root.clone()];
            while let Some(dir) = queue.pop() {
                if flag.load(Ordering::Relaxed) || found >= LIMIT {
                    break;
                }
                let Ok(read) = std::fs::read_dir(&dir) else { continue };
                let mut subdirs = Vec::new();
                for item in read.filter_map(Result::ok) {
                    let name = item.file_name().to_string_lossy().into_owned();
                    if !hidden && name.starts_with('.') {
                        continue;
                    }
                    let Ok(ft) = item.file_type() else { continue };
                    // Don't follow links into folders: that's how a walk loops forever.
                    if recursive && ft.is_dir() && !is_pseudo(&item.path(), &root) {
                        subdirs.push(item.path());
                    }
                    if matches(&name, &words)
                        && let Some(mut entry) = listing::entry(&item.path())
                    {
                        entry.location = dir.strip_prefix(&root).ok().map(|rel| {
                            if rel.as_os_str().is_empty() {
                                crate::places::dir_title(&root).into()
                            } else {
                                rel.display().to_string().into()
                            }
                        });
                        batch.push(entry);
                        found += 1;
                    }
                }
                // Breadth-ish: nearer folders first, so the likely hits come early.
                subdirs.sort();
                queue.splice(0..0, subdirs.into_iter().rev());
                if !batch.is_empty() && (sent.elapsed() > Duration::from_millis(80) || batch.len() > 300) {
                    if tx.send_blocking(std::mem::take(&mut batch)).is_err() {
                        return;
                    }
                    sent = Instant::now();
                }
            }
            let _ = tx.send_blocking(batch);
        })
        .expect("start a search thread");
    Search { stop, results: rx }
}

/// Folders a search shouldn't wander into from outside: the kernel's, and the GVfs mounts
/// under `/run` (searching inside one is fine).
fn is_pseudo(path: &Path, root: &Path) -> bool {
    ["/proc", "/sys", "/dev", "/run"].iter().any(|p| path.starts_with(p) && !root.starts_with(p))
}

/// The words of a query, folded for matching.
pub fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(fold).filter(|w| !w.is_empty()).collect()
}

fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// Whether every word appears in `name`.
pub fn matches(name: &str, words: &[String]) -> bool {
    if words.is_empty() {
        return false;
    }
    let name = fold(name);
    words.iter().all(|w| name.contains(w.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_must_match() {
        let w = words("inv 2024");
        assert!(matches("Invoice March 2024.pdf", &w));
        assert!(!matches("Invoice March 2023.pdf", &w));
        assert!(matches("Café.txt", &words("cafe")));
        assert!(!matches("anything", &[]));
    }

    #[test]
    fn a_search_walks_subfolders() {
        let dir = std::env::temp_dir().join(format!("kista-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/report.txt"), "").unwrap();
        std::fs::write(dir.join("report-old.txt"), "").unwrap();
        std::fs::write(dir.join(".report-hidden"), "").unwrap();
        let search = start(dir.clone(), "report", true, false);
        let mut found = Vec::new();
        while let Ok(batch) = search.results.recv_blocking() {
            found.extend(batch);
        }
        let mut names: Vec<_> = found.iter().map(|e| e.name.to_string()).collect();
        names.sort();
        assert_eq!(names, vec!["report-old.txt", "report.txt"]);
        let deep = found.iter().find(|e| e.name == "report.txt").unwrap();
        assert_eq!(deep.location.as_deref(), Some("a/b"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
