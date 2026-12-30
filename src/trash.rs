//! Moving paths to the system trash, and restoring them from it

use crate::{on_disk, shown};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) use platform::Contents;

/// Whether [`restore`] makes the dirs the item was in, if they are gone
/// The freedesktop trash does, but on macOS and Windows restoring there fails
pub(crate) const RESTORE_MAKES_PARENTS: bool = cfg!(all(unix, not(target_os = "macos")));

/// A path that was moved to the trash, and can be restored with [`restore`]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Trashed {
    /// Where it was before it was trashed
    #[serde(with = "crate::serde_path")]
    pub original: PathBuf,
    /// Where to find it in the trash
    /// On macOS and the web it is the path inside the trash, on other systems it is
    /// `trash::TrashItem::id`
    #[serde(with = "crate::serde_path")]
    id: PathBuf,
    /// What tells it apart from what is trashed later at `id`, which is free again once the
    /// trash is emptied (see `platform::Stamp`), so that is never restored in its place
    /// `None` if it can not be told (a trash that keeps no times), then whatever is at `id` is
    /// taken for it
    stamp: Option<platform::Stamp>,
}

/// Whether what is at `path` can be moved to the trash: not where its volume has none, like a
/// network share (SMB, on macOS and Windows) or, on Windows, a removable drive, nor what its
/// trash does not take. [`trash`](fn@trash) refuses it, and koil deletes it for good only where
/// user says so (the `for_good` of [`Koil::apply_only`](crate::Koil::apply_only) and the undos).
///
/// A path that is not there yet is told by the closest dir it would be in.
/// macOS asks `NSFileManager` for the trash of its volume, which makes it if nothing was
/// trashed there yet. On Windows only a fixed drive has a recycle bin, which user can turn off,
/// and it takes nothing larger than it may hold, no path of 260 characters or more, and no name
/// that only a `\\?\` path can have (`x.`, `aux`), so for a dir each file in it is asked its
/// size (see `recycle.rs`). The freedesktop trash (Linux) has one on every volume, or fails to
/// trash without deleting anything, and so does the web's.
pub fn has_trash(path: &Path) -> bool {
    #[cfg(test)]
    if no_trash_here(path) {
        return false;
    }
    platform::has_trash(path)
}

/// The dirs the tests pretend have no trash (see [`pretend_no_trash`])
#[cfg(test)]
static NO_TRASH: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Have [`has_trash`] say there is no trash in `dir`, as on a network share, for the tests
#[cfg(test)]
pub(crate) fn pretend_no_trash(dir: &Path) {
    NO_TRASH.lock().unwrap().push(dir.to_path_buf());
}

#[cfg(test)]
fn no_trash_here(path: &Path) -> bool {
    (NO_TRASH.lock().unwrap().iter()).any(|dir| path.starts_with(dir))
}

/// What [`trash`] fails with where there is no trash (see [`has_trash`])
pub(crate) fn no_trash(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("`{}` can't go to the trash", shown(path)),
    )
}

/// The closest of `path` and the dirs it is in that is there, which tells where it would be
pub(crate) fn closest_there(path: &Path) -> &Path {
    (path.ancestors())
        .find(|p| !p.as_os_str().is_empty() && on_disk(p))
        .unwrap_or(path)
}

/// Move `path` to the trash.
///
/// Refused where there is none, before anything is tried, and what else can not go there (see
/// [`has_trash`]) by the system.
pub fn trash(path: &Path) -> io::Result<Trashed> {
    #[cfg(test)]
    if no_trash_here(path) {
        return Err(no_trash(path));
    }
    if !platform::has_bin(path) {
        return Err(no_trash(path));
    }
    let (id, stamp) = platform::trash(path)?;
    Ok(Trashed {
        original: path.to_path_buf(),
        id,
        stamp,
    })
}

/// Move `trashed` back to where it was, never overwrites an existing path
pub fn restore(trashed: &Trashed) -> io::Result<()> {
    if on_disk(&trashed.original) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("`{}` already exists", shown(&trashed.original)),
        ));
    }
    platform::restore(trashed)
}

fn not_in_trash(trashed: &Trashed) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("`{}` is no longer in the trash", shown(&trashed.original)),
    )
}

