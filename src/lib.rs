#![doc = include_str!("../README.md")]

use crate::apply::{Blocked, ForGood, Undo, inside, same_entry};
use crate::diff::{Diff, Outcome};
use crate::disk::on_disk;
use crate::drives::{drive_name, is_drive_root, is_drives};
use crate::error::io_error;
use crate::pattern::{View, Walked};
use crate::progress::{Copies, Temps, is_stop, temps};
use crate::spelling::Spelling;
use crate::sync::{FileKey, Seen};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf, Prefix, is_separator};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use std::{fmt, io};
use typed_builder::TypedBuilder;

pub mod apply;
mod diff;
mod disk;
mod drives;
mod elsewhere;
mod error;
mod find;
#[cfg(windows)]
mod junction;
mod location;
mod names;
#[cfg(windows)]
mod numbers;
mod pattern;
#[cfg(windows)]
mod permissions;
mod planner;
mod preview;
mod progress;
#[cfg(windows)]
mod recycle;
mod serde_path;
mod shown;
mod sort;
mod spelling;
mod sync;
pub mod trash;

pub use drives::in_drives;
pub use error::{
    EntryError, EntryErrorKind, EntryWarning, EntryWarningKind, GlobError, KoilError, OpenError,
    OverLimit, UpdateError, UpdateOpenError, Warning,
};
pub use location::{Completion, Location};
pub use pattern::{Limits, Pattern};
pub use preview::{FindDir, FindIndex};
pub use progress::{Progress, SoFar};
pub use shown::shown_name;
use sort::OnDisk;
pub use sort::{Metadata, Sort, SortBy, disk_size};
pub use spelling::composed;
pub use sync::{Conflict, ConflictKind, Edit, Synced, Watched};

/// A stable handle of a path that koil has seen.
///
/// It never starts pointing to a different file, even after navigating or applying, but it
/// follows its file when [`Koil::sync`] sees it renamed or moved on disk.
/// A frontend can show it however it likes, or hide it and keep it next to its entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(pub u64);

impl Id {
    /// What a [`Id::moving`] ID has more than the one it is made of: more than there can be
    /// paths, and less than JSON's numbers can be told apart from
    const MOVING: u64 = 1 << 52;

    /// This ID to move its file with: written in the listing of another dir, it copies the file
    /// there, as nothing says that it is gone from its own dir, and this one moves it there.
    ///
    /// The file is only gone from where it was while an entry has this ID: once none has, it
    /// stays there, where an entry that user cut in its own dir's listing is deleted. So a
    /// frontend gives it to what it moves from somewhere no listing shows it deleted (a file cut
    /// in a file manager), which user does not expect to be deleted by taking its entry back.
    /// It is the same file's in every other way ([`Koil::path_of`] and the rest take it too),
    /// and [`Koil::listing`] gives it again until it is applied.
    pub fn moving(self) -> Id {
        Id(self.0 | Id::MOVING)
    }

    /// Whether it is one that [`Id::moving`] gave
    pub fn is_moving(self) -> bool {
        self.0 & Id::MOVING != 0 && self.0 < Id::MOVING << 1
    }

    /// The ID that [`Id::moving`] was made of, or this one if it is not one
    pub fn plain(self) -> Id {
        match self.is_moving() {
            true => Id(self.0 & !Id::MOVING),
            false => self,
        }
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A single file or directory in a listing
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The path this entry was before, `None` if it is new and should be created.
    /// One of another dir copies it here, but moves it if it is a [`Id::moving`] one, or if the
    /// entry it had there was deleted.
    pub id: Option<Id>,
    /// Path relative to the open dir.
    /// [`Koil::listing`] only gives plain names, but [`Koil::update`] also takes nested paths
    /// like `dir/A`.
    #[serde(with = "serde_path")]
    pub name: PathBuf,
    /// Whether this entry is a directory.
    /// [`Koil::update`] only uses it for new entries, an existing entry keeps its type.
    pub is_dir: bool,
}

/// How the listing is shown, a frontend usually lets user change these
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Show hidden entries (names starting with `.`).
    /// Hidden entries that were changed are always shown, so the change is not lost.
    pub show_hidden: bool,

    /// Hide paths that git ignores (`.gitignore` files, `.git/info/exclude`, and the global
    /// excludes file), and the `.git` dir.
    /// Like git, it only works inside a git repo, and reads `.gitignore` files up to its root.
    /// Ignored entries that were changed are always shown, so the change is not lost.
    pub respect_gitignore: bool,

    /// [`Koil::open`] reads patterns as regexes, instead of globs.
    /// A pattern that is already open stays as it is until something else is opened.
    pub regex: bool,

    /// The order of [`Koil::listing`]
    pub sort: Sort,

    /// The order of [`Koil::listing`] while it shows what words find ([`Pattern::Find`]),
    /// instead of [`Settings::sort`]: what is found best first by default
    pub find_sort: Sort,

    /// Names that words do not find, nor anything in them, as if each was after a `-` in the
    /// words (see [`Pattern::Find`]), like `node_modules`, where a `*` is any text.
    /// One that is a word to find is not left out, as user looks for it.
    pub find_skip: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            show_hidden: false,
            respect_gitignore: false,
            regex: false,
            sort: Sort::default(),
            find_sort: Sort {
                by: SortBy::Match,
                ..Sort::default()
            },
            find_skip: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
/// A change on the filesystem that an apply makes
pub enum Action {
    /// Move a dir to the trash, with everything in it
    DeleteDir(PathBuf),
    /// Move a file to the trash
    DeleteFile(PathBuf),
    /// `mv <src> <dst>`
    Rename(PathBuf, PathBuf),
    /// `cp <src> <dst>`
    Copy(PathBuf, PathBuf),
    /// `touch <name>`
    CreateFile(PathBuf),
    /// `mkdir -p <name>`
    CreateDir(PathBuf),
}

impl Action {
    /// The path this action **removes** (deletes from the filesystem), if any.
    pub fn removes(&self) -> Option<&Path> {
        match self {
            Action::DeleteFile(n) | Action::DeleteDir(n) => Some(n),
            Action::Rename(s, _) => Some(s),
            Action::CreateFile(_) | Action::CreateDir(_) | Action::Copy(_, _) => None,
        }
    }

    /// The path this action **creates** (places on the filesystem), if any.
    pub fn creates(&self) -> Option<&Path> {
        match self {
            Action::CreateFile(n) | Action::CreateDir(n) | Action::Copy(_, n) => Some(n),
            Action::Rename(_, d) => Some(d),
            Action::DeleteFile(_) | Action::DeleteDir(_) => None,
        }
    }

    /// The path this action requires to exist, if any
    pub fn depends_on(&self) -> Option<&Path> {
        match self {
            Action::DeleteFile(n) | Action::DeleteDir(n) => Some(n),
            Action::Rename(s, _) | Action::Copy(s, _) => Some(s),
            Action::CreateFile(n) | Action::CreateDir(n) => n.parent(),
        }
    }

    /// Return the path that this action is operating on
    pub fn path(&self) -> &Path {
        match self {
            Action::DeleteFile(p)
            | Action::DeleteDir(p)
            | Action::Rename(p, _)
            | Action::Copy(p, _)
            | Action::CreateFile(p)
            | Action::CreateDir(p) => p,
        }
    }
}

/// What [`Koil::update_and_open`] did
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Updated {
    /// Names that can be used, but are not recommended, see [`Koil::update`]
    pub warnings: Vec<EntryWarning>,
    /// Set if the open dir was read again with the new settings, and it is gone, or its pattern
    /// goes over [`Limits`] with them, so something else was opened (see [`Koil::set_settings`])
    pub warning: Option<Warning>,
    /// Whether the listing shows other entries now: another dir or pattern is open, or the
    /// settings show or hide other entries. A frontend should then show the listing as a new
    /// one, as the old one's text is of another view, which must not be read as this one's
    pub moved: bool,
}

/// A change that applying would make, see [`Koil::changes`]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Change {
    pub action: Action,
    /// The indexes of the changes (in the list this one is in) that it can not be applied
    /// without, only directly: the one that moves or deletes what is at the path it creates,
    /// and the ones that create the new dir it creates something in.
    /// The renames of a cycle (like swapping two names) need each other.
    pub needs: Vec<usize>,
}

/// An apply (or [`Koil::create_now`]) that can be reverted, one of [`Koil::history`]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Applied {
    /// When it was applied, which also tells it apart from the others
    pub time: SystemTime,
    /// The dir that was open ([`Koil::current_dir`]), so a frontend can show its paths
    /// relative to it
    #[serde(with = "serde_path")]
    pub dir: PathBuf,
    /// The steps that revert it, in the order they run
    pub steps: Vec<Undo>,
}

impl Applied {
    /// The apply at `time`, with `dir` open, whose actions `steps` revert, in the order it ran
    /// them: an undo runs them backwards, but the ones that trash what goes to the trash
    /// anyway, with a dir the apply made it in
    fn new(time: SystemTime, dir: PathBuf, mut steps: Vec<Undo>) -> Applied {
        steps.reverse();
        let mut with_dir = apply::trashed_with_dir(&steps).into_iter();
        steps.retain(|_| !with_dir.next().unwrap());
        Applied { time, dir, steps }
    }
}

/// What an apply or an undo just did, or is about to do, which [`Koil::recording`] gives while it
/// runs
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ran {
    /// The apply at `time` is about to do what `undo` reverts (not said of a delete)
    Applying {
        time: SystemTime,
        #[serde(with = "serde_path")]
        dir: PathBuf,
        undo: Undo,
    },
    /// The apply at `time`, with `dir` open, did what `undo` reverts
    Applied {
        time: SystemTime,
        #[serde(with = "serde_path")]
        dir: PathBuf,
        undo: Undo,
    },
    /// An undo is about to run this step of the apply at `time`
    Undoing { time: SystemTime, step: Undo },
    /// An undo ran this step of the apply at `time`
    Undone { time: SystemTime, step: Undo },
}

impl Ran {
    /// `history` (see [`Koil::history`]) with what was recorded in `ran`, in order, and not kept
    /// in it, as koil was stopped before it was done (the program was killed): an apply that is
    /// not in it, as far as it ran, and without the steps that were undone.
    ///
    /// If the last is only about to be done, the disk says whether it was.
    pub fn recover(mut history: Vec<Applied>, mut ran: Vec<Ran>) -> Vec<Applied> {
        let last = match ran.pop() {
            Some(Ran::Applying { time, dir, undo }) => {
                (undo.has_what_it_reverts()).then_some(Ran::Applied { time, dir, undo })
            }
            Some(Ran::Undoing { time, step }) => {
                step.was_run().then_some(Ran::Undone { time, step })
            }
            last => last,
        };
        let mut new: BTreeMap<SystemTime, (PathBuf, Vec<Undo>)> = BTreeMap::new();
        for ran in ran.into_iter().chain(last) {
            match ran {
                // it was done, which comes after it, or it failed
                Ran::Applying { .. } | Ran::Undoing { .. } => {}
                Ran::Applied { time, dir, undo } => {
                    let (_, steps) = new.entry(time).or_insert_with(|| (dir, Vec::new()));
                    steps.push(undo);
                }
                Ran::Undone { time, step } => {
                    let applied = history.iter_mut().find(|applied| applied.time == time);
                    let steps = applied.map(|applied| &mut applied.steps);
                    if let Some(steps) = steps
                        && let Some(i) = steps.iter().position(|s| *s == step)
                    {
                        steps.remove(i);
                    }
                }
            }
        }
        for (time, (dir, steps)) in new {
            if !history.iter().any(|applied| applied.time == time) {
                history.push(Applied::new(time, dir, steps));
            }
        }
        history.retain(|applied| !applied.steps.is_empty());
        history.sort_by_key(|applied| applied.time);
        history
    }
}

/// What [`Koil::recording`] calls
#[derive(Clone)]
struct Recorder(Arc<dyn Fn(&Ran) + Send + Sync>);

impl fmt::Debug for Recorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Recorder")
    }
}

/// The changes that were pending at some point (see [`Koil::pending`]), which
/// [`Koil::unapply`] has pending again: a frontend keeps them before [`Koil::apply_only`], to
/// undo it as if it never ran. A frontend keeps them as they are, serialized too
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    diff: Diff,
    /// What [`Koil::keep_elsewhere`] kept until then
    elsewhere: Vec<Diff>,
    /// What was taken out of deleted dirs until then, see [`Koil::keep_taken_out`]
    #[serde(default)]
    taken_out: Diff,
}

/// An apply of [`Koil::history`], as [`Koil::undo_only`] can revert it, see
/// [`Koil::undoable`]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Undoable {
    pub applied: Applied,
    /// The indexes of the newer applies (in the list this one is in) that it can not be undone
    /// without, only directly: those that changed a path it changed, or one inside it or that
    /// it is in, so undoing them first puts back what it changed
    pub needs: Vec<usize>,
    /// Why it can not be undone now, with the applies it needs (all of them, not only
    /// directly): the first step that can not run, and why, `None` if it can
    pub blocked: Option<(Undo, Blocked)>,
    /// Each of its steps (`applied.steps`), as [`Koil::undo_some`] can revert it without the
    /// others
    pub steps: Vec<UndoableStep>,
}

/// A step of an apply of [`Koil::history`], as [`Koil::undo_some`] can revert it without the
/// rest of its apply, see [`Undoable::steps`]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UndoableStep {
    /// The steps it can not be undone without, only directly, each as the index of its apply
    /// (in the list this one's apply is in) and its index in that apply's steps: those that
    /// run before it (a newer apply's, or one before it in its own apply) and change a path
    /// it changes, or one inside it or that it is in
    pub needs: Vec<(usize, usize)>,
    /// Why it can not be undone now, with the steps it needs (all of them, not only
    /// directly): the first step that can not run, and why, `None` if it can
    pub blocked: Option<(Undo, Blocked)>,
    /// Whether it is blocked by itself: it could not be undone either if the other steps that
    /// are were taken out of the history (with [`Koil::set_history`]), so a frontend that takes
    /// all of these out leaves none that is blocked, and loses none that could be undone then
    pub stuck: bool,
}

/// What opening a location would list, see [`Koil::preview`]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Preview {
    /// The first ones, in the listing's order, without IDs, as nothing is open
    pub entries: Vec<Entry>,
    /// How many there are
    pub count: usize,
    /// The user's `Library` on macOS, when nothing was found and it was not searched (see
    /// [`Koil::not_searched`]), as what is looked for may be there: a frontend can say so
    /// then. `None` when something was found, as it would build the pattern's DFA again
    pub not_searched: Option<PathBuf>,
}

