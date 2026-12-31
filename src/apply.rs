//! The steps that an apply and an undo run: an [`Action`] makes a change on disk, and gives the
//! [`Undo`] that reverts it

use crate::disk::{self, real};
use crate::progress::{FileCopy, Progress, Volumes};
use crate::spelling::Spelling;
use crate::trash::{self, Contents, Trashed};
use crate::{Action, on_disk, rebase, shown};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fmt, fs, io, thread};

impl Action {
    /// What this action deletes for good, if it is a delete and there is no trash to move it
    /// to (see [`trash::has_trash`]), which a frontend asks user about before it lets the
    /// apply do it (its `for_good`, see [`Koil::apply_only`](crate::Koil::apply_only)).
    ///
    /// Asks the disk, which a frontend calls only on what it shows.
    pub fn deletes_for_good(&self) -> Option<&Path> {
        match self {
            Action::DeleteFile(n) | Action::DeleteDir(n) if !trash::has_trash(n) => Some(n),
            _ => None,
        }
    }

    /// Run this action on the filesystem, deleted paths are moved to the trash, and where
    /// there is none, it fails (see [`trash::trash`]).
    ///
    /// Never overwrites an existing path, the planner makes sure it was removed first.
    /// Returns the step that reverts it, or `None` if it changed nothing.
    pub fn run(&self) -> io::Result<Option<Undo>> {
        self.run_telling(&Progress::default())
    }

    /// [`Action::run`], telling `progress` what it copies, until that stops it, and then nothing
    /// was changed
    pub(crate) fn run_telling(&self, progress: &Progress) -> io::Result<Option<Undo>> {
        // what the system says of that differs, as that access is denied, for a file where a dir
        // is on Windows
        let is_taken = |path: &Path, err: io::Error| match on_disk(path) {
            true => already_exists(path),
            false => err,
        };
        let undo = match self {
            Action::CreateFile(n) => {
                fs::File::create_new(real(n)).map_err(|err| is_taken(n, err))?;
                Undo::Trash(n.clone())
            }
            Action::CreateDir(n) => {
                // `mkdir -p` does nothing if it is already there, so there is nothing to revert
                if disk::is_dir(n) {
                    return Ok(None);
                }
                let first = first_missing(n);
                fs::create_dir_all(real(n)).map_err(|err| is_taken(n, err))?;
                Undo::Trash(first)
            }
            Action::DeleteFile(n) | Action::DeleteDir(n) => Undo::Restore(trash::trash(n)?),
            Action::Rename(s, d) => {
                if inside(s, d) {
                    return Err(into_itself(s, d));
                }
                rename(s, d, progress)?;
                Undo::Rename(d.clone(), s.clone())
            }
            Action::Copy(s, d) => {
                // the copy would be copied again into itself, until the path is too long
                if inside(s, d) {
                    return Err(into_itself(s, d));
                }
                copy_whole(s, d, false, progress)?;
                Undo::Trash(d.clone())
            }
        };
        Ok(Some(undo))
    }

    /// The step that would revert this action, before it is run, where that can be told: not a
    /// delete, as the trash says where it puts what it is given, nor what changes nothing
    pub(crate) fn undo_ahead(&self) -> Option<Undo> {
        match self {
            Action::CreateFile(n) | Action::Copy(_, n) => Some(Undo::Trash(n.clone())),
            Action::CreateDir(n) => (!disk::is_dir(n)).then(|| Undo::Trash(first_missing(n))),
            Action::Rename(s, d) => Some(Undo::Rename(d.clone(), s.clone())),
            Action::DeleteFile(_) | Action::DeleteDir(_) => None,
        }
    }

    /// What the action does, like `move a -> b`, with each path as `show` gives it (see
    /// [`KoilError::message`](crate::KoilError::message))
    pub fn message(&self, show: impl Fn(&Path) -> String) -> String {
        match self {
            Action::CreateFile(n) => format!("create {}", show(n)),
            Action::CreateDir(n) => format!("create {}/", show(n)),
            Action::DeleteFile(n) => format!("delete {}", show(n)),
            Action::DeleteDir(n) => format!("delete {}/", show(n)),
            Action::Rename(s, d) => format!("move {} -> {}", show(s), show(d)),
            Action::Copy(s, d) => format!("copy {} -> {}", show(s), show(d)),
        }
    }
}

/// The first dir that making the dir `path` makes: with the dirs it is in that are not there
/// (deleted since they were read)
fn first_missing(path: &Path) -> PathBuf {
    let missing = path.ancestors().take_while(|dir| !on_disk(dir));
    missing.last().unwrap_or(path).to_path_buf()
}

/// [`Action::message`] with full paths
impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message(shown))
    }
}