// `trash` can only restore on Windows and Linux, and does not tell where it put the item on macOS,
// so on macOS it is trashed with `NSFileManager`, which returns the path inside the trash
#[cfg(target_os = "macos")]
mod platform {
    use super::{Trashed, not_in_trash};
    use crate::on_disk;
    use crate::sync::FileKey;
    use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL};
    use std::io;
    use std::path::{Path, PathBuf};

    /// The key of the item in the trash (see [`FileKey`]), which moving it there keeps: a
    /// file trashed later with the same name, once the trash is emptied, has another (its
    /// device is not compared, as it is only the disk's until it is ejected)
    pub(crate) type Stamp = FileKey;

    /// Whether the volume of `path` has a trash: `NSFileManager` finds the one for it, or
    /// says the feature is not supported (an SMB share has none, nor a disk that can only be
    /// read)
    /// It is asked to make it (`create`), as trashing there would: on a disk nothing was
    /// trashed on yet (a new one), it says the same as for a share otherwise, and what could be
    /// trashed was deleted for good. On a share that makes nothing
    /// Asked of the closest dir, as it makes no trash for a file. Its URL ends with a `/`, as a
    /// share's mount point without it is taken for a file in the dir it is in, on another volume
    pub fn has_trash(path: &Path) -> bool {
        let is_dir = |p: &&Path| p.symlink_metadata().is_ok_and(|m| m.is_dir());
        let dir = path.ancestors().find(is_dir).unwrap_or(path);
        let Some(url) = NSURL::from_directory_path(dir) else {
            return true;
        };
        NSFileManager::defaultManager()
            .URLForDirectory_inDomain_appropriateForURL_create_error(
                NSSearchPathDirectory::TrashDirectory,
                NSSearchPathDomainMask::UserDomainMask,
                Some(&url),
                true,
            )
            .is_ok()
    }

    pub(super) use has_trash as has_bin;

    pub fn trash(path: &Path) -> io::Result<(PathBuf, Option<Stamp>)> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid path");
        let url = NSURL::from_file_path(path).ok_or_else(invalid)?;
        // macOS now and then can't find the trash for a moment while something else is trashed
        // too (`dirNFErr`), and it works right after: once more, if nothing was moved
        let in_trash = trash_url(&url).or_else(|err| match on_disk(path) {
            true => trash_url(&url),
            false => Err(err),
        })?;
        let stamp = FileKey::at(&in_trash);
        Ok((in_trash, stamp))
    }

    /// Moves what is at `url` to the trash, and gives its path there
    fn trash_url(url: &NSURL) -> io::Result<PathBuf> {
        let mut in_trash = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(url, Some(&mut in_trash))
            .map_err(|err| io::Error::other(err.localizedDescription().to_string()))?;
        in_trash
            .and_then(|url| url.to_file_path())
            .ok_or_else(|| io::Error::other("The trash didn't say where it put the item"))
    }

    pub fn restore(trashed: &Trashed) -> io::Result<()> {
        if !in_trash(trashed) {
            return Err(not_in_trash(trashed));
        }
        crate::apply::rename_to_free(&trashed.id, &trashed.original)
    }

    /// Whether what was trashed is at its path in the trash still, and not something trashed
    /// there later
    fn in_trash(trashed: &Trashed) -> bool {
        match trashed.stamp {
            Some(stamp) => FileKey::at(&trashed.id).is_some_and(|key| key.same_on_disk(stamp)),
            None => on_disk(&trashed.id),
        }
    }

    /// Tells whether items are still in the trash, so [`restore`] can bring them back
    /// Made with `default`, as on other systems, so not a unit struct
    #[derive(Default)]
    pub struct Contents {}

    impl Contents {
        pub fn has(&self, trashed: &Trashed) -> bool {
            in_trash(trashed)
        }
    }
}

// The web (Emscripten) has a home dir, where `trash` keeps the freedesktop trash, but `trash`
// can not find the mount points there, and fails to trash, list or restore anything without
// them, so there koil keeps that trash itself (see `home`)
#[cfg(target_os = "emscripten")]
mod platform {
    use super::{Trashed, home, not_in_trash};
    use std::io;
    use std::path::{Path, PathBuf};

    pub(crate) use home::Stamp;

    /// Every path has the home trash, which takes what goes there across file systems
    pub fn has_trash(_path: &Path) -> bool {
        true
    }

    pub(super) use has_trash as has_bin;