/// What [`Koil::apply`] or [`Koil::undo`] did
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Report {
    /// How many changes were made on the filesystem
    pub changes: usize,
    /// Set if the open dir is gone now, and its closest parent was opened instead
    pub warning: Option<Warning>,
}

/// A dir (or what a pattern or words find) opened to be edited as a list of entries, with the
/// changes made to it that are not applied yet, and the applies that can be undone.
///
/// [`Koil::open`] opens one, [`Koil::listing`] gives its entries, [`Koil::update`] reads them back
/// as user edited them, and [`Koil::apply`] makes the changes on disk.
#[derive(Debug, Clone, TypedBuilder, Serialize, Deserialize)]
#[builder(mutators(
    /// Will ignore the given path (never show in the listing).
    ///
    /// This can be used to hide the koil listing file.
    /// You can call this multiple times to ignore multiple files.
    pub fn ignore<P: Into<PathBuf>>(self, path: P) {
        self.ignore.insert(path.into());
    }
))]
pub struct Koil {
    #[builder(default)]
    #[serde(default)]
    /// How the listing is shown
    settings: Settings,

    #[builder(via_mutators)]
    #[serde(with = "serde_path::many")]
    /// Ignore every path in this set
    ignore: HashSet<PathBuf>,

    #[builder(default)]
    #[serde(default)]
    /// How much opening a pattern can read
    limits: Limits,

    // Private fields
    #[builder(default, setter(skip))]
    #[serde(with = "serde_path::many")]
    /// All IDs, pointing to their corresponding path
    ids: Vec<PathBuf>,

    #[builder(default, setter(skip))]
    /// The saved indexes that are shows in the current listing
    current_listing: HashSet<usize>,

    #[builder(default, setter(skip))]
    #[serde(with = "serde_path")]
    /// The currently open directory, or the base dir of [`Koil::pattern`]
    current_dir: PathBuf,

    #[builder(default, setter(skip))]
    #[serde(default)]
    /// The open pattern, relative to [`Koil::current_dir`], `None` if a plain dir is open
    pattern: Option<Pattern>,

    #[builder(default, setter(skip))]
    /// Partial diff, which stores all changes made in other listings
    diff: Diff,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// What was pending elsewhere than in the open listing, see [`Koil::keep_elsewhere`]
    elsewhere: Vec<Diff>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// What was taken out of deleted dirs, and can come back, see [`Koil::keep_taken_out`]
    taken_out: Diff,

    #[builder(default, setter(skip))]
    #[serde(default)]
    /// The applies that can be reverted, the last apply is last (see [`Koil::history`])
    undo: Vec<Applied>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// What was at the path of each ID when koil last read it, so [`Koil::sync`] can find it
    /// again after it is renamed or moved
    seen: HashMap<usize, Seen>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// [`Koil::current_dir`] and every dir it is in, as they were on disk when it was read, so
    /// [`Koil::sync`] can follow it when one of them is renamed or moved
    dirs_seen: Vec<(PathBuf, FileKey)>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// What [`Koil::delete_now`] deleted since the last [`Koil::sync`], which then does not say
    /// that it is gone
    deleted_now: HashSet<PathBuf>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// The IDs of the open dir that stay in it since [`Koil::delete_now`] deleted where they were
    /// to go, which the next [`Koil::sync`] has listed again
    put_back: BTreeSet<usize>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// What stops reading the open dir, while [`Koil::until`] reads it
    stop: Option<Arc<AtomicBool>>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// What is told of each step, while [`Koil::recording`] runs them
    record: Option<Recorder>,

    #[builder(default, setter(skip))]
    #[serde(skip)]
    /// What is told how far an apply or an undo is, in [`Koil::with_progress`]
    progress: Option<Arc<Progress>>,

    #[builder(default = pattern::user_library(), setter(skip))]
    #[serde(skip, default = "pattern::user_library")]
    /// The user's `Library` dir on macOS, which a pattern opened above it does not search (see
    /// [`Koil::not_searched`])
    library: Option<PathBuf>,
}

impl Default for Koil {
    fn default() -> Self {
        Koil::builder().build()
    }
}

// Public functions
impl Koil {
    /// Open `location`, which is either a dir, or a pattern like `src/**/*.rs`, read as a glob,
    /// or as a regex if [`Settings::regex`] is on.
    ///
    /// If it is relative, it will be opened relative to [`Koil::current_dir`].
    /// A dir can also be a new dir that was written in a listing, but does not exist yet,
    /// then it is opened with an empty listing.
    /// A pattern shows every file and dir whose path matches it, relative to its base dir:
    /// the dirs before the first part with a special character (`*?[{` for a glob, and
    /// `.,*+?()[]{}|^$\` for a regex). A dir's path has a `/` at its end, so `,*/` shows only
    /// dirs, and `,*` only files. A glob's `*` never matches `/`, and a regex must match the
    /// whole path, where `,` is any character except `/`.
    /// A regex can look around and back (`.*(?<!\.min)\.js`, `(,+)/\1\.rs`), see `fancy-regex`
    /// for its syntax.
    /// Only `/` separates, also on Windows: a plain path with `\` (like one pasted from
    /// Windows) opens, and [`Koil::location`] then shows it with `/`, but in a pattern `\` is
    /// an escape, as everywhere else (so `C:\src\*.rs` is not the glob `*.rs` in `src`).
    /// It ignores case unless it has an uppercase letter (see [`Pattern`]).
    /// A pattern fails with [`OverLimit`] if it matches or has to search more paths than
    /// [`Limits`] allow, dirs that nothing inside can match are never searched (also those that
    /// a regex rules out with a `(?!...)` at its start), and neither is the user's `Library` on
    /// macOS, unless it is named (see [`Koil::not_searched`]).
    /// A path that is a dir is always opened as a dir, even if its name looks like a pattern.
    /// It is read like a shell reads a path, without splitting it at spaces: what is quoted
    /// (`'my dir'`, `"my dir"`), or escaped with `\` (`my\ dir`, but not on Windows, where `\`
    /// is a separator) is never special in a pattern (`"[1]"*` is the glob `\[1\]*`), and
    /// [`Koil::location`] then shows it without quotes, and `~/` at its start is the home dir,
    /// see [`Koil::read_location`].
    /// The dir (or the base dir of the pattern) must be on disk or new in the diff, else it
    /// fails with [`OpenError::NotFound`], or [`OpenError::NotADirectory`] if it is a file.
    /// On Windows, `..` of a drive's root (`C:/..`) and `/` open the drives, see
    /// [`Koil::shows_drives`], and a drive's name alone (`C:`) is its root.
    /// This never adds changes, new dirs must be written in the listing.
    pub fn open<P: AsRef<Path>>(&mut self, location: P) -> Result<(), OpenError> {
        self.atomically(|koil| koil.open_in_place(Place::Location(location.as_ref())))
    }

    /// Open what `words` find in `dir` and every dir in it (see [`Pattern::Find`]): files and
    /// dirs by words in their paths, the best first (see [`Settings::find_sort`]).
    ///
    /// `dir` is read as [`Koil::open`] reads a dir (from [`Koil::current_dir`], `~` for the home
    /// dir), and must be one, else it fails as `open` does for a dir. Afterwards
    /// [`Koil::location`] is that dir, and [`Koil::pattern`] has the words.
    /// It fails with [`OverLimit`] as a pattern does.
    pub fn find<P: AsRef<Path>>(&mut self, dir: P, words: &str) -> Result<(), OpenError> {
        self.atomically(|koil| koil.open_in_place(Place::Find(dir.as_ref(), words)))
    }

    /// [`Koil::find`] with `settings`, as [`Koil::open_with`] opens a location
    pub fn find_with<P: AsRef<Path>>(
        &mut self,
        dir: P,
        words: &str,
        settings: Settings,
    ) -> Result<(), OpenError> {
        self.atomically(|koil| {
            koil.settings = settings;
            koil.open_in_place(Place::Find(dir.as_ref(), words))
        })
    }

    /// [`Koil::open`] `location` with `settings`, as one step: if it fails, nothing changes,
    /// the settings neither. Unlike [`Koil::set_settings`] and then `open`, what is open now is
    /// not read again with them first.
    ///
    /// This is how a frontend opens something when it has no listing to read (it shows
    /// something else), see [`Koil::update_and_open`] for when it has.
    pub fn open_with<P: AsRef<Path>>(
        &mut self,
        location: P,
        settings: Settings,
    ) -> Result<(), OpenError> {
        self.atomically(|koil| {
            koil.settings = settings;
            koil.open_in_place(Place::Location(location.as_ref()))
        })
    }

    /// [`Koil::open_with`], until `stop` is set (see [`Koil::until`]), as a dir of 260,000 files
    /// takes seconds to read.
    ///
    /// A frontend can show what is in a dir with it while user is on it, and stop once it
    /// shows something else.
    pub fn open_until<P: AsRef<Path>>(
        &mut self,
        location: P,
        settings: Settings,
        stop: Arc<AtomicBool>,
    ) -> Result<(), OpenError> {
        self.until(stop, |koil| koil.open_with(location, settings))
    }

    /// Run `read`, which reads the open dir again, or opens another ([`Koil::open`],
    /// [`Koil::update_and_open`], [`Koil::sync`]), until `stop` is set (from another thread):
    /// then it fails with an [`io::ErrorKind::Interrupted`] soon after, and nothing changes.
    ///
    /// What the system is asked for is waited for (a share whose server is gone).
    /// Not for an apply or an undo: they run all the same, and only what they read after fails
    /// (see [`Koil::with_progress`] for stopping one).
    pub fn until<T>(&mut self, stop: Arc<AtomicBool>, read: impl FnOnce(&mut Koil) -> T) -> T {
        let before = self.stop.replace(stop);
        let result = read(self);
        self.stop = before;
        result
    }

    /// What opening `location` with `settings` would list now, without opening it: the first
    /// `most` entries, until `stop` is set (see [`Koil::until`]).
    ///
    /// A frontend can show it while user is still writing the location: it is not limited in
    /// how many paths match ([`Limits::matches`]), and only the first `most` of what a pattern
    /// matches are listed, as listing all of them took longer than finding them; all are read
    /// only if the listing is sorted by what is on disk.
    pub fn preview<P: AsRef<Path>>(
        &self,
        location: P,
        settings: Settings,
        most: usize,
        stop: Arc<AtomicBool>,
    ) -> Result<Preview, OpenError> {
        self.preview_at(Place::Location(location.as_ref()), settings, most, stop)
    }

    /// [`Koil::preview`] of what `words` find in `dir` (see [`Koil::find`]), for a frontend
    /// to show as they are typed, where the first letters find many (see
    /// [`Koil::preview_find_in`], which does not walk the dir at each key)
    pub fn preview_find<P: AsRef<Path>>(
        &self,
        dir: P,
        words: &str,
        settings: Settings,
        most: usize,
        stop: Arc<AtomicBool>,
    ) -> Result<Preview, OpenError> {
        self.preview_at(Place::Find(dir.as_ref(), words), settings, most, stop)
    }

    /// Walks `dir` (read as [`Koil::find`] reads it) once, for what words can find there with
    /// `settings`, until `stop` is set (see [`Koil::until`]), so a frontend can show what words
    /// being typed find at each key from it ([`Koil::preview_find_in`]), without walking it
    /// again: a home dir took a third of a second a key, and what the words found showed only
    /// once user stopped typing for that long.
    ///
    /// It is what is on disk now: a frontend walks it again now and then, and opening the words
    /// walks the dir as ever. It has every path that any words can find (not over
    /// [`Limits::searched`]), but those that only a word that starts with a `.` finds while
    /// hidden entries are not shown, and those that [`Settings::find_skip`] leaves out.
    pub fn find_index<P: AsRef<Path>>(
        &self,
        dir: P,
        settings: Settings,
        stop: Arc<AtomicBool>,
    ) -> Result<FindIndex, OpenError> {
        self.index_find(dir.as_ref(), settings, stop)
    }

