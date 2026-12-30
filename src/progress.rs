//! How far an apply or an undo is, and stopping it, both from another thread than the one it
//! runs on (see [`Koil::with_progress`])

use crate::apply::{Undo, apple_double, on_other_volume};
use crate::{Action, Koil};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::{fmt, fs, io};

/// What an apply, a [`Koil::create_now`] or an undo that runs in [`Koil::with_progress`] tells of
/// how far it is, and what stops it
#[derive(Debug, Default)]
pub struct Progress {
    /// Whether it was asked to stop
    stop: AtomicBool,
    /// Whether it may not stop now: something is at a temp path (see [`halfway`])
    halfway: AtomicBool,
    done: AtomicUsize,
    total: AtomicUsize,
    copied: AtomicU64,
    to_copy: AtomicU64,
    deleted: AtomicU64,
    /// Has it stop by itself once this says so, which the tests stop it halfway with
    #[cfg(test)]
    pub(crate) stop_once: std::sync::Mutex<Option<StopOnce>>,
}

#[cfg(test)]
type StopOnce = fn(SoFar) -> bool;

/// How far an apply or an undo is, see [`Progress::so_far`]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SoFar {
    /// How many changes were made, of how many
    pub done: usize,
    pub total: usize,
    /// How many bytes were copied, of how many: what is copied, or moved to another volume.
    /// It can be more than there were to copy, as what is copied can grow, or be where nothing
    /// was yet when that was counted.
    pub copied: u64,
    pub to_copy: u64,
    /// How many files, dirs and links were deleted for good, where there is no trash
    pub deleted: u64,
}

impl Progress {
    /// Have what runs stop as soon as it can: what it is copying is removed again, so each
    /// change is made whole, or not at all, and the ones made stay, and can be undone. It then
    /// fails with [`KoilError::ApplyStopped`](crate::KoilError::ApplyStopped) or
    /// [`KoilError::UndoStopped`](crate::KoilError::UndoStopped), but if all of it was done by
    /// then.
    ///
    /// Only what is deleted for good is left as it is then, a part of a dir gone, as stopping
    /// is what keeps the rest.
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    /// Whether [`Progress::stop`] was called
    pub fn is_stopping(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// How far it is now
    pub fn so_far(&self) -> SoFar {
        SoFar {
            done: self.done.load(Relaxed),
            total: self.total.load(Relaxed),
            copied: self.copied.load(Relaxed),
            to_copy: self.to_copy.load(Relaxed),
            deleted: self.deleted.load(Relaxed),
        }
    }

    /// Something that has `total` changes to make starts
    pub(crate) fn start(&self, total: usize) {
        self.total.store(total, Relaxed);
        self.done.store(0, Relaxed);
        self.copied.store(0, Relaxed);
        self.to_copy.store(0, Relaxed);
        self.deleted.store(0, Relaxed);
        self.set_halfway(false);
    }

    pub(crate) fn set_halfway(&self, halfway: bool) {
        self.halfway.store(halfway, Relaxed);
    }

    pub(crate) fn add_done(&self) {
        self.done.fetch_add(1, Relaxed);
    }

    pub(crate) fn add_deleted(&self) {
        self.deleted.fetch_add(1, Relaxed);
    }

    /// Whether what runs has to stop now
    pub(crate) fn stops(&self) -> bool {
        #[cfg(test)]
        if (self.stop_once.lock().unwrap()).is_some_and(|stops| stops(self.so_far())) {
            self.stop();
        }
        self.is_stopping() && !self.halfway.load(Relaxed)
    }

    /// Fails if what runs has to stop now, with what [`is_stop`] tells from other errors
    pub(crate) fn check(&self) -> io::Result<()> {
        match self.stops() {
            true => Err(stopped()),
            false => Ok(()),
        }
    }

    /// Count how much `copies` (what is copied, or renamed, and where to) will copy, until it
    /// is stopped
    pub(crate) fn count_copies<'a>(&self, copies: impl Iterator<Item = Copies<'a>>) {
        // of the dirs things are renamed from and to
        let mut volumes = HashMap::new();
        for copy in copies {
            let from = match copy {
                Copies::Copy(from) => from,
                Copies::Rename(from, to) if on_other_volume(from, to, &mut volumes) => from,
                Copies::Rename(..) => continue,
            };
            if self.count(from).is_none() {
                return;
            }
        }
    }