/// A step that reverts an [`Action`] that was run.
///
/// Nothing is deleted for good, what the action created is moved to the trash, unless there
/// is none and user says so (see [`Undo::deletes_for_good`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Undo {
    /// Move a created path to the trash
    Trash(#[serde(with = "crate::serde_path")] PathBuf),
    /// Move a trashed path back from the trash
    Restore(Trashed),
    /// `mv <src> <dst>`
    Rename(
        #[serde(with = "crate::serde_path")] PathBuf,
        #[serde(with = "crate::serde_path")] PathBuf,
    ),
    /// Bring back what was deleted for good, where there was no trash to move it to, or as user
    /// asked for that ([`Koil::delete_now`](crate::Koil::delete_now)), which can never run: it
    /// keeps what was done in the history, where it is blocked
    /// ([`Blocked::DeletedForGood`]), and the other steps of its apply can still be undone
    Lost(#[serde(with = "crate::serde_path")] PathBuf),
}

impl Undo {
    /// Run this step on the filesystem, never overwrites an existing path
    pub fn run(&self) -> io::Result<()> {
        self.run_telling(&Progress::default())
    }

    /// [`Undo::run`], as [`Action::run_telling`] runs an action
    pub(crate) fn run_telling(&self, progress: &Progress) -> io::Result<()> {
        match self {
            Undo::Trash(n) => {
                trash::trash(n)?;
            }
            Undo::Restore(t) => trash::restore(t)?,
            Undo::Rename(s, d) => {
                Action::Rename(s.clone(), d.clone()).run_telling(progress)?;
            }
            Undo::Lost(n) => {
                let blocked = Blocked::DeletedForGood(n.clone());
                return Err(io::Error::other(blocked.to_string()));
            }
        }
        Ok(())
    }

    /// Whether what this step reverts was done, for one that was about to be when koil was
    /// stopped, as its action checks that what it makes is not there
    pub(crate) fn has_what_it_reverts(&self) -> bool {
        match self {
            Undo::Trash(n) => on_disk(n),
            // both are there while it is copied to another filesystem
            Undo::Rename(from, to) => on_disk(from) && !on_disk(to),
            Undo::Restore(_) | Undo::Lost(_) => false,
        }
    }

    /// Whether this step was run, for one that was about to be when koil was stopped
    pub(crate) fn was_run(&self) -> bool {
        match self {
            Undo::Trash(n) => !on_disk(n),
            Undo::Rename(from, to) => !on_disk(from) && on_disk(to),
            Undo::Restore(t) => on_disk(&t.original),
            Undo::Lost(_) => false,
        }
    }

    /// What the step does, like `move a -> b`, with each path as `show` gives it (see
    /// [`KoilError::message`](crate::KoilError::message))
    pub fn message(&self, show: impl Fn(&Path) -> String) -> String {
        match self {
            Undo::Trash(n) => format!("trash {}", show(n)),
            Undo::Restore(t) => format!("restore {}", show(&t.original)),
            Undo::Lost(n) => format!("restore {}", show(n)),
            Undo::Rename(s, d) => format!("move {} -> {}", show(s), show(d)),
        }
    }

    /// What this step deletes for good, if it trashes what an apply made and there is no
    /// trash to move it to (see [`trash::has_trash`]), which a frontend asks user about
    /// before it lets the undo do it (its `for_good`, see
    /// [`Koil::undo_some`](crate::Koil::undo_some)).
    ///
    /// Asks the disk, which a frontend calls only on what it shows.
    pub fn deletes_for_good(&self) -> Option<&Path> {
        match self {
            Undo::Trash(n) if !trash::has_trash(n) => Some(n),
            _ => None,
        }
    }

    /// The paths this step changes on disk: what it trashes, restores, or moves, and where to
    pub fn paths(&self) -> Vec<&Path> {
        match self {
            Undo::Trash(p) | Undo::Lost(p) => vec![p],
            Undo::Restore(t) => vec![&t.original],
            Undo::Rename(s, d) => vec![s, d],
        }
    }

    /// The path this step takes something away from, and the one it puts something at, if any
    pub(crate) fn moves(&self) -> (Option<&Path>, Option<&Path>) {
        match self {
            Undo::Trash(p) => (Some(p), None),
            Undo::Restore(t) => (None, Some(&t.original)),
            Undo::Rename(s, d) => (Some(s), Some(d)),
            Undo::Lost(_) => (None, None),
        }
    }

    /// [`Undo::paths`], to change them
    pub(crate) fn paths_mut(&mut self) -> Vec<&mut PathBuf> {
        match self {
            Undo::Trash(p) | Undo::Lost(p) => vec![p],
            Undo::Restore(t) => vec![&mut t.original],
            Undo::Rename(s, d) => vec![s, d],
        }
    }
}

/// For each of `steps`, which revert an apply, in the order they run, whether it trashes what
/// goes to the trash anyway, with the dir it was made in, which the apply made too: it is not
/// a separate item then
/// Not by their paths alone: a dir made at a path may not be the one that was there when
/// something was made in it (`b` renamed to `c`, and a new `b` made), and one that was moved
/// into a dir the apply made is moved out of it before that is trashed (`a` moved to `new/a`,
/// and `new/a/x` made), with what was made in it
pub(crate) fn trashed_with_dir(steps: &[Undo]) -> Vec<bool> {
    // what the apply put at each path so far, true for what it made and false for what it
    // moved there, in order, so what is inside a dir comes right after it
    let mut put: BTreeMap<PathBuf, bool> = BTreeMap::new();
    let take_inside = |put: &mut BTreeMap<PathBuf, bool>, dir: &Path| {
        let inside: Vec<PathBuf> = (put.range::<Path, _>((Bound::Included(dir), Bound::Unbounded)))
            .take_while(|(path, _)| path.starts_with(dir))
            .map(|(path, _)| path.clone())
            .collect();
        (inside.into_iter())
            .map(|path| {
                let made = put.remove(&path).unwrap();
                (path, made)
            })
            .collect::<Vec<_>>()
    };
    let mut with_dir = vec![false; steps.len()];
    // in the order the apply did what they revert
    for (i, step) in steps.iter().enumerate().rev() {
        match step {
            Undo::Trash(path) => {
                let dir = path.ancestors().skip(1).find_map(|dir| put.get(dir));
                with_dir[i] = dir == Some(&true);
                put.insert(path.clone(), true);
            }
            Undo::Rename(to, from) => {
                let moved = take_inside(&mut put, from);
                put.insert(to.clone(), false);
                // what the apply made is still that where it moved it (from a temp path)
                put.extend((moved.into_iter()).map(|(path, made)| {
                    let path = rebase(&path, from, to).unwrap();
                    (path, made)
                }));
            }
            Undo::Restore(Trashed { original: path, .. }) | Undo::Lost(path) => {
                take_inside(&mut put, path);
            }
        }
    }
    with_dir
}

/// What may be deleted for good where there is no trash (see [`trash::has_trash`]): what user
/// said may, or anything, to tell what else would stop an undo; or all of it is, also where there
/// is one, as user asked for that (see [`Koil::delete_now`](crate::Koil::delete_now))
pub(crate) enum ForGood<'a> {
    Any,
    Only(HashSet<&'a Path>),
    Always,
}

impl<'a> ForGood<'a> {
    pub(crate) fn only(paths: &'a [PathBuf]) -> ForGood<'a> {
        ForGood::Only(paths.iter().map(PathBuf::as_path).collect())
    }

    /// Whether `path` may be deleted for good, if it has to be
    pub(crate) fn allows(&self, path: &Path) -> bool {
        match self {
            ForGood::Any | ForGood::Always => true,
            ForGood::Only(paths) => paths.contains(path),
        }
    }

    /// Whether `path` is deleted for good, not moved to the trash
    pub(crate) fn takes(&self, path: &Path) -> bool {
        matches!(self, ForGood::Always) || self.allows(path) && !trash::has_trash(path)
    }
}

/// Delete what is at `path` for good, as there is no trash (see [`trash::has_trash`]) or it is not
/// to go there, and user said so: a dir with everything in it, a link itself
/// On Windows by its path as it is written: `x.` there, not `x`, which Windows reads it as
/// Tells `progress` each file and dir it deletes, until that stops it, which leaves the rest of
/// a dir: `removed` is then whether anything of it is gone
pub(crate) fn delete_for_good(
    path: &Path,
    progress: &Progress,
    removed: &mut bool,
) -> io::Result<()> {
    remove(&real(path), removed, Some(progress))
}

/// Why an [`Undo`] step can not run now (see [`Undoable::blocked`](crate::Undoable::blocked))
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Blocked {
    /// Nothing is at the path it trashes or moves, or the dir it puts something in is gone
    Missing(#[serde(with = "crate::serde_path")] PathBuf),
    /// Something is already at the path it puts something at
    Taken(#[serde(with = "crate::serde_path")] PathBuf),
    /// What it restores is no longer in the trash (it was emptied)
    NotInTrash(#[serde(with = "crate::serde_path")] PathBuf),
    /// What it brings back was deleted for good (see [`Undo::Lost`])
    DeletedForGood(#[serde(with = "crate::serde_path")] PathBuf),
    /// What it trashes has no trash to go to (see [`trash::has_trash`]), and user did not say
    /// it may be deleted for good
    NoTrash(#[serde(with = "crate::serde_path")] PathBuf),
}

impl Blocked {
    /// Why it can not run, with each path as `show` gives it (see
    /// [`KoilError::message`](crate::KoilError::message))
    pub fn message(&self, show: impl Fn(&Path) -> String) -> String {
        match self {
            Blocked::Missing(p) => format!("`{}` is gone", show(p)),
            Blocked::Taken(p) => format!("`{}` already exists", show(p)),
            Blocked::NotInTrash(p) => format!("`{}` is no longer in the trash", show(p)),
            Blocked::DeletedForGood(p) => format!("`{}` was permanently deleted", show(p)),
            Blocked::NoTrash(p) => format!("`{}` can't go to the trash", show(p)),
        }
    }
}

/// [`Blocked::message`] with full paths
impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message(shown))
    }
}

/// Checks that `steps` can run in order now, as far as can be told without running them:
/// what each one trashes or moves is there, where it puts something is free and in a dir
/// that is there, what it restores is still in the trash (asked of `trash`), and what it
/// trashes where there is no trash, `for_good` allows to be deleted for good
/// Each step is checked on the filesystem as the steps before it would leave it
/// Returns the first step that can not run, and why
pub(crate) fn check<'a>(
    steps: impl IntoIterator<Item = &'a Undo>,
    trash: &Contents,
    for_good: &ForGood,
) -> Result<(), (Undo, Blocked)> {
    let mut disk = Simulated::default();
    for step in steps {
        disk.check(step, trash, for_good)
            .map_err(|blocked| (step.clone(), blocked))?;
        disk.run(step);
    }
    Ok(())
}

/// Why each of `steps` can not run, if it can not, as [`check`] tells it, with all the steps
/// before it run, also the ones that can not run themselves
pub(crate) fn check_each<'a>(
    steps: impl IntoIterator<Item = &'a Undo>,
    trash: &Contents,
    for_good: &ForGood,
) -> Vec<Option<Blocked>> {
    let mut disk = Simulated::default();
    (steps.into_iter())
        .map(|step| {
            let blocked = disk.check(step, trash, for_good).err();
            disk.run(step);
            blocked
        })
        .collect()
}

/// Which of `steps` can not run even without the others that can not, as [`check`] tells it:
/// each is checked with only the steps before it that can run, so one that needs a step that
/// can not run is not one of them, if it can run without it
pub(crate) fn check_stuck<'a>(
    steps: impl IntoIterator<Item = &'a Undo>,
    trash: &Contents,
    for_good: &ForGood,
) -> Vec<bool> {
    let mut disk = Simulated::default();
    (steps.into_iter())
        .map(|step| {
            let stuck = disk.check(step, trash, for_good).is_err();
            if !stuck {
                disk.run(step);
            }
            stuck
        })
        .collect()
}

/// The filesystem as some [`Undo`] steps would leave it, without running them
#[derive(Default)]
struct Simulated {
    /// What the steps did, in order
    done: Vec<Done>,
    /// The indexes in `done` of what was done at each path, in order, so the ones that say
    /// something about a path (done at it, or at a dir it is in) are found without going
    /// through all of them, as an apply can have thousands. By their [`Spelling::key`], as `A`
    /// undone where `a` is made room for it, where case is ignored
    at: HashMap<PathBuf, Vec<usize>>,
    spelling: Spelling,
}

/// What would be at a path, see [`Simulated::find`]
enum Found {
    Nothing,
    /// What is at this path on disk now
    Now(PathBuf),
    /// What comes back from the trash there
    Restored,
    /// It is in a dir that comes back from the trash, and can not be told
    Unknown,
}

enum Done {
    /// Nothing is at the path, nor inside it
    Gone,
    /// What was at the first path (and inside it) is at the second
    Moved(PathBuf, PathBuf),
    /// Something is at the path, but what is inside it is not known
    Restored(PathBuf),
}

impl Simulated {
    /// What would be at `path`
    fn find(&self, path: &Path) -> Found {
        let mut path = path.to_path_buf();
        // the newest step that says anything about it decides, a move sends it back to where
        // it was before, where the steps before that one decide
        let mut before = self.done.len();
        while let Some(newest) = self.newest(&path, before) {
            match &self.done[newest] {
                Done::Gone => return Found::Nothing,
                Done::Moved(from, to) => match self.spelling.rebase(&path, to, from) {
                    Some(back) => path = back,
                    None => return Found::Nothing,
                },
                Done::Restored(p) if self.spelling.same(&path, p) => return Found::Restored,
                Done::Restored(_) => return Found::Unknown,
            }
            before = newest;
        }
        match on_disk(&path) {
            true => Found::Now(path),
            false => Found::Nothing,
        }
    }

    /// Whether something would be at `path`, as far as that can be told
    fn exists(&self, path: &Path) -> bool {
        matches!(self.find(path), Found::Now(_) | Found::Restored)
    }

    /// The last step before the one at `before` in `done` that did something at `path`, or at
    /// a dir it is in
    fn newest(&self, path: &Path, before: usize) -> Option<usize> {
        (self.spelling.key(path).ancestors())
            .filter_map(|p| {
                let done = self.at.get(p)?;
                let earlier = done.partition_point(|&i| i < before);
                done[..earlier].last().copied()
            })
            .max()
    }

    /// Something is (or may be) at `path`
    fn there(&self, path: &Path) -> Result<(), Blocked> {
        match self.find(path) {
            Found::Nothing => Err(Blocked::Missing(path.to_path_buf())),
            _ => Ok(()),
        }
    }

    /// The dir `path` goes in is (or may be) there
    fn in_dir(&self, path: &Path) -> Result<(), Blocked> {
        match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.there(parent),
            _ => Ok(()),
        }
    }

    /// Checks that `step` can run, as [`Undo::run`] would
    fn check(&self, step: &Undo, trash: &Contents, for_good: &ForGood) -> Result<(), Blocked> {
        match step {
            Undo::Trash(p) => {
                self.there(p)?;
                if !for_good.allows(p) && !trash::has_trash(p) {
                    return Err(Blocked::NoTrash(p.clone()));
                }
            }
            Undo::Lost(p) => return Err(Blocked::DeletedForGood(p.clone())),
            Undo::Restore(t) => {
                if !trash.has(t) {
                    return Err(Blocked::NotInTrash(t.original.clone()));
                }
                if self.exists(&t.original) {
                    return Err(Blocked::Taken(t.original.clone()));
                }
                if !trash::RESTORE_MAKES_PARENTS {
                    self.in_dir(&t.original)?;
                }
            }
            Undo::Rename(s, d) => {
                self.there(s)?;
                // as in `Action::run`, on case insensitive filesystems `A -> a` sees `a` as taken,
                // but it is `A` itself, also where the dir they are in is somewhere else now
                let itself = || match (self.find(s), self.find(d)) {
                    (Found::Now(s), Found::Now(d)) => same_entry(&s, &d).unwrap_or(false),
                    _ => self.spelling.same(s, d),
                };
                if self.exists(d) && !itself() {
                    return Err(Blocked::Taken(d.clone()));
                }
                self.in_dir(d)?;
            }
        }
        Ok(())
    }

    /// Does `step`
    fn run(&mut self, step: &Undo) {
        let done = match step {
            Undo::Trash(_) => Done::Gone,
            Undo::Lost(p) => Done::Restored(p.clone()),
            Undo::Restore(t) => Done::Restored(t.original.clone()),
            Undo::Rename(s, d) => Done::Moved(s.clone(), d.clone()),
        };
        for path in step.paths() {
            let key = self.spelling.key(path).into_owned();
            self.at.entry(key).or_default().push(self.done.len());
        }
        self.done.push(done);
    }
}