    pub fn trash(path: &Path) -> io::Result<(PathBuf, Option<Stamp>)> {
        let (id, stamp) = home::trash(&home::dir()?, path)?;
        Ok((id, Some(stamp)))
    }

    pub fn restore(trashed: &Trashed) -> io::Result<()> {
        if !in_trash(trashed) {
            return Err(not_in_trash(trashed));
        }
        home::put_back(&trashed.id, &trashed.original)
    }

    fn in_trash(trashed: &Trashed) -> bool {
        home::has(&trashed.id, trashed.stamp.as_deref())
    }

    /// Tells whether items are still in the trash, so [`restore`] can bring them back
    /// Made with `default`, as on other systems, so not a unit struct
    #[derive(Default)]
    pub struct Contents {}

    impl Contents {
        pub fn has(&self, trashed: &Trashed) -> bool {
            in_trash(trashed)
        }
    }
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android"),
        not(target_os = "emscripten")
    )
))]
mod platform {
    use super::{Trashed, no_trash, not_in_trash};
    use crate::apply::retry;
    use crate::on_disk;
    use std::cell::OnceCell;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;
    use std::{fs, io};
    use trash::TrashItem;
    use trash::os_limited::list;

    /// When the item was trashed ([`TrashItem::time_deleted`]): one trashed later at its `id`
    /// (the freedesktop trash names its info file after the item) was trashed at another time
    pub(crate) type Stamp = i64;

    #[cfg(windows)]
    use crate::recycle;
    #[cfg(windows)]
    pub(super) use crate::recycle::{has_bin, takes as has_trash};

    /// The freedesktop trash has one on every volume (the home trash, or one at its top
    /// dir), and fails without deleting anything where it can not make it
    #[cfg(not(windows))]
    pub fn has_trash(_path: &Path) -> bool {
        true
    }
    #[cfg(not(windows))]
    pub(super) use has_trash as has_bin;

    pub fn trash(path: &Path) -> io::Result<(PathBuf, Option<Stamp>)> {
        // before it is trashed, while its parent can still be canonicalized the same way
        let parent = canonical_parent(path)?;
        let numbers = file_numbers(path).ok();
        let start = SystemTime::now();
        // while it is still there, as what was refused moved nothing
        retry(|| trash::delete(path), |err| refused(err) && on_disk(path)).map_err(|err| {
            match not_taken(&err) {
                true => no_trash(path),
                false => said(path, err),
            }
        })?;
        // the item that came from `path` and is the file that was there, as the trash gives
        // those trashed within a second the same time; or the newest, if that can't be told
        // (a trash on another disk, which it was copied to)
        #[cfg(windows)]
        if let Some(record) = recycle::just_trashed(path, &parent, start, |id| {
            numbers.is_some() && file_numbers(id).ok() == numbers
        }) {
            return Ok((record.id, Some(record.time)));
        }
        let items = list().map_err(io::Error::other)?;
        items
            .into_iter()
            .filter(|item| {
                Some(item.name.as_os_str()) == path.file_name()
                    && trashed_since(item, start)
                    && fs::canonicalize(&item.original_parent).is_ok_and(|p| p == parent)
            })
            .max_by_key(|item| {
                let is_it = numbers.is_some() && file_numbers(&in_trash(item)).ok() == numbers;
                (is_it, item.time_deleted)
            })
            .map(|item| (PathBuf::from(&item.id), stamp(&item)))
            .ok_or_else(|| io::Error::other("Can't find the trashed item in the trash"))
    }

    #[cfg(windows)]
    pub fn restore(trashed: &Trashed) -> io::Result<()> {
        if !Contents::default().has(trashed) {
            return Err(not_in_trash(trashed));
        }
        retry(
            || recycle::put_back(&trashed.id, &trashed.original),
            crate::apply::in_use,
        )
    }

    #[cfg(not(windows))]
    pub fn restore(trashed: &Trashed) -> io::Result<()> {
        let items = list().map_err(io::Error::other)?;
        let item: TrashItem = items
            .into_iter()
            .find(|item| item.id == trashed.id.as_os_str() && same(stamp(item), trashed))
            .ok_or_else(|| not_in_trash(trashed))?;
        // what is at its path then is never overwritten: `restore_all` fails on it
        trash::os_limited::restore_all([item]).map_err(io::Error::other)
    }