    /// Every dir that [`Koil::find`] looks for words in, in `dir` (read as it reads it) with
    /// `settings`, and how many entries each has, until `stop` is set (see [`Koil::until`]):
    /// what makes finding there slow, so a frontend can tell what [`Settings::find_skip`] could
    /// leave out.
    ///
    /// They are in the order of their paths, so what is in a dir comes right after it, and
    /// `dir` is the first. It has no limit on how many paths it reads, as those who need it
    /// most are over [`Limits::searched`].
    pub fn find_dirs<P: AsRef<Path>>(
        &self,
        dir: P,
        settings: Settings,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<FindDir>, OpenError> {
        self.dirs_to_find_in(dir.as_ref(), settings, stop)
    }

    /// [`Koil::preview_find`] from `index` ([`Koil::find_index`]), which takes a few
    /// milliseconds for a home dir; walking `dir` as that does if `index` does not have all that
    /// `words` can find: it is of another dir, or walked with other settings, or a word starts
    /// with a `.` or is one of [`Settings::find_skip`]
    pub fn preview_find_in<P: AsRef<Path>>(
        &self,
        index: &FindIndex,
        dir: P,
        words: &str,
        settings: Settings,
        most: usize,
        stop: Arc<AtomicBool>,
    ) -> Result<Preview, OpenError> {
        self.preview_in(index, dir.as_ref(), words, settings, most, stop)
    }

    /// The currently open directory as an absolute path, or the base dir of [`Koil::pattern`].
    ///
    /// Names of entries are relative to it.
    /// It is `/` while the drives are open, which is no dir on disk (see
    /// [`Koil::shows_drives`]).
    pub fn current_dir(&self) -> &Path {
        &self.current_dir
    }

    /// The open pattern, relative to [`Koil::current_dir`], `None` if a plain dir is open
    pub fn pattern(&self) -> Option<&Pattern> {
        self.pattern.as_ref()
    }

    /// What is open, for frontends to show, as it can be given to [`Koil::open`] again:
    /// [`Koil::current_dir`], then a `/` and [`Koil::pattern`] if there is one, but words to
    /// find, which are found again with [`Koil::find`] in this dir.
    ///
    /// It only has `/`, also on Windows (`C:/src/*.rs`), so a pattern can be written after it.
    /// It is `/` while the drives are open (see [`Koil::shows_drives`]).
    pub fn location(&self) -> PathBuf {
        let dir = with_slashes(&self.current_dir);
        let Some(Pattern::Glob(pattern) | Pattern::Regex(pattern)) = &self.pattern else {
            return dir;
        };
        let mut location = dir.into_os_string();
        // a root, like `/` or `C:/`, already ends with one
        if !location.to_string_lossy().ends_with(is_separator) {
            location.push("/");
        }
        location.push(pattern);
        location.into()
    }

    /// How the listing is shown
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Change how the listing is shown, and reopen [`Koil::current_dir`] with the new settings.
    ///
    /// Returns a warning, if the open dir is gone and its closest parent was opened instead, or
    /// the open pattern goes over [`Limits`] now, and its base dir was opened instead.
    pub fn set_settings(&mut self, settings: Settings) -> io::Result<Option<Warning>> {
        self.settings = settings;
        self.reopen()
    }

    /// The entries of the open dir or glob, with every change made so far, which user should
    /// modify.
    ///
    /// Existing entries (dirs, then files), then new entries, each sorted as [`Settings::sort`]
    /// says (see [`Sort`]).
    /// It never has `..`, which a frontend opens some other way.
    pub fn listing(&self) -> Vec<Entry> {
        self.listing_with(|_| None)
    }

    /// [`Koil::listing`], but sorted by size (or size on disk, or how many items are in the
    /// dirs, see [`SortBy`]), a dir goes by what `dir_size` gives for its path, as koil does not
    /// count what is inside one: with [`Sort::dirs_first`] among the dirs, else among the files
    /// too. Where that is `None` (a frontend has not counted it yet), it goes after those that
    /// have one, by how many entries it has, as all of them do in [`Koil::listing`].
    ///
    /// It is asked for each dir once, and only when the listing is sorted by one of those.
    pub fn listing_with(&self, dir_size: impl Fn(&Path) -> Option<u64>) -> Vec<Entry> {
        disk::once(|| self.listing_in(&self.view(), dir_size))
    }

    /// [`Koil::listing_with`], where `view` is the open view, compiled already
    pub(crate) fn listing_in(
        &self,
        view: &View,
        dir_size: impl Fn(&Path) -> Option<u64>,
    ) -> Vec<Entry> {
        let in_view = |index: usize, path: &Path| view.contains(path, self.is_dir_at(index));
        // a drive is a dir, even with no disk in it
        let is_dir = |index: usize| is_drive_root(&self.ids[index]) || self.is_dir_at(index);
        let entry = |index: usize, path: &Path| Entry {
            id: Some(match self.diff.is_moving_to(index, path) {
                true => to_id(index).moving(),
                false => to_id(index),
            }),
            name: self.name(path),
            is_dir: is_dir(index),
        };

        let mut entries = Vec::new();

        // IDs from current listing, and changed IDs from other folders
        let others = (self.diff.with_id.keys()).filter(|i| !self.current_listing.contains(i));
        for &index in self.current_listing.iter().chain(others) {
            match self.diff.with_id.get(&index) {
                Some((_before, afters)) => entries.extend(
                    afters
                        .iter()
                        .filter(|p| in_view(index, p))
                        .map(|p| entry(index, p)),
                ),
                None => entries.push(entry(index, &self.ids[index])),
            }
        }

        // dirs that are created because something new is inside them are shown too
        let parents = self.diff.missing_parents().into_iter().map(|p| (p, true));
        let created = self
            .diff
            .without_id
            .iter()
            .map(|(p, &is_dir)| (p.clone(), is_dir));
        let new = created
            .chain(parents)
            .filter(|(p, is_dir)| view.contains(p, *is_dir))
            .map(|(p, is_dir)| Entry {
                id: None,
                name: self.name(&p),
                is_dir,
            });
        entries.extend(new);

        // what is on disk is read once per entry, not once per comparison
        let mut sorted: Vec<(Entry, OnDisk)> = (entries.into_iter())
            .map(|entry| {
                let disk = self.on_disk_of(&entry, &dir_size);
                (entry, disk)
            })
            .collect();
        sorted.sort_by(|(a, a_disk), (b, b_disk)| self.order(a, a_disk, b, b_disk));
        sorted.into_iter().map(|(entry, _)| entry).collect()
    }

    /// Update the internal diff with `entries`, the listing of the open dir as user edited it.
    ///
    /// An entry of the open dir that is missing is deleted, a changed name is a rename (or a
    /// move, if it is a path in another dir), an ID written more than once is a copy, and an
    /// entry without an ID is created, along with its parents that do not exist yet.
    /// Changes made in the listings of other dirs are kept.
    /// If any entry is invalid, nothing is changed, and every problem is returned.
    /// Returns warnings about names that can be used, but are not recommended.
    pub fn update(&mut self, entries: &[Entry]) -> Result<Vec<EntryWarning>, UpdateError> {
        self.atomically(|koil| koil.update_entries(entries))
    }

    /// What [`Koil::update`] would return for `entries`, without changing anything.
    ///
    /// A frontend can use it to show problems while user is still editing.
    pub fn check(&self, entries: &[Entry]) -> Result<Vec<EntryWarning>, UpdateError> {
        self.clone().update_entries(entries)
    }

    /// [`Koil::update`] with `entries`, then use `settings`, then [`Koil::open`] `location`
    /// (if there is one) with them, as one step: if any of it fails, nothing changes.
    ///
    /// This is how a frontend reads an edited listing, and then shows what user asked for. The
    /// entries must be read with the settings they were listed with, as `update` takes every
    /// listed entry that is missing as deleted: read with [`Settings::show_hidden`] just
    /// turned on, a listing that does not show the hidden entries yet would delete them all.
    /// Without `location`, the open dir is read again if the settings changed.
    pub fn update_and_open(
        &mut self,
        entries: &[Entry],
        settings: Settings,
        location: Option<&Path>,
    ) -> Result<Updated, UpdateOpenError> {
        self.update_and_go(entries, settings, location.map(Place::Location))
    }

    /// [`Koil::update_and_open`], then [`Koil::find`] `words` in `dir`, as one step
    pub fn update_and_find(
        &mut self,
        entries: &[Entry],
        settings: Settings,
        dir: &Path,
        words: &str,
    ) -> Result<Updated, UpdateOpenError> {
        self.update_and_go(entries, settings, Some(Place::Find(dir, words)))
    }

    /// See [`Koil::update_and_open`]
    fn update_and_go(
        &mut self,
        entries: &[Entry],
        settings: Settings,
        place: Option<Place>,
    ) -> Result<Updated, UpdateOpenError> {
        // in a copy, so nothing changes if it fails
        let mut updated = self.clone();
        let warnings = updated.update_entries(entries)?;
        let mut warning = None;
        match place {
            // not read again first, as the location is read with them right away
            Some(place) => {
                updated.settings = settings;
                updated.open_in_place(place)?;
            }
            None if settings != updated.settings => {
                warning = updated.set_settings(settings).map_err(OpenError::from)?;
            }
            None => {}
        }
        let moved = updated.shows() != self.shows();
        *self = updated;
        Ok(Updated {
            warnings,
            warning,
            moved,
        })
    }

    /// The actions that [`Koil::apply`] would run to do what user did, in order
    pub fn compute_actions(&self) -> Vec<Action> {
        disk::once(|| self.diff.clone().compute_actions())
    }

    /// Whether there are changes to apply (see [`Koil::compute_actions`]), from the changes
    /// alone, without reading the disk or planning them
    pub fn has_changes(&self) -> bool {
        !self.diff.is_empty()
    }

    /// What applying would change, one [`Change`] per action, in the order they run.
    ///
    /// Unlike [`Koil::compute_actions`], a rename cycle (like swapping two names) is its
    /// renames, not the steps through a temp path that run it.
    /// A frontend can show them to confirm, and apply only the ones user picks with
    /// [`Koil::apply_only`], picking what each needs along with it.
    pub fn changes(&self) -> Vec<Change> {
        disk::once(|| self.changes_there())
    }

    /// See [`Koil::changes`]
    fn changes_there(&self) -> Vec<Change> {
        let actions: Vec<Action> = planner::order(&self.diff.clone().actions(), disk::is_dir)
            .into_iter()
            .flatten()
            .collect();
        let needs = planner::needs(&actions, disk::is_dir);
        (actions.into_iter().zip(needs))
            .map(|(action, needs)| Change { action, needs })
            .collect()
    }

    /// Run every change made so far on the filesystem, deleted paths are moved to the trash.
    ///
    /// Then the listing is refreshed, and the changes can be reverted with [`Koil::undo`].
    /// If an action fails, the rest are not run, and every change that was not applied is
    /// forgotten, the ones that were applied can still be undone.
    /// Nothing is deleted for good: a delete where there is no trash fails with
    /// [`KoilError::NoTrash`] before anything runs (see [`Koil::apply_only`] for doing it).
    pub fn apply(&mut self) -> Result<Report, KoilError> {
        can_run(&self.diff.clone().actions())?;
        let actions = self.compute_actions();
        self.run_actions(&actions)
    }

    /// [`Koil::apply`], but only the changes in `picked` (actions of [`Koil::changes`]), and
    /// every other change stays pending, where what was applied moved it (see
    /// `Diff::after_steps`: a change inside a dir that was renamed is inside it where it is
    /// now), under the ID of the path its file is at now.
    ///
    /// A change that needs one that is not picked is not applied either (see
    /// [`Change::needs`]): it would fail (a rename onto a path that is still taken), or do
    /// what was not picked (create the new dir it goes into).
    /// A delete where there is no trash to move it to (see [`Action::deletes_for_good`])
    /// deletes it for good if its path is in `for_good`, what user said may be (its undo step
    /// is then [`Undo::Lost`]), else nothing runs ([`KoilError::NoTrash`]).
    /// If an action fails, the rest are not run, and stay pending too.
    pub fn apply_only(
        &mut self,
        picked: &[Action],
        for_good: &[PathBuf],
    ) -> Result<Report, KoilError> {
        let picked: HashSet<&Action> = picked.iter().collect();
        let actions: Vec<Action> = (self.pick(|a| picked.contains(a)).into_iter())
            .filter_map(|(action, applied)| applied.then_some(action))
            .collect();
        can_run(&actions)?;
        let steps = disk::once(|| planner::plan_actions(&actions, on_disk, disk::is_dir));
        self.run_keeping(&steps, &ForGood::only(for_good))
    }

    /// Take the changes in `picked` (actions of [`Koil::changes`]) back, as if user never made
    /// them, without changing anything on disk, and with them every change that needs one
    /// (see [`Change::needs`]), which could not be applied without it; the others stay
    /// pending. The open dir is read again, so its listing shows the entries as they are.
    ///
    /// `changes` in the [`Report`] is how many were taken back.
    pub fn discard_only(&mut self, picked: &[Action]) -> io::Result<Report> {
        let picked: HashSet<&Action> = picked.iter().collect();
        let discarded: Vec<Action> = (self.pick(|a| !picked.contains(a)).into_iter())
            .filter_map(|(action, kept)| (!kept).then_some(action))
            .collect();
        let old = self.diff.clone();
        self.diff.without(&discarded);
        self.keep_taken_out(&old);
        Ok(Report {
            changes: discarded.len(),
            warning: self.reopen()?,
        })
    }

    /// [`Koil::changes`]' actions, each with whether `picked` picks it and every change it
    /// needs, also through others (see [`Change::needs`])
    fn pick(&self, picked: impl Fn(&Action) -> bool) -> Vec<(Action, bool)> {
        let (actions, needs): (Vec<Action>, Vec<Vec<usize>>) = (self.changes().into_iter())
            .map(|c| (c.action, c.needs))
            .unzip();
        let mut kept: Vec<bool> = actions.iter().map(picked).collect();
        without_unmet(&needs, &mut kept);
        actions.into_iter().zip(kept).collect()
    }

    /// What [`Koil::create_now`] would run to make the new files, dirs or copies at `paths`:
    /// their creates and copies, after the creates of the new dirs they are in, and the copies
    /// of a dir they go in (which copy it as it is on disk, see [`Koil::copies_of`]), in order.
    ///
    /// Fails with [`KoilError::NotNew`] if the changes do not create or copy to one of `paths`,
    /// and with [`KoilError::NeedsChanges`] if one needs changes that are not creates or copies
    /// (see [`Change::needs`]), like the rename that moves away what is at its path now.
    pub fn create_steps(&self, paths: &[impl AsRef<Path>]) -> Result<Vec<Action>, KoilError> {
        let (actions, needs): (Vec<Action>, Vec<Vec<usize>>) = (self.changes().into_iter())
            .map(|c| (c.action, c.needs))
            .unzip();
        // found by their paths, as there can be thousands of them (comparing each of `paths` with
        // every action took 0.75 s for 2,000 copies): what makes each path, and the copies of
        // each dir
        let mut makes: HashMap<&Path, usize> = HashMap::new();
        let mut copies: HashMap<&Path, Vec<usize>> = HashMap::new();
        for (i, action) in actions.iter().enumerate() {
            if let Action::CreateFile(p) | Action::CreateDir(p) | Action::Copy(_, p) = action {
                makes.entry(p).or_insert(i);
            }
            if let Action::Copy(source, _) = action {
                copies.entry(source).or_default().push(i);
            }
        }
        let mut picked = vec![false; actions.len()];
        for path in paths {
            let path = path.as_ref();
            let first = *(makes.get(path)).ok_or_else(|| KoilError::NotNew(path.to_path_buf()))?;
            let mut stack = vec![first];
            while let Some(i) = stack.pop() {
                if picked[i] {
                    continue;
                }
                if !matches!(actions[i], Action::CreateDir(_) | Action::Copy(..)) && i != first {
                    return Err(KoilError::NeedsChanges(path.to_path_buf()));
                }
                picked[i] = true;
                stack.extend(&needs[i]);
                // the copies of a dir it goes in, which applying runs first (once: then they are
                // picked, or about to be)
                let made = actions[i].creates().into_iter();
                let dirs = made.flat_map(|made| made.ancestors().skip(1));
                stack.extend(dirs.filter_map(|dir| copies.remove(dir)).flatten());
            }
        }
        // in the order they run
        let steps = (actions.into_iter().zip(picked))
            .filter_map(|(action, picked)| picked.then_some(action));
        Ok(steps.collect())
    }

    /// Make the new files, dirs or copies at `paths` on disk now, with the new dirs they are in
    /// (see [`Koil::create_steps`]), rather than when the changes are applied, so a frontend
    /// can open a new file to write in it, or a copy to change it apart from what it copies.
    ///
    /// Like [`Koil::apply_only`], every other change stays pending. The open dir is read
    /// again, so its listing shows what was made as on disk (with an ID, a copy's own), and it
    /// can be reverted with [`Koil::undo`], like an apply.
    pub fn create_now(&mut self, paths: &[impl AsRef<Path>]) -> Result<Report, KoilError> {
        let actions = self.create_steps(paths)?;
        // two dirs copied into each other are a cycle
        let steps = disk::once(|| planner::plan_actions(&actions, on_disk, disk::is_dir));
        self.run_keeping(&steps, &ForGood::only(&[]))
    }

    /// What [`Koil::delete_now`] would run to delete what is at `paths` (as [`Koil::path_of`]
    /// gives them): a delete each, in their order, but none for what is in a dir that another
    /// deletes.
    ///
    /// Fails with [`KoilError::TakenFrom`] if a change copies one of them, or something in it,
    /// to somewhere else, or moves something out of it: once it is gone, that could not be
    /// applied, and what user took out of a dir would be gone with it. Not if one of them is
    /// renamed itself, which its delete takes the place of.
    /// Fails too for what is never meant: the home dir, or a dir it is in
    /// ([`KoilError::HasHome`]), and a disk ([`KoilError::IsDisk`]).
    pub fn delete_steps(&self, paths: &[impl AsRef<Path>]) -> Result<Vec<Action>, KoilError> {
        let given: HashSet<&Path> = paths.iter().map(AsRef::as_ref).collect();
        let goes = |path: &Path| path.ancestors().any(|dir| given.contains(dir));
        let taken = (self.diff.clone().actions().into_iter()).find(|action| match action {
            Action::Copy(from, to) => goes(from) && !goes(to),
            Action::Rename(from, to) => goes(from) && !given.contains(from.as_path()) && !goes(to),
            _ => false,
        });
        if let Some(action) = taken {
            return Err(KoilError::TakenFrom(action));
        }
        let home = std::env::home_dir().filter(|home| !home.as_os_str().is_empty());
        let mut seen = HashSet::new();
        let mut steps = Vec::new();
        for path in paths.iter().map(AsRef::as_ref) {
            let in_another = path.ancestors().skip(1).any(|dir| given.contains(dir));
            if in_another || !seen.insert(path) {
                continue;
            }
            // a link to one is only a link
            let is_dir = disk::real(path)
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_dir());
            if is_dir
                && home
                    .as_deref()
                    .is_some_and(|home| apply::has_home(path, home))
            {
                return Err(KoilError::HasHome(path.to_path_buf()));
            }
            if is_dir && apply::is_disk(path) {
                return Err(KoilError::IsDisk(path.to_path_buf()));
            }
            steps.push(match is_dir {
                true => Action::DeleteDir(path.to_path_buf()),
                false => Action::DeleteFile(path.to_path_buf()),
            });
        }
        Ok(steps)
    }