/// [`Undo::message`] with full paths
impl fmt::Display for Undo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message(shown))
    }
}

/// How long a step that Windows refuses for a moment is tried again (see [`retry`])
/// A step that fails for good waits that long first, and a frontend that applies on its UI
/// thread does not answer meanwhile, which Windows takes for hung after 5 s
const RETRY_FOR: Duration = Duration::from_secs(3);

/// The longest wait between two tries of [`retry`]
const RETRY_WAIT: Duration = Duration::from_millis(250);

/// Runs `step` until it works, or fails for good: while `refused` says its error is Windows
/// refusing it for now, it runs again, waiting longer each time, for up to [`RETRY_FOR`]
/// Windows can not rename, trash or remove a path while another program has it, or anything
/// in it, open, and programs that watch the disk open what just changed, for a moment
/// (OneDrive to sync it, an antivirus to scan it, the search indexer), so a step right after
/// another one on the same paths was refused, where the same steps seconds apart worked (a dir
/// moved out of the dir it is in, which was deleted, then put in its place). git and npm try
/// again there too. Elsewhere nothing refuses that way, and `refused` is never true
pub(crate) fn retry<T, E>(
    mut step: impl FnMut() -> Result<T, E>,
    refused: impl Fn(&E) -> bool,
) -> Result<T, E> {
    let start = Instant::now();
    let mut wait = Duration::from_millis(5);
    loop {
        match step() {
            Err(err) if refused(&err) && start.elapsed() + wait < RETRY_FOR => {
                thread::sleep(wait);
                wait = (wait * 2).min(RETRY_WAIT);
            }
            result => return result,
        }
    }
}