    /// Whether `item` was trashed after `start`, or that can't be told: what was there before
    /// is never what was just trashed, which undoing would then bring back in its place
    /// Only on Windows, as the freedesktop trash keeps the local time, which can be ambiguous
    fn trashed_since(item: &TrashItem, start: SystemTime) -> bool {
        let start = start.duration_since(SystemTime::UNIX_EPOCH);
        // in whole seconds, and what sets it may have another clock (a disk's, to 2 s)
        cfg!(not(windows))
            || start.map_or(true, |start| {
                item.time_deleted + 2 >= start.as_secs() as i64
            })
    }

    /// Where `item` itself is in the trash: at its ID on Windows, while the freedesktop
    /// trash's is its info file (`info/<its name>.trashinfo`), and it is in `files`
    fn in_trash(item: &TrashItem) -> PathBuf {
        let id = Path::new(&item.id);
        if cfg!(windows) {
            return id.to_path_buf();
        }
        let trash = id.parent().and_then(Path::parent).unwrap_or(Path::new(""));
        trash.join("files").join(id.file_stem().unwrap_or_default())
    }

    /// The numbers that tell what is at `path` (a link itself) apart from any other file as
    /// long as it is there, which moving it on its disk keeps: its device and inode
    #[cfg(not(windows))]
    fn file_numbers(path: &Path) -> io::Result<(u64, u64)> {
        crate::apply::file_id(path)
    }

    /// Its volume's serial and its file index; not a [`FileId`](crate::apply::FileId), which
    /// keeps the file open, while it is to be trashed
    #[cfg(windows)]
    fn file_numbers(path: &Path) -> io::Result<(u64, u64)> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let file = crate::apply::open_itself(path)?;
        // SAFETY: all zeros is a valid `BY_HANDLE_FILE_INFORMATION` (numbers)
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open while `file` is
        match unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok((
                u64::from(info.dwVolumeSerialNumber),
                u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
            )),
        }
    }

    /// Whether Windows' shell says the recycle bin does not take what it was given, which stays
    /// where it is (see `recycle.rs`, which tells most of it before)
    #[cfg(windows)]
    fn not_taken(err: &trash::Error) -> bool {
        const NOT_TAKEN: [u32; 5] = [
            0x8027_0036, // COPYENGINE_E_RECYCLE_FORCE_NUKE: the bin is turned off
            0x8027_0037, // COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
            0x8027_0038, // COPYENGINE_E_RECYCLE_PATH_TOO_LONG
            0x8027_003A, // COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
            0x8007_007B, // ERROR_INVALID_NAME: `trash` does not give the shell such a path
        ];
        matches!(err, trash::Error::Os { code, .. } if NOT_TAKEN.contains(&(*code as u32)))
    }

    /// Why the shell did not trash what is at `path`, without its codes
    #[cfg(windows)]
    fn said(path: &Path, err: trash::Error) -> io::Error {
        if refused(&err) {
            return crate::apply::is_in_use(path);
        }
        match err {
            trash::Error::Os { description, .. } | trash::Error::Unknown { description } => {
                io::Error::other(description.replace("windows error: ", ""))
            }
            err => io::Error::other(err),
        }
    }

    #[cfg(not(windows))]
    fn said(_: &Path, err: trash::Error) -> io::Error {
        io::Error::other(err)
    }

    /// The freedesktop trash takes anything (see [`has_trash`])
    #[cfg(not(windows))]
    fn not_taken(_: &trash::Error) -> bool {
        false
    }

    /// Whether Windows' shell refused to trash or restore something for now, as another
    /// program has it, or something in it, open (see [`retry`]): the copy engine's errors for
    /// that, and Windows' own, or one only said to be aborted
    #[cfg(windows)]
    fn refused(err: &trash::Error) -> bool {
        const IN_USE: [u32; 7] = [
            0x8007_0005, // E_ACCESSDENIED
            0x8007_0020, // ERROR_SHARING_VIOLATION
            0x8007_0021, // ERROR_LOCK_VIOLATION
            0x8027_0021, // COPYENGINE_E_ACCESS_DENIED_SRC
            0x8027_0022, // COPYENGINE_E_ACCESS_DENIED_DEST
            0x8027_0027, // COPYENGINE_E_SHARING_VIOLATION_SRC
            0x8027_0028, // COPYENGINE_E_SHARING_VIOLATION_DEST
        ];
        match err {
            trash::Error::Unknown { .. } => true,
            trash::Error::Os { code, .. } => IN_USE.contains(&(*code as u32)),
            _ => false,
        }
    }

    /// Nothing refuses that way on the freedesktop trash (see [`retry`])
    #[cfg(not(windows))]
    fn refused(_: &trash::Error) -> bool {
        false
    }

    /// The stamp of `item`, `None` if the trash does not say when it was trashed
    fn stamp(item: &TrashItem) -> Option<Stamp> {
        (item.time_deleted >= 0).then_some(item.time_deleted)
    }

    /// Whether an item in the trash at the `id` of `trashed`, with `stamp`, is what was trashed
    fn same(stamp: Option<Stamp>, trashed: &Trashed) -> bool {
        trashed.stamp.is_none() || stamp == trashed.stamp
    }

    /// Tells whether items are still in the trash, so [`restore`] can bring them back
    /// The trash is listed once, on the first item asked about whose record can not be read
    /// (only Windows' is, see [`recycle::Record`])
    #[derive(Default)]
    pub struct Contents {
        /// The items' stamps by their IDs, `None` if it can not be listed, then every item
        /// counts as there
        ids: OnceCell<Option<HashMap<OsString, Option<Stamp>>>>,
    }

    impl Contents {
        pub fn has(&self, trashed: &Trashed) -> bool {
            #[cfg(windows)]
            if let Some(record) = recycle::Record::of(&trashed.id) {
                return same(Some(record.time), trashed);
            }
            if cfg!(windows) && !on_disk(&trashed.id) {
                return false;
            }
            let ids = self.ids.get_or_init(|| {
                let items = list().ok()?;
                Some(
                    items
                        .iter()
                        .map(|item| (item.id.clone(), stamp(item)))
                        .collect(),
                )
            });
            ids.as_ref().is_none_or(|ids| {
                (ids.get(trashed.id.as_os_str())).is_some_and(|&stamp| same(stamp, trashed))
            })
        }
    }

    fn canonical_parent(path: &Path) -> io::Result<PathBuf> {
        match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => fs::canonicalize(p),
            _ => std::env::current_dir(),
        }
    }
}

