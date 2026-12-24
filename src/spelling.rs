//! Paths that are one on disk though they are written differently: in another case where the
//! filesystem ignores it (macOS' default, Windows), or with an accent written as one character
//! or as two (macOS). What is on disk tells itself (see [`crate::apply::same_entry`]), and this
//! tells for paths that are not there yet, or not anymore

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// How a filesystem tells names apart
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Rule {
    /// As they are written
    Exact,
    /// But an accent is one however it is written, as `é` or as `e` and the accent
    Accents,
    /// Nor by their case
    Case,
}

/// Compares paths as their filesystems do, asked for each dir once, so one is made for each
/// thing done with many paths, and not kept: what is mounted can change
#[derive(Default)]
pub(crate) struct Spelling {
    rules: RefCell<HashMap<PathBuf, Rule>>,
}

impl Spelling {
    /// `path` as every path that is the same on disk is written, to compare it with others, or to
    /// look it up (what is inside a dir starts with its key)
    /// As it is for a relative path, which nothing on disk is asked about
    pub(crate) fn key<'a>(&self, path: &'a Path) -> Cow<'a, Path> {
        // what is not Unicode is compared as it is
        let Some(text) = path.to_str() else {
            return Cow::Borrowed(path);
        };
        match self.rule(path) {
            Rule::Exact => Cow::Borrowed(path),
            Rule::Accents if text.is_ascii() => Cow::Borrowed(path),
            Rule::Accents => Cow::Owned(decomposed(text).into_owned().into()),
            Rule::Case if text.is_ascii() => match text.bytes().any(|b| b.is_ascii_uppercase()) {
                true => Cow::Owned(text.to_ascii_lowercase().into()),
                false => Cow::Borrowed(path),
            },
            // each character by itself: `str::to_lowercase` writes a `Σ` at a word's end as `ς`
            Rule::Case => {
                let text = decomposed(text);
                let lowercase = (text.chars().flat_map(char::to_lowercase))
                    .map(|c| if c == 'ς' { 'σ' } else { c });
                Cow::Owned(lowercase.collect::<String>().into())
            }
        }
    }

    /// Whether `a` and `b` are one path on disk
    pub(crate) fn same(&self, a: &Path, b: &Path) -> bool {
        a == b || self.key(a) == self.key(b)
    }

    /// [`crate::rebase`], where `path` may write `from` in another way
    pub(crate) fn rebase(&self, path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
        if !self.key(path).starts_with(self.key(from)) {
            return None;
        }
        // `join` with nothing would add a separator at the end
        let rest = path.components().skip(from.components().count());
        Some(to.components().chain(rest).collect())
    }

    /// `path`, which is inside `root`, with each dir between them as it is written on disk, or
    /// else as `made` gives the paths that are not there yet by their keys, so a path written in a
    /// dir starts with the dir's own (not a file's, which has to go away for the dir)
    pub(crate) fn in_dirs_as_written(
        &self,
        path: &Path,
        root: &Path,
        made: impl Fn(&Path) -> Option<PathBuf>,
    ) -> PathBuf {
        let Ok(rest) = path.strip_prefix(root) else {
            return path.to_path_buf();
        };
        if rest.components().count() < 2 || self.rule(path) == Rule::Exact {
            return path.to_path_buf();
        }
        let mut written = root.to_path_buf();
        let mut parts = rest.components().peekable();
        while let Some(part) = parts.next() {
            let next = written.join(part);
            written = match parts.peek() {
                None => next,
                Some(_) if next.is_dir() => self.name_on_disk(&written, &next).unwrap_or(next),
                Some(_) => made(&self.key(&next)).unwrap_or(next),
            };
        }
        written
    }

    /// `path`, which is in `dir`, with its name as `dir` has it
    fn name_on_disk(&self, dir: &Path, path: &Path) -> Option<PathBuf> {
        let mut found = None;
        for item in fs::read_dir(dir).ok()?.flatten() {
            let item = item.path();
            if item == path {
                return Some(item);
            }
            if found.is_none() && self.same(&item, path) {
                found = Some(item);
            }
        }
        found
    }

    /// How names are told apart where `path` is
    fn rule(&self, path: &Path) -> Rule {
        if cfg!(not(any(target_os = "macos", windows))) || !path.is_absolute() {
            return Rule::Exact;
        }
        let Some(dir) = path.parent() else {
            return Rule::Exact;
        };
        if let Some(&rule) = self.rules.borrow().get(dir) {
            return rule;
        }
        // a dir that is not there yet is like the one it will be in
        let rule = match dir.is_dir() {
            true => rule_in(dir),
            false => self.rule(dir),
        };
        self.rules.borrow_mut().insert(dir.to_path_buf(), rule);
        rule
    }
}

/// How the filesystem of `dir`, which is there, tells names apart
#[cfg(target_os = "macos")]
fn rule_in(dir: &Path) -> Rule {
    use std::os::unix::ffi::OsStrExt;
    let Ok(dir) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return Rule::Exact;
    };
    // SAFETY: `dir` ends with a 0
    match unsafe { libc::pathconf(dir.as_ptr(), libc::_PC_CASE_SENSITIVE) } {
        0 => Rule::Case,
        1 => Rule::Accents,
        // it does not say
        _ => Rule::Exact,
    }
}

/// Windows ignores case but in a dir that is set not to, which is only told by its files (see
/// [`crate::apply::same_entry`])
#[cfg(windows)]
fn rule_in(_dir: &Path) -> Rule {
    Rule::Case
}

#[cfg(not(any(target_os = "macos", windows)))]
fn rule_in(_dir: &Path) -> Rule {
    Rule::Exact
}

/// `text` with each accent in one character with its letter, as a keyboard types it (NFC)
/// What user looks for and the names it is looked for in are matched so, as macOS' apps write a
/// name with them apart (NFD), which looks the same; a frontend that matches names itself can too
pub fn composed(text: &str) -> Cow<'_, str> {
    // most names are, and nothing is made for them
    match text.is_ascii() || unicode_normalization::is_nfc(text) {
        true => Cow::Borrowed(text),
        false => Cow::Owned(text.nfc().collect()),
    }
}

/// `text` with each accent apart from its letter, where that is the same name
#[cfg(target_os = "macos")]
fn decomposed(text: &str) -> Cow<'_, str> {
    use objc2_foundation::NSString;
    let decomposed = NSString::from_str(text).decomposedStringWithCanonicalMapping();
    Cow::Owned(decomposed.to_string())
}

#[cfg(not(target_os = "macos"))]
fn decomposed(text: &str) -> Cow<'_, str> {
    Cow::Borrowed(text)
}