/// Whether Windows refused a step, as another program has the path, or something in it, open
/// (see [`retry`]): `ERROR_ACCESS_DENIED` (a dir with something open in it),
/// `ERROR_SHARING_VIOLATION` (a file open by a program that does not let it be renamed, a dir
/// that is a program's current dir), or `ERROR_LOCK_VIOLATION`
pub(crate) fn in_use(err: &io::Error) -> bool {
    cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// What a step fails with once Windows refused it for too long (see [`in_use`]): it does not say
/// which program has what open, nor of a dir that it is that at all, but `Access is denied`
pub(crate) fn is_in_use(path: &Path) -> io::Error {
    let what = match disk::is_dir(path) {
        true => ", or something in it,",
        false => "",
    };
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        format!(
            "`{}`{what} is open in another program, or can't be changed",
            shown(path)
        ),
    )
}

/// Move `src` to `dst`, which must be free: a rename, but to another filesystem (another
/// drive), where nothing can be renamed to, it is copied and then removed ([`move_across`])
/// Retried while Windows refuses it (see [`retry`]), and `dst` is checked before each try, as it
/// may have come while it waited
pub(crate) fn rename(src: &Path, dst: &Path, progress: &Progress) -> io::Result<()> {
    #[cfg(target_os = "emscripten")]
    if let Some(home) = std::env::home_dir() {
        leave_home(src, &home)?;
    }
    let renamed = retry(
        || {
            // on case insensitive filesystems `a -> A` sees `A` as taken, but it is `a` itself
            match on_disk(dst) {
                true if same_entry(src, dst)? => fs::rename(real(src), real(dst)),
                true => Err(already_exists(dst)),
                false => rename_to_free(src, dst),
            }
        },
        in_use,
    );
    match renamed {
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => move_across(src, dst, progress),
        Err(err) if in_use(&err) => Err(is_in_use(src)),
        result => result,
    }
}

/// Fails if `src` is the home dir `home`, or a dir it is in, which on the web can not go
/// anywhere: it is a file system of its own there, which the browser keeps by its path, so once
/// a dir above it was renamed, all that was in it was gone from what is kept
/// Built everywhere, so it is tested, but only the web uses it
#[cfg_attr(not(target_os = "emscripten"), allow(dead_code))]
pub(crate) fn leave_home(src: &Path, home: &Path) -> io::Result<()> {
    if src != home && !inside(src, home) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("`{}` has to stay where it is", shown(home)),
    ))
}

/// Rename `src` to `dst`, where nothing is: if something came there since that was checked (it
/// takes a moment, in which another program can make a file), it fails, and what came stays,
/// where `fs::rename` replaces it for good
/// A filesystem that can not do that (some network ones) has only the check
pub(crate) fn rename_to_free(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use crate::recycle::{as_written, wide};
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let path = |path: &Path| wide(as_written(path).as_os_str());
        // SAFETY: both paths end with a 0; without a flag it replaces nothing, nor copies to
        // another drive
        if unsafe { MoveFileExW(path(src).as_ptr(), path(dst).as_ptr(), 0) } != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        Err(match err.kind() {
            io::ErrorKind::AlreadyExists => already_exists(dst),
            _ => err,
        })
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let (from, to) = (c_path(src)?, c_path(dst)?);
        // SAFETY: both paths end with a 0
        #[cfg(target_os = "macos")]
        let done = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
        // SAFETY: as above, and each argument is as `renameat2` takes it
        #[cfg(target_os = "linux")]
        let done = unsafe {
            const RENAME_NOREPLACE: libc::c_uint = 1;
            let (from, to) = (from.as_ptr(), to.as_ptr());
            let dir = libc::AT_FDCWD;
            libc::syscall(libc::SYS_renameat2, dir, from, dir, to, RENAME_NOREPLACE)
        };
        if done == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EEXIST) => return Err(already_exists(dst)),
            Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL) => {}
            _ => return Err(err),
        }
        // it may be what is wrong with the paths that it says so of
        if on_disk(dst) {
            return Err(already_exists(dst));
        }
    }
    #[cfg(not(windows))]
    fs::rename(src, dst)
}

/// `path` as the system's functions take it
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::CString::new(path.as_os_str().as_bytes())?)
}

/// Move `src` to `dst` by copying it there, as it is (see [`copy`]), and then removing it, for
/// good, as `mv` does to another filesystem
/// If it can not be copied, what was copied is removed, and `src` stays as it was; so it does
/// if nothing of it can be removed (it is on a disk that can only be read, or on Windows,
/// something in it is open), or if `progress` stops the copy: once that is made, it is moved
pub(crate) fn move_across(src: &Path, dst: &Path, progress: &Progress) -> io::Result<()> {
    let (src, dst) = (&*real(src), &*real(dst));
    copy_whole(src, dst, true, progress)?;
    let mut removed = false;
    let Err(err) = remove_source(src, &mut removed) else {
        return Ok(());
    };
    // all of it is still there, so the copy goes instead
    if !removed && remove_copy(dst).is_ok() {
        return Err(err);
    }
    Err(io::Error::new(
        err.kind(),
        format!(
            "`{}` was copied to `{}`, but can't be removed: {err}",
            shown(src),
            shown(dst)
        ),
    ))
}