/// The freedesktop home trash, as koil keeps it on the web (see `platform` there):
/// `$XDG_DATA_HOME/Trash`, by default `~/.local/share/Trash`, with the items in its `files`,
/// and an info file for each in its `info` (`<its name>.trashinfo`), which says where it came
/// from and when it was trashed. Making the info file takes the name, so an item gets the first
/// one free: its own, then `name.2`, `name.3`…, as `trash` gives on Linux
/// Built everywhere, so it keeps compiling and is tested, but only the web uses it, so it takes
/// an item's path in the trash and its stamp, not a [`Trashed`], whose stamp is another elsewhere
#[cfg_attr(not(target_os = "emscripten"), allow(dead_code))]
pub(crate) mod home {
    use crate::apply::{inside, into_itself, rename};
    use crate::{Progress, on_disk, shown};
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};
    use std::{env, fs, io};

    /// When the item was trashed, as its info file's `DeletionDate` says (see [`date`]): an
    /// item trashed at the same path after the trash was emptied has another
    pub(crate) type Stamp = String;

    /// The home trash: `$XDG_DATA_HOME/Trash`, else `$HOME/.local/share/Trash`
    pub fn dir() -> io::Result<PathBuf> {
        let var = |name| (env::var_os(name).map(PathBuf::from)).filter(|path| path.is_absolute());
        let data =
            var("XDG_DATA_HOME").or_else(|| var("HOME").map(|home| home.join(".local/share")));
        (data.map(|data| data.join("Trash"))).ok_or_else(|| {
            io::Error::other("Neither XDG_DATA_HOME nor HOME says where the trash is")
        })
    }

    /// Move `path` into the trash at `dir`, which is made if it is not there
    /// Returns where it is in the trash, and its stamp
    pub fn trash(dir: &Path, path: &Path) -> io::Result<(PathBuf, Stamp)> {
        let path = std::path::absolute(path)?;
        let Some(name) = path.file_name() else {
            let why = format!("`{}` has no name to trash it by", shown(&path));
            return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        };
        let files = dir.join("files");
        // a dir the trash is in: the web's home dir is a file system of its own, and a dir moved
        // to it from outside is copied, which would copy it into itself
        if inside(&path, &files.join(name)) {
            return Err(into_itself(&path, &files));
        }
        fs::create_dir_all(&files)?;
        fs::create_dir_all(dir.join("info"))?;
        let date = date(SystemTime::now());
        let info = format!(
            "[Trash Info]\nPath={}\nDeletionDate={date}\n",
            uri_path(&path)
        );
        let mut count = 0;
        loop {
            count += 1;
            let mut in_trash = name.to_owned();
            if count > 1 {
                in_trash.push(format!(".{count}"));
            }
            let id = files.join(&in_trash);
            let info_file = info_file(&id);
            let mut file = match fs::File::create_new(&info_file) {
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                file => file?,
            };
            // before it moves, so nothing is in the trash without saying where it came from;
            // `rename` copies it, if it is on another file system, and never overwrites
            match (file.write_all(info.as_bytes()))
                .and_then(|()| rename(&path, &id, &Progress::default()))
            {
                Ok(()) => return Ok((id, date)),
                Err(err) => {
                    let _ = fs::remove_file(&info_file);
                    // something is in `files` at that name, without an info file
                    if err.kind() != io::ErrorKind::AlreadyExists {
                        return Err(err);
                    }
                }
            }
        }
    }

    /// Move the item at `id` in the trash back to `original`, making the dirs it was in if
    /// they are gone, as the freedesktop trash does (see [`super::RESTORE_MAKES_PARENTS`]); never
    /// overwrites what is there
    pub fn put_back(id: &Path, original: &Path) -> io::Result<()> {
        if let Some(parent) = original.parent() {
            fs::create_dir_all(parent)?;
        }
        rename(id, original, &Progress::default())?;
        // it is back, and an info file left behind would only keep its name taken
        let _ = fs::remove_file(info_file(id));
        Ok(())
    }

    /// Whether the item at `id` is still in the trash, and not one trashed at its path later:
    /// its info file has `stamp`, if one is given
    pub fn has(id: &Path, stamp: Option<&str>) -> bool {
        on_disk(id) && stamp.is_none_or(|stamp| deletion_date(id).as_deref() == Some(stamp))
    }

    /// The `DeletionDate` of the item at `id` in the trash, from its info file
    fn deletion_date(id: &Path) -> Option<String> {
        let info = fs::read_to_string(info_file(id)).ok()?;
        let date = info
            .lines()
            .find_map(|line| line.strip_prefix("DeletionDate="))?;
        Some(date.trim().to_string())
    }

    /// The info file of the item at `id`, in the trash's `files`
    fn info_file(id: &Path) -> PathBuf {
        let trash = id.parent().and_then(Path::parent).unwrap_or(Path::new(""));
        let mut name = id.file_name().unwrap_or_default().to_owned();
        name.push(".trashinfo");
        trash.join("info").join(name)
    }

    /// `time` as an info file's `DeletionDate` has it (`2026-12-29T19:24:55`), to the second
    /// That is in local time, but the web has no time zones, so it is in UTC
    pub fn date(time: SystemTime) -> String {
        let seconds = (time.duration_since(UNIX_EPOCH)).map_or(0, |since| since.as_secs());
        let (mut day, second) = (seconds / 86_400, seconds % 86_400);
        let mut year = 1970;
        let is_leap = |year: u64| {
            year.is_multiple_of(4) && !year.is_multiple_of(100) || year.is_multiple_of(400)
        };
        while day >= 365 + u64::from(is_leap(year)) {
            day -= 365 + u64::from(is_leap(year));
            year += 1;
        }
        let february = 28 + u64::from(is_leap(year));
        let mut month = 1;
        for days in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30] {
            if day < days {
                break;
            }
            day -= days;
            month += 1;
        }
        let (hour, minute, second) = (second / 3600, second / 60 % 60, second % 60);
        let day = day + 1;
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
    }

    /// `path` as an info file's `Path` has it: escaped as in a URI, every byte but an ASCII
    /// letter or digit and `/-._~` as `%` and its hex
    fn uri_path(path: &Path) -> String {
        let mut uri = String::new();
        for &byte in path.as_os_str().as_encoded_bytes() {
            match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                    uri.push(char::from(byte))
                }
                _ => {
                    let _ = write!(uri, "%{byte:02X}");
                }
            }
        }
        uri
    }
}
