//! Names as a frontend's text shows them, and reading them back, see [`shown_name`] and
//! [`Koil::read_shown`]

use crate::location::resolve;
use crate::{Entry, Koil, in_drives, on_disk, with_slashes};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

/// What a space that a line of text would lose is shown as
const SPACE: char = '\u{2423}';
/// What else a line of text can not have is shown as, as `to_string_lossy` shows what is not
/// Unicode
const OTHER: char = char::REPLACEMENT_CHARACTER;

/// Whether `c` stands for another character in a name that is shown
fn stands_in(c: char) -> bool {
    matches!(c, SPACE | OTHER)
}

/// What `c` is shown as, if a line of text can not have it, wherever it is in a name: it ends
/// the line, also for Qt, which keeps the line and paragraph separators and U+FDD0 and U+FDD1
/// for itself and makes a no-break space a space
fn stand_in(c: char) -> Option<char> {
    match c {
        '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{fdd0}' | '\u{fdd1}' => Some(OTHER),
        '\u{a0}' => Some(SPACE),
        _ => None,
    }
}

/// Whether the name `part` is shown as it is
fn is_plain(part: &str) -> bool {
    !part.starts_with(char::is_whitespace)
        && !part.ends_with(char::is_whitespace)
        && !part.contains(|c| stand_in(c).is_some())
}

/// The name `part` (one part of a path) as it is shown, with as many characters: see
/// [`shown_name`]
fn shown_part(part: &str) -> Cow<'_, str> {
    if is_plain(part) {
        return Cow::Borrowed(part);
    }
    // the spaces at its edges, which who reads a line takes off
    let start = part.len() - part.trim_start().len();
    let end = part.trim_end().len();
    let shown = part.char_indices().map(|(i, c)| match stand_in(c) {
        Some(shown) => shown,
        None if c.is_whitespace() && (i < start || i >= end) => SPACE,
        None => c,
    });
    Cow::Owned(shown.collect())
}

/// `path` (a name, or any path) as a frontend shows it on a line of text, which can not have
/// every name as it is: with `/` (see [`with_slashes`]), and in each part, `␣` for a no-break
/// space and for a space at its edges, and `�` for a line break and for what is not Unicode.
///
/// [`Koil::read_shown`] reads an entry's name back, and [`Koil::read_location`] a dir's.
pub fn shown_name(path: &Path) -> String {
    let path = with_slashes(path);
    let path = path.to_string_lossy();
    match path.split('/').all(is_plain) {
        true => path.into_owned(),
        false => path
            .split('/')
            .map(shown_part)
            .collect::<Vec<_>>()
            .join("/"),
    }
}

/// The name that `part` is, written from how the name `real` is shown: `real` if it was not
/// changed, or else with the characters of `real` that its stand-ins are of, so `a␣b` with
/// a no-break space keeps it as `a␣c`
/// `None` if it is what it says
fn read_part(part: &str, real: &OsStr) -> Option<OsString> {
    let Some(name) = real.to_str() else {
        // as it is shown, or it is another name, as what is not Unicode has no characters
        return (part == shown_part(&real.to_string_lossy())).then(|| real.to_owned());
    };
    if is_plain(name) || !part.contains(stands_in) {
        return None;
    }
    let shown = shown_part(name);
    // each stand-in that is shown, with what it is of
    let of: Vec<(char, char)> = (shown.chars().zip(name.chars()))
        .filter(|(shown, _)| stands_in(*shown))
        .collect();
    let left = part.chars().filter(|c| stands_in(*c));
    if left.eq(of.iter().map(|(shown, _)| *shown)) {
        let mut of = of.into_iter();
        let read = part.chars().map(|c| match stands_in(c) {
            true => of.next().map_or(c, |(_, real)| real),
            false => c,
        });
        return Some(read.collect::<String>().into());
    }
    // some are gone, or there are more: those before and after what changed
    let same = |a: &mut dyn Iterator<Item = char>, b: &mut dyn Iterator<Item = char>| {
        a.zip(b).take_while(|(a, b)| a == b).count()
    };
    let (len, before) = (part.chars().count(), shown.chars().count());
    let start = same(&mut part.chars(), &mut shown.chars());
    let end = same(&mut part.chars().rev(), &mut shown.chars().rev());
    let end = end.min(len - start).min(before - start);
    let read = (name.chars().take(start))
        .chain(part.chars().skip(start).take(len - start - end))
        .chain(name.chars().skip(before - end));
    Some(read.collect::<String>().into())
}

impl Koil {
    /// `entry` as a frontend reads it back from a listing it showed as text, with its names as
    /// [`shown_name`] gives them: each part of its name that shows the part of its ID's path in
    /// the same place from the end is that part, so a line user did not change is not read as
    /// a rename (`a�` is the `a\xff` or the `a\n` it shows), nor one moved elsewhere (`dir/a�`).
    ///
    /// Where user changed the part, what is left of the characters it could not show stays.
    pub fn read_shown(&self, mut entry: Entry) -> Entry {
        let Some(path) = entry.id.and_then(|id| self.path_of(id)) else {
            return entry;
        };
        let plain = |part: Component| part.as_os_str().to_str().is_some_and(is_plain);
        let count = entry.name.components().count();
        // almost every path
        if path.components().rev().take(count).all(plain) {
            return entry;
        }
        let mut parts: Vec<Cow<OsStr>> = (entry.name.components())
            .map(|c| Cow::Borrowed(c.as_os_str()))
            .collect();
        for (part, real) in parts.iter_mut().rev().zip(path.components().rev()) {
            let read = (part.to_str()).and_then(|part| read_part(part, real.as_os_str()));
            if let Some(read) = read {
                *part = Cow::Owned(read);
            }
        }
        entry.name = parts.iter().collect();
        entry
    }

    /// What is on disk at `path` (relative to [`Koil::current_dir`]), written as
    /// [`shown_name`] shows it: where a part has a stand-in and nothing has that name, what
    /// is shown so in the dir it is in (what is open, or else the first by name).
    ///
    /// `None` if there is nothing, or `path` has no stand-in, so it is what it says.
    pub fn path_shown(&self, path: &Path) -> Option<PathBuf> {
        if !path.to_str()?.contains(stands_in) {
            return None;
        }
        let path = self.joined(path);
        if in_drives(&path) {
            return None;
        }
        let mut found = PathBuf::new();
        for part in path.components() {
            let next = found.join(part);
            let name = part.as_os_str().to_str()?;
            if !name.contains(stands_in) || on_disk(&next) {
                found = next;
                continue;
            }
            let names = resolve(&found).ok()?.read_dir().ok()?;
            let shown = names
                .flatten()
                .map(|item| item.file_name())
                .filter(|real| shown_part(&real.to_string_lossy()) == name);
            let real = shown.min_by_key(|real| {
                let open = self.current_dir.starts_with(found.join(real));
                (!open, real.clone())
            })?;
            found.push(real);
        }
        on_disk(&found).then_some(found)
    }
}
