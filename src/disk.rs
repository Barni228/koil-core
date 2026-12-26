//! What is at a path on disk. While many are asked about at once, and nothing changes them, each
//! is asked once, and a dir many of them are in is read instead (see [`once`]): asking takes some
//! 30 us a path on Windows, and longer on a share, where a dir gives all that is in it with their
//! kinds in 1 us each. An update of a dir with 8,000 changes asked the disk 40,000 times

use crate::drives::in_drives;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// How many paths in one dir are asked about before it is read, as it can have far more in it
const MANY: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    Link,
    /// A file, or what is none of these
    Other,
}

impl From<fs::FileType> for Kind {
    fn from(kind: fs::FileType) -> Kind {
        match kind {
            _ if kind.is_dir() => Kind::Dir,
            _ if kind.is_symlink() => Kind::Link,
            _ => Kind::Other,
        }
    }
}

/// What [`once`] knows of the disk
#[derive(Default)]
struct Seen {
    /// What is at each path, `None` if nothing is
    at: HashMap<PathBuf, Option<Kind>>,
    /// How many paths in each dir were asked about
    asked: HashMap<PathBuf, usize>,
}

/// `path` for the system to read as it is written: on Windows, which takes a dot or a space off the
/// end of a name, and some names for devices, one that it would read as another path starts with
/// `\\?\` (`x.`, which is `x` otherwise, or `aux`)
/// Every path that koil gives the system goes through it, but those in a dir that is open, which
/// starts with that already if it has to (see [`resolve`](crate::location::resolve))
pub(crate) fn real(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    if !crate::recycle::reads_as_written(path) {
        return Cow::Owned(crate::recycle::as_written(path));
    }
    Cow::Borrowed(path)
}

thread_local! {
    static SEEN: RefCell<Option<Seen>> = const { RefCell::new(None) };
}

/// Runs `run`, in which each path is asked about once (by this module's functions, on this
/// thread): it must not change the disk, nor wait for something to
pub(crate) fn once<T>(run: impl FnOnce() -> T) -> T {
    /// Forgets it all again, also if `run` panics
    struct Forget;
    impl Drop for Forget {
        fn drop(&mut self) {
            SEEN.set(None);
        }
    }
    // in another one already, which goes on
    if SEEN.with_borrow(Option::is_some) {
        return run();
    }
    SEEN.set(Some(Seen::default()));
    let _forget = Forget;
    run()
}

/// Whether something is at `path`, even a broken link, as a link is not followed
/// Nothing is in the drives, which Windows would read on its current drive (see [`in_drives`])
pub(crate) fn on_disk(path: &Path) -> bool {
    !in_drives(path) && kind_at(path).is_some()
}

/// [`Path::is_dir`]: also a link to one
pub(crate) fn is_dir(path: &Path) -> bool {
    match kind_at(path) {
        Some(Kind::Link) => real(path).is_dir(),
        kind => kind == Some(Kind::Dir),
    }
}

/// Whether a dir itself is at `path`, not a link to one
pub(crate) fn is_dir_itself(path: &Path) -> bool {
    kind_at(path) == Some(Kind::Dir)
}

fn kind_at(path: &Path) -> Option<Kind> {
    let ask = || Some(real(path).symlink_metadata().ok()?.file_type().into());
    SEEN.with_borrow_mut(|seen| {
        let Some(seen) = seen else {
            return ask();
        };
        if let Some(&kind) = seen.at.get(path) {
            return kind;
        }
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            let asked = seen.asked.entry(dir.to_path_buf()).or_default();
            *asked += 1;
            if *asked == MANY {
                // what is not in it as it is written is asked about still: the disk may take it
                // for one that is (in another case)
                let items = fs::read_dir(real(dir)).into_iter().flatten().flatten();
                let kinds = items.filter_map(|item| {
                    let kind = item.file_type().ok()?;
                    Some((dir.join(item.file_name()), Some(kind.into())))
                });
                seen.at.extend(kinds);
                if let Some(&kind) = seen.at.get(path) {
                    return kind;
                }
            }
        }
        let kind = ask();
        seen.at.insert(path.to_path_buf(), kind);
        kind
    })
}