/// [`remove`] `src`, which was copied, but on Windows a dir is moved out of the way first, next to
/// where it is, which Windows refuses while anything in it is open: nothing is gone then, where
/// removing it took away what was not open, up to what was
fn remove_source(src: &Path, removed: &mut bool) -> io::Result<()> {
    #[cfg(windows)]
    if src.symlink_metadata()?.is_dir()
        && let Some(name) = src.file_name()
    {
        let mut hidden = std::ffi::OsString::from(".");
        // where that is not longer than a name can be
        if name.len() + ".".len() + ".koil-moved".len() <= crate::names::MAX_NAME_BYTES {
            hidden.push(name);
            hidden.push(".");
        }
        hidden.push("koil-moved");
        let away = src.with_file_name(hidden);
        retry(|| rename_to_free(src, &away), in_use).map_err(|err| match in_use(&err) {
            true => is_in_use(src),
            false => err,
        })?;
        // something in it that can not be removed, or was opened since
        return remove(&away, removed, None).inspect_err(|_| {
            let _ = rename_to_free(&away, src);
        });
    }
    remove(src, removed, None)
}

/// Remove what is at `path` for good: a dir with everything in it, and a link itself
/// Sets `removed` once anything is gone, and tells `progress`, if there is one, which can stop it
/// Each file and dir is retried while Windows refuses it (see [`retry`]), and what is read-only
/// is not while it is removed, as Windows does not remove such a dir (nor a file, but on NTFS)
/// Fails at a dir in it where another disk is mounted (see [`is_mounted`]), before anything on
/// that is gone
fn remove(path: &Path, removed: &mut bool, progress: Option<&Progress>) -> io::Result<()> {
    remove_from(None, path, removed, progress)
}

/// [`remove`] what is at `path`, in the dir with the metadata `dir`, if that is removed too
fn remove_from(
    dir: Option<&fs::Metadata>,
    path: &Path,
    removed: &mut bool,
    progress: Option<&Progress>,
) -> io::Result<()> {
    if let Some(progress) = progress {
        progress.check()?;
    }
    let meta = path.symlink_metadata()?;
    if dir.is_some_and(|dir| is_mounted(&meta, dir)) {
        let why = format!("another disk is mounted at `{}`", shown(path));
        return Err(io::Error::other(why));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_READONLY, SetFileAttributesW,
        };
        let attributes = meta.file_attributes();
        if attributes & FILE_ATTRIBUTE_READONLY != 0 {
            let name = crate::recycle::wide(crate::recycle::as_written(path).as_os_str());
            // SAFETY: `name` ends with a 0; of a link, it sets those of the link itself
            let set = |attributes| unsafe { SetFileAttributesW(name.as_ptr(), attributes) };
            set(attributes & !FILE_ATTRIBUTE_READONLY);
            return remove_writable(path, &meta, removed, progress).inspect_err(|_| {
                set(attributes);
            });
        }
    }
    remove_writable(path, &meta, removed, progress)
}

/// [`remove`] what is at `path`, with `meta`, and not read-only on Windows
fn remove_writable(
    path: &Path,
    meta: &fs::Metadata,
    removed: &mut bool,
    progress: Option<&Progress>,
) -> io::Result<()> {
    let file_type = meta.file_type();
    if file_type.is_dir() {
        for item in fs::read_dir(path)? {
            // gone already: on a share, macOS removes the `._` file of a file's extended
            // attributes with it (see `apple_double`)
            match remove_from(Some(meta), &item?.path(), removed, progress) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                removed => removed?,
            }
        }
        // ERROR_DIR_NOT_EMPTY too: a file removed while another program had it open is there
        // until that program lets go of it (on a filesystem that is not NTFS)
        let not_empty = |err: &io::Error| cfg!(windows) && err.raw_os_error() == Some(145);
        retry(|| fs::remove_dir(path), |err| in_use(err) || not_empty(err))?;
    } else {
        // on Windows a link to a dir is removed as a dir
        let remove_file = || {
            fs::remove_file(path).or_else(|err| match file_type.is_symlink() {
                true => fs::remove_dir(path),
                false => Err(err),
            })
        };
        retry(remove_file, in_use)?;
    }
    *removed = true;
    if let Some(progress) = progress {
        progress.add_deleted();
    }
    Ok(())
}

/// Whether another disk is mounted at what has the metadata `meta`, in the dir with `dir`: what is
/// in it is that disk's, and is not to go with the dir
/// Not on Windows, where a disk mounted in a dir is a link there, which is removed as one
#[cfg(unix)]
fn is_mounted(meta: &fs::Metadata, dir: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.is_dir() && meta.dev() != dir.dev()
}

#[cfg(not(unix))]
fn is_mounted(_meta: &fs::Metadata, _dir: &fs::Metadata) -> bool {
    false
}

/// Whether `path` is a disk's root, or where one is mounted, not something on the disk it is in
/// (see [`is_mounted`])
pub(crate) fn is_disk(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return true;
    };
    let metas = (real(path).symlink_metadata(), real(dir).metadata());
    matches!(metas, (Ok(meta), Ok(dir)) if is_mounted(&meta, &dir))
}

/// Whether the home dir `home` is `path`, or is in it, however `path` is written (macOS has
/// `/Users` at `/System/Volumes/Data/Users` too)
pub(crate) fn has_home(path: &Path, home: &Path) -> bool {
    (home.ancestors()).any(|dir| dir == path || same_file(dir, path).unwrap_or(false))
}

/// [`copy`] `src` to `dst`, which must be free, or nothing: if it fails, what was copied before
/// that is removed, so a part of a dir is not taken for a copy of it, and the same copy can be
/// made again once what stopped it is gone (a full disk, a file that can not be read), or the
/// user, by `progress`
fn copy_whole(src: &Path, dst: &Path, moved: bool, progress: &Progress) -> io::Result<()> {
    let (src, dst) = (&*real(src), &*real(dst));
    // before anything is copied, so what is removed below is only what was copied
    if on_disk(dst) {
        return Err(already_exists(dst));
    }
    copy(src, dst, moved, progress).inspect_err(|err| {
        // something that came there meanwhile, which is not koil's to remove
        if err.kind() != io::ErrorKind::AlreadyExists {
            let _ = remove_copy(dst);
        }
    })
}

/// [`remove`] what koil copied to `path`, also what the copy has from its source that stops
/// that: a file that is locked (on macOS), or a dir that nothing can be removed from
fn remove_copy(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    unlock(path);
    remove(path, &mut false, None)
}