    /// Delete what is at `paths` on disk for good now (see [`Koil::delete_steps`]), rather than
    /// move it to the trash when the changes are applied: also where there is a trash, so a
    /// frontend calls it only once user said so.
    ///
    /// Every change stays pending, but those to what is gone, and the listing stays as it is: the
    /// next [`Koil::sync`] shows what is gone, keeping what user edits, as it does when another
    /// program deleted it, but without a conflict for what user did to it, and shows what was to
    /// go in a dir that is gone where it is again.
    /// It is in [`Koil::history`], but can not be undone ([`Undo::Lost`]). If something can not be
    /// deleted, the rest is not either.
    pub fn delete_now(&mut self, paths: &[impl AsRef<Path>]) -> Result<Report, KoilError> {
        let steps = self.delete_steps(paths)?;
        let (were_dirs, result) = self.run(&steps, &ForGood::Always);
        self.deleted_now
            .extend(steps.iter().filter_map(Action::removes).map(PathBuf::from));
        let changed: Vec<usize> = self.diff.with_id.keys().copied().collect();
        for diff in self.diffs_mut() {
            // only those that ran
            diff.after_steps(steps.iter().zip(were_dirs.iter().copied()));
        }
        let stays = |index: &usize| {
            !self.diff.with_id.contains_key(index)
                && self.current_listing.contains(index)
                && on_disk(&self.ids[*index])
        };
        let put_back: Vec<usize> = changed.into_iter().filter(stays).collect();
        self.put_back.extend(put_back);
        result?;
        Ok(Report {
            changes: steps.len(),
            warning: None,
        })
    }

    /// What applying copies to `path`, if it does: `path` is written with the ID of a file (or
    /// dir) that stays where it is, or is renamed to another of its paths.
    ///
    /// A frontend opens it only once it is copied (with [`Koil::create_now`]), as a new file,
    /// rather than open the file it copies: what it changes there, the copy would get too.
    pub fn copied_from(&self, path: &Path) -> Option<PathBuf> {
        self.diff.copied_from(path).map(Path::to_path_buf)
    }

    /// Where applying copies `path`, or a dir it is in, sorted: a copy is of what is on disk
    /// when it is made, so a frontend makes these copies first (with [`Koil::create_now`])
    /// before it lets user change the file at `path`, or they would get what user changes.
    ///
    /// Applying copies a dir before the changes inside it, so what the changes do inside a dir,
    /// the copies of it never get.
    pub fn copies_of(&self, path: &Path) -> Vec<PathBuf> {
        let actions = self.diff.clone().actions().into_iter();
        let mut copies: Vec<PathBuf> = actions
            .filter_map(|action| match action {
                Action::Copy(source, to) if path.starts_with(&source) => Some(to),
                _ => None,
            })
            .collect();
        copies.sort();
        copies
    }

    /// Runs `run`, and calls `record` right before and after each step that an apply, a
    /// [`Koil::create_now`] or an undo in it runs, on the thread it runs on.
    ///
    /// A frontend keeps each in a file, as [`Koil::history`] has them only once all of it ran,
    /// and if it is killed before that, what was done could not be undone; then
    /// [`Ran::recover`] gives the history they make.
    pub fn recording<T>(
        &mut self,
        record: impl Fn(&Ran) + Send + Sync + 'static,
        run: impl FnOnce(&mut Koil) -> T,
    ) -> T {
        let before = self.record.replace(Recorder(Arc::new(record)));
        let result = run(self);
        self.record = before;
        result
    }

    /// The steps that [`Koil::undo`] would run to revert the last apply, in order.
    ///
    /// `None` if there is nothing to undo.
    /// Fails if there are changes that are not applied, since undo would make them wrong.
    pub fn undo_steps(&self) -> Result<Option<&[Undo]>, KoilError> {
        self.check_nothing_pending()?;
        Ok(self.undo.last().map(|applied| applied.steps.as_slice()))
    }

    /// Revert the last apply, deleted paths come back from the trash, and created paths are
    /// moved to the trash.
    ///
    /// See [`Koil::undo_only`], which this is with only the last apply.
    pub fn undo(&mut self) -> Result<Report, KoilError> {
        self.check_nothing_pending()?;
        let last = self.undo.last().cloned().ok_or(KoilError::NothingToUndo)?;
        self.undo_only(&[last], &[])
    }

    /// Every apply (and [`Koil::create_now`]) that can still be reverted, the last one last.
    ///
    /// A frontend can keep them across sessions with [`Koil::set_history`].
    pub fn history(&self) -> &[Applied] {
        &self.undo
    }

    /// Have `history` as the applies that can be reverted (see [`Koil::history`]), like the
    /// ones of an earlier session, the last one last
    pub fn set_history(&mut self, history: Vec<Applied>) {
        self.undo = history;
    }

    /// [`Koil::history`], each with the newer applies it can not be undone without, and why it
    /// can not be undone now, if it can not (see [`Undoable`]), for a frontend to pick from
    /// for [`Koil::undo_only`].
    ///
    /// Fails if there are changes that are not applied, since undo would make them wrong.
    pub fn undoable(&self) -> Result<Vec<Undoable>, KoilError> {
        self.check_nothing_pending()?;
        let step_needs = self.step_needs();
        let needs = undo_needs(&step_needs);
        // every step, in the order they would run if all were undone, and where each apply's
        // start. Each is checked once, as all before it would leave the disk: what a step does
        // not need changes nothing that it asks about, so why it can not run is the same as with
        // only what it needs, which is not run again for each (a step can need thousands)
        let order: Vec<(usize, usize)> = (self.undo.iter().enumerate().rev())
            .flat_map(|(i, applied)| (0..applied.steps.len()).map(move |k| (i, k)))
            .collect();
        let mut starts = vec![0; self.undo.len()];
        for (at, &(i, k)) in order.iter().enumerate().rev() {
            if k == 0 {
                starts[i] = at;
            }
        }
        let steps = || order.iter().map(|&(i, k)| &self.undo[i].steps[k]);
        let (blocked, stuck) = disk::once(|| {
            let trash = trash::Contents::default();
            let blocked = apply::check_each(steps(), &trash, &ForGood::Any);
            // mostly none is, and then none has to be checked again
            let stuck = match blocked.iter().any(Option::is_some) {
                true => apply::check_stuck(steps(), &trash, &ForGood::Any),
                false => vec![false; blocked.len()],
            };
            (blocked, stuck)
        });
        let why = |at: usize| {
            let (i, k) = order[at];
            Some((self.undo[i].steps[k].clone(), blocked[at].clone()?))
        };

        // the first that can not run of each step and what it needs, which runs before it
        let mut first: Vec<Option<usize>> = Vec::with_capacity(order.len());
        for (at, &(i, k)) in order.iter().enumerate() {
            let needed = (step_needs[i][k].iter()).filter_map(|&(j, k)| first[starts[j] + k]);
            let own = blocked[at].is_some().then_some(at);
            first.push(needed.chain(own).min());
        }
        // and of each apply, with every apply it needs, which are newer
        let mut first_of: Vec<Option<usize>> = vec![None; self.undo.len()];
        for (i, applied) in self.undo.iter().enumerate().rev() {
            let needed = needs[i].iter().filter_map(|&j| first_of[j]);
            let own = (0..applied.steps.len()).filter_map(|k| first[starts[i] + k]);
            first_of[i] = needed.chain(own).min();
        }

        let undoable = (self.undo.iter().zip(needs).zip(step_needs).enumerate())
            .map(|(i, ((applied, needs), step_needs))| Undoable {
                applied: applied.clone(),
                needs,
                blocked: first_of[i].and_then(why),
                steps: (step_needs.into_iter().enumerate())
                    .map(|(k, needs)| UndoableStep {
                        needs,
                        blocked: first[starts[i] + k].and_then(why),
                        stuck: stuck[starts[i] + k],
                    })
                    .collect(),
            })
            .collect();
        Ok(undoable)
    }

    /// Revert the applies of [`Koil::history`] in `picked`, newest first: deleted paths come
    /// back from the trash, and created paths are moved to the trash. Then the listing is
    /// refreshed.
    ///
    /// An apply that needs one that is not picked (see [`Undoable::needs`]) is not undone
    /// either, nor are the ones not in the history anymore.
    /// Nothing is undone if a step can not run, as far as can be told before running them
    /// ([`KoilError::UndoBlocked`]), and if a step fails anyway, the ones not run yet stay, so
    /// they can be undone later.
    /// What a step trashes where there is no trash to move it to (see
    /// [`Undo::deletes_for_good`]) is deleted for good if it is in `for_good`, what user said
    /// may be, else nothing is undone ([`Blocked::NoTrash`]); [`Koil::undoable`] does not
    /// count that as blocked, for a frontend to ask.
    /// Fails if there are changes that are not applied, since undo would make them wrong.
    pub fn undo_only(
        &mut self,
        picked: &[Applied],
        for_good: &[PathBuf],
    ) -> Result<Report, KoilError> {
        self.check_nothing_pending()?;
        let picked: HashSet<&Applied> = picked.iter().collect();
        let mut undone: Vec<bool> = self.undo.iter().map(|a| picked.contains(a)).collect();
        without_unmet(&undo_needs(&self.step_needs()), &mut undone);
        // newest first, which also keeps the indexes of the rest as they are while each goes
        let order: Vec<(usize, Vec<usize>)> = (0..undone.len())
            .rev()
            .filter(|&i| undone[i])
            .map(|i| (i, (0..self.undo[i].steps.len()).collect()))
            .collect();
        let (ran, result) = self.revert(&order, &ForGood::only(for_good))?;
        let refreshed = self.refresh();
        result?;
        Ok(Report {
            changes: ran.len(),
            warning: refreshed?,
        })
    }

    /// Revert only some steps of the applies of [`Koil::history`]: `picked` has applies, each
    /// with the indexes of its steps to revert (see [`Undoable::steps`]), which run newest
    /// apply first, and in their order in an apply. An apply keeps its steps that are not
    /// reverted, to undo later, and is out of the history once it has none. Then the listing
    /// is refreshed.
    ///
    /// A step that needs one that is not picked (see [`UndoableStep::needs`]) is not undone
    /// either, nor are those of an apply not in the history anymore.
    /// Like [`Koil::undo_only`], nothing is undone if a step can not run
    /// ([`KoilError::UndoBlocked`]), and if a step fails anyway, the ones not run yet stay,
    /// and what has no trash to go to is deleted for good only if it is in `for_good`.
    /// Fails if there are changes that are not applied, since undo would make them wrong.
    pub fn undo_some(
        &mut self,
        picked: &[(Applied, Vec<usize>)],
        for_good: &[PathBuf],
    ) -> Result<Report, KoilError> {
        self.check_nothing_pending()?;
        // every step, an apply after another, and where each apply's start
        let starts: Vec<usize> = (self.undo.iter())
            .scan(0, |next, applied| {
                let start = *next;
                *next += applied.steps.len();
                Some(start)
            })
            .collect();
        let total: usize = self.undo.iter().map(|applied| applied.steps.len()).sum();
        let mut undone = vec![false; total];
        for (applied, steps) in picked {
            let Some(i) = self.undo.iter().position(|a| a == applied) else {
                continue;
            };
            for &k in steps.iter().filter(|&&k| k < applied.steps.len()) {
                undone[starts[i] + k] = true;
            }
        }
        let needs: Vec<Vec<usize>> = (self.step_needs().into_iter().flatten())
            .map(|needs| needs.iter().map(|&(j, k)| starts[j] + k).collect())
            .collect();
        without_unmet(&needs, &mut undone);
        // newest first, which also keeps the indexes of the rest as they are while each goes
        let order: Vec<(usize, Vec<usize>)> = (0..self.undo.len())
            .rev()
            .map(|i| {
                let steps = 0..self.undo[i].steps.len();
                (i, steps.filter(|k| undone[starts[i] + k]).collect())
            })
            .filter(|(_, steps): &(usize, Vec<usize>)| !steps.is_empty())
            .collect();
        let (ran, result) = self.revert(&order, &ForGood::only(for_good))?;
        let refreshed = self.refresh();
        result?;
        Ok(Report {
            changes: ran.len(),
            warning: refreshed?,
        })
    }

