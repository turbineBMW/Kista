//! The window side of file operations: the running jobs (polled while any run), the undo and
//! redo stacks, and the events the windows act on (a job finished, a job asks about a name).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, Global, Task};

use crate::ops::{self, Direction, Job, JobSpec, Undo};

pub struct Jobs {
    pub running: Vec<Arc<Job>>,
    /// Finished jobs, shown for a moment in the operations list.
    pub recent: Vec<(Arc<Job>, Instant)>,
    pub undo: Vec<Undo>,
    pub redo: Vec<Undo>,
    /// Conflicts already handed to a window, so each is asked once.
    asked: Vec<(u64, PathBuf)>,
    poll: Option<Task<()>>,
}

#[derive(Clone)]
pub enum JobEvent {
    Finished { title: String, created: Vec<PathBuf>, touched: Vec<PathBuf>, error: Option<String> },
    Conflict(Arc<Job>),
}

impl EventEmitter<JobEvent> for Jobs {}

pub struct JobsHandle(pub Entity<Jobs>);

impl Global for JobsHandle {}

pub fn init(cx: &mut App) {
    let jobs = cx.new(|_| Jobs {
        running: Vec::new(),
        recent: Vec::new(),
        undo: Vec::new(),
        redo: Vec::new(),
        asked: Vec::new(),
        poll: None,
    });
    cx.set_global(JobsHandle(jobs));
}

pub fn entity(cx: &App) -> Entity<Jobs> {
    cx.global::<JobsHandle>().0.clone()
}

/// Start a job, and poll until it (and every other) is done.
pub fn start(spec: JobSpec, cx: &mut App) -> Arc<Job> {
    start_as(spec, Direction::Do, cx)
}

fn start_as(spec: JobSpec, direction: Direction, cx: &mut App) -> Arc<Job> {
    let job = ops::start(spec, direction);
    let jobs = entity(cx);
    jobs.update(cx, |jobs, cx| {
        jobs.running.push(job.clone());
        jobs.ensure_polling(cx);
        cx.notify();
    });
    job
}

/// Note an operation done right away (a rename, a new folder) so it can be undone.
pub fn push_undo(record: Undo, cx: &mut App) {
    entity(cx).update(cx, |jobs, cx| {
        jobs.undo.push(record);
        jobs.redo.clear();
        cx.notify();
    });
}

pub fn undo_label(cx: &App) -> Option<String> {
    entity(cx).read(cx).undo.last().map(Undo::label)
}

pub fn redo_label(cx: &App) -> Option<String> {
    entity(cx).read(cx).redo.last().map(|u| u.label().replacen("Undo", "Redo", 1))
}

pub fn undo(cx: &mut App) -> bool {
    let Some(record) = entity(cx).update(cx, |jobs, _| jobs.undo.pop()) else { return false };
    start_as(record.inverse(), Direction::Undo, cx);
    true
}

pub fn redo(cx: &mut App) -> bool {
    let Some(record) = entity(cx).update(cx, |jobs, _| jobs.redo.pop()) else { return false };
    start_as(record.inverse(), Direction::Redo, cx);
    true
}

pub fn cancel(id: u64, cx: &mut App) {
    let jobs = entity(cx);
    if let Some(job) = jobs.read(cx).running.iter().find(|j| j.id == id) {
        job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        // A job waiting on a question is told to stop too.
        if let Some(conflict) = job.snapshot().conflict {
            let _ = conflict.reply.try_send((ops::Resolution::Cancel, false));
        }
    }
}

impl Jobs {
    pub fn busy(&self) -> bool {
        !self.running.is_empty()
    }

    /// Overall progress of everything running, 0..1.
    pub fn progress(&self) -> Option<f32> {
        let fractions: Vec<f32> = self.running.iter().filter_map(|j| j.snapshot().fraction()).collect();
        (!fractions.is_empty()).then(|| fractions.iter().sum::<f32>() / fractions.len() as f32)
    }

    fn ensure_polling(&mut self, cx: &mut Context<Self>) {
        if self.poll.is_some() {
            return;
        }
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let keep = this.update(cx, |jobs, cx| jobs.tick(cx)).unwrap_or(false);
                if !keep {
                    let _ = this.update(cx, |jobs, _| jobs.poll = None);
                    break;
                }
            }
        }));
    }

    /// Hand finished jobs and new questions to the windows; true while anything runs or a
    /// finished job is still being shown.
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let mut still = Vec::new();
        for job in std::mem::take(&mut self.running) {
            let state = job.snapshot();
            if state.finished {
                if let Some(record) = state.undo.clone() {
                    match job.direction {
                        Direction::Do => {
                            self.undo.push(record);
                            self.redo.clear();
                        }
                        Direction::Undo => self.redo.push(record),
                        Direction::Redo => self.undo.push(record),
                    }
                }
                cx.emit(JobEvent::Finished {
                    title: job.title.clone(),
                    created: state.created.clone(),
                    touched: state.touched.clone(),
                    error: state.error.clone(),
                });
                self.asked.retain(|(id, _)| *id != job.id);
                self.recent.push((job, Instant::now()));
            } else {
                // Keyed by the name asked about: a job can ask again right after an answer.
                if let Some(conflict) = &state.conflict {
                    let key = (job.id, conflict.target.clone());
                    if !self.asked.contains(&key) {
                        self.asked.push(key);
                        cx.emit(JobEvent::Conflict(job.clone()));
                    }
                }
                still.push(job);
            }
        }
        self.running = still;
        self.recent.retain(|(_, at)| at.elapsed() < Duration::from_secs(4));
        cx.notify();
        !self.running.is_empty() || !self.recent.is_empty()
    }
}