/// Let what is at `path`, and in it, be removed (see [`remove_copy`]), as far as it can
#[cfg(unix)]
fn unlock(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    #[cfg(target_os = "macos")]
    set_flags(path, &meta, !(libc::UF_IMMUTABLE | libc::UF_APPEND), 0);
    if meta.is_dir() {
        let mode = meta.permissions().mode() | 0o700;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        for item in fs::read_dir(path).into_iter().flatten().flatten() {
            unlock(&item.path());
        }
    }
}

/// Give what is at `path`, which has `meta`, the flags of it in `keep`, and those in `add`, if
/// those are others (not a link, whose target would get them)
#[cfg(target_os = "macos")]
fn set_flags(path: &Path, meta: &fs::Metadata, keep: u32, add: u32) {
    use std::os::macos::fs::MetadataExt;
    let flags = meta.st_flags() & keep | add;
    if flags != meta.st_flags()
        && !meta.is_symlink()
        && let Ok(path) = c_path(path)
    {
        // SAFETY: `path` ends with a 0
        unsafe { libc::chflags(path.as_ptr(), flags) };
    }
}

/// Copy a file, dir (recursively), or symlink (the link itself) from `src` to `dst`, as far as
/// it can, see [`copy_whole`]
/// With `moved`, it is the copy of a move ([`move_across`]), which keeps what a rename would,
/// also when each was modified and accessed (see [`keep_metadata`]), as far as the filesystem it
/// goes to can keep it
/// Nothing is replaced, also not what comes where something is copied to while it is copied
/// Tells `progress` what it copies, and fails once that stops it, also halfway through a file
fn copy(src: &Path, dst: &Path, moved: bool, progress: &Progress) -> io::Result<()> {
    progress.check()?;
    if on_disk(dst) {
        return Err(already_exists(dst));
    }
    let meta = src.symlink_metadata()?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        copy_symlink(src, dst)?;
    } else if file_type.is_dir() {
        fs::create_dir(dst)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            if apple_double(&item.path()) {
                continue;
            }
            copy(&item.path(), &dst.join(item.file_name()), moved, progress)?;
        }
    } else if file_type.is_file() {
        let mut told = FileCopy::new(progress);
        copy_file(src, dst, &mut told)?;
        // what it did not tell: a clone is made at once
        told.reached(meta.len());
    } else {
        // a named pipe, a socket or a device: reading a pipe would wait forever
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("`{}` isn't a file, a dir or a link", shown(src)),
        ));
    }
    keep_metadata(src, &meta, dst, moved);
    Ok(())
}

/// Copy the file `src` to `dst`, with its permissions, and on macOS all that is kept with it,
/// where on APFS it takes no room (a clone)
/// Tells `told` how much is copied as it goes, and stops once that says so, with a part of it
/// at `dst`, or nothing
/// Fails if something is at `dst`, which `fs::copy` would replace
fn copy_file(src: &Path, dst: &Path, told: &mut FileCopy) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use libc::{COPYFILE_DATA, COPYFILE_EXCL, COPYFILE_METADATA};
        // with its ACL, which a clone does not have otherwise
        const CLONE_ACL: u32 = 0x4;
        let (from, to) = (c_path(src)?, c_path(dst)?);
        // SAFETY: both paths end with a 0
        if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), CLONE_ACL) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            // another disk, or one that can not clone
            Some(libc::ENOTSUP | libc::EXDEV) => {
                let flags = COPYFILE_METADATA | COPYFILE_DATA | COPYFILE_EXCL;
                copyfile_telling(src, dst, flags, told)
            }
            _ => Err(err),
        }
    }
    #[cfg(windows)]
    {
        fs::File::create_new(dst)?;
        copy_file_ex(src, dst, told)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        use std::io::Read;
        // how much is copied between two looks at `told`, which the system may copy itself
        const PART: u64 = 16 * 1024 * 1024;
        let mut from = fs::File::open(src)?;
        let mut to = fs::File::create_new(dst)?;
        // before anything is in it, which others may not read
        to.set_permissions(from.metadata()?.permissions())?;
        let mut copied = 0;
        loop {
            match io::copy(&mut from.by_ref().take(PART), &mut to)? {
                0 => return Ok(()),
                part => copied += part,
            }
            if !told.reached(copied) {
                return Err(crate::progress::stopped());
            }
        }
    }
}