    /// The changes pending now, for [`Koil::unapply`] to have pending again
    pub fn pending(&self) -> Pending {
        Pending {
            diff: self.diff.clone(),
            elsewhere: self.elsewhere.clone(),
            taken_out: self.taken_out.clone(),
        }
    }

    /// Revert `applied`, the last apply of [`Koil::history`] (see [`Koil::undo_only`]), and
    /// have the changes in `pending` pending, in place of those pending now, as if it never
    /// ran: given what [`Koil::pending`] gave right before [`Koil::apply_only`], what it
    /// applied is pending again, with what it left, which a frontend's undo of the apply it
    /// just made does. Then the open dir is read again.
    ///
    /// Unlike [`Koil::undo_only`], it runs while changes are pending, which `pending` takes
    /// the place of. It fails with [`KoilError::AppliedSince`] if `applied` is not the last
    /// apply (`pending` would have what was applied since pending again), and like
    /// [`Koil::undo_only`], nothing changes if a step can not run
    /// ([`KoilError::UndoBlocked`]); if a step fails anyway, the steps that did not run stay
    /// in the history, and so do the changes pending now, where the steps that ran moved them
    /// (see `Diff::after_undo`), as `pending` is not what is on disk then.
    /// What has no trash to go to is deleted for good only if it is in `for_good`, as
    /// [`Koil::undo_only`] does.
    pub fn unapply(
        &mut self,
        applied: &Applied,
        pending: Pending,
        for_good: &[PathBuf],
    ) -> Result<Report, KoilError> {
        let last = (self.undo.len().checked_sub(1)).filter(|&i| &self.undo[i] == applied);
        let Some(last) = last else {
            return Err(match self.undo.contains(applied) {
                true => KoilError::AppliedSince,
                false => KoilError::NothingToUndo,
            });
        };
        let steps = (0..self.undo[last].steps.len()).collect();
        let (ran, result) = self.revert(&[(last, steps)], &ForGood::only(for_good))?;
        if result.is_ok() {
            self.diff = pending.diff;
            self.elsewhere = pending.elsewhere;
            self.taken_out = pending.taken_out;
        } else {
            let mut left = std::mem::take(&mut self.diff);
            left.after_undo(ran.iter().map(|(step, was_dir)| (step, *was_dir)));
            // what is gone from disk can not change anymore
            left.with_id.retain(|_, (before, _)| on_disk(before));
            self.rekey(left);
        }
        let reopened = self.reopen();
        result?;
        Ok(Report {
            changes: ran.len(),
            warning: reopened?,
        })
    }

    /// Forget every change, and reopen [`Koil::current_dir`] from the filesystem.
    ///
    /// Use this after the actions were applied, so the listing shows what is on disk now.
    /// IDs are kept, so an ID never starts pointing to a different path.
    pub fn refresh(&mut self) -> io::Result<Option<Warning>> {
        self.forget_elsewhere();
        self.diff = Diff::default();
        self.reopen()
    }

    /// Save the whole session (IDs, open dir, diff, and undo steps), so it can be continued later
    /// with [`Koil::load_state`], even by a different process
    pub fn save_state(&self) -> String {
        serde_json::to_string(self).expect("koil state is always valid JSON")
    }

    /// Continue a session saved with [`Koil::save_state`]. It fails if `state` is not one
    pub fn load_state(state: &str) -> io::Result<Koil> {
        Ok(serde_json::from_str(state)?)
    }

    /// The path that `id` pointed to when koil first saw it, `None` if the ID is not known.
    ///
    /// It stays the same until the changes are applied, even if the entry was renamed.
    pub fn path_of(&self, id: Id) -> Option<&Path> {
        self.ids.get(self.index_of(id)?).map(PathBuf::as_path)
    }

    /// Whether what is at the path of `id` is in the open dir (or matches its pattern), as koil
    /// last read it: the next [`Koil::update`] takes one that is, but has no entry, as deleted
    pub fn is_listed(&self, id: Id) -> bool {
        (self.index_of(id)).is_some_and(|index| self.current_listing.contains(&index))
    }

    /// The ID of each path that is in the open dir (or matches its pattern), as koil last read it
    /// (see [`Koil::is_listed`]), in no order.
    ///
    /// A frontend that has more texts of the listing than the one shown (user's undo) can tell
    /// with it what came or went on disk between two reads, which none of them says.
    pub fn listed(&self) -> impl Iterator<Item = Id> + '_ {
        self.current_listing.iter().map(|&index| to_id(index))
    }

    /// The ID of `path`, `None` if koil has not seen it in any dir it opened
    pub fn id_of(&self, path: &Path) -> Option<Id> {
        self.ids.iter().position(|p| p == path).map(to_id)
    }

    /// The ID of each of `paths` (absolute), a new one for a path koil has not seen in any dir
    /// it opened: a frontend writes it in a listing to copy there what no listing showed, like
    /// what it unpacked from an archive.
    ///
    /// What is at the path must be there by the time [`Koil::update`] reads it, which copies
    /// it, and leaves it where it is, as it does an entry of another dir ([`Id::moving`] makes
    /// one that moves it).
    pub fn ids_for(&mut self, paths: Vec<PathBuf>) -> Vec<Id> {
        self.indexes_of(paths).into_iter().map(to_id).collect()
    }

    /// `path` relative to [`Koil::current_dir`], only with `/` (see [`with_slashes`]), like
    /// the names in the listing, `None` if it is not inside it.
    ///
    /// In the drives (see [`Koil::shows_drives`]), it is its drive's name and the rest of it
    /// (`C:/x`), or for a drive's root its name (`C:`), `None` if it is not on a drive.
    pub fn relative(&self, path: &Path) -> Option<PathBuf> {
        if self.shows_drives() {
            return drive_name(path);
        }
        let rest = path.strip_prefix(&self.current_dir).ok()?;
        (!rest.as_os_str().is_empty()).then(|| with_slashes(rest))
    }

    /// Whether applying would change `entry`, as it is written in a listing of the open dir:
    /// it is new, or not at the path of its ID, so it is renamed, copied, or moved here from
    /// another dir.
    ///
    /// A frontend can use it to mark the entries that are not on disk as they are written.
    pub fn is_pending(&self, entry: &Entry) -> bool {
        match entry.id {
            None => true,
            Some(id) => self.path_of(id) != Some(self.path_at(&entry.name).as_path()),
        }
    }
}

// Private functions
impl Koil {
    /// Run `change` on a copy, which is kept only if it works, so nothing changes if it fails
    fn atomically<T, E>(&mut self, change: impl FnOnce(&mut Koil) -> Result<T, E>) -> Result<T, E> {
        let mut copy = self.clone();
        let result = change(&mut copy)?;
        *self = copy;
        Ok(result)
    }

    /// See [`Koil::open`], which runs it on a copy, as it is left half done if it fails
    fn open_in_place(&mut self, place: Place) -> Result<(), OpenError> {
        let view = self.go_to(place)?;
        let paths = self.read_view(&view)?;
        self.list_in(paths, &view);
        Ok(())
    }

    /// Have `place` open, without reading what it lists, and give the view it shows, which it
    /// compiled to check it (see [`Koil::view`])
    fn go_to(&mut self, place: Place) -> Result<View, OpenError> {
        let Location { dir, pattern, .. } = match place {
            Place::Location(location) => self.read_location(location, self.settings.regex),
            Place::Find(dir, words) => match self.read_location(dir, false) {
                Location {
                    dir, pattern: None, ..
                } => Location {
                    dir,
                    pattern: Some(Pattern::Find(words.to_string())),
                    pattern_start: None,
                },
                // a pattern's base dir, but what it is written as is none
                _ => return Err(OpenError::NotFound(self.absolute(dir))),
            },
        };
        if let Some(pattern) = &pattern {
            // the drives are no dir to walk
            if is_drives(&dir) {
                return Err(match pattern {
                    Pattern::Find(_) => OpenError::FindInDrives,
                    pattern => OpenError::PatternInDrives(pattern.as_str().to_string()),
                });
            }
        }
        let matcher = (pattern.as_ref())
            .map(|pattern| pattern.matcher(&self.settings.find_skip))
            .transpose()?;
        if !self.is_dir(&dir) {
            return Err(self.not_a_dir(&dir));
        }
        self.current_dir = dir;
        self.pattern = pattern;
        Ok(View {
            base: self.current_dir.clone(),
            matcher,
        })
    }

    /// Run `actions` in order, then refresh, see [`Koil::apply`]
    /// [`Koil::run`] `steps` (actions of the diff, planned), keeping the rest of the diff
    /// pending, where they moved it (see [`Diff::after_steps`]), even if one failed: what
    /// was made is not new or a copy anymore, and what moved is under the ID of the path it
    /// is at now. Then the open dir is read again, like [`Koil::refresh`] does
    fn run_keeping(&mut self, steps: &[Action], for_good: &ForGood) -> Result<Report, KoilError> {
        // before anything runs, or changes
        can_delete(steps, for_good)?;
        let (were_dirs, result) = self.run(steps, for_good);
        self.forget_elsewhere();
        let mut left = std::mem::take(&mut self.diff);
        // only those that ran
        left.after_steps(steps.iter().zip(were_dirs));
        // what is gone from disk can not change anymore
        left.with_id.retain(|_, (before, _)| on_disk(before));
        self.rekey(left);
        let reopened = self.reopen();
        result?;
        Ok(Report {
            changes: steps.len(),
            warning: reopened?,
        })
    }

    /// Make `diff` koil's, each ID's change under the ID of the path it is at now: an apply
    /// moved it there (see [`Koil::run_keeping`]), and a path koil knows is always its own ID
    fn rekey(&mut self, diff: Diff) {
        let (moved, befores): (Vec<usize>, Vec<PathBuf>) = (diff.with_id.iter())
            .filter(|(index, (before, _))| self.ids.get(**index) != Some(before))
            .map(|(&index, (before, _))| (index, before.clone()))
            .unzip();
        let now: HashMap<usize, usize> = moved.into_iter().zip(self.indexes_of(befores)).collect();
        self.diff = diff.rekeyed(|index| now.get(&index).copied().unwrap_or(index));
    }

    fn run_actions(&mut self, actions: &[Action]) -> Result<Report, KoilError> {
        let for_good = ForGood::only(&[]);
        // before anything runs, or the changes are forgotten
        can_delete(actions, &for_good)?;
        let (_, result) = self.run(actions, &for_good);
        // even if some action failed, others changed the filesystem
        let refreshed = self.refresh();
        result?;
        Ok(Report {
            changes: actions.len(),
            warning: refreshed?,
        })
    }

    /// Run `actions` in order, and remember the steps that revert them for [`Koil::undo`]
    /// A delete deletes for good what `for_good` says (see [`can_delete`] for what it does not
    /// allow where there is no trash)
    /// If one fails, the rest are not run, and the ones that ran can still be undone
    /// Tells [`Koil::with_progress`]' progress how far it is, and once that stops it, the rest
    /// are not run either ([`KoilError::ApplyStopped`]), but never halfway through a cycle
    /// (see [`temps`])
    /// Gives whether each that ran moved or deleted a dir, and how it ended
    fn run(
        &mut self,
        actions: &[Action],
        for_good: &ForGood,
    ) -> (Vec<bool>, Result<(), KoilError>) {
        let time = SystemTime::now();
        let mut were_dirs = Vec::with_capacity(actions.len());
        let mut steps = Vec::new();
        let mut result = Ok(());
        let mut removed = HashSet::new();
        let Temps { halfway, from_temp } =
            temps(actions.iter().map(|a| (a.removes(), a.creates())));
        // each change once, as [`Koil::changes`] has them
        let total = from_temp.iter().filter(|&&rest| !rest).count();
        let progress = self.telling(total, || actions.iter().filter_map(Copies::of));
        for (i, action) in actions.iter().enumerate() {
            progress.set_halfway(halfway[i]);
            // anything of what this one deletes for good
            let mut partly = false;
            let stopped = |partly: bool| {
                let done = (actions[..i].iter().zip(&from_temp))
                    .filter(|(_, rest)| !**rest)
                    .map(|(action, _)| action.clone());
                Err(KoilError::ApplyStopped {
                    done: done.collect(),
                    total,
                    partly: (action.removes().filter(|_| partly)).map(Path::to_path_buf),
                })
            };
            if progress.stops() {
                result = stopped(false);
                break;
            }
            // before it is gone from there
            let was_dir = action.removes().is_some_and(Path::is_dir);
            if let Some(Recorder(record)) = &self.record
                && let Some(undo) = action.undo_ahead()
            {
                record(&Ran::Applying {
                    time,
                    dir: self.current_dir.clone(),
                    undo,
                });
            }
            let ran = match action {
                Action::DeleteFile(path) | Action::DeleteDir(path) if for_good.takes(path) => {
                    apply::delete_for_good(path, &progress, &mut partly)
                        .map(|()| Some(Undo::Lost(path.clone())))
                }
                _ => action.run_telling(&progress),
            };
            match ran {
                Ok(step) => {
                    if let (Some(Recorder(record)), Some(undo)) = (&self.record, &step) {
                        record(&Ran::Applied {
                            time,
                            dir: self.current_dir.clone(),
                            undo: undo.clone(),
                        });
                    }
                    steps.extend(step);
                    were_dirs.push(was_dir);
                    removed.extend(action.removes().map(Path::to_path_buf));
                    if !from_temp[i] {
                        progress.add_done();
                    }
                }
                Err(source) if is_stop(&source) => {
                    result = stopped(partly);
                    break;
                }
                Err(source) => {
                    result = Err(KoilError::ApplyFailed {
                        action: action.clone(),
                        done: i,
                        total: actions.len(),
                        partly,
                        source,
                    });
                    break;
                }
            }
        }
        self.unsee(&removed);
        self.push_undo(time, steps);
        (were_dirs, result)
    }