    /// Add what is at `path` to what is to be copied, `None` once it is stopped
    fn count(&self, path: &Path) -> Option<()> {
        // what can not be read is not counted, and copying it says why
        let Ok(meta) = path.symlink_metadata() else {
            return Some(());
        };
        if meta.is_file() {
            self.to_copy.fetch_add(meta.len(), Relaxed);
        }
        if !meta.is_dir() {
            return Some(());
        }
        let mut dirs = vec![path.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for item in fs::read_dir(dir).into_iter().flatten().flatten() {
                if self.stops() {
                    return None;
                }
                // of the item itself, which reading the dir gave on Windows
                let Ok(meta) = item.metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    dirs.push(item.path());
                } else if meta.is_file() && !apple_double(&item.path()) {
                    self.to_copy.fetch_add(meta.len(), Relaxed);
                }
            }
        }
        Some(())
    }
}

/// A step that copies what is at its first path, or may (see [`Progress::count_copies`])
pub(crate) enum Copies<'a> {
    Copy(&'a Path),
    /// It copies only to another volume
    Rename(&'a Path, &'a Path),
}

impl<'a> Copies<'a> {
    pub(crate) fn of(action: &'a Action) -> Option<Copies<'a>> {
        match action {
            Action::Copy(from, _) => Some(Copies::Copy(from)),
            Action::Rename(from, to) => Some(Copies::Rename(from, to)),
            _ => None,
        }
    }

    pub(crate) fn of_undo(step: &'a Undo) -> Option<Copies<'a>> {
        match step {
            Undo::Rename(from, to) => Some(Copies::Rename(from, to)),
            _ => None,
        }
    }
}

/// The volume each dir is on, `None` if that can not be told
pub(crate) type Volumes = HashMap<PathBuf, Option<u64>>;

/// How much of a file was copied so far, as its copy tells `progress`
pub(crate) struct FileCopy<'a> {
    progress: &'a Progress,
    copied: u64,
}

impl<'a> FileCopy<'a> {
    pub(crate) fn new(progress: &'a Progress) -> FileCopy<'a> {
        FileCopy {
            progress,
            copied: 0,
        }
    }

    /// `copied` bytes of it are, in all. Whether to go on, rather than stop
    pub(crate) fn reached(&mut self, copied: u64) -> bool {
        let more = copied.saturating_sub(self.copied);
        self.progress.copied.fetch_add(more, Relaxed);
        self.copied += more;
        !self.progress.stops()
    }
}

/// What something that [`Progress::stop`] stopped fails with, in an [`io::Error`]
#[derive(Debug)]
struct Stopped;

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Stopped")
    }
}

impl std::error::Error for Stopped {}

/// Not of the kind `Interrupted`, which the system gives too, and what reads tries again on
pub(crate) fn stopped() -> io::Error {
    io::Error::other(Stopped)
}

/// Whether `error` says that [`Progress::stop`] stopped something, not that it failed
pub(crate) fn is_stop(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|error| error.is::<Stopped>())
}

/// Where steps go through a temp path (see `planner.rs`), as swapping two names does
pub(crate) struct Temps {
    /// For each step, whether something is at a temp path before it: stopping there would
    /// leave it, under a name the user never saw
    pub(crate) halfway: Vec<bool>,
    /// For each step, whether it moves something out of one, so it is the rest of a change that
    /// an earlier step began
    pub(crate) from_temp: Vec<bool>,
}

/// Where steps go through temp paths, by what each removes and creates, in the order they run: a
/// path that one creates and a later one removes, as what the changes make they never remove
pub(crate) fn temps<'a>(
    steps: impl IntoIterator<Item = (Option<&'a Path>, Option<&'a Path>)>,
) -> Temps {
    let mut made: HashMap<&Path, usize> = HashMap::new();
    let (mut halfway, mut from_temp) = (Vec::new(), Vec::new());
    for (i, (removes, creates)) in steps.into_iter().enumerate() {
        halfway.push(false);
        let made_at = removes.and_then(|path| made.remove(path));
        if let Some(made_at) = made_at {
            halfway[made_at + 1..].fill(true);
        }
        from_temp.push(made_at.is_some());
        if let Some(path) = creates {
            made.insert(path, i);
        }
    }
    Temps { halfway, from_temp }
}

impl Koil {
    /// Runs `run`, and has an apply, a [`Koil::create_now`] or an undo in it tell `progress` how
    /// far it is, and stop once it says so (see [`Progress::stop`]).
    ///
    /// A frontend runs it on a thread of its own, and shows [`Progress::so_far`] meanwhile. What
    /// there is to copy is counted before anything runs, which takes a moment for a big dir.
    pub fn with_progress<T>(
        &mut self,
        progress: Arc<Progress>,
        run: impl FnOnce(&mut Koil) -> T,
    ) -> T {
        let before = self.progress.replace(progress);
        let result = run(self);
        self.progress = before;
        result
    }
}
