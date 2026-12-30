//! The errors and warnings that koil returns
//!
//! Those that name paths have a `message`, which takes how to show them: a frontend shows them
//! its own way (relative to the open dir, with `~`), without wording the messages again. What
//! they are as text (`Display`) is that with full paths
//!
//! None of them has a type of a crate that koil uses, or a new version of that would break what
//! uses koil, so what such a crate says is a `Box<dyn Error>`

use crate::apply::{Blocked, Undo};
use crate::{Action, Id, shown};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::{fmt, io};

/// `Display` for types whose `message` takes how to show their paths: with full paths (see
/// [`shown`])
macro_rules! display_with_full_paths {
    ($($type:ty),*) => {$(
        impl fmt::Display for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.message(shown))
            }
        }
    )*};
}

display_with_full_paths!(Warning, KoilError, OpenError, EntryErrorKind);

/// Something that did not stop koil, but user should know about
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Warning {
    /// The open dir is neither on disk nor new in the diff anymore (when it is opened again,
    /// like after an apply), so its closest parent was opened instead
    DirNotFound {
        /// The dir that user wanted to open
        requested: PathBuf,
        /// The dir that was opened instead
        opened: PathBuf,
    },

    /// The open pattern went over [`Limits`](crate::Limits) when it was opened again (like
    /// after showing hidden paths), so its base dir was opened instead
    OverLimit {
        error: OverLimit,
        /// The dir that was opened instead
        opened: PathBuf,
    },
}

impl Warning {
    /// What it says, with each path as `show` gives it (see [`KoilError::message`])
    pub fn message(&self, show: impl Fn(&Path) -> String) -> String {
        match self {
            Warning::DirNotFound { requested, opened } => format!(
                "`{}` isn't a directory, opened `{}` instead",
                show(requested),
                show(opened)
            ),
            Warning::OverLimit { error, opened } => {
                format!("{error}, opened `{}` instead", show(opened))
            }
        }
    }
}

/// Why an apply, an undo, or anything else that changes what is on disk failed, or can not run
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum KoilError {
    IOError(#[from] io::Error),

    ApplyFailed {
        action: Action,
        /// How many actions ran before this one, they can be undone
        done: usize,
        total: usize,
        /// Whether `action` was deleting a dir for good, and a part of that is gone, which can not
        /// be undone
        partly: bool,
        #[source]
        source: io::Error,
    },

    /// [`Progress::stop`](crate::Progress::stop) stopped an apply, a
    /// [`Koil::create_now`](crate::Koil::create_now) or a
    /// [`Koil::delete_now`](crate::Koil::delete_now), before all of it was done
    ApplyStopped {
        /// The actions that ran before it, which can be undone, each change once (the first step
        /// of one that takes two, through a temp path)
        done: Vec<Action>,
        /// How many changes there were
        total: usize,
        /// The dir it was deleting for good, if a part of that is gone, which can not be undone;
        /// deleting it is still pending
        partly: Option<PathBuf>,
    },

    /// [`Koil::undo`](crate::Koil::undo) or [`Koil::undo_only`](crate::Koil::undo_only) can
    /// not run a step, so nothing was undone
    UndoBlocked {
        step: Undo,
        blocked: Blocked,
    },

    UndoFailed {
        step: Undo,
        /// How many steps ran before this one, the rest can be undone again
        done: usize,
        total: usize,
        /// Whether `step` was deleting a dir for good, and a part of that is gone
        partly: bool,
        #[source]
        source: io::Error,
    },

    /// [`KoilError::ApplyStopped`], of an undo
    UndoStopped {
        /// How many steps ran before it, the rest can be undone again
        done: usize,
        total: usize,
        partly: Option<PathBuf>,
    },

    PendingChanges,

    NothingToUndo,

    /// [`Koil::unapply`](crate::Koil::unapply) was given an apply that is not the last one,
    /// so the changes pending before it would have what was applied since pending again
    AppliedSince,

    /// [`Koil::create_now`](crate::Koil::create_now) was given a path that the changes do not
    /// create or copy to
    NotNew(PathBuf),

    /// [`Koil::create_now`](crate::Koil::create_now) can not create the path without applying
    /// other changes, like the one that moves away what is at the path now
    NeedsChanges(PathBuf),

    /// An apply would delete a path that can not go to the trash (see
    /// [`trash::has_trash`](crate::trash::has_trash)), which it was not allowed to delete for
    /// good, so nothing was applied
    NoTrash(PathBuf),

    /// [`Koil::delete_now`](crate::Koil::delete_now) was given a path that this change, which is
    /// not applied yet, copies or moves something from, and could not anymore
    TakenFrom(Action),

    /// [`Koil::delete_now`](crate::Koil::delete_now) was given the home dir, or a dir it is in
    HasHome(PathBuf),

    /// [`Koil::delete_now`](crate::Koil::delete_now) was given a disk (a drive on Windows, or the
    /// dir where one is mounted), not something on it
    IsDisk(PathBuf),
}

impl KoilError {
    /// What it says, like its text (`Display`), but with each path as `show` gives it, rather
    /// than in full: a frontend can show one relative to the open dir, or with `~`, as it
    /// shows every other. What caused it ([`std::error::Error::source`]) is not in it, and
    /// names its own paths in full
    pub fn message(&self, show: impl Fn(&Path) -> String) -> String {
        match self {
            KoilError::IOError(_) => "IO Error".to_string(),
            KoilError::ApplyFailed {
                action,
                done,
                total,
                partly,
                ..
            } => {
                format!(
                    "Failed to {}, {done} of {total} changes were applied{}",
                    action.message(show),
                    partly_message(*partly)
                )
            }
            KoilError::ApplyStopped {
                done,
                total,
                partly,
            } => stopped_message(done.len(), *total, partly.as_deref().map(show), "applied"),
            KoilError::UndoStopped {
                done,
                total,
                partly,
            } => stopped_message(*done, *total, partly.as_deref().map(show), "undone"),
            KoilError::UndoBlocked { step, blocked } => {
                format!("Can't {}, {}", step.message(&show), blocked.message(&show))
            }
            KoilError::UndoFailed {
                step,
                done,
                total,
                partly,
                ..
            } => format!(
                "Failed to {}, {done} of {total} changes were undone{}",
                step.message(show),
                partly_message(*partly)
            ),
            KoilError::PendingChanges => "Some changes aren't applied yet, apply them or remove \
                                          them from the listing first"
                .to_string(),
            KoilError::NothingToUndo => "Nothing to undo".to_string(),
            KoilError::AppliedSince => {
                "Something was applied after it, undo that first".to_string()
            }
            KoilError::NotNew(p) => format!("`{}` isn't new", show(p)),
            KoilError::NeedsChanges(p) => format!(
                "`{}` can't be created before the other changes are applied",
                show(p)
            ),
            KoilError::NoTrash(p) => format!("`{}` can't go to the trash", show(p)),
            KoilError::TakenFrom(action) => {
                format!("`{}` has to be applied first", action.message(show))
            }
            KoilError::HasHome(p) => format!("`{}` is your home folder, or has it in it", show(p)),
            KoilError::IsDisk(p) => format!("`{}` is a disk, not something on one", show(p)),
        }
    }
}

/// What a failed apply or undo says too, if it deleted a part of a dir for good (`partly`)
fn partly_message(partly: bool) -> &'static str {
    match partly {
        true => ", but a part of it was permanently deleted",
        false => "",
    }
}