    /// Run undo steps of the applies of [`Koil::history`]: `order` has the index of each
    /// apply (newest first, which keeps the indexes of the rest as they are while each goes),
    /// with the indexes of its steps to run, in order. Each step is taken out of its apply
    /// once it ran, and an apply out of the history once it has none left, if
    /// [`apply::check`] says they can all run (else nothing runs:
    /// [`KoilError::UndoBlocked`]). Gives the steps that ran, each with whether it moved or
    /// trashed a dir, and how it ended: if a step failed, the ones after it did not run, and
    /// stay in their applies, so they can be undone later, and so do those not run yet once
    /// [`Koil::with_progress`]' progress stops it ([`KoilError::UndoStopped`]), as it stops
    /// [`Koil::run`]
    fn revert(
        &mut self,
        order: &[(usize, Vec<usize>)],
        for_good: &ForGood,
    ) -> Result<Reverted, KoilError> {
        let steps =
            || (order.iter()).flat_map(|(i, steps)| steps.iter().map(|&k| &self.undo[*i].steps[k]));
        let total = steps().count();
        if total == 0 {
            return Err(KoilError::NothingToUndo);
        }
        disk::once(|| apply::check(steps(), &trash::Contents::default(), for_good))
            .map_err(|(step, blocked)| KoilError::UndoBlocked { step, blocked })?;
        let progress = self.telling(total, || steps().filter_map(Copies::of_undo));

        let mut ran = Vec::new();
        let mut result = Ok(());
        let mut removed = HashSet::new();
        for (i, picked) in order {
            let time = self.undo[*i].time;
            let steps = std::mem::take(&mut self.undo[*i].steps);
            let mut done = vec![false; steps.len()];
            // of this apply alone: one undone before it can put something at a path that this
            // one takes it from, which is no temp path
            let halfway = temps(picked.iter().map(|&k| steps[k].moves())).halfway;
            for (&k, halfway) in picked.iter().zip(halfway) {
                let step = &steps[k];
                progress.set_halfway(halfway);
                if progress.stops() {
                    result = Err(KoilError::UndoStopped {
                        done: ran.len(),
                        total,
                        partly: None,
                    });
                    break;
                }
                let mut partly = false;
                let mut was_dir = false;
                if let Undo::Trash(path) | Undo::Rename(path, _) = step {
                    removed.insert(path.clone());
                    // before it is gone from there
                    was_dir = disk::is_dir(path);
                }
                if let Some(Recorder(record)) = &self.record {
                    record(&Ran::Undoing {
                        time,
                        step: step.clone(),
                    });
                }
                let undone = match step {
                    Undo::Trash(path) if for_good.takes(path) => {
                        apply::delete_for_good(path, &progress, &mut partly)
                    }
                    _ => step.run_telling(&progress),
                };
                if let Err(source) = undone {
                    if is_stop(&source) {
                        result = Err(KoilError::UndoStopped {
                            done: ran.len(),
                            total,
                            partly: (step.paths().first().filter(|_| partly))
                                .map(|p| p.to_path_buf()),
                        });
                        break;
                    }
                    result = Err(KoilError::UndoFailed {
                        step: step.clone(),
                        done: ran.len(),
                        total,
                        partly,
                        source,
                    });
                    break;
                }
                if let Some(Recorder(record)) = &self.record {
                    record(&Ran::Undone {
                        time,
                        step: step.clone(),
                    });
                }
                done[k] = true;
                progress.add_done();
                ran.push((step.clone(), was_dir));
            }
            // the apply keeps the steps that did not run
            let left: Vec<Undo> = (steps.into_iter().zip(done))
                .filter(|(_, done)| !done)
                .map(|(step, _)| step)
                .collect();
            if left.is_empty() {
                self.undo.remove(*i);
            } else {
                self.undo[*i].steps = left;
            }
            if result.is_err() {
                break;
            }
        }
        self.unsee(&removed);
        Ok((ran, result))
    }

    /// What an apply or an undo that makes `total` changes tells how far it is, which starts now:
    /// [`Koil::with_progress`]' progress, with how much its steps in `copies` copy, else one that
    /// nothing asks, nor stops
    fn telling<'a, C: Iterator<Item = Copies<'a>>>(
        &self,
        total: usize,
        copies: impl FnOnce() -> C,
    ) -> Arc<Progress> {
        let Some(progress) = &self.progress else {
            return Arc::default();
        };
        progress.start(total);
        progress.count_copies(copies());
        Arc::clone(progress)
    }

    /// Forget what was seen at the paths in `removed` and inside them, which were moved away or
    /// deleted: a file moved is at another path now, with another ID, and [`Koil::sync`] never
    /// follows a key that two IDs were seen with
    fn unsee(&mut self, removed: &HashSet<PathBuf>) {
        if removed.is_empty() {
            return;
        }
        let ids = &self.ids;
        (self.seen).retain(|&index, _| !ids[index].ancestors().any(|a| removed.contains(a)));
    }

    /// For each step of each apply of [`Koil::history`], the steps it can not be undone
    /// without (see [`UndoableStep::needs`]), sorted
    fn step_needs(&self) -> Vec<Vec<Vec<(usize, usize)>>> {
        // the steps that ran so far with each path, and with a path at or inside each
        // (by their keys, as a step at `A` can be about what one at `a` changed)
        let spelling = Spelling::default();
        let mut exact: HashMap<PathBuf, Vec<(usize, usize)>> = HashMap::new();
        let mut around: HashMap<PathBuf, Vec<(usize, usize)>> = HashMap::new();
        let mut needs: Vec<Vec<Vec<(usize, usize)>>> = (self.undo.iter())
            .map(|applied| vec![Vec::new(); applied.steps.len()])
            .collect();
        // in the order they would run, so each finds only the ones before it
        for (i, applied) in self.undo.iter().enumerate().rev() {
            for (k, step) in applied.steps.iter().enumerate() {
                let paths = step.paths().into_iter();
                let paths: Vec<_> = paths.map(|path| spelling.key(path)).collect();
                let mut touched: BTreeSet<(usize, usize)> = BTreeSet::new();
                for path in &paths {
                    // a path of the other is this one or inside it, or a dir this one is in
                    touched.extend(around.get(path.as_ref()).into_iter().flatten());
                    let dirs = path.ancestors().skip(1);
                    touched.extend(dirs.filter_map(|dir| exact.get(dir)).flatten());
                }
                needs[i][k] = touched.into_iter().collect();
                for path in paths {
                    for dir in path.ancestors() {
                        around.entry(dir.to_path_buf()).or_default().push((i, k));
                    }
                    exact.entry(path.into_owned()).or_default().push((i, k));
                }
            }
        }
        needs
    }

    /// Remember the apply at `time`, whose actions `steps` revert, in the order it ran them, so
    /// [`Koil::undo`] can revert it later. Nothing is remembered if there are none
    fn push_undo(&mut self, time: SystemTime, steps: Vec<Undo>) {
        if !steps.is_empty() {
            (self.undo).push(Applied::new(time, self.current_dir.clone(), steps));
        }
    }

    /// Open [`Koil::location`] again, so it shows what is on disk now
    /// Does nothing if nothing was opened yet
    /// If the open dir is gone, or the open pattern goes over [`Limits`] now, something else is
    /// opened instead (see [`Koil::read_or_fall_back`])
    fn reopen(&mut self) -> io::Result<Option<Warning>> {
        if self.current_dir.as_os_str().is_empty() {
            return Ok(None);
        }
        // not parsed again, so a pattern stays a glob or a regex, even if the settings changed
        let (paths, warning) = self.read_or_fall_back()?;
        self.list(paths);
        Ok(warning)
    }

    /// [`Koil::read_view`] of the open view, but if the open dir is gone (like after an
    /// apply), its closest parent that is a dir is opened instead, and if the open pattern goes
    /// over [`Limits`], its base dir is, with a warning that says so
    /// [`Koil::open`] checks both first, so only reading what is open again can fall back
    fn read_or_fall_back(&mut self) -> io::Result<(Walked, Option<Warning>)> {
        let mut warning = None;
        if !self.is_dir(&self.current_dir) {
            let dir = (self.current_dir.ancestors())
                .find(|p| self.is_dir(p))
                .ok_or(io::Error::from(io::ErrorKind::NotFound))?
                .to_path_buf();
            warning = Some(Warning::DirNotFound {
                requested: std::mem::replace(&mut self.current_dir, dir.clone()),
                opened: dir,
            });
            // the pattern is relative to its base dir, so it can not be used in another dir
            self.pattern = None;
        }
        match self.read_view(&self.view()) {
            Err(OpenError::OverLimit(error)) => {
                // a plain dir has no limits
                self.pattern = None;
                let paths = self.read_view(&self.view()).map_err(io_error)?;
                let opened = self.current_dir.clone();
                Ok((paths, Some(Warning::OverLimit { error, opened })))
            }
            result => Ok((result.map_err(io_error)?, warning)),
        }
    }

    /// Every path on disk that `view` shows (see [`Koil::walk`]), with what is there, nothing
    /// if [`Koil::current_dir`] is a new dir that is not created yet, and the drives' roots if
    /// they are open (see [`Koil::read_drives`])
    fn read_view(&self, view: &View) -> Result<Walked, OpenError> {
        if self.shows_drives() {
            return Ok(self.read_drives());
        }
        match self.current_dir.is_dir() {
            true => self.walk(view),
            false => Ok(Vec::new()),
        }
    }

    /// Make `paths` (read by [`Koil::read_view`]) [`Koil::current_listing`], giving new IDs to
    /// the ones koil has not seen, and remember what is at each, and what
    /// [`Koil::current_dir`] and the dirs it is in are (see [`Koil::dirs_seen`]; none for the
    /// drives, which are no dir on disk)
    /// A changed entry in the view stays too, even if it is hidden, so it is not taken for
    /// deleted in the next update
    pub(crate) fn list(&mut self, paths: Walked) {
        self.list_in(paths, &self.view());
    }

    /// [`Koil::list`], where `view` is the open view, compiled already
    pub(crate) fn list_in(&mut self, paths: Walked, view: &View) {
        self.dirs_seen = match self.shows_drives() {
            true => Vec::new(),
            false => (self.current_dir.ancestors())
                .filter_map(|dir| Some((dir.to_path_buf(), FileKey::of_dir(dir)?)))
                .collect(),
        };
        self.current_listing.clear();
        let (paths, seen): (Vec<PathBuf>, Vec<Option<Seen>>) = (paths.into_iter())
            .filter(|(path, _)| !self.ignore.contains(path))
            .unzip();
        self.respell(&paths);
        for (index, seen) in self.indexes_of(paths).into_iter().zip(seen) {
            self.current_listing.insert(index);
            if let Some(seen) = seen {
                self.seen.insert(index, seen);
            }
        }

        disk::once(|| {
            for (&index, (before, _afters)) in &self.diff.with_id {
                if view.contains(before, disk::is_dir(&self.ids[index])) {
                    self.current_listing.insert(index);
                }
            }
            self.drop_dirs_there();
        });
    }

    /// Take the new dirs that are on disk already, and stay there, out of the diff: making them
    /// changes nothing, and the listing would have them twice, once it shows the one on disk
    /// (one written where a hidden one is, which user may write to go into it)
    fn drop_dirs_there(&mut self) {
        let there: Vec<PathBuf> = (self.diff.without_id.iter())
            .filter(|(path, is_dir)| **is_dir && disk::is_dir(path))
            .map(|(path, _)| path.clone())
            .collect();
        if there.is_empty() {
            return;
        }
        let outcome = self.diff.outcome();
        let there: Vec<PathBuf> = (there.into_iter())
            .filter(|path| !outcome.frees(path))
            .collect();
        for path in there {
            self.diff.without_id.remove(&path);
        }
    }

    /// Which paths the listing shows
    fn view(&self) -> View {
        View {
            base: self.current_dir.clone(),
            matcher: (self.pattern.as_ref())
                .map(|p| p.matcher(&self.settings.find_skip))
                .map(|matcher| matcher.expect("the pattern was valid when opened")),
        }
    }

    /// The name of `path` in the listing, relative to [`Koil::current_dir`], only with `/`,
    /// also on Windows, as users write it, or in the drives, its drive's (see
    /// [`Koil::relative`])
    fn name(&self, path: &Path) -> PathBuf {
        if self.shows_drives() {
            return drive_name(path).unwrap_or_else(|| path.to_path_buf());
        }
        with_slashes(path.strip_prefix(&self.current_dir).unwrap())
    }

    /// Fails once what is being read is to stop (see [`Koil::until`])
    pub(crate) fn check_stopped(&self) -> io::Result<()> {
        match self.stopped() {
            true => Err(io::ErrorKind::Interrupted.into()),
            false => Ok(()),
        }
    }

    pub(crate) fn stopped(&self) -> bool {
        (self.stop.as_ref()).is_some_and(|stop| stop.load(Ordering::Relaxed))
    }

    /// What decides which entries the listing shows (not [`Settings::regex`], which only
    /// changes how the next location is read), see [`Updated::moved`]
    fn shows(&self) -> (&Path, Option<&Pattern>, bool, bool, &[String]) {
        let settings = &self.settings;
        let pattern = self.pattern.as_ref();
        (
            &self.current_dir,
            pattern,
            settings.show_hidden,
            settings.respect_gitignore,
            match pattern {
                Some(Pattern::Find(_)) => &settings.find_skip,
                _ => &[],
            },
        )
    }

    /// Whether the path of the ID `index` is a dir on disk, like [`Path::is_dir`]: as the open
    /// view was read, if it is in it (see [`Koil::seen`]), so the listing of a dir of 260,000
    /// files does not ask the disk about each again (which took seconds)
    fn is_dir_at(&self, index: usize) -> bool {
        match self.seen.get(&index) {
            Some(seen) if self.current_listing.contains(&index) => seen.meta.is_dir,
            _ => disk::is_dir(&self.ids[index]),
        }
    }

    /// Whether `path` is a dir on disk, or a new dir in [`Koil::diff`], or the drives, which
    /// are a dir of their own, though nothing else in them is (see [`in_drives`])
    fn is_dir(&self, path: &Path) -> bool {
        match in_drives(path) {
            true => is_drives(path),
            false => disk::is_dir(path) || self.diff.creates_dir(path),
        }
    }

