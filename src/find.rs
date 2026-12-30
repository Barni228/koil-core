//! Finding files and dirs by words in their paths, see [`Pattern::Find`](crate::Pattern::Find)

use crate::location::escape_special;
use crate::spelling::composed;
use std::borrow::Cow;
use std::ops::Range;
use std::path::Path;

/// The words of a [`Pattern::Find`](crate::Pattern::Find), as they are read
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Find {
    /// What to find, in order
    words: Vec<Word>,
    /// What to leave out, with what is in it: names, not parts of them
    without: Vec<Word>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Word {
    /// Its text between its `*`, so a word without one is a single piece
    /// A word with a `*` is a whole name
    pieces: Vec<String>,
    /// It starts with a `/`, so a name starts with it
    starts: bool,
    /// It ends with a `/`, so it is in the name of a dir
    dirs_only: bool,
}

impl Word {
    fn has_wildcard(&self) -> bool {
        self.pieces.len() > 1
    }

    /// The name to leave out `name`, where a `*` is any text, and a `/` after it makes it only
    /// a dir's, `None` if it is empty
    fn name(name: &str) -> Option<Word> {
        let text = composed(name.trim_matches('/'));
        (!text.is_empty()).then(|| Word {
            pieces: text.split('*').map(str::to_string).collect(),
            starts: false,
            dirs_only: name.ends_with('/'),
        })
    }

    fn ignores_case(&self) -> bool {
        self.pieces
            .iter()
            .all(|piece| piece.to_lowercase() == *piece)
    }

    /// A regex of its text, see [`Find::regex`]
    /// In one that does not ignore case (`strict`), as another word has an uppercase letter, it
    /// still does if it has none
    fn regex(&self, strict: bool) -> String {
        let pieces: Vec<String> = (self.pieces.iter()).map(|p| escape_regex(p)).collect();
        let mut text = pieces.join(",*");
        // `src/*` is what is in `src`, not the dir itself, whose path ends with a `/`
        if text.ends_with("/,*") {
            text.pop();
            text.push('+');
        }
        match strict && self.ignores_case() {
            true => format!("(?i:{text})"),
            false => text,
        }
    }

    /// Whether only a hidden name can start with it, as it starts with a `.`
    fn is_hidden(&self) -> bool {
        self.pieces[0].starts_with('.')
    }
}

/// `text` as a regex that matches it, as it can be written in a location, where a quote would
/// quote what comes after it, unless it is escaped, which it can not be on Windows (`\` is a
/// separator there), so there it is written by its number
fn escape_regex(text: &str) -> String {
    let (single, double) = match cfg!(windows) {
        true => (r"\x27", r"\x22"),
        false => (r"\'", r#"\""#),
    };
    let text = escape_special(text, true);
    text.replace('\'', single).replace('"', double)
}

/// The names in `names` (see [`Settings::find_skip`](crate::Settings::find_skip)) as words to
/// leave out
fn skip_words(names: &[String]) -> impl Iterator<Item = Word> {
    names.iter().filter_map(|name| Word::name(name))
}

impl Find {
    /// The words in `text`: split at spaces, where `"` quotes (to the end, if it is not closed
    /// yet), so a space, `-`, `*` or `/` in it is only that
    pub(crate) fn read(text: &str) -> Find {
        let mut find = Find::default();
        let text = composed(text);
        let mut chars = text.chars().peekable();
        while chars.peek().is_some() {
            if chars.next_if(|c| c.is_whitespace()).is_some() {
                continue;
            }
            let without = chars.next_if_eq(&'-').is_some();
            let mut pieces = vec![String::new()];
            let mut quoted = false;
            let mut dirs_only = false;
            while let Some(c) = chars.next_if(|c| quoted || !c.is_whitespace()) {
                dirs_only = c == '/' && !quoted;
                match c {
                    '"' => quoted = !quoted,
                    '*' if !quoted => pieces.push(String::new()),
                    c => pieces.last_mut().unwrap().push(c),
                }
            }
            if dirs_only {
                let last = pieces.last_mut().unwrap();
                last.truncate(last.trim_end_matches('/').len());
            }
            let starts = pieces[0].starts_with('/');
            pieces[0] = pieces[0].trim_start_matches('/').to_string();
            // like a `-` whose name is not written yet
            if pieces == [""] {
                continue;
            }
            let word = Word {
                pieces,
                starts,
                dirs_only,
            };
            match without {
                true => find.without.push(word),
                false => find.words.push(word),
            }
        }
        find
    }

    /// Leaves out `names` too (see [`Settings::find_skip`](crate::Settings::find_skip)), but
    /// those that are one of its words, which say to look there
    pub(crate) fn skipping(mut self, names: &[String]) -> Find {
        // nothing is found yet
        if self.words.is_empty() && self.without.is_empty() {
            return self;
        }
        let lower =
            |word: &Word| -> Vec<String> { word.pieces.iter().map(|p| p.to_lowercase()).collect() };
        let names: Vec<Word> = skip_words(names)
            .filter(|name| !self.words.iter().any(|word| lower(word) == lower(name)))
            .filter(|name| !self.without.contains(name))
            .collect();
        self.without.extend(names);
        self
    }

    /// Whether it leaves out every name of `names` (see [`Find::skipping`], which leaves out
    /// only those that are not one of its words)
    pub(crate) fn skips_all(&self, names: &[String]) -> bool {
        skip_words(names).all(|name| self.without.contains(&name))
    }

    /// The regex of every path, but what is in a name of `names` (see [`Find::skipping`]):
    /// what words can find there, whatever they are, but a word that is one of those names
    pub(crate) fn skip_regex(names: &[String]) -> String {
        let find = Find {
            words: Vec::new(),
            without: skip_words(names).collect(),
        };
        match find.without.is_empty() {
            true => ".*".to_string(),
            false => find.regex(),
        }
    }

    /// The regex that matches what it finds, see [`Pattern::to_regex`](crate::Pattern::to_regex)
    /// The last word is in the name, the ones before it anywhere before it, in order, and a
    /// word with a `*` is the whole name, whatever is around it
    pub(crate) fn regex(&self) -> String {
        if self.words.is_empty() && self.without.is_empty() {
            return "(?!)".to_string();
        }
        let words = self.words.iter().chain(&self.without);
        let strict = !words.clone().all(Word::ignores_case);
        let text = |word: &Word| word.regex(strict);
        let mut regex = String::new();
        for (dirs_only, end) in [(false, "(/|$)"), (true, "/")] {
            let names: Vec<String> = (self.without.iter())
                .filter(|word| word.dirs_only == dirs_only)
                .map(text)
                .collect();
            match names.as_slice() {
                [] => {}
                [name] => regex += &format!("(?!(.*/)?{name}{end})"),
                names => regex += &format!("(?!(.*/)?({}){end})", names.join("|")),
            }
        }
        let Some((last, before)) = self.words.split_last() else {
            return regex + ".*";
        };
        for word in before.iter().filter(|word| word.has_wildcard()) {
            let end = if word.dirs_only { "/" } else { "/?" };
            regex += &format!("(?=(.*/)?{}{end}$)", text(word));
        }
        let mut plain = String::new();
        let words = (self.words.iter()).filter(|word| !word.has_wildcard());
        for word in words {
            plain += match (word.starts, plain.is_empty() || plain.ends_with(",*/")) {
                (false, _) => ".*",
                (true, true) => "(.*/)?",
                (true, false) => ".*/",
            };
            plain += &text(word);
            if word.dirs_only && word != last {
                plain += ",*/";
            }
        }
        let end = if last.dirs_only { "/" } else { "/?" };
        match last.has_wildcard() {
            false => regex += &format!("{plain},*{end}"),
            true => {
                if !plain.is_empty() {
                    regex += &format!("(?={plain})");
                }
                regex += &format!("(.*/)?{}{end}", text(last));
            }
        }
        regex
    }

    /// A glob of the hidden paths it finds even while hidden entries are not shown, which a
    /// word that starts with a `.` can only be about (`.gitignore`, `.config nvim`), as a part
    /// of a glob that starts with one is; `None` if there is no such word
    /// Some of those words, in order, can each be a hidden name of a path (`.config .env`)
    pub(crate) fn hidden_glob(&self) -> Option<String> {
        // each more doubles the globs, and `Dots` reads only so many
        const MOST: usize = 4;
        let last = self.words.len().checked_sub(1)?;
        let hidden = (self.words.iter().enumerate()).filter(|(_, word)| word.is_hidden());
        // the dirs before a word, and the names in them that the words so far are
        let mut before = vec![String::new()];
        let mut globs = Vec::new();
        for (i, word) in hidden.take(MOST) {
            let pieces: Vec<String> = (word.pieces.iter())
                .map(|piece| escape_special(piece, false))
                .collect();
            let mut name = pieces.join("*");
            if !word.has_wildcard() {
                name.push('*');
            }
            for dirs in before.clone() {
                // a dir, and the words after it can be in what is inside it
                globs.push(match i < last {
                    true => format!("{dirs}{name}/**"),
                    false => format!("{dirs}{name}/"),
                });
                globs.push(format!("{dirs}{name}"));
                before.push(format!("{dirs}{name}/**/"));
            }
        }
        (!globs.is_empty()).then(|| format!("**/{{{}}}", globs.join(",")))
    }

    /// The parts of `path` (relative to the dir it searches, as listed, with `/`) that its words
    /// are, to show them, as byte ranges, in order and apart: each word's every match, also
    /// where another word is the one that found it, as a search shows them all. The text
    /// between a word's `*` is in the last name only; a word that starts with a `/` starts a
    /// name. Case is ignored as the word ignores it, and an accent is with its letter, however
    /// it is written
    pub(crate) fn marks(&self, path: &str) -> Vec<Range<usize>> {
        let chars = composed_chars(path);
        let at = |i: usize| chars.get(i).map_or(path.len(), |&(at, _)| at);
        // where the last name starts, as chars
        let name = (chars.iter().rposition(|&(_, c)| c == '/'))
            .filter(|&i| i + 1 < chars.len())
            .or_else(|| {
                let end = chars.len().checked_sub(1)?;
                chars[..end].iter().rposition(|&(_, c)| c == '/')
            })
            .map_or(0, |i| i + 1);
        let mut marks: Vec<Range<usize>> = Vec::new();
        for word in &self.words {
            let any_case = word.ignores_case();
            let fold = |c: char| match any_case {
                true => c.to_lowercase().next().unwrap_or(c),
                false => c,
            };
            let text: Vec<char> = chars.iter().map(|&(_, c)| fold(c)).collect();
            let from = if word.has_wildcard() { name } else { 0 };
            for piece in word.pieces.iter().filter(|piece| !piece.is_empty()) {
                let piece: Vec<char> = piece.chars().map(fold).collect();
                let starts_name = |i: usize| i == 0 || chars[i - 1].1 == '/';
                for i in from..(text.len() + 1).saturating_sub(piece.len()) {
                    let mark = at(i)..at(i + piece.len());
                    let is_word = text[i..i + piece.len()] == piece[..];
                    if is_word && (!word.starts || starts_name(i)) && !mark.is_empty() {
                        marks.push(mark);
                    }
                }
            }
        }
        marks.sort_by_key(|mark| mark.start);
        let mut merged: Vec<Range<usize>> = Vec::new();
        for mark in marks {
            match merged.last_mut() {
                Some(last) if mark.start < last.end => last.end = last.end.max(mark.end),
                _ => merged.push(mark),
            }
        }
        merged
    }

    /// How well it finds `path` (relative to the dir it searches), the best first
    /// Without a word that is a part of a name (`*.rs`), all are the same, as no name has more
    /// of it than another
    /// It is asked of every path found, which can be 200,000 for the first letter, so it makes
    /// nothing new for one, as each name and word copied took longer than the walk
    pub(crate) fn rank(&self, path: &Path) -> Rank {
        let mut parts = path.iter();
        let Some(name) = parts.next_back() else {
            return Rank::default();
        };
        let name = name.to_string_lossy();
        let name = composed(&name);
        let dirs = parts;
        // of the words without a `*`, the last one's and the others' added up
        let (mut last, mut others) = (None, 0);
        for word in self.words.iter().filter(|word| !word.has_wildcard()) {
            // of `src/lib`, `lib` is in the name
            let text = word.pieces[0].rsplit('/').next().unwrap_or_default();
            let in_dirs = || {
                (dirs.clone())
                    .filter_map(|dir| rank_in(&composed(&dir.to_string_lossy()), text))
                    .min()
            };
            let rank =
                rank_in(&name, text).unwrap_or_else(|| INSIDE + 1 + in_dirs().unwrap_or(INSIDE));
            others += last.replace(rank).unwrap_or(0);
        }
        match last {
            None => Rank::default(),
            Some(last) => Rank {
                last,
                others,
                depth: dirs.count(),
                length: name.chars().count(),
            },
        }
    }
}

/// The characters of `path` as [`composed`] has them, and where each is in it, in bytes: a letter
/// and its accents are where the letter starts (what they make more than one of, where they end)
fn composed_chars(path: &str) -> Vec<(usize, char)> {
    if let Cow::Borrowed(_) = composed(path) {
        return path.char_indices().collect();
    }
    let mut chars = Vec::new();
    let mut start = 0;
    while start < path.len() {
        // what makes one with what is before it is in it
        let ends = path[start..].char_indices().skip(1).map(|(i, _)| start + i);
        let end = (ends.chain([path.len()])).find(|&end| {
            let (part, rest) = (&path[start..end], &path[end..]);
            rest.chars().next().is_none_or(|next| {
                let apart = format!("{}{next}", composed(part));
                composed(&format!("{part}{next}")) == apart
            })
        });
        let end = end.unwrap_or(path.len());
        for (i, c) in composed(&path[start..end]).chars().enumerate() {
            chars.push((if i == 0 { start } else { end }, c));
        }
        start = end;
    }
    chars
}

/// How well a [`Find`] finds a path, the best is the least
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rank {
    /// Of its last word, see [`rank_in`], or after all of those, where it is in the dirs the
    /// path is in
    last: usize,
    /// Of its other words, added up
    others: usize,
    /// How many dirs it is in
    depth: usize,
    /// How long its name is
    length: usize,
}

/// The last of what [`rank_in`] gives
const INSIDE: usize = 4;

/// How `name` has `word`, ignoring case: 0 if it is the name, 1 the name without its extension,
/// 2 a whole word in it, 3 the start of one, or else [`INSIDE`], `None` if it does not have it
/// A word also starts at an uppercase letter after a lowercase one (`ListView`)
fn rank_in(name: &str, word: &str) -> Option<usize> {
    match name.is_ascii() && word.is_ascii() {
        true => rank_in_ascii(name.as_bytes(), word.as_bytes()),
        false => rank_in_chars(name, word),
    }
}

/// [`rank_in`] of an ASCII `name` and `word`, as almost every one is, which it compares as
/// bytes, as it is asked of every path found
fn rank_in_ascii(name: &[u8], word: &[u8]) -> Option<usize> {
    if word.is_empty() {
        return Some(INSIDE);
    }
    let edge = |at: usize| match (at.checked_sub(1).and_then(|i| name.get(i)), name.get(at)) {
        (Some(before), Some(after)) => {
            !before.is_ascii_alphanumeric()
                || !after.is_ascii_alphanumeric()
                || before.is_ascii_lowercase() && after.is_ascii_uppercase()
        }
        _ => true,
    };
    (name.windows(word.len()).enumerate())
        .filter(|(_, part)| part.eq_ignore_ascii_case(word))
        .map(|(start, _)| {
            let end = start + word.len();
            match (start, name.get(end)) {
                (0, None) => 0,
                (0, Some(b'.')) => 1,
                _ if edge(start) && edge(end) => 2,
                _ if edge(start) => 3,
                _ => INSIDE,
            }
        })
        .min()
}

/// [`rank_in`] of any `name` and `word`, by characters
fn rank_in_chars(name: &str, word: &str) -> Option<usize> {
    let name: Vec<char> = name.chars().collect();
    let lower = |c: &char| c.to_lowercase().next().unwrap_or(*c);
    let folded: Vec<char> = name.iter().map(lower).collect();
    let word: Vec<char> = word.chars().map(|c| lower(&c)).collect();
    if word.is_empty() {
        return Some(INSIDE);
    }
    // whether a word of the name ends, or another starts, before its character `at`
    let edge = |at: usize| match (at.checked_sub(1).and_then(|i| name.get(i)), name.get(at)) {
        (Some(before), Some(after)) => {
            !before.is_alphanumeric()
                || !after.is_alphanumeric()
                || before.is_lowercase() && after.is_uppercase()
        }
        _ => true,
    };
    (folded.windows(word.len()).enumerate())
        .filter(|(_, part)| *part == word)
        .map(|(start, _)| {
            let end = start + word.len();
            match (start, name.get(end)) {
                (0, None) => 0,
                (0, Some('.')) => 1,
                _ if edge(start) && edge(end) => 2,
                _ if edge(start) => 3,
                _ => INSIDE,
            }
        })
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Comparing bytes ranks an ASCII name as comparing characters does
    #[test]
    fn rank_in_ascii_as_chars() {
        let names = [
            "bob", "Bob.txt", "bobcat", "a_bob", "ListView", "listview", "xBOBx", "BOBcat",
            "my-bob-2", "BoB", ".bob", "bob.", "abobab", "", "b", "x9bob9", "aBob",
        ];
        let words = [
            "bob",
            "BOB",
            "view",
            "b",
            "",
            "bob.txt",
            "x",
            "9bob",
            "longer than it",
        ];
        for name in names {
            for word in words {
                let (bytes, chars) = (rank_in(name, word), rank_in_chars(name, word));
                assert_eq!(bytes, chars, "{word:?} in {name:?}");
            }
        }
    }
}