/// What `fs::copy` does on Windows, to `dst`, which is there, telling `told` how much is copied
#[cfg(windows)]
fn copy_file_ex(src: &Path, dst: &Path, told: &mut FileCopy) -> io::Result<()> {
    use crate::recycle::{as_written, wide};
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        CopyFileExW, PROGRESS_CANCEL, PROGRESS_CONTINUE,
    };

    struct Told<'a, 'b> {
        file: &'a mut FileCopy<'b>,
        stopped: bool,
    }
    unsafe extern "system" fn tell(
        _size: i64,
        _copied: i64,
        _stream_size: i64,
        stream_copied: i64,
        stream: u32,
        _reason: u32,
        _from: HANDLE,
        _to: HANDLE,
        told: *const c_void,
    ) -> u32 {
        // SAFETY: it is what `CopyFileExW` was given, which only this uses while it runs
        let told = unsafe { &mut *told.cast_mut().cast::<Told>() };
        // the first is the file's text, whose size is the file's
        let copied = match stream {
            1 => stream_copied.max(0) as u64,
            _ => 0,
        };
        match told.file.reached(copied) {
            true => PROGRESS_CONTINUE,
            false => {
                told.stopped = true;
                PROGRESS_CANCEL
            }
        }
    }

    let path = |path: &Path| wide(as_written(path).as_os_str());
    let mut told = Told {
        file: told,
        stopped: false,
    };
    // SAFETY: both paths end with a 0, and `told` is there until it is done
    let copied = unsafe {
        CopyFileExW(
            path(src).as_ptr(),
            path(dst).as_ptr(),
            Some(tell),
            (&raw mut told).cast_const().cast(),
            std::ptr::null_mut(),
            0,
        )
    };
    match copied {
        0 if told.stopped => Err(crate::progress::stopped()),
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// macOS' own `copyfile`, of what `flags` say
#[cfg(target_os = "macos")]
fn copyfile(src: &Path, dst: &Path, flags: libc::copyfile_flags_t) -> io::Result<()> {
    let (from, to) = (c_path(src)?, c_path(dst)?);
    // SAFETY: both paths end with a 0, and it can do without a state
    match unsafe { libc::copyfile(from.as_ptr(), to.as_ptr(), std::ptr::null_mut(), flags) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// [`copyfile`] with a file's data, telling `told` how much is copied, and stopping once that says
/// so
#[cfg(target_os = "macos")]
fn copyfile_telling(
    src: &Path,
    dst: &Path,
    flags: libc::copyfile_flags_t,
    told: &mut FileCopy,
) -> io::Result<()> {
    use libc::{c_char, c_int, c_void, copyfile_state_t};

    struct Told<'a, 'b> {
        file: &'a mut FileCopy<'b>,
        stopped: bool,
        /// Why it failed, which `errno` does not always say after it
        failed: Option<io::Error>,
    }
    /// Without one, `copyfile` fails on any error, but for those it passes over, and with one it
    /// is this that says so: going on after one of the data's would try to write it again
    extern "C" fn tell(
        what: c_int,
        stage: c_int,
        state: copyfile_state_t,
        _src: *const c_char,
        _dst: *const c_char,
        told: *mut c_void,
    ) -> c_int {
        // before anything else sets it
        let error = io::Error::last_os_error();
        // SAFETY: it is what the state was given, which only this uses while it runs
        let told = unsafe { &mut *told.cast::<Told>() };
        if stage == libc::COPYFILE_ERR {
            if what == libc::COPYFILE_COPY_XATTR && passed_over(state, &error) {
                return libc::COPYFILE_CONTINUE;
            }
            told.failed = Some(error);
            return libc::COPYFILE_QUIT;
        }
        let mut copied: libc::off_t = 0;
        if what == libc::COPYFILE_COPY_DATA {
            let copied = (&raw mut copied).cast();
            // SAFETY: `state` is the one of this copy, and what it has copied is an `off_t`
            unsafe { libc::copyfile_state_get(state, libc::COPYFILE_STATE_COPIED as u32, copied) };
        }
        match told.file.reached(copied.max(0) as u64) {
            true => libc::COPYFILE_CONTINUE,
            false => {
                told.stopped = true;
                libc::COPYFILE_QUIT
            }
        }
    }
    /// Whether `copyfile` goes on after `error` on an extended attribute without a callback: one
    /// that is gone since it was listed, and the quarantine, which the system keeps itself
    fn passed_over(state: copyfile_state_t, error: &io::Error) -> bool {
        let mut name: *const c_char = std::ptr::null();
        let to = (&raw mut name).cast();
        // SAFETY: `state` is the one of this copy, and the name is its own, or none
        unsafe { libc::copyfile_state_get(state, libc::COPYFILE_STATE_XATTRNAME as u32, to) };
        // SAFETY: a name ends with a 0
        let name = (!name.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(name) });
        error.raw_os_error() == Some(libc::ENOATTR) || name == Some(c"com.apple.quarantine")
    }

    /// Frees it, however the copy ends
    struct State(copyfile_state_t);
    impl Drop for State {
        fn drop(&mut self) {
            // SAFETY: `copyfile_state_alloc` gave it, and it is freed once
            unsafe { libc::copyfile_state_free(self.0) };
        }
    }

    let (from, to) = (c_path(src)?, c_path(dst)?);
    let mut told = Told {
        file: told,
        stopped: false,
        failed: None,
    };
    // SAFETY: it takes nothing
    let state = State(unsafe { libc::copyfile_state_alloc() });
    if state.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let tell: extern "C" fn(_, _, _, _, _, _) -> _ = tell;
    // SAFETY: the callback is one as `copyfile` calls it, and `told` is there until it is done;
    // both paths end with a 0
    let copied = unsafe {
        let set = |what: c_int, to| libc::copyfile_state_set(state.0, what as u32, to);
        set(libc::COPYFILE_STATE_STATUS_CB, tell as *const c_void);
        set(
            libc::COPYFILE_STATE_STATUS_CTX,
            (&raw mut told).cast_const().cast(),
        );
        libc::copyfile(from.as_ptr(), to.as_ptr(), state.0, flags)
    };
    match copied {
        0 => Ok(()),
        _ if told.stopped => Err(crate::progress::stopped()),
        _ => Err(told.failed.unwrap_or_else(io::Error::last_os_error)),
    }
}

/// Whether `path` is the `._` file macOS keeps the extended attributes of the file next to it
/// in (`._a` of `a`), on a volume that can not keep them (an SMB share without streams, FAT),
/// where a dir lists it: copying the file copies them (`fs::copy` on macOS, as `copyfile`
/// does), and macOS makes the `._` file again where it has to, so a copy of it would be one
/// more file on a volume that keeps them
pub(crate) fn apple_double(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let file = name.as_encoded_bytes().strip_prefix(b"._");
    cfg!(target_os = "macos")
        && file.is_some_and(|file| {
            // SAFETY: what is left of the name after the ASCII `._` is still a whole name
            let file = unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(file) };
            !file.is_empty() && on_disk(&path.with_file_name(file))
        })
}

/// Give `dst`, the copy of `src`, which has `meta` (of the link itself, for a link), what is kept
/// with it that the copy does not have, once everything is in it (it may not be writable, and
/// each file copied into a dir changes when it was modified)
/// A dir always gets its permissions, or everyone could read a copy of one that only its owner
/// could, and on macOS its extended attributes (tags, a comment, an icon), its ACL, and whether
/// it is hidden, as a file's copy has them
/// With `moved`, all of it, also its times, on macOS all its flags (locked), and on Windows a
/// file's own permissions too, which its copy does not have
/// A filesystem that can not keep one of them (a link's times, on some) keeps the rest
fn keep_metadata(src: &Path, meta: &fs::Metadata, dst: &Path, moved: bool) {
    let _ = src;
    if meta.is_dir() {
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt;
            let _ = copyfile(src, dst, libc::COPYFILE_ACL | libc::COPYFILE_XATTR);
            if let Ok(now) = dst.symlink_metadata() {
                let hidden = meta.st_flags() & libc::UF_HIDDEN;
                set_flags(dst, &now, u32::MAX, hidden);
            }
        }
        let _ = fs::set_permissions(dst, meta.permissions());
    }
    #[cfg(windows)]
    if !meta.is_symlink() && (moved || meta.is_dir()) {
        crate::permissions::copy_own(src, dst);
    }
    if !moved {
        return;
    }
    #[cfg(windows)]
    let _ = keep_times(meta, dst);
    #[cfg(not(windows))]
    keep_times_and_flags(meta, dst);
}

/// Give `dst` (a link itself) the times in `meta`, also when it was made, as Explorer does
#[cfg(windows)]
fn keep_times(meta: &fs::Metadata, dst: &Path) -> io::Result<()> {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES,
    };
    let times = fs::FileTimes::new()
        .set_accessed(meta.accessed()?)
        .set_modified(meta.modified()?)
        .set_created(meta.created()?);
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dst)?
        .set_times(times)
}

/// Give `dst` (a link itself) the times in `meta`, and on macOS a dir its flags
#[cfg(not(windows))]
#[allow(deprecated)] // `filetime` is, for what `std` has only from Rust 1.99
fn keep_times_and_flags(meta: &fs::Metadata, dst: &Path) {
    use filetime::FileTime;
    let accessed = FileTime::from_last_access_time(meta);
    let modified = FileTime::from_last_modification_time(meta);
    if meta.is_symlink() {
        let _ = filetime::set_symlink_file_times(dst, accessed, modified);
        return;
    }
    let _ = filetime::set_file_times(dst, accessed, modified);
    // last, as nothing of what is locked can be changed (a file's copy has them)
    #[cfg(target_os = "macos")]
    if meta.is_dir()
        && let Ok(now) = dst.symlink_metadata()
    {
        use std::os::macos::fs::MetadataExt;
        set_flags(dst, &now, u32::MAX, meta.st_flags() & libc::UF_SETTABLE);
    }
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(src)?, dst)
}

