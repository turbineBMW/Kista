//! File operations: copy, move, trash, delete, restore, compress and extract. Each runs on its
//! own thread and reports progress through a shared [`JobState`] the window polls while
//! anything is running. A name that is already taken pauses the job and asks (Replace, Skip,
//! Keep Both, or Merge for two folders) through the same state.
//!
//! Every operation that can be undone leaves an [`Undo`] record. Undoing one runs its inverse,
//! which leaves the record that redoes it.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::util::{display_path, free_copy_name, free_name};

/// What a job does.
#[derive(Clone, Debug)]
pub enum JobSpec {
    Copy {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    Move {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    /// Exact source → target moves (undoing a move, or a rename of many).
    MovePairs {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    Link {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    Trash {
        paths: Vec<PathBuf>,
    },
    Delete {
        paths: Vec<PathBuf>,
    },
    /// Put trashed items back; `originals` are where they came from.
    Restore {
        originals: Vec<PathBuf>,
    },
    EmptyTrash,
    Compress {
        sources: Vec<PathBuf>,
        archive: PathBuf,
    },
    Extract {
        archives: Vec<PathBuf>,
        dest: PathBuf,
    },
}

impl JobSpec {
    pub fn title(&self) -> String {
        let count = |n: usize, one: &str| if n == 1 { one.to_string() } else { format!("{n} items") };
        let first = |v: &[PathBuf]| {
            v.first().and_then(|p| p.file_name()).map(|n| format!("“{}”", n.to_string_lossy())).unwrap_or_default()
        };
        let place = |p: &Path| format!("“{}”", crate::places::dir_title(p));
        match self {
            JobSpec::Copy { sources, dest } => {
                format!("Copying {} to {}", count(sources.len(), &first(sources)), place(dest))
            }
            JobSpec::Move { sources, dest } => {
                format!("Moving {} to {}", count(sources.len(), &first(sources)), place(dest))
            }
            JobSpec::MovePairs { pairs } => format!("Moving {}", count(pairs.len(), "1 item")),
            JobSpec::Link { sources, dest } => {
                format!("Linking {} in {}", count(sources.len(), &first(sources)), place(dest))
            }
            JobSpec::Trash { paths } => format!("Moving {} to the trash", count(paths.len(), &first(paths))),
            JobSpec::Delete { paths } => format!("Deleting {}", count(paths.len(), &first(paths))),
            JobSpec::Restore { originals } => format!("Restoring {}", count(originals.len(), &first(originals))),
            JobSpec::EmptyTrash => "Emptying the trash".into(),
            JobSpec::Compress { archive, .. } => format!("Compressing into “{}”", file_name(archive)),
            JobSpec::Extract { archives, .. } => format!("Extracting {}", count(archives.len(), &first(archives))),
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// How to settle a name that is already taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Replace,
    /// Two folders: copy into the one that's there.
    Merge,
    KeepBoth,
    Skip,
    Cancel,
}

/// A job waiting for the user to settle a taken name.
#[derive(Clone, Debug)]
pub struct Conflict {
    pub source: PathBuf,
    pub target: PathBuf,
    pub both_dirs: bool,
    pub reply: smol::channel::Sender<(Resolution, bool)>,
}

/// What the window shows of a job.
#[derive(Clone, Debug, Default)]
pub struct JobState {
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: usize,
    pub done_items: usize,
    /// The file being worked on.
    pub current: String,
    pub finished: bool,
    pub error: Option<String>,
    pub conflict: Option<Conflict>,
    /// Set when it finishes, if it can be undone.
    pub undo: Option<Undo>,
    /// What it made, to select once it's done.
    pub created: Vec<PathBuf>,
    /// Folders that changed, to reload.
    pub touched: Vec<PathBuf>,
}

impl JobState {
    pub fn fraction(&self) -> Option<f32> {
        if self.total_bytes > 0 {
            Some((self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32)
        } else if self.total_items > 0 {
            Some((self.done_items as f32 / self.total_items as f32).clamp(0.0, 1.0))
        } else {
            None
        }
    }
}

pub struct Job {
    pub id: u64,
    pub title: String,
    pub state: Arc<Mutex<JobState>>,
    pub cancel: Arc<AtomicBool>,
    /// The job is an undo or redo: its record goes to the other stack.
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Do,
    Undo,
    Redo,
}

impl Job {
    pub fn snapshot(&self) -> JobState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// Start `spec` on its own thread.
pub fn start(spec: JobSpec, direction: Direction) -> Arc<Job> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let job = Arc::new(Job {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        title: spec.title(),
        state: Arc::new(Mutex::new(JobState::default())),
        cancel: Arc::new(AtomicBool::new(false)),
        direction,
    });
    let state = job.state.clone();
    let cancel = job.cancel.clone();
    std::thread::Builder::new()
        .name("kista-job".into())
        .spawn(move || {
            let mut runner = Runner { state: state.clone(), cancel, decided: None, undo_pairs: Vec::new() };
            let result = runner.run(spec);
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = result
                && e != CANCELLED
            {
                s.error = Some(e);
            }
            s.conflict = None;
            s.finished = true;
        })
        .expect("start a job thread");
    job
}

const CANCELLED: &str = "Cancelled";

/// What's done so far, for undo: each source and where it ended up.
struct Runner {
    state: Arc<Mutex<JobState>>,
    cancel: Arc<AtomicBool>,
    /// "Apply to all" answer to taken names.
    decided: Option<Resolution>,
    undo_pairs: Vec<(PathBuf, PathBuf)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Copy,
    Move,
    Link,
}

impl Runner {
    fn with<R>(&self, f: impl FnOnce(&mut JobState) -> R) -> R {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut s)
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<(), String> {
        if self.cancelled() { Err(CANCELLED.into()) } else { Ok(()) }
    }

    fn run(&mut self, spec: JobSpec) -> Result<(), String> {
        match spec {
            JobSpec::Copy { sources, dest } => self.transfer(&sources, &dest, Mode::Copy),
            JobSpec::Move { sources, dest } => self.transfer(&sources, &dest, Mode::Move),
            JobSpec::Link { sources, dest } => self.transfer(&sources, &dest, Mode::Link),
            JobSpec::MovePairs { pairs } => self.move_pairs(&pairs),
            JobSpec::Trash { paths } => self.trash(&paths),
            JobSpec::Delete { paths } => self.delete(&paths),
            JobSpec::Restore { originals } => self.restore(&originals),
            JobSpec::EmptyTrash => {
                self.with(|s| s.current = "Trash".into());
                crate::trash::empty()
            }
            JobSpec::Compress { sources, archive } => self.compress(&sources, &archive),
            JobSpec::Extract { archives, dest } => self.extract(&archives, &dest),
        }
    }

    /// Ask the window how to settle a taken name, unless "apply to all" already did.
    fn ask(&mut self, source: &Path, target: &Path) -> Resolution {
        let both_dirs = source.is_dir() && target.is_dir() && !target.is_symlink();
        if let Some(decided) = self.decided {
            // "Merge" for all only applies to folder pairs; files fall back to replacing.
            return match decided {
                Resolution::Merge if !both_dirs => Resolution::Replace,
                d => d,
            };
        }
        let (tx, rx) = smol::channel::bounded(1);
        self.with(|s| {
            s.conflict = Some(Conflict { source: source.into(), target: target.into(), both_dirs, reply: tx })
        });
        let (answer, all) = rx.recv_blocking().unwrap_or((Resolution::Cancel, false));
        self.with(|s| s.conflict = None);
        if all {
            self.decided = Some(answer);
        }
        answer
    }

    fn transfer(&mut self, sources: &[PathBuf], dest: &Path, mode: Mode) -> Result<(), String> {
        // Totals first, so the bar moves evenly. A move within one drive is a rename, and
        // counts items instead of bytes.
        let dest_dev = device(dest);
        let mut total_bytes = 0;
        for src in sources {
            if mode == Mode::Copy || mode == Mode::Move && device(src) != dest_dev {
                total_bytes += tree_size(src);
            }
        }
        self.with(|s| {
            s.total_bytes = total_bytes;
            s.total_items = sources.len();
            s.touched.push(dest.to_path_buf());
        });
        let mut created = Vec::new();
        for src in sources {
            self.check()?;
            let name = src.file_name().ok_or("Can't copy the root folder")?.to_string_lossy().into_owned();
            self.with(|s| s.current = name.clone());
            if mode == Mode::Move && src.parent() == Some(dest) {
                self.with(|s| s.done_items += 1);
                continue;
            }
            if mode != Mode::Link && dest.starts_with(src) {
                return Err(format!("“{name}” can't be put inside itself."));
            }
            let mut target = dest.join(&name);
            // Pasting a copy beside its original makes "name (copy)".
            if mode != Mode::Move && src.parent() == Some(dest) {
                target = dest.join(free_copy_name(dest, &name));
            } else if target.symlink_metadata().is_ok() {
                match self.ask(src, &target) {
                    Resolution::Skip => {
                        self.with(|s| {
                            s.done_items += 1;
                            s.done_bytes += tree_size(src);
                        });
                        continue;
                    }
                    Resolution::Cancel => return Err(CANCELLED.into()),
                    Resolution::KeepBoth => target = dest.join(free_name(dest, &name)),
                    Resolution::Replace => {
                        if same_file(src, &target) {
                            continue;
                        }
                        remove_tree(&target).map_err(|e| format!("Couldn't replace “{name}”: {e}"))?;
                    }
                    Resolution::Merge => {
                        self.merge(src, &target, mode)?;
                        if mode == Mode::Move {
                            let _ = remove_tree(src);
                        }
                        self.with(|s| s.done_items += 1);
                        continue;
                    }
                }
            }
            match mode {
                Mode::Link => {
                    std::os::unix::fs::symlink(src, &target).map_err(|e| format!("Couldn't link “{name}”: {e}"))?
                }
                Mode::Move => self.move_one(src, &target)?,
                Mode::Copy => self.copy_one(src, &target)?,
            }
            if mode == Mode::Move {
                self.undo_pairs.push((src.clone(), target.clone()));
            }
            created.push(target);
            self.with(|s| s.done_items += 1);
        }
        let undo = match mode {
            Mode::Move => {
                crate::places::follow_moves(&self.undo_pairs);
                Some(Undo::Moved { moves: std::mem::take(&mut self.undo_pairs) })
            }
            Mode::Copy | Mode::Link => Some(Undo::Created { paths: created.clone() }),
        };
        self.with(|s| {
            s.created = created;
            s.undo = undo;
            for src in sources {
                if mode == Mode::Move
                    && let Some(parent) = src.parent()
                {
                    s.touched.push(parent.to_path_buf());
                }
            }
        });
        Ok(())
    }

    /// Copy (or move) the contents of folder `src` into the existing folder `target`, asking
    /// again about each name that is taken inside.
    fn merge(&mut self, src: &Path, target: &Path, mode: Mode) -> Result<(), String> {
        let read = fs::read_dir(src).map_err(|e| e.to_string())?;
        for item in read.filter_map(Result::ok) {
            self.check()?;
            let from = item.path();
            let to = target.join(item.file_name());
            if to.symlink_metadata().is_ok() {
                match self.ask(&from, &to) {
                    Resolution::Skip => continue,
                    Resolution::Cancel => return Err(CANCELLED.into()),
                    Resolution::Merge => {
                        self.merge(&from, &to, mode)?;
                        continue;
                    }
                    Resolution::KeepBoth => {
                        let name = free_name(target, &item.file_name().to_string_lossy());
                        let to = target.join(name);
                        if mode == Mode::Move {
                            self.move_one(&from, &to)?
                        } else {
                            self.copy_one(&from, &to)?
                        }
                        continue;
                    }
                    Resolution::Replace => remove_tree(&to).map_err(|e| e.to_string())?,
                }
            }
            if mode == Mode::Move { self.move_one(&from, &to)? } else { self.copy_one(&from, &to)? }
        }
        Ok(())
    }

    fn move_one(&mut self, src: &Path, target: &Path) -> Result<(), String> {
        match fs::rename(src, target) {
            Ok(()) => Ok(()),
            // EXDEV: another drive. Copy, then remove the original.
            Err(e) if e.raw_os_error() == Some(18) => {
                self.copy_one(src, target)?;
                remove_tree(src).map_err(|e| format!("Copied, but couldn't remove the original: {e}"))
            }
            Err(e) => Err(format!("Couldn't move “{}”: {e}", file_name(src))),
        }
    }

    fn copy_one(&mut self, src: &Path, target: &Path) -> Result<(), String> {
        let state = self.state.clone();
        let cancel = self.cancel.clone();
        let mut progress = |bytes: u64| {
            if let Ok(mut s) = state.lock() {
                s.done_bytes += bytes;
            }
            !cancel.load(Ordering::Relaxed)
        };
        let result = copy_tree(src, target, &mut progress);
        if self.cancelled() {
            let _ = remove_tree(target);
            return Err(CANCELLED.into());
        }
        result.map_err(|e| format!("Couldn't copy “{}”: {e}", file_name(src)))
    }

    fn move_pairs(&mut self, pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
        self.with(|s| s.total_items = pairs.len());
        let mut done = Vec::new();
        for (from, to) in pairs {
            self.check()?;
            self.with(|s| {
                s.current = file_name(from);
                if let Some(p) = from.parent() {
                    s.touched.push(p.into());
                }
                if let Some(p) = to.parent() {
                    s.touched.push(p.into());
                }
            });
            if to.symlink_metadata().is_ok() {
                return Err(format!("“{}” already exists.", display_path(to)));
            }
            if let Some(parent) = to.parent() {
                let _ = fs::create_dir_all(parent);
            }
            self.move_one(from, to)?;
            done.push((from.clone(), to.clone()));
            self.with(|s| s.done_items += 1);
        }
        crate::places::follow_moves(&done);
        self.with(|s| {
            s.created = done.iter().map(|(_, to)| to.clone()).collect();
            s.undo = Some(Undo::Moved { moves: done });
        });
        Ok(())
    }

    fn trash(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        self.with(|s| s.total_items = paths.len());
        let mut trashed = Vec::new();
        let mut failed = Vec::new();
        for path in paths {
            self.check()?;
            self.with(|s| {
                s.current = file_name(path);
                if let Some(p) = path.parent() {
                    s.touched.push(p.into());
                }
            });
            match crate::trash::trash(path) {
                Ok(()) => trashed.push(path.clone()),
                Err(e) => failed.push((file_name(path), e)),
            }
            self.with(|s| s.done_items += 1);
        }
        let _ = crate::places::set_starred(&trashed, false);
        crate::tags::trashed(&trashed);
        self.with(|s| s.undo = (!trashed.is_empty()).then_some(Undo::Trashed { originals: trashed }));
        match (paths, failed.as_slice()) {
            (_, []) => Ok(()),
            // The job's title already names the one item: "Moving “x” to the trash: <why>".
            ([_], [(_, why)]) => Err(why.clone()),
            _ => Err(format!(
                "Couldn't move to the trash: {}",
                failed.iter().map(|(name, why)| format!("“{name}”: {why}")).collect::<Vec<_>>().join("; ")
            )),
        }
    }

    fn delete(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        self.with(|s| s.total_items = paths.len());
        for path in paths {
            self.check()?;
            self.with(|s| {
                s.current = file_name(path);
                if let Some(p) = path.parent() {
                    s.touched.push(p.into());
                }
            });
            // An item in the trash takes its .trashinfo with it.
            let trashed = crate::trash::list().into_iter().find(|e| e.path == *path);
            match trashed {
                Some(entry) => {
                    crate::trash::delete(&entry)?;
                    if let Some(info) = entry.trash {
                        crate::tags::forget(&[info.original], true);
                    }
                }
                None => remove_tree(path).map_err(|e| format!("Couldn't delete “{}”: {e}", file_name(path)))?,
            }
            self.with(|s| s.done_items += 1);
        }
        let _ = crate::places::set_starred(paths, false);
        crate::tags::forget(paths, false);
        Ok(())
    }

    fn restore(&mut self, originals: &[PathBuf]) -> Result<(), String> {
        self.with(|s| s.total_items = originals.len());
        let mut restored = Vec::new();
        let mut failed = Vec::new();
        for original in originals {
            self.check()?;
            self.with(|s| s.current = file_name(original));
            match crate::trash::find(original) {
                Some(entry) => match crate::trash::restore(&entry) {
                    Ok(path) => {
                        if let Some(p) = path.parent() {
                            self.with(|s| s.touched.push(p.into()));
                        }
                        crate::tags::restored(original, &path);
                        restored.push(path)
                    }
                    Err(e) => failed.push(e),
                },
                None => failed.push(format!("“{}” isn't in the trash.", file_name(original))),
            }
            self.with(|s| s.done_items += 1);
        }
        self.with(|s| {
            s.created = restored.clone();
            s.undo = (!restored.is_empty()).then_some(Undo::Restored { paths: restored });
        });
        if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
    }

    fn compress(&mut self, sources: &[PathBuf], archive: &Path) -> Result<(), String> {
        let parent = archive.parent().ok_or("No folder for the archive")?;
        let base = sources.first().and_then(|p| p.parent()).ok_or("Nothing to compress")?;
        self.with(|s| {
            s.current = file_name(archive);
            s.touched.push(parent.into());
        });
        let mut cmd = std::process::Command::new("bsdtar");
        cmd.arg("-a").arg("-c").arg("-f").arg(archive).arg("-C").arg(base);
        // `--` so a name starting with a dash isn't read as an option.
        cmd.arg("--");
        for src in sources {
            cmd.arg(src.file_name().ok_or("Can't compress the root folder")?);
        }
        self.run_command(cmd, Some(archive))?;
        self.with(|s| {
            s.created = vec![archive.to_path_buf()];
            s.undo = Some(Undo::Created { paths: vec![archive.to_path_buf()] });
        });
        Ok(())
    }

    /// Extract each archive the way Nautilus does: a single top-level item lands beside the
    /// archive as it is; anything else goes in a folder named after the archive.
    fn extract(&mut self, archives: &[PathBuf], dest: &Path) -> Result<(), String> {
        self.with(|s| {
            s.total_items = archives.len();
            s.touched.push(dest.into());
        });
        let mut created = Vec::new();
        for archive in archives {
            self.check()?;
            let name = file_name(archive);
            self.with(|s| s.current = name.clone());
            let scratch = dest.join(format!(".kista-extract-{}", std::process::id()));
            let _ = remove_tree(&scratch);
            fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
            let mut cmd = std::process::Command::new("bsdtar");
            cmd.arg("-x").arg("-f").arg(archive).arg("-C").arg(&scratch);
            if let Err(e) = self.run_command(cmd, None) {
                let _ = remove_tree(&scratch);
                return Err(format!("Couldn't extract “{name}”: {e}"));
            }
            let items: Vec<PathBuf> =
                fs::read_dir(&scratch).map_err(|e| e.to_string())?.filter_map(Result::ok).map(|e| e.path()).collect();
            let result = if items.len() == 1 {
                let only = &items[0];
                let target = dest.join(free_name(dest, &file_name(only)));
                fs::rename(only, &target).map(|()| target)
            } else {
                let stem = crate::util::split_extension(&name).0.to_string();
                let target = dest.join(free_name(dest, &stem));
                fs::rename(&scratch, &target).map(|()| target)
            };
            let _ = remove_tree(&scratch);
            let target = result.map_err(|e| e.to_string())?;
            created.push(target);
            self.with(|s| s.done_items += 1);
        }
        self.with(|s| {
            s.created = created.clone();
            s.undo = Some(Undo::Created { paths: created });
        });
        Ok(())
    }

    /// Run a helper, stopping it if the job is cancelled; `partial` is removed on cancel.
    fn run_command(&mut self, mut cmd: std::process::Command, partial: Option<&Path>) -> Result<(), String> {
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("Couldn't run {:?}: {e}", cmd.get_program()))?;
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err);
                }
                let first = err.lines().next().unwrap_or("it failed").trim().trim_start_matches("bsdtar: ").to_string();
                if let Some(p) = partial {
                    let _ = remove_tree(p);
                }
                return Err(first);
            }
            if self.cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(p) = partial {
                    let _ = remove_tree(p);
                }
                return Err(CANCELLED.into());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// An operation that can be undone, and how.
#[derive(Clone, Debug, PartialEq)]
pub enum Undo {
    /// Files made (copies, links, new folders, archives): undone by trashing them.
    Created { paths: Vec<PathBuf> },
    /// Moves and renames: undone by moving back.
    Moved { moves: Vec<(PathBuf, PathBuf)> },
    /// Undone by restoring them from the trash.
    Trashed { originals: Vec<PathBuf> },
    /// Restored from the trash: undone by trashing again.
    Restored { paths: Vec<PathBuf> },
}

impl Undo {
    pub fn label(&self) -> String {
        let n = |v: usize| if v == 1 { "1 item".to_string() } else { format!("{v} items") };
        match self {
            Undo::Created { paths } => format!("Undo creating {}", n(paths.len())),
            Undo::Moved { moves } if moves.len() == 1 && moves[0].0.parent() == moves[0].1.parent() => {
                "Undo rename".into()
            }
            Undo::Moved { moves } => format!("Undo moving {}", n(moves.len())),
            Undo::Trashed { originals } => format!("Undo trashing {}", n(originals.len())),
            Undo::Restored { paths } => format!("Undo restoring {}", n(paths.len())),
        }
    }

    /// The job that undoes this.
    pub fn inverse(&self) -> JobSpec {
        match self {
            Undo::Created { paths } | Undo::Restored { paths } => JobSpec::Trash { paths: paths.clone() },
            Undo::Moved { moves } => {
                JobSpec::MovePairs { pairs: moves.iter().rev().map(|(a, b)| (b.clone(), a.clone())).collect() }
            }
            Undo::Trashed { originals } => JobSpec::Restore { originals: originals.clone() },
        }
    }
}

/// Copy a file, link or folder tree. `progress` gets the bytes copied as they go and returns
/// false to stop.
pub fn copy_tree(src: &Path, dst: &Path, progress: &mut dyn FnMut(u64) -> bool) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(target, dst)?;
        return Ok(());
    }
    if ft.is_dir() {
        fs::create_dir(dst)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_tree(&item.path(), &dst.join(item.file_name()), progress)?;
        }
        let _ = fs::set_permissions(dst, meta.permissions());
        let _ = set_times(dst, &meta);
        return Ok(());
    }
    if !ft.is_file() {
        // Sockets, fifos and devices aren't copied.
        return Ok(());
    }
    if meta.len() < 8 * 1024 * 1024 {
        // Small files: the kernel's copy (copy_file_range, reflinks on btrfs).
        fs::copy(src, dst)?;
        if !progress(meta.len()) {
            return Err(std::io::Error::other(CANCELLED));
        }
    } else {
        let mut from = fs::File::open(src)?;
        let mut to = fs::File::create(dst)?;
        let mut buf = vec![0u8; 4 * 1024 * 1024];
        loop {
            let n = from.read(&mut buf)?;
            if n == 0 {
                break;
            }
            to.write_all(&buf[..n])?;
            if !progress(n as u64) {
                return Err(std::io::Error::other(CANCELLED));
            }
        }
        to.flush()?;
        fs::set_permissions(dst, meta.permissions())?;
    }
    let _ = set_times(dst, &meta);
    Ok(())
}

fn set_times(path: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
    let mut times = fs::FileTimes::new();
    if let Ok(m) = meta.modified() {
        times = times.set_modified(m);
    }
    if let Ok(a) = meta.accessed() {
        times = times.set_accessed(a);
    }
    fs::File::options().write(!meta.is_dir()).read(meta.is_dir()).open(path)?.set_times(times)
}

/// Remove a file, link or whole folder.
pub fn remove_tree(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

/// Bytes in a tree (links count as nothing).
pub fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if meta.is_dir() {
        fs::read_dir(path).map(|r| r.filter_map(Result::ok).map(|e| tree_size(&e.path())).sum()).unwrap_or(0)
    } else if meta.is_file() {
        meta.len()
    } else {
        0
    }
}

/// Bytes, files and folders in a tree, for the properties dialog. Stops when `stop` is set.
pub fn tree_stats(path: &Path, stop: &AtomicBool) -> (u64, u64, u64) {
    let Ok(meta) = fs::symlink_metadata(path) else { return (0, 0, 0) };
    if stop.load(Ordering::Relaxed) {
        return (0, 0, 0);
    }
    if meta.is_dir() {
        let mut total = (0, 0, 1);
        for item in fs::read_dir(path).into_iter().flatten().filter_map(Result::ok) {
            let (b, f, d) = tree_stats(&item.path(), stop);
            total.0 += b;
            total.1 += f;
            total.2 += d;
        }
        total
    } else {
        (meta.len(), 1, 0)
    }
}

fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    fs::metadata(path).ok().map(|m| m.dev())
}

fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kista-ops-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait(job: &Job) -> JobState {
        for _ in 0..500 {
            let s = job.snapshot();
            if let Some(c) = &s.conflict {
                let _ = c.reply.send_blocking((Resolution::KeepBoth, true));
            }
            if s.finished {
                return s;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("job didn't finish");
    }

    #[test]
    fn copy_then_paste_beside_makes_copies() {
        let dir = temp("copy");
        fs::create_dir_all(dir.join("src/inner")).unwrap();
        fs::write(dir.join("src/inner/a.txt"), "hello").unwrap();
        fs::create_dir(dir.join("dest")).unwrap();
        let s = wait(&start(JobSpec::Copy { sources: vec![dir.join("src")], dest: dir.join("dest") }, Direction::Do));
        assert_eq!(s.error, None);
        assert_eq!(fs::read_to_string(dir.join("dest/src/inner/a.txt")).unwrap(), "hello");
        assert_eq!(s.done_bytes, 5);
        let s =
            wait(&start(JobSpec::Copy { sources: vec![dir.join("dest/src")], dest: dir.join("dest") }, Direction::Do));
        assert!(dir.join("dest/src (copy)/inner/a.txt").exists(), "{s:?}");
        // A taken name: the test answers Keep Both.
        let s = wait(&start(JobSpec::Copy { sources: vec![dir.join("src")], dest: dir.join("dest") }, Direction::Do));
        assert!(dir.join("dest/src (2)").exists(), "{s:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn moves_undo() {
        let dir = temp("move");
        fs::write(dir.join("a.txt"), "x").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        let s = wait(&start(JobSpec::Move { sources: vec![dir.join("a.txt")], dest: dir.join("sub") }, Direction::Do));
        assert!(dir.join("sub/a.txt").exists());
        let undo = s.undo.unwrap();
        let s = wait(&start(undo.inverse(), Direction::Undo));
        assert_eq!(s.error, None);
        assert!(dir.join("a.txt").exists() && !dir.join("sub/a.txt").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_cant_go_inside_itself() {
        let dir = temp("inside");
        fs::create_dir_all(dir.join("a/b")).unwrap();
        let s = wait(&start(JobSpec::Move { sources: vec![dir.join("a")], dest: dir.join("a/b") }, Direction::Do));
        assert!(s.error.unwrap().contains("inside itself"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn archives_round_trip() {
        if !crate::util::have("bsdtar") {
            return;
        }
        let dir = temp("archive");
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("docs/a.txt"), "a").unwrap();
        fs::write(dir.join("b.txt"), "b").unwrap();
        let archive = dir.join("pack.zip");
        let s = wait(&start(
            JobSpec::Compress { sources: vec![dir.join("docs"), dir.join("b.txt")], archive: archive.clone() },
            Direction::Do,
        ));
        assert_eq!(s.error, None);
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let s = wait(&start(JobSpec::Extract { archives: vec![archive], dest: out.clone() }, Direction::Do));
        assert_eq!(s.error, None);
        assert_eq!(fs::read_to_string(out.join("pack/docs/a.txt")).unwrap(), "a", "two items go in a folder");
        fs::remove_dir_all(&dir).unwrap();
    }
}