/// What a stopped apply or undo says, where `partly` is what it deleted only a part of
fn stopped_message(done: usize, total: usize, partly: Option<String>, made: &str) -> String {
    let done = match done {
        0 => format!("nothing was {made}"),
        done => format!("{done} of {total} changes were {made}"),
    };
    match partly {
        Some(dir) => format!("Stopped, {done}, but a part of `{dir}` was permanently deleted"),
        None => format!("Stopped, {done}"),
    }
}

/// Why [`Koil::open`](crate::Koil::open) failed, nothing was changed
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OpenError {
    Io(#[from] io::Error),

    /// The first part of the path that is neither on disk nor new in the diff
    NotFound(PathBuf),

    /// The first part of the path that is a file, on disk or new in the diff
    NotADirectory(PathBuf),

    /// A pattern (as read) whose base is the drives (see
    /// [`Koil::shows_drives`](crate::Koil::shows_drives)), which are no dir to search
    PatternInDrives(String),

    /// Words to find (see [`Koil::find`](crate::Koil::find)) in the drives (see
    /// [`Koil::shows_drives`](crate::Koil::shows_drives)), which are no dir to search
    FindInDrives,

    InvalidGlob {
        glob: String,
        #[source]
        source: GlobError,
    },

    InvalidRegex {
        regex: String,
        /// What is wrong with it, to show to user
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },

    /// Says only what `OverLimit` does, so that is not what caused it
    OverLimit(OverLimit),
}

impl From<OverLimit> for OpenError {
    fn from(error: OverLimit) -> Self {
        OpenError::OverLimit(error)
    }
}

impl OpenError {
    /// What it says, with each path as `show` gives it (see [`KoilError::message`]), but the
    /// patterns as they were written
    pub fn message(&self, show: impl Fn(&Path) -> String) -> String {
        match self {
            OpenError::Io(_) => "Can't read the dir".to_string(),
            OpenError::NotFound(p) => format!("`{}` doesn't exist", show(p)),
            OpenError::NotADirectory(p) => format!("`{}` is a file, not a directory", show(p)),
            OpenError::PatternInDrives(pattern) => {
                format!("A pattern can't search the drives, start it with one, like `C:/{pattern}`")
            }
            OpenError::FindInDrives => {
                "Words can't be found in all the drives, find them in one, like `C:/`".to_string()
            }
            OpenError::InvalidGlob { glob, .. } => {
                format!("`{glob}` isn't a valid glob pattern")
            }
            OpenError::InvalidRegex { regex, .. } => format!("`{regex}` isn't a valid regex"),
            OpenError::OverLimit(error) => error.to_string(),
        }
    }
}

/// Why a glob is not valid, see [`OpenError::InvalidGlob`]
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GlobError {
    /// What is wrong with it, to show to user
    #[error(transparent)]
    Syntax(Box<dyn Error + Send + Sync>),

    /// The name of a POSIX class, like `digit` in `[[:digit:]]`, which globset does not
    /// support: it reads it as a class of `[:digt` and a `]`
    #[error("{}", posix_message(.0))]
    PosixClass(String),
}

/// What [`GlobError::PosixClass`] says for the class `name`
fn posix_message(name: &str) -> String {
    let range = match name {
        "digit" => "0-9",
        "alpha" => "a-zA-Z",
        "alnum" => "a-zA-Z0-9",
        "upper" => "A-Z",
        "lower" => "a-z",
        "xdigit" => "0-9a-fA-F",
        _ => {
            return format!(
                "POSIX classes aren't supported, write the characters of `[[:{name}:]]` instead"
            );
        }
    };
    format!("POSIX classes aren't supported, write `[{range}]` instead of `[[:{name}:]]`")
}

/// Why [`Koil::update_and_open`](crate::Koil::update_and_open) failed, nothing was changed
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UpdateOpenError {
    /// The entries can not be read
    #[error(transparent)]
    Update(#[from] UpdateError),
    /// The location can not be opened, or the open dir read again with the new settings
    #[error(transparent)]
    Open(#[from] OpenError),
}

/// A pattern matched or searched more paths than [`Limits`](crate::Limits) allow
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OverLimit {
    #[error("`{pattern}` matches more than {limit} paths")]
    Matches { pattern: String, limit: usize },

    #[error("`{pattern}` has to search more than {limit} paths")]
    Searched { pattern: String, limit: usize },

    /// A regex that looks around or back went back over one path more than `limit` times to
    /// try another way to match it, as one that can match the same text in very many ways
    /// does, like `(a|aa)+(?<!a)`
    #[error("`{pattern}` takes too long to match, it can match the same text in too many ways")]
    Backtracking { pattern: String, limit: usize },
}

/// Why [`Koil::update`](crate::Koil::update) rejected the entries, nothing was changed
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", join_lines(errors))]
#[non_exhaustive]
pub struct UpdateError {
    /// Every problem that was found, in the order of the entries
    pub errors: Vec<EntryError>,
    /// Every warning that was found, in the order of the entries, like
    /// [`Koil::update`](crate::Koil::update) returns when it works
    pub warnings: Vec<EntryWarning>,
}

/// A problem with one of the entries given to [`Koil::update`](crate::Koil::update)
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Entry {entry}: {kind}")]
#[non_exhaustive]
pub struct EntryError {
    /// Index of the entry in the entries given to [`Koil::update`](crate::Koil::update)
    pub entry: usize,
    pub kind: EntryErrorKind,
}

/// What is wrong with an entry, see [`EntryError`]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EntryErrorKind {
    UnknownId(Id),

    InvalidName(PathBuf),

    Duplicate {
        path: PathBuf,
        /// Index of the entry where this path appears first
        first: usize,
    },

    /// A parent of the entry is a file, so nothing can be inside it, or the entry is a file
    /// that something is written inside in another listing (or as a nested name like `dir/A`)
    NotADirectory(PathBuf),

    /// The entry is new, copied or moved into this dir (or into a dir moved into it), which is
    /// deleted: it would be made, and then go to the trash with the dir
    IntoDeleted(PathBuf),

    /// Something that is not deleted or moved away is already at this path, maybe hidden or
    /// ignored, or with a name that only differs in case on a filesystem that ignores case.
    /// Or something else is written at this path where this listing does not show it (in the
    /// listing of another dir, or as a nested name like `dir/A`), which applying would create.
    AlreadyExists(PathBuf),

    /// The entry is a dir copied or moved to a path inside it: the move would fail, and the
    /// copy would copy itself again, until the path is too long
    IntoItself(PathBuf),

    /// A part of the name is longer than most filesystems allow
    NameTooLong {
        name: String,
        len: usize,
    },

    /// A part of the name has a control character, which breaks terminals and scripts
    ControlCharacter {
        name: String,
        char: char,
    },

    /// The entry's ID is of a path that is no longer on disk (it was deleted, or moved where
    /// koil did not see it go), so nothing can be done with it
    NotOnDisk(PathBuf),

    /// On Windows, a name it can not use (elsewhere only a warning): a character it does not
    /// allow, a reserved name, or a `.` at the end, which it would remove
    WindowsName(EntryWarningKind),

    /// The ID of a drive's root (the path), which is in no dir, written anywhere but at its
    /// own name in the listing of the drives (see
    /// [`Koil::shows_drives`](crate::Koil::shows_drives)): it can not be renamed, moved or
    /// copied
    Drive(PathBuf),

    /// An entry in the listing of the drives that is not one of them (by its name, as
    /// written): new, or another ID moved there
    NotADrive(PathBuf),
}

impl EntryErrorKind {
    /// What it says, with each path as `show` gives it (see [`KoilError::message`]): a name as
    /// the listing has it is relative already, but what is not in the open dir is in full.
    ///
    /// A name that is wrong as it is written ([`EntryErrorKind::InvalidName`],
    /// [`EntryErrorKind::NotADrive`]) stays so: shown relative, an absolute one would look fine.
    pub fn message(&self, show: impl Fn(&Path) -> String) -> String {
        match self {
            EntryErrorKind::UnknownId(id) => format!("ID `{id}` isn't recognized"),
            EntryErrorKind::InvalidName(p) => format!(
                "`{}` isn't a valid name, it can't be empty, absolute, or contain `.` or `..`",
                shown(p)
            ),
            EntryErrorKind::Duplicate { path, .. } => {
                format!("`{}` appears more than once", show(path))
            }
            EntryErrorKind::NotADirectory(p) => format!("`{}` isn't a directory", show(p)),
            EntryErrorKind::IntoDeleted(p) => {
                format!("`{}` is deleted, so nothing can go into it", show(p))
            }
            EntryErrorKind::AlreadyExists(p) => format!("`{}` already exists", show(p)),
            EntryErrorKind::IntoItself(p) => {
                format!("`{}` would copy or move a dir into itself", show(p))
            }
            EntryErrorKind::NameTooLong { name, len } => {
                format!("`{name}` is {len} bytes long, but a name can be at most 255")
            }
            EntryErrorKind::ControlCharacter { name, char } => format!(
                "`{}` has the control character {char:?}",
                name.escape_debug()
            ),
            EntryErrorKind::NotOnDisk(p) => format!("`{}` is no longer on disk", show(p)),
            EntryErrorKind::WindowsName(kind) => kind.to_string(),
            EntryErrorKind::Drive(p) => format!(
                "`{}` is a drive, which can't be renamed, moved or copied",
                show(p)
            ),
            EntryErrorKind::NotADrive(p) => format!(
                "`{}` isn't a drive, and only the drives can be here",
                shown(p)
            ),
        }
    }
}

/// Something about one of the entries given to [`Koil::update`](crate::Koil::update) that is
/// not recommended, but does not stop the update.
///
/// Only names that do not exist yet are checked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Entry {entry}: {kind}")]
#[non_exhaustive]
pub struct EntryWarning {
    /// Index of the entry in the entries given to [`Koil::update`](crate::Koil::update)
    pub entry: usize,
    pub kind: EntryWarningKind,
}

/// What is not recommended about an entry, see [`EntryWarning`]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EntryWarningKind {
    #[error("`{name}` has `{chars}`, which can't be used in names on Windows")]
    WindowsCharacter { name: String, chars: String },

    #[error("`{name}` has `{chars}`, which must be quoted in a shell")]
    ShellCharacter { name: String, chars: String },

    /// Like `CON` or `nul.txt`
    #[error("`{name}` is a reserved name on Windows")]
    WindowsReservedName { name: String },

    #[error("`{name}` has emoji, which some programs and terminals don't show well")]
    Emoji { name: String },

    /// An invisible character, or one that looks like a different one, like a no-break space
    #[error(
        "`{}` has {char:?}, which is invisible, or looks like a different character",
        name.escape_debug()
    )]
    UnusualCharacter { name: String, char: char },

    #[error("`{name}` starts or ends with a space, which is easy to miss")]
    SpaceAtEdge { name: String },

    #[error("`{name}` ends with `.`, which Windows removes")]
    TrailingDot { name: String },

    #[error("`{name}` starts with `-`, so commands can read it as an option")]
    LeadingDash { name: String },

    #[error("`{name}` isn't valid UTF-8")]
    NotUtf8 { name: String },
}

fn join_lines(errors: &[EntryError]) -> String {
    let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

/// `error` as an [`io::Error`], for what can not fail any other way
pub(crate) fn io_error(error: OpenError) -> io::Error {
    match error {
        OpenError::Io(error) => error,
        error => io::Error::other(error),
    }
}