#[cfg(windows)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
    if crate::junction::copy(src, dst)? {
        return Ok(());
    }
    let target = fs::read_link(src)?;
    let linked = match src.symlink_metadata()?.file_type().is_symlink_dir() {
        true => symlink_dir(&target, dst),
        false => symlink_file(&target, dst),
    };
    // making one takes a privilege (or developer mode) there; without it, what a link to a file
    // points to is copied
    linked.or_else(|err| match src.is_file() {
        true => fs::copy(src, dst).map(|_| ()),
        false if err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) => {
            let why = format!(
                "`{}` is a link, which only an admin can make, or anyone in developer mode",
                shown(src)
            );
            Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
        }
        false => Err(err),
    })
}

#[cfg(not(any(unix, windows)))]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    fs::copy(src, dst).map(|_| ())
}

/// Whether `src` can not be renamed to `dst`, as that is on another volume, but is copied there (see
/// [`rename`]); `volumes` keeps what volume each dir is on
pub(crate) fn on_other_volume(src: &Path, dst: &Path, volumes: &mut Volumes) -> bool {
    let (Some(from), Some(to)) = (src.parent(), dst.parent()) else {
        return false;
    };
    if from == to {
        return false;
    }
    let mut on = |dir: &Path| match volumes.get(dir) {
        Some(&volume) => volume,
        None => {
            // one that is not made yet will be where the closest that is there is
            let volume = volume(trash::closest_there(dir)).ok();
            volumes.insert(dir.to_path_buf(), volume);
            volume
        }
    };
    matches!((on(from), on(to)), (Some(from), Some(to)) if from != to)
}

/// The number of the volume the dir `path` (or what a link there leads to) is on
#[cfg(unix)]
fn volume(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(path.metadata()?.dev())
}

#[cfg(windows)]
fn volume(path: &Path) -> io::Result<u64> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };
    let dir = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(real(path))?;
    // SAFETY: all zeros is a valid `BY_HANDLE_FILE_INFORMATION` (numbers)
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open while `dir` is
    match unsafe { GetFileInformationByHandle(dir.as_raw_handle(), &mut info) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(info.dwVolumeSerialNumber.into()),
    }
}

#[cfg(not(any(unix, windows)))]
fn volume(_path: &Path) -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether `a` and `b` are the same file, a link compared as itself, not what it points to
/// (never where nothing tells files apart, see [`file_id`])
pub(crate) fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    if cfg!(not(any(unix, windows))) {
        return Ok(false);
    }
    Ok(file_id(a)? == file_id(b)?)
}

/// Whether `a` and `b` are one entry of a dir, written in two ways, as on a filesystem that
/// ignores case: the same file (see [`same_file`]), but not two names of it (hard links), which
/// a rename of one to the other would leave as they are
pub(crate) fn same_entry(a: &Path, b: &Path) -> io::Result<bool> {
    if !same_file(a, b)? {
        return Ok(false);
    }
    if a == b || !has_other_names(a)? {
        return Ok(true);
    }
    let dir = |path: &Path| match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let (dir_a, dir_b) = (dir(a), dir(b));
    if !same_file(&dir_a, &dir_b)? {
        return Ok(false);
    }
    // two names, if the dir has both of them as they are written
    let mut found = 0;
    for item in fs::read_dir(real(&dir_a))? {
        let name = item?.file_name();
        found += usize::from([a, b].iter().any(|p| p.file_name() == Some(&name)));
    }
    Ok(found < 2)
}

/// Whether the file at `path` has other names (hard links), which a dir can not have
#[cfg(unix)]
fn has_other_names(path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.symlink_metadata()?;
    Ok(!meta.is_dir() && meta.nlink() > 1)
}

#[cfg(windows)]
fn has_other_names(path: &Path) -> io::Result<bool> {
    Ok(standard_info(path)?.NumberOfLinks > 1)
}

#[cfg(not(any(unix, windows)))]
fn has_other_names(_path: &Path) -> io::Result<bool> {
    Ok(false)
}

/// What Windows keeps with what is at `path` (the link itself, for a link) that the metadata of
/// a directory walk does not have: the space it takes, and how many names it has
#[cfg(windows)]
pub(crate) fn standard_info(
    path: &Path,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::FILE_STANDARD_INFO> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
    };
    let file = open_itself(path)?;
    // SAFETY: all zeros is a valid `FILE_STANDARD_INFO` (numbers, and `false`)
    let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open while `file` is, and `info` is as big as the size given
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    match read {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(info),
    }
}

/// What tells what is at a path apart from any other file while it is there, see [`file_id`]
#[cfg(unix)]
pub(crate) type FileId = (u64, u64);

/// The volume serial and the file index, which the file is kept open for, as it is its own only
/// that long
#[cfg(windows)]
pub(crate) type FileId = same_file::Handle;

/// Nothing tells files apart there
#[cfg(not(any(unix, windows)))]
#[derive(PartialEq, Eq, Hash)]
pub(crate) enum FileId {}

/// The [`FileId`] of what is at `path`, of a link itself, not what it points to
/// Not `same_file::is_same_file`, which follows links, and on Unix opens both files to read
/// them, which waits forever on a named pipe, and fails without read access
#[cfg(unix)]
pub(crate) fn file_id(path: &Path) -> io::Result<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.symlink_metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub(crate) fn file_id(path: &Path) -> io::Result<FileId> {
    // opened here, as `same_file::is_same_file` follows links (and so would let `link` be
    // renamed onto the file it points to)
    same_file::Handle::from_file(open_itself(path)?)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_id(_path: &Path) -> io::Result<FileId> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Open what is at `path` only to read its information, which needs no access to the file:
/// a dir too, and a link itself, not what it points to (like `symlink_metadata`)
#[cfg(windows)]
pub(crate) fn open_itself(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS, which opening a dir needs, and FILE_FLAG_OPEN_REPARSE_POINT,
    // which opens a link itself
    const FLAGS: u32 = 0x0200_0000 | 0x0020_0000;
    fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FLAGS)
        .open(real(path))
}

/// True if `dst` is inside `src`, a dir (not a symlink to one), so copying or moving `src` to
/// `dst` would put it into itself
/// The parents of `dst` that exist are also compared as files, which catches a path that only
/// differs in case on a filesystem that ignores case
pub(crate) fn inside(src: &Path, dst: &Path) -> bool {
    crate::disk::is_dir_itself(src)
        && (dst.ancestors().skip(1))
            .any(|parent| parent == src || same_file(parent, src).unwrap_or(false))
}

pub(crate) fn into_itself(src: &Path, dst: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("`{}` can't go into itself, at `{}`", shown(src), shown(dst)),
    )
}

/// Why nothing can be put in `path`, which is a file by then
pub(crate) fn not_a_dir(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotADirectory,
        format!("`{}` isn't a directory", shown(path)),
    )
}

pub(crate) fn already_exists(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("`{}` already exists", shown(path)),
    )
}