    /// Why `path`, which is not a dir, can not be opened: its first part that is not a dir is
    /// a file (on disk, or new in the diff), or does not exist, or is a drive that can not be
    /// read (with no disk in it)
    fn not_a_dir(&self, path: &Path) -> OpenError {
        let first = path.ancestors().take_while(|p| !self.is_dir(p)).last();
        let first = first.unwrap_or(path).to_path_buf();
        if is_drive_root(&first)
            && let Err(error) = std::fs::read_dir(&first)
            && error.kind() != io::ErrorKind::NotFound
        {
            return OpenError::Io(error);
        }
        let exists = !in_drives(&first) && disk::real(&first).exists();
        match exists || self.diff.without_id.get(&first) == Some(&false) {
            true => OpenError::NotADirectory(first),
            false => OpenError::NotFound(first),
        }
    }

    /// Fail if there are changes that are not applied yet
    fn check_nothing_pending(&self) -> Result<(), KoilError> {
        match self.has_changes() {
            false => Ok(()),
            true => Err(KoilError::PendingChanges),
        }
    }

    /// The index of `id` in [`Koil::ids`], `None` if it is not there
    /// The ID index of each of `paths`, a new one for a path koil has none for
    /// A pattern can show thousands of paths, so they are not searched for in `ids` one by one
    fn indexes_of(&mut self, paths: Vec<PathBuf>) -> Vec<usize> {
        if paths.is_empty() {
            return Vec::new();
        }
        // the fewer are put in a map, and the others looked up in it, as `ids` only grows, and
        // a preview lists a few hundred paths at each key (the last of two IDs of a path wins)
        let found: Vec<Option<usize>> = match paths.len() < self.ids.len() {
            true => {
                let mut known: HashMap<&Path, Option<usize>> =
                    paths.iter().map(|path| (path.as_path(), None)).collect();
                for (index, path) in self.ids.iter().enumerate() {
                    if let Some(found) = known.get_mut(path.as_path()) {
                        *found = Some(index);
                    }
                }
                paths.iter().map(|path| known[path.as_path()]).collect()
            }
            false => {
                let known: HashMap<&Path, usize> = (self.ids.iter().enumerate())
                    .map(|(index, path)| (path.as_path(), index))
                    .collect();
                paths
                    .iter()
                    .map(|path| known.get(path.as_path()).copied())
                    .collect()
            }
        };
        (found.into_iter().zip(paths))
            .map(|(index, path)| {
                index.unwrap_or_else(|| {
                    self.ids.push(path);
                    self.ids.len() - 1
                })
            })
            .collect()
    }

    fn index_of(&self, id: Id) -> Option<usize> {
        let index = usize::try_from(id.plain().0).ok()?;
        (index < self.ids.len()).then_some(index)
    }

    /// Whether `entries` are just what the listing had when it was read, and nothing is pending
    /// in it, so there is nothing to update, and nothing to ask the disk about: a share that
    /// stopped answering would have user wait for it, who may only want to go elsewhere
    /// What is pending in a dir in the listing counts as in it, though it may not show
    fn is_untouched(&self, entries: &[Entry]) -> bool {
        let mut listed = HashSet::new();
        let mut as_read = |entry: &Entry| {
            (entry.id.and_then(|id| self.index_of(id))).is_some_and(|index| {
                self.current_listing.contains(&index)
                    && listed.insert(index)
                    && self.relative(&self.ids[index]).as_ref() == Some(&entry.name)
            })
        };
        if entries.len() != self.current_listing.len() || !entries.iter().all(&mut as_read) {
            return false;
        }
        if self.diff.with_id.is_empty() && self.diff.without_id.is_empty() {
            return true;
        }
        let view = self.view();
        // without asking the disk whether it is a dir
        let is_here = |path: &Path| {
            (path.ancestors()).any(|p| view.contains(p, true) || view.contains(p, false))
        };
        let new = self.diff.without_id.keys();
        let written = (self.diff.with_id.values())
            .flat_map(|(before, afters)| afters.iter().filter(move |after| *after != before));
        // user can have put the line of one that is deleted back
        let gone = (self.diff.with_id.values())
            .filter(|(before, afters)| !afters.contains(before))
            .map(|(before, _)| before);
        !new.chain(written).chain(gone).any(|path| is_here(path))
    }

    /// See [`Koil::update`], which runs it on a copy, as it is left half updated if it fails
    fn update_entries(&mut self, entries: &[Entry]) -> Result<Vec<EntryWarning>, UpdateError> {
        disk::once(|| self.read_entries(entries))
    }

    /// See [`Koil::update_entries`]
    fn read_entries(&mut self, entries: &[Entry]) -> Result<Vec<EntryWarning>, UpdateError> {
        if self.shows_drives() {
            return self.update_drives(entries);
        }
        if self.is_untouched(entries) {
            return Ok(Vec::new());
        }
        let mut errors = Vec::new();
        let mut error = |entry, kind| errors.push(EntryError { entry, kind });

        let spelling = Spelling::default();
        // each written path, by its key (names that only differ in case can be one): the entry
        // that has it first, and whether that is where it was
        let mut seen: HashMap<PathBuf, (usize, bool, PathBuf)> = HashMap::new();
        // index of each ID, and every (entry, path) it is written as
        let mut with_id: BTreeMap<usize, Vec<(usize, PathBuf)>> = BTreeMap::new();
        // (entry, path, is_dir) of every new entry
        let mut without_id = Vec::new();

        for (i, entry) in entries.iter().enumerate() {
            let index = match entry.id.map(|id| (id, self.index_of(id))) {
                Some((_, Some(index))) => Some(index),
                Some((id, None)) => {
                    error(i, EntryErrorKind::UnknownId(id));
                    continue;
                }
                None => None,
            };
            // a drive is in no dir, so it can not be moved or copied into one
            if let Some(index) = index
                && is_drive_root(&self.ids[index])
            {
                error(i, EntryErrorKind::Drive(self.ids[index].clone()));
                continue;
            }
            // what the listing shows was on disk when it was read, and is followed by `sync`
            if let Some(index) = index
                && !self.current_listing.contains(&index)
                && !on_disk(&self.ids[index])
            {
                let path = &self.ids[index];
                let path = self.relative(path).unwrap_or_else(|| with_slashes(path));
                error(i, EntryErrorKind::NotOnDisk(path));
                continue;
            }
            let Some(path) = relative_path(&entry.name) else {
                error(i, EntryErrorKind::InvalidName(entry.name.clone()));
                continue;
            };
            let full = self.current_dir.join(&path);
            let stays = index.is_some_and(|index| self.ids[index] == full);
            let key = spelling.key(&full).into_owned();
            match seen.get(&key) {
                // one that is there, where it was, is not written there: the other one is told
                // that it is taken (if both are, they are two for the disk), here for a new dir,
                // which can be written where a dir is that is not listed
                Some((first, there, other)) if (stays || *there) && *other != path => {
                    let new = if stays { *first } else { i };
                    if !(stays && *there) && entries[new].id.is_none() && entries[new].is_dir {
                        let name = with_slashes(if stays { other } else { &path });
                        error(new, EntryErrorKind::AlreadyExists(name));
                    }
                }
                Some(&(first, ..)) => {
                    let path = with_slashes(&path);
                    error(i, EntryErrorKind::Duplicate { path, first });
                    continue;
                }
                None => {
                    seen.insert(key, (i, stays, path.clone()));
                }
            }
            match index {
                Some(index) => with_id.entry(index).or_default().push((i, path)),
                None => without_id.push((i, path, entry.is_dir)),
            }
        }

        let was_renamed = self.diff.renamed_and_copied();
        // the diff of the current listing is outdated
        let view = self.view();
        let elsewhere = self.diff_elsewhere(&view);
        let old = std::mem::replace(&mut self.diff, elsewhere);
        // a file that is back where it was has no other dir there anymore, only the dirs it is in
        let is_back = |index: usize, path: &Path| self.ids[index] == path && !self.is_dir_at(index);
        let mut files_back = Vec::new();
        let mut written: Vec<PathBuf> = (without_id.iter())
            .map(|(_, path, _)| self.current_dir.join(path))
            .collect();
        for (&index, names) in &with_id {
            for (_, path) in names {
                let mut path = self.current_dir.join(path);
                if old.with_id.contains_key(&index) && is_back(index, &path) {
                    files_back.push(path.clone());
                    path.pop();
                }
                written.push(path);
            }
        }
        let stay = self.take_back(&old, &view, written.into_iter(), files_back);

        // what is left was written in other listings (or as a nested name, which no listing of
        // this view shows): each path it creates, by its key, and the index of the ID it creates it
        // with, or whether it is a new dir
        let elsewhere: HashMap<PathBuf, (Result<usize, bool>, PathBuf)> =
            (self.diff.with_id.iter())
                .flat_map(|(&index, (before, afters))| {
                    let created = afters.iter().filter(move |p| *p != before);
                    created.map(move |p| (p, Ok(index)))
                })
                .chain((self.diff.without_id.iter()).map(|(p, is_dir)| (p, Err(*is_dir))))
                .map(|(p, index)| (spelling.key(p).into_owned(), (index, p.clone())))
                .collect();
        // the dirs it is in, which must be dirs
        let mut around_elsewhere: HashSet<&Path> = HashSet::new();
        for path in elsewhere.keys() {
            for dir in path.ancestors().skip(1) {
                // if it was added already, so were the dirs it is in
                if !around_elsewhere.insert(dir) {
                    break;
                }
            }
        }

        // the paths that the changes make, and the dirs they are in, by their keys, each with
        // whether it is a new dir
        let mut made: HashMap<PathBuf, (PathBuf, bool)> = HashMap::new();
        let make = |made: &mut HashMap<PathBuf, (PathBuf, bool)>, path: &Path, new_dir: bool| {
            for around in path.ancestors() {
                let key = spelling.key(around);
                if around == self.current_dir || made.contains_key(key.as_ref()) {
                    break;
                }
                let new_dir = new_dir || around != path;
                made.insert(key.into_owned(), (around.to_path_buf(), new_dir));
            }
        };
        let afters = self.diff.with_id.values().flat_map(|(_, afters)| afters);
        for (path, new_dir) in (self.diff.without_id.iter().map(|(p, is_dir)| (p, *is_dir)))
            .chain(afters.map(|p| (p, false)))
        {
            make(&mut made, path, new_dir);
        }
        // where an entry is written: in a dir that is `dir` on disk, or for another entry, it is
        // not in `DIR`, or what goes with `dir` would not take it along; and a new dir is the one
        // that another entry goes in
        let mut full = |name: &Path, index: Option<usize>, new_dir: bool| {
            let path = self.current_dir.join(name);
            if index.is_some_and(|index| self.ids[index] == path) {
                return path;
            }
            let mut path = spelling.in_dirs_as_written(&path, &self.current_dir, |key| {
                made.get(key).map(|(path, _)| path.clone())
            });
            if new_dir && let Some((there, true)) = made.get(spelling.key(&path).as_ref()) {
                path = there.clone();
            }
            make(&mut made, &path, new_dir);
            path
        };

        // if something existed before, but does not exist now, tell the diff that it used to exist
        for &index in &self.current_listing {
            if !with_id.contains_key(&index) && !stay.contains(&index) {
                self.diff.set_before(index, self.ids[index].clone());
            }
        }

        // every (entry, path, index of its ID) written in this listing, to check them later
        let mut written = Vec::new();

        // Creates
        for (i, path, is_dir) in without_id {
            let path = full(&path, None, is_dir);
            self.diff.without_id.insert(path.clone(), is_dir);
            written.push((i, path, None));
        }

        // Renames / Copy
        for (index, names) in with_id {
            // if this id only has 1 name, and that name is same as before, user did nothing
            if let [(_, path)] = names.as_slice()
                && self.current_listing.contains(&index)
                && self.current_dir.join(path) == self.ids[index]
                && !self.diff.with_id.contains_key(&index)
            {
                continue;
            }
            // at this point, user did something...

            // If this ID came from current listing, just update before and after
            if self.current_listing.contains(&index) {
                self.diff.set_before(index, self.ids[index].clone());

            // If this ID came from another folder, and no change was made to it there yet
            } else if !self.diff.with_id.contains_key(&index) {
                self.diff.set_before(index, self.ids[index].clone());

                // it still exists where it came from (if it did not, that folder's listing
                // would have changed it already)
                self.diff.push_after(index, self.ids[index].to_path_buf());
            }
            // user deleted it where it was, so it is gone from there whether or not this moves it,
            // and stays deleted once its entry here is
            let is_cut = !self.current_listing.contains(&index) && self.diff.is_taken_away(index);

            // Add what we see to `diff`
            let mut moved_to = Vec::new();
            for (i, path) in names {
                let path = full(&path, Some(index), false);
                self.diff.push_after(index, path.clone());
                if entries[i].id.is_some_and(Id::is_moving) && path != self.ids[index] && !is_cut {
                    moved_to.push(path.clone());
                }
                written.push((i, path, Some(index)));
            }
            for path in moved_to {
                self.diff.move_to(index, path);
            }
        }

        // what no entry moves here anymore is still in this listing, and not deleted, and so is
        // what waited for its place
        let back: Vec<usize> = (self.current_listing.iter().copied())
            .filter(|&index| old.is_moving(index) && self.diff.moving(index).next().is_none())
            .filter(|&index| {
                let mut to = old.moving(index).peekable();
                to.peek().is_none() || to.any(|p| view.contains(p, self.is_dir_at(index)))
            })
            .collect();
        self.diff.stay(&back);
        self.diff.tidy();

        let changed = written.iter().filter_map(|(_, _, index)| *index);
        (self.diff).renamed_last(changed.collect::<BTreeSet<_>>(), &was_renamed);
        let outcome = self.diff.outcome();
        let clashes = self.clashes(&written, &outcome, &spelling);
        errors.extend(clashes);
        let mut warnings = Vec::new();
        for (i, path, index) in written {
            let mut error = |kind| errors.push(EntryError { entry: i, kind });
            // as it is written, which may be in another case than the dir it is in
            let name = || {
                relative_path(&entries[i].name)
                    .map_or_else(PathBuf::new, |name| with_slashes(&name))
            };
            // `dir/A` also means create `dir/`, if it does not exist yet, so it can not be a file
            if let Err(parent) = self.check_parents(&path, &outcome) {
                error(EntryErrorKind::NotADirectory(parent));
            }
            // something else is written there, which applying would create and then fail to
            // put this at (writing the same new entry again is the same create)
            let key = spelling.key(&path);
            let written_elsewhere = (elsewhere.get(key.as_ref())).is_some_and(|(by, other)| {
                *by != index.ok_or(self.diff.without_id.get(&path) == Some(&true)) || *other != path
            });
            if written_elsewhere {
                error(EntryErrorKind::AlreadyExists(name()));
            }
            // the name did not change
            if index.is_some_and(|index| self.ids[index] == path) {
                continue;
            }
            if !written_elsewhere && self.taken(&path, index, &outcome) {
                error(EntryErrorKind::AlreadyExists(name()));
            }
            // a file that something written elsewhere is inside: not on disk yet, or where a file
            // is that moves away or is deleted, for the dir which that goes in (else that is
            // inside what is there now)
            let is_dir = match index {
                Some(index) => disk::is_dir(&self.ids[index]),
                None => self.diff.without_id.get(&path) == Some(&true),
            };
            let is_new = || !on_disk(&path) || outcome.takes_file(&path);
            if !is_dir && around_elsewhere.contains(key.as_ref()) && is_new() {
                error(EntryErrorKind::NotADirectory(name()));
            }
            let way = outcome.way(&path);
            // what was there already is shown, though the dir was deleted since in the listing
            // it is in: as an error, no key would leave this one; also once it was taken out,
            // as user's undo brings it back
            let written_before = || {
                [&old, &self.taken_out].iter().any(|diff| match index {
                    Some(index) => (diff.with_id.get(&index)).is_some_and(|c| c.1.contains(&path)),
                    // also a dir that is only there for what goes in it
                    None => {
                        diff.without_id.contains_key(&path) || is_dir && diff.creates_dir(&path)
                    }
                })
            };
            if let Some(dir) = way.deleted
                && !written_before()
            {
                let dir = self.relative(dir).unwrap_or_else(|| with_slashes(dir));
                error(EntryErrorKind::IntoDeleted(dir));
            }
            // a dir moved into itself, also through dirs moved into it, which it then goes with
            // again and again (a copy goes before them, and stays where it is)
            let into_itself = index.is_some_and(|index| {
                let before = &self.ids[index];
                inside(before, &path)
                    || outcome.renamed_to(before) == Some(path.as_path())
                        && way.by.contains(&before.as_path())
            });
            if into_itself {
                error(EntryErrorKind::IntoItself(name()));
            }
            // it has that name already (a folder's `Icon\r` on macOS), so it can keep it
            let kept = (index.and_then(|index| self.ids[index].file_name()))
                .filter(|name| path.file_name() == Some(name));
            for problem in self.new_names(&path).flat_map(names::check) {
                match problem {
                    names::Problem::Error(EntryErrorKind::ControlCharacter { name, .. })
                        if kept.is_some_and(|kept| kept == name.as_str()) => {}
                    names::Problem::Error(kind) => error(kind),
                    names::Problem::Warning(kind) => {
                        warnings.push(EntryWarning { entry: i, kind });
                    }
                }
            }
        }

        self.drop_dirs_there();
        self.keep_taken_out(&old);
        errors.sort_by_key(|e| e.entry);
        warnings.sort_by_key(|w| w.entry);
        match errors.is_empty() {
            true => Ok(warnings),
            false => Err(UpdateError { errors, warnings }),
        }
    }

    /// The entries of `written` (each with its path) that put something where a dir that is
    /// renamed or copied brings something else with it, or that bring something where another
    /// entry puts something, in any listing: the apply would fail halfway, as it is not there
    /// yet for [`Koil::taken`] to find
    fn clashes(
        &self,
        written: &[(usize, PathBuf, Option<usize>)],
        outcome: &Outcome,
        spelling: &Spelling,
    ) -> Vec<EntryError> {
        if !outcome.brings_any() {
            return Vec::new();
        }
        let entries: HashMap<&Path, usize> = (written.iter())
            .map(|(i, path, _)| (path.as_path(), *i))
            .collect();
        let afters = (self.diff.with_id.values())
            .flat_map(|(before, afters)| afters.iter().filter(move |p| *p != before));
        let missing = self.diff.missing_parents();
        let mut made: Vec<&Path> = (self.diff.without_id.keys())
            .chain(afters)
            .chain(&missing)
            .map(PathBuf::as_path)
            .collect();
        made.sort_unstable();
        // `mkdir -p` does nothing to a dir that is already there
        let new_dir =
            |path: &Path| self.diff.without_id.get(path) == Some(&true) || missing.contains(path);
        let shown = |path: &Path| self.relative(path).unwrap_or_else(|| with_slashes(path));
        let mut ends: HashMap<PathBuf, &Path> = HashMap::new();
        let mut errors = Vec::new();
        for path in made {
            // an entry that is there itself, or the dir that brings what is in the way
            let entry = |other: Option<&Path>| {
                let dir = outcome.brought_in(path);
                [Some(path), other, dir]
                    .into_iter()
                    .flatten()
                    .find_map(|p| entries.get(p).copied())
                    // or what makes the new dir, as it goes in it
                    .or_else(|| {
                        let makes = |p: &Path| {
                            p.starts_with(path) || other.is_some_and(|o| p.starts_with(o))
                        };
                        let inside = written.iter().find(|(_, p, _)| makes(p));
                        inside.map(|(i, ..)| *i)
                    })
            };
            let is_file = |dir: &&Path| {
                outcome
                    .brought(dir)
                    .is_some_and(|there| !disk::is_dir(&there))
            };
            let kind = if let Some(file) = path.ancestors().skip(1).find(is_file) {
                Some((None, EntryErrorKind::NotADirectory(shown(file))))
            } else if let Some(there) = outcome.brought(path) {
                // a file where a dir is missing is said of what goes in it
                (!(new_dir(path) && disk::is_dir(&there) || missing.contains(path)))
                    .then(|| (None, EntryErrorKind::AlreadyExists(shown(path))))
            } else {
                let way = outcome.way(path);
                let end = spelling.key(&way.to).into_owned();
                match ends.get(&end) {
                    _ if way.deleted.is_some() => None,
                    Some(other) if !(new_dir(path) && new_dir(other)) => {
                        Some((Some(*other), EntryErrorKind::AlreadyExists(shown(path))))
                    }
                    _ => {
                        ends.insert(end, path);
                        None
                    }
                }
            };
            if let Some((other, kind)) = kind
                && let Some(entry) = entry(other)
            {
                errors.push(EntryError { entry, kind });
            }
        }
        errors
    }

    /// Whether something is at `path` on disk, which is not deleted or moved away in
    /// [`Koil::diff`] (see `outcome` of it), so `path` can not be created there
    /// `index` is the ID of the entry that is written at `path`, if it has one
    fn taken(&self, path: &Path, index: Option<usize>, outcome: &Outcome) -> bool {
        if !on_disk(path) {
            return false;
        }
        // `mkdir -p` does nothing to a dir that is already there
        let new_dir = self.diff.without_id.get(path) == Some(&true);
        // a rename that only changes the case, on a filesystem that ignores case, but not a copy
        let renamed = index.is_some_and(|index| {
            let before = &self.ids[index];
            let stays = || (self.diff.with_id.get(&index)).is_some_and(|c| c.1.contains(before));
            before == path || !stays() && same_entry(before, path).unwrap_or(false)
        });
        !(renamed || outcome.frees(path) || new_dir && disk::is_dir(path))
    }

    /// Every part of `path` (inside [`Koil::current_dir`]) that is not on disk yet, so it is a
    /// new name
    fn new_names<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a std::ffi::OsStr> {
        path.ancestors()
            .take_while(|p| p.starts_with(&self.current_dir) && *p != self.current_dir)
            .filter(|p| !on_disk(p))
            .filter_map(Path::file_name)
    }

    /// Check that no parent of `path` (inside [`Koil::current_dir`]) is a file, on disk (and
    /// not moved away or deleted, then a dir is made there) or one that [`Koil::diff`] makes (new,
    /// renamed or copied there), see `outcome` of it
    /// Fails with the parent (relative to [`Koil::current_dir`]) that is a file
    /// Parents that do not exist yet are created by [`Diff::compute_actions`]
    fn check_parents(&self, path: &Path, outcome: &Outcome) -> Result<(), PathBuf> {
        let parents = path
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(&self.current_dir) && *p != self.current_dir);

        for parent in parents {
            if on_disk(parent) && !outcome.takes_file(parent) {
                if disk::is_dir(parent) {
                    break;
                }
                return Err(self.name(parent));
            }
            if outcome.has_file(parent) {
                return Err(self.name(parent));
            }
        }
        Ok(())
    }
}

/// What to open, see [`Koil::open`] and [`Koil::find`]
#[derive(Clone, Copy)]
enum Place<'a> {
    /// A location as written
    Location(&'a Path),
    /// Words to find in a dir
    Find(&'a Path, &'a str),
}

/// What [`Koil::revert`] did: the steps that ran, each with whether it moved or trashed a dir,
/// and how it ended
type Reverted = (Vec<(Undo, bool)>, Result<(), KoilError>);

fn to_id(index: usize) -> Id {
    Id(index as u64)
}

/// Fails with [`KoilError::NoTrash`] if one of `actions` deletes what has no trash to go to
/// (see [`Action::deletes_for_good`]), and `for_good` does not allow it to be deleted for good,
/// so nothing runs: the system would fail on it halfway
fn can_delete(actions: &[Action], for_good: &ForGood) -> Result<(), KoilError> {
    let refused = (actions.iter())
        .filter_map(Action::deletes_for_good)
        .find(|path| !for_good.allows(path));
    match refused {
        Some(path) => Err(KoilError::NoTrash(path.to_path_buf())),
        None => Ok(()),
    }
}

/// Fails with [`KoilError::ApplyFailed`] if one of `actions`, which none of ran yet, moves or
/// copies a dir into itself (see [`diff::goes_into_itself`]), or puts something in what others
/// have as a file (see [`diff::goes_in_a_file`]), or where they put another (see
/// [`diff::goes_where_brought`]), which would fail halfway
fn can_run(actions: &[Action]) -> Result<(), KoilError> {
    let refused = disk::once(|| {
        if let Some(action @ (Action::Rename(from, to) | Action::Copy(from, to))) =
            diff::goes_into_itself(actions)
        {
            return Some((action, apply::into_itself(from, to)));
        }
        if let Some((action, file)) = diff::goes_in_a_file(actions) {
            return Some((action, apply::not_a_dir(file)));
        }
        let action = diff::goes_where_brought(actions)?;
        Some((action, apply::already_exists(action.creates()?)))
    });
    match refused {
        Some((action, source)) => Err(KoilError::ApplyFailed {
            action: action.clone(),
            done: 0,
            total: actions.len(),
            partly: false,
            source,
        }),
        None => Ok(()),
    }
}

/// Leave out of `picked` every item that needs one that is not picked, also through others,
/// where `needs` are the items each needs directly (see [`Change::needs`] and
/// [`Undoable::needs`])
fn without_unmet(needs: &[Vec<usize>], picked: &mut [bool]) {
    let mut needed_by = vec![Vec::new(); needs.len()];
    for (i, needs) in needs.iter().enumerate() {
        for &j in needs {
            needed_by[j].push(i);
        }
    }
    let mut left_out: Vec<usize> = (0..picked.len()).filter(|&i| !picked[i]).collect();
    while let Some(j) = left_out.pop() {
        for &i in &needed_by[j] {
            if picked[i] {
                picked[i] = false;
                left_out.push(i);
            }
        }
    }
}

/// For each apply of [`Koil::history`], the newer ones it can not be undone without (see
/// [`Undoable::needs`]), sorted: those with a step that one of its steps needs (see
/// [`Koil::step_needs`])
fn undo_needs(step_needs: &[Vec<Vec<(usize, usize)>>]) -> Vec<Vec<usize>> {
    (step_needs.iter().enumerate())
        .map(|(i, steps)| {
            let applies: BTreeSet<usize> = (steps.iter().flatten())
                .map(|&(j, _)| j)
                .filter(|&j| j != i)
                .collect();
            applies.into_iter().collect()
        })
        .collect()
}

/// `name` as a path relative to the listing's dir, `None` if it is empty, absolute, or has a
/// `.` or `..` part, or one that starts with a drive, like `C:A` on Windows
/// Name can have `/` inside, like `dir/A` (and `\` on Windows, where it is a separator too)
fn relative_path(name: &Path) -> Option<PathBuf> {
    let raw = name.to_string_lossy();
    // `Path::components` ignores `.` in the middle of a path, so check the raw parts
    let dots = raw.split(is_separator).any(|p| p == "." || p == "..");
    // In the middle it is a name to `components` (`dir/C:/A`), but joined it would take the place
    // of all before it: `C:A`, in the dir the program runs in
    let starts_drive = |p| matches!(Path::new(p).components().next(), Some(Component::Prefix(_)));
    let drive = raw.split(is_separator).any(starts_drive);
    if raw.is_empty() || name.has_root() || drive || dots {
        return None;
    }
    Some(name.components().collect())
}

/// `path` with `/` instead of `\` on Windows, where both are separators, as users write it:
/// koil gives every path it shows that way (names, [`Koil::location`], and the paths in its
/// messages), and a frontend should show the others like that too.
///
/// Without the `\\?\` that a dir's path starts with where Windows would read a name in it as another
/// (`x.`, `aux`), or it is too long without: koil reads it back as that dir (see
/// [`Koil::read_location`]).
/// Not if it is not Unicode, or of a volume that has no other name (`\\?\Volume{…}`).
pub fn with_slashes(path: &Path) -> PathBuf {
    let Some(text) = path.to_str().filter(|_| cfg!(windows)) else {
        return path.to_path_buf();
    };
    let prefix = match path.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.kind()),
        _ => None,
    };
    let (start, rest) = match prefix {
        Some(Prefix::VerbatimDisk(_)) => ("", &text[r"\\?\".len()..]),
        Some(Prefix::VerbatimUNC(..)) => ("//", &text[r"\\?\UNC\".len()..]),
        Some(Prefix::Verbatim(_)) => return path.to_path_buf(),
        _ => ("", text),
    };
    format!("{start}{}", rest.replace('\\', "/")).into()
}

/// `path` as koil's messages show it, see [`with_slashes`]
pub(crate) fn shown(path: &Path) -> String {
    with_slashes(path).display().to_string()
}

/// Whether `name` is hidden, as it starts with a `.`
fn is_hidden(name: impl AsRef<OsStr>) -> bool {
    name.as_ref().as_encoded_bytes().starts_with(b".")
}

/// `path` with its start `from` replaced by `to`, `None` if it is neither `from` nor inside it
pub(crate) fn rebase(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    // `join` with nothing would add a separator at the end
    Some(match rest.as_os_str().is_empty() {
        true => to.to_path_buf(),
        false => to.join(rest),
    })
}

#[cfg(test)]
mod tests;
