//! The patterns a listing can show (see [`Pattern`]), and walking the open dir to find what
//! they match

use crate::drives::{is_drive_root, is_drives};
use crate::find::Find;
use crate::spelling::composed;
use crate::sync::Seen;
use crate::{GlobError, Koil, OpenError, OverLimit, Settings, SortBy, is_hidden};
use fancy_regex::{Absent, Assertion, Expr, LookAround, Regex, RegexBuilder};
use globset::GlobBuilder;
use ignore::{DirEntry, WalkBuilder, WalkState};
use regex_automata::dfa::{Automaton, StartKind, dense};
use regex_automata::{Anchored, Input};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// How much opening a pattern can read, so one that matches too much (like `.*` in a home dir)
/// stops early, instead of reading every path, and the listing stays short enough to edit.
///
/// A plain dir has no limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    /// How many paths a pattern can match
    pub matches: usize,
    /// How many paths can be read to find them (dirs that nothing inside can match are skipped)
    pub searched: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            matches: 10_000,
            // a home dir can have a few hundred thousand, which take about a second to read
            searched: 1_000_000,
        }
    }
}

impl Limits {
    /// Fail if `pattern` went over a limit, with `matches` paths found in `searched` ones
    fn check(&self, pattern: &Pattern, matches: usize, searched: usize) -> Result<(), OverLimit> {
        let pattern = || pattern.as_str().to_string();
        if matches > self.matches {
            return Err(OverLimit::Matches {
                pattern: pattern(),
                limit: self.matches,
            });
        }
        if searched > self.searched {
            return Err(OverLimit::Searched {
                pattern: pattern(),
                limit: self.searched,
            });
        }
        Ok(())
    }
}

/// A pattern of the paths to show, relative to [`Koil::current_dir`].
///
/// It shows every file and dir that matches it, a dir is matched with a `/` after its path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pattern {
    /// Like `**/*.rs`, where `*` never matches `/`, and `\*` is a `*` (also on Windows, where
    /// a pattern's parts are split only at `/`).
    /// Case is ignored unless it has an uppercase letter, like vim's `smartcase`: `*readme*`
    /// matches `README.md`, and `*README*` does not match `readme.md`.
    Glob(String),
    /// Like `src/.*\.rs`, which must match the whole path.
    /// `,` means any character except `/` (like `.`, but within one dir), and `\,` is a `,`.
    /// It can look around and back, like `,*(?<!\.min)\.js` or `(,+)-\1` (see `fancy-regex`).
    /// Case is ignored as for a glob, unless it says itself (`(?-i)`, `(?i)`); the letters of
    /// an escape (`\S`, `\p{Lu}`) and of a group's name are not uppercase ones.
    Regex(String),
    /// Words to find files and dirs by, like `koil list -target` (see [`Koil::find`]).
    /// The last word is in the name, the others before it, in the name or in the dirs it is
    /// in. A word with a `*` is the whole name (`*.rs`), one that ends with a `/` is in the
    /// name of a dir, and one that starts with a `/` starts a name. A word after a `-` is a
    /// whole name to leave out, with what is in it. A `"` quotes, so `"my file"` is one word,
    /// and `"-x"` is not left out.
    /// Case is ignored as for a glob. A hidden entry that a word starting with a `.` finds
    /// (`.gitignore`) is shown even while hidden entries are not. The best are first, see
    /// [`SortBy::Match`](crate::SortBy::Match).
    Find(String),
}

impl Pattern {
    /// The pattern, as it was written
    pub fn as_str(&self) -> &str {
        match self {
            Pattern::Glob(p) | Pattern::Regex(p) | Pattern::Find(p) => p,
        }
    }

    /// The regex that matches what its words find, without what is in the names in `skip` (see
    /// [`Settings::find_skip`]), `None` for another kind.
    ///
    /// A frontend can write it in a location in place of them, for what words can not say.
    pub fn to_regex(&self, skip: &[String]) -> Option<String> {
        self.find().map(|find| find.skipping(skip).regex())
    }

    /// The parts of `path` (relative to the dir, as listed, with `/`) that its words are, as
    /// byte ranges, in order and apart, for a frontend to show them, as a search shows what it
    /// matches: every match of each word. None but for words to find
    pub fn marks(&self, path: &str) -> Vec<std::ops::Range<usize>> {
        self.find().map_or_else(Vec::new, |find| find.marks(path))
    }

    /// Its words, `None` for another kind
    pub(crate) fn find(&self) -> Option<Find> {
        match self {
            Pattern::Find(words) => Some(Find::read(words)),
            _ => None,
        }
    }

    /// What matches its paths, where words do not find the names in `skip` (see
    /// [`Settings::find_skip`])
    pub(crate) fn matcher(&self, skip: &[String]) -> Result<Matcher, OpenError> {
        match self {
            Pattern::Glob(glob) => {
                let invalid = |source| OpenError::InvalidGlob {
                    glob: glob.clone(),
                    source,
                };
                if let Some(name) = posix_class(glob) {
                    return Err(invalid(GlobError::PosixClass(name)));
                }
                let (rest, dirs_only) = split_slash(glob);
                Ok(Matcher::Glob {
                    glob: glob_regex(&composed(rest))
                        .map_err(|source| invalid(GlobError::Syntax(source.into())))?,
                    dirs_only,
                    any_case: ignores_case(glob),
                })
            }
            Pattern::Regex(regex) => {
                let invalid = |source: fancy_regex::Error| OpenError::InvalidRegex {
                    regex: regex.clone(),
                    source: source.into(),
                };
                // checked as it was written first, so errors point at what user wrote
                Regex::new(regex).map_err(invalid)?;
                // a name can have a line break, which `.` is too then, as in a glob
                let flags = if regex_ignores_case(regex) {
                    "(?is)"
                } else {
                    "(?s)"
                };
                // the whole path must match
                let whole = format!("{flags}^(?:{})$", expand_commas(&composed(regex)));
                RegexMatcher::new(&whole)
                    .map(|regex| Matcher::Regex(regex.into()))
                    .map_err(invalid)
            }
            Pattern::Find(words) => {
                Pattern::Regex(Find::read(words).skipping(skip).regex()).matcher(&[])
            }
        }
    }
}

/// Paths read from disk, with what is at each (`None` if it can not be read), see
/// [`Koil::walk`]
pub(crate) type Walked = Vec<(PathBuf, Option<Seen>)>;

/// Which paths a listing shows
#[derive(Clone)]
pub(crate) struct View {
    /// The open dir, or the base dir of the pattern
    pub(crate) base: PathBuf,
    pub(crate) matcher: Option<Matcher>,
}

impl View {
    /// Whether `path` is shown in the listing (not if its pattern takes too long to tell, see
    /// [`View::try_contains`])
    pub(crate) fn contains(&self, path: &Path, is_dir: bool) -> bool {
        self.try_contains(path, is_dir).unwrap_or(false)
    }

    /// Whether `path` is shown in the listing, or [`TooSlow`]
    pub(crate) fn try_contains(&self, path: &Path, is_dir: bool) -> Result<bool, TooSlow> {
        match &self.matcher {
            None if is_drives(&self.base) => Ok(is_drive_root(path)),
            None => Ok(path.parent() == Some(&self.base)),
            // not the base dir itself, whose path is empty, and a `/`, which `**/*` matches
            Some(matcher) => match path.strip_prefix(&self.base) {
                Ok(path) if !path.as_os_str().is_empty() => matcher.is_match(path, is_dir),
                _ => Ok(false),
            },
        }
    }
}

/// A regex gave up on a path, as it went back over it more than [`BACKTRACK_LIMIT`] times (see
/// [`OverLimit::Backtracking`])
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TooSlow;

/// A compiled [`Pattern`]
#[derive(Clone)]
pub(crate) enum Matcher {
    Glob {
        /// The glob without its trailing `/` (see [`glob_regex`])
        glob: Regex,
        /// Whether it had a trailing `/`, so it matches only dirs
        dirs_only: bool,
        /// See [`ignores_case`]
        any_case: bool,
    },
    Regex(Box<RegexMatcher>),
}

impl Matcher {
    /// Whether `path`, relative to the base dir, matches (see [`Matcher::text`])
    fn is_match(&self, path: &Path, is_dir: bool) -> Result<bool, TooSlow> {
        self.is_match_text(&match_text(path, is_dir))
    }

    /// Whether the path whose [`match_text`] is `text` matches
    pub(crate) fn is_match_text(&self, text: &str) -> Result<bool, TooSlow> {
        let text: Cow<str> = match self {
            Matcher::Glob { any_case: true, .. } => text.to_lowercase().into(),
            _ => text.into(),
        };
        match self {
            Matcher::Glob {
                glob,
                dirs_only: true,
                ..
            } => Ok((text.strip_suffix('/')).is_some_and(|t| is_glob_match(glob, t))),
            Matcher::Glob { glob, .. } => Ok(is_glob_match(glob, &text)),
            Matcher::Regex(regex) => regex.is_match(&text),
        }
    }

    /// The [`match_text`] of `path`, in lowercase if case is ignored
    fn text(&self, path: &Path, is_dir: bool) -> String {
        let text = match_text(path, is_dir);
        match self {
            Matcher::Glob { any_case: true, .. } => text.to_lowercase(),
            _ => text,
        }
    }

    /// A regex that matches the [`Matcher::text`] of all that [`Matcher::is_match`] does (and
    /// for a regex that looks around, more, see [`RegexMatcher::loose`]), as a DFA, `None` if
    /// it would be too big, or there is no such regex
    fn dfa(&self) -> Option<dense::DFA<Vec<u32>>> {
        let regex = match self {
            Matcher::Glob { glob, .. } => glob.as_str(),
            Matcher::Regex(regex) => regex.loose.as_deref()?,
        };
        let size = Some(DFA_SIZE_LIMIT);
        let config = dense::Config::new()
            .start_kind(StartKind::Anchored)
            .determinize_size_limit(size)
            .dfa_size_limit(size);
        dense::Builder::new().configure(config).build(regex).ok()
    }
}

/// How many bytes a pattern's DFA can take, a bigger one skips no dirs
const DFA_SIZE_LIMIT: usize = 1 << 20;

/// How many times a regex can go back over one path to try another way to match it, before it
/// gives up ([`TooSlow`]): only one that looks around or back goes back at all, and far less
/// than this, unless it can match the same text in very many ways, like `(a|aa)+(?<!a)`
pub(crate) const BACKTRACK_LIMIT: usize = 100_000;

/// A compiled [`Pattern::Regex`]
#[derive(Clone)]
pub(crate) struct RegexMatcher {
    /// What says whether a path matches: the regex as it was written (between `^` and `$`)
    /// One with nothing that the `regex` crate can not do is matched by it, in linear time
    exact: Regex,
    /// A regex for the `regex` crate that matches every path `exact` does: the same regex, or
    /// for one that looks around or back, one without that, which matches more (see
    /// [`Loosener`]). `None` if it has something that [`Loosener`] does not know
    /// It tells which dirs to skip ([`Prune`]), which only needs to never skip a match
    loose: Option<String>,
    /// `loose` compiled, if it matches more than `exact`: a path it does not match is not
    /// tried with `exact`, which is much slower when it has to go back
    filter: Option<Regex>,
    /// What the regex says at its start that a path does not start with, see [`ruled_out`]
    ruled_out: Option<Regex>,
}

impl RegexMatcher {
    /// `whole` is the regex that must match all of a path's text (see [`match_text`])
    fn new(whole: &str) -> Result<RegexMatcher, fancy_regex::Error> {
        let exact = RegexBuilder::new(whole)
            .backtrack_limit(BACKTRACK_LIMIT)
            .build()?;
        let tree = Expr::parse_tree(whole)?;
        let mut loosener = Loosener::new(&tree.expr);
        let loose = loosener.loosen(&tree.expr, false).map(|expr| {
            let mut loose = String::new();
            expr.to_str(&mut loose, 0);
            loose
        });
        let looser = loosener.looser;
        let filter = (loose.as_deref())
            .filter(|_| looser)
            .and_then(|loose| Regex::new(loose).ok());
        Ok(RegexMatcher {
            // without a regex to tell the dirs to skip, they are all entered
            loose: loose.filter(|_| !looser || filter.is_some()),
            exact,
            filter,
            ruled_out: ruled_out(&tree.expr),
        })
    }

    fn is_match(&self, text: &str) -> Result<bool, TooSlow> {
        if let Some(filter) = &self.filter
            && !filter.is_match(text).unwrap_or(true)
        {
            return Ok(false);
        }
        self.exact.is_match(text).map_err(|_| TooSlow)
    }
}

/// A regex of the texts that no match of `expr` starts with: what is in the `(?!...)` it starts
/// with, like `(.*/)?target/` in `(?!(.*/)?target/).*\.rs`. If a dir's text starts with one,
/// so does the text of everything inside it
/// That is only so if what comes after the text it matches does not matter, so one that looks
/// around, or has a `$` or a `\b`, is left out. `None` if there are none
fn ruled_out(expr: &Expr) -> Option<Regex> {
    /// Adds the ones `expr` starts with to `found`, and returns whether it takes no text, so
    /// what is after it is still at the start
    fn find(expr: &Expr, found: &mut Vec<String>) -> bool {
        match expr {
            Expr::Empty | Expr::Assertion(_) => true,
            Expr::LookAround(child, LookAround::LookAheadNeg) => {
                add(child, found);
                true
            }
            Expr::LookAround(..) => true,
            Expr::Group(child) => find(child, found),
            Expr::Concat(children) => children.iter().all(|child| find(child, found)),
            _ => false,
        }
    }
    /// Adds `expr`, or each option of it (`a|b`) that can be added, as a text that starts with
    /// any of them is ruled out
    fn add(expr: &Expr, found: &mut Vec<String>) {
        match expr {
            Expr::Group(child) => return add(child, found),
            Expr::Alt(options) => return options.iter().for_each(|option| add(option, found)),
            // `a(/|$)` is `a/` or `a$`, where only the first can be added
            Expr::Concat(children) if has_assertion(expr) => {
                if let Some((Expr::Group(last), before)) = children.split_last()
                    && let Expr::Alt(options) = &**last
                {
                    for option in options {
                        let children = before.iter().chain([option]).cloned().collect();
                        add(&Expr::Concat(children), found);
                    }
                }
                return;
            }
            _ => {}
        }
        let mut loosener = Loosener::new(expr);
        if !has_assertion(expr)
            && let Some(same) = loosener.loosen(expr, false)
            && !loosener.looser
        {
            let mut text = String::new();
            same.to_str(&mut text, 0);
            found.push(format!("(?:{text})"));
        }
    }
    fn has_assertion(expr: &Expr) -> bool {
        matches!(expr, Expr::Assertion(_)) || expr.children_iter().any(has_assertion)
    }
    let mut found = Vec::new();
    find(expr, &mut found);
    if found.is_empty() {
        return None;
    }
    Regex::new(&format!("^(?:{})", found.join("|"))).ok()
}

/// Makes a regex the `regex` crate can do (see [`Expr::to_str`]) that matches everything
/// another does, see [`Loosener::loosen`]
struct Loosener<'a> {
    /// What is in each group of the regex, `(...)`, in the order they open: `\1` is the
    /// first one
    groups: Vec<&'a Expr>,
    /// How many groups opened so far
    opened: usize,
    /// The groups that are open now, by their numbers (from 1)
    open: Vec<usize>,
    /// Whether something was taken out, so the regex made matches more
    looser: bool,
}

impl<'a> Loosener<'a> {
    fn new(expr: &'a Expr) -> Loosener<'a> {
        fn collect<'a>(expr: &'a Expr, groups: &mut Vec<&'a Expr>) {
            if let Expr::Group(child) = expr {
                groups.push(child);
            }
            for child in expr.children_iter() {
                collect(child, groups);
            }
        }
        let mut groups = Vec::new();
        collect(expr, &mut groups);
        Loosener {
            groups,
            opened: 0,
            open: Vec::new(),
            looser: false,
        }
    }

    /// A regex that matches everything `expr` does, `None` if `expr` has something that is
    /// not known here
    /// What the `regex` crate can not do is taken out, each in a way that can only match more
    /// ([`Loosener::looser`] is set then): a look around matches where it is not checked too,
    /// and a `\1` anything its group can
    /// `copy` if `expr` is read again for a `\1`, which leaves the `\1` in it out
    fn loosen(&mut self, expr: &Expr, copy: bool) -> Option<Expr> {
        // these stand alone when printed, also right before a `*`, unlike `Expr::Empty`
        let delegate = |inner: &str| Expr::Delegate {
            inner: inner.into(),
            casei: false,
        };
        let (nothing, anything) = ("(?:)", "(?s:.*)");
        Some(match expr {
            Expr::Empty | Expr::Any { .. } | Expr::Literal { .. } | Expr::Delegate { .. } => {
                expr.clone()
            }
            // the ones [`Expr::to_str`] prints
            Expr::Assertion(
                Assertion::StartText
                | Assertion::EndText
                | Assertion::StartLine { .. }
                | Assertion::StartLineOniguruma { .. }
                | Assertion::EndLine { .. }
                | Assertion::WordBoundary
                | Assertion::NotWordBoundary
                | Assertion::LeftWordBoundary
                | Assertion::RightWordBoundary
                | Assertion::LeftWordHalfBoundary
                | Assertion::RightWordHalfBoundary,
            ) => expr.clone(),
            Expr::Concat(children) => Expr::Concat(self.loosen_all(children, copy)?),
            Expr::Alt(children) => Expr::Alt(self.loosen_all(children, copy)?),
            Expr::Group(child) => {
                if !copy {
                    self.opened += 1;
                    self.open.push(self.opened);
                }
                let child = self.loosen(child, copy);
                if !copy {
                    self.open.pop();
                }
                Expr::Group(child?.into())
            }
            Expr::Repeat {
                child,
                lo,
                hi,
                greedy,
            } => Expr::Repeat {
                child: self.loosen(child, copy)?.into(),
                lo: *lo,
                hi: *hi,
                greedy: *greedy,
            },
            // `(?>a)` and `a++` match what `a` does, when they match
            Expr::AtomicGroup(child) => {
                self.looser = true;
                self.loosen(child, copy)?
            }
            // `(?(1)a|b)` matches what `a` or `b` does
            Expr::Conditional {
                condition,
                true_branch,
                false_branch,
            } => {
                self.looser = true;
                self.skip(condition, copy);
                Expr::Alt(vec![
                    self.loosen(true_branch, copy)?,
                    self.loosen(false_branch, copy)?,
                ])
            }
            // these take no text, and only say where there is no match
            Expr::LookAround(..)
            | Expr::KeepOut
            | Expr::ContinueFromPreviousMatchEnd
            | Expr::BackrefExistsCondition { .. }
            | Expr::BacktrackingControlVerb(_)
            | Expr::DefineGroup { .. }
            | Expr::Absent(Absent::Stopper(_) | Absent::Clear) => {
                self.looser = true;
                self.skip(expr, copy);
                delegate(nothing)
            }
            // the text of a group that closed, which is one that what is in it matches
            &Expr::Backref { group, casei }
                if !copy && group <= self.opened && !self.open.contains(&group) =>
            {
                self.looser = true;
                let inside = self.loosen(self.groups.get(group.checked_sub(1)?)?, true)?;
                let mut inner = String::new();
                // as one thing, like a group, also before a `*`
                inside.to_str(&mut inner, 3);
                Expr::Delegate { inner, casei }
            }
            // these take some text, which is not looked into here
            Expr::Backref { .. }
            | Expr::BackrefWithRelativeRecursionLevel { .. }
            | Expr::SubroutineCall(_)
            | Expr::Absent(Absent::Repeater(_) | Absent::Expression { .. }) => {
                self.looser = true;
                self.skip(expr, copy);
                delegate(anything)
            }
            _ => return None,
        })
    }

    fn loosen_all(&mut self, exprs: &[Expr], copy: bool) -> Option<Vec<Expr>> {
        exprs.iter().map(|e| self.loosen(e, copy)).collect()
    }

    /// Counts the groups in `expr`, which is left out
    fn skip(&mut self, expr: &Expr, copy: bool) {
        fn groups(expr: &Expr) -> usize {
            let own = matches!(expr, Expr::Group(_)) as usize;
            own + expr.children_iter().map(groups).sum::<usize>()
        }
        if !copy {
            self.opened += groups(expr);
        }
    }
}

/// The text a pattern is matched against: `path` (relative to the base dir) with a `/` between
/// its parts, and after it if it is a dir, and its accents as they are typed (see [`composed`],
/// which the pattern is too)
pub(crate) fn match_text(path: &Path, is_dir: bool) -> String {
    let parts: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    let mut text = parts.join("/");
    if is_dir {
        text.push('/');
    }
    if let Cow::Owned(composed) = composed(&text) {
        return composed;
    }
    text
}

/// `glob` without its trailing `/`, and whether it had one, which makes it match only dirs:
/// globset reads `**/` as `**`, so a trailing `/` is matched apart
fn split_slash(glob: &str) -> (&str, bool) {
    match glob.strip_suffix('/') {
        Some(rest) => (rest, true),
        None => (glob, false),
    }
}

/// Whether `glob` ignores case (see [`Pattern::Glob`]), so it is matched against text in
/// lowercase: globset's own way ignores it only for ASCII
fn ignores_case(glob: &str) -> bool {
    glob.to_lowercase() == glob
}

/// Whether `regex` ignores case (see [`Pattern::Regex`]), as a frontend's search does in text
fn regex_ignores_case(regex: &str) -> bool {
    /// What has letters that are not text to match: an escape, with what it takes (`\x4A`,
    /// `\p{Lu}`, `\k<Name>`), a group's name (`(?<Name>`), and a verb (`(*FAIL)`)
    static NOT_TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?s)\\(?:x\{[0-9a-fA-F]*\}?|x[0-9a-fA-F]{0,2}|[uU]\{?[0-9a-fA-F]*\}?",
            r"|[pP]\{[^}]*\}?|[pP].?|[kg]\{[^}]*\}?|[kg]<[^>]*>?|[kg]'[^']*'?|.)",
            r"|\(\?P?[<'][A-Za-z_]\w*[>']|\(\?P[=>]\w*|\(\*[A-Z_]+",
        ))
        .expect("it is valid")
    });
    ignores_case(&NOT_TEXT.replace_all(regex, ""))
}

/// The regex of `glob`, as koil reads globs, of characters: globset makes one of bytes, where a
/// `?` or a `[!a]` is a byte, so `caf?` would not match `café`
fn glob_regex(glob: &str) -> Result<Regex, globset::Error> {
    let bytes = GlobBuilder::new(glob)
        .literal_separator(true)
        // globset's default is off on Windows, where `\` is a separator, but patterns use
        // only `/`
        .backslash_escape(true)
        // `a{,.txt}` is `a` or `a.txt`, as a shell expands it
        .empty_alternates(true)
        .build()?;
    // in it, only what is not ASCII is written as its bytes (`\xc3\xa9`), after one another
    let mut regex = String::from("(?s)");
    let mut character = Vec::new();
    let mut rest = bytes.regex().strip_prefix("(?-u)").unwrap_or(bytes.regex());
    while let Some(c) = rest.chars().next() {
        let escaped = (rest.strip_prefix("\\x")).and_then(|hex| hex.get(..2));
        if let Some(byte) = escaped.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            character.push(byte);
            if let Ok(text) = std::str::from_utf8(&character) {
                regex += text;
                character.clear();
            }
            rest = &rest[4..];
            continue;
        }
        // what is escaped is one with its `\`, or a `\\x41` would be read as a byte
        let end = c.len_utf8() + (c == '\\') as usize;
        regex += &rest[..end];
        rest = &rest[end..];
    }
    // a glob that globset reads is always a regex
    Ok(Regex::new(&regex).expect("globset made it"))
}

/// Whether `text` is matched by the regex `glob` (see [`glob_regex`]), which never goes back over
/// it, so it is never too slow
fn is_glob_match(glob: &Regex, text: &str) -> bool {
    glob.is_match(text).unwrap_or(false)
}

/// A piece of a glob, as globset reads it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobPiece<'a> {
    /// A `[...]` class, with its brackets (a `\` in it is a plain character)
    Class(&'a str),
    /// `\` and the character it escapes
    Escaped(&'a str),
    /// `{`
    Open,
    /// `,`, which is a plain character outside `{...}`
    Comma,
    /// `}`
    Close,
    /// `/`
    Slash,
    /// Any other character
    Char(&'a str),
}

impl GlobPiece<'_> {
    fn text(&self) -> &str {
        match self {
            GlobPiece::Class(text) | GlobPiece::Escaped(text) | GlobPiece::Char(text) => text,
            GlobPiece::Open => "{",
            GlobPiece::Comma => ",",
            GlobPiece::Close => "}",
            GlobPiece::Slash => "/",
        }
    }
}

/// The pieces of `glob`, `None` if a class is never closed (which globset rejects)
fn glob_pieces(glob: &str) -> Option<Vec<GlobPiece<'_>>> {
    let mut pieces = Vec::new();
    let mut chars = glob.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '[' => {
                // `!` or `^` negates it, and a `]` first is in it
                chars.next_if(|&(_, c)| c == '!' || c == '^');
                chars.next_if(|&(_, c)| c == ']');
                chars.find(|&(_, c)| c == ']')?;
            }
            _ => {}
        }
        let end = chars.peek().map_or(glob.len(), |&(i, _)| i);
        let text = &glob[start..end];
        pieces.push(match c {
            '\\' => GlobPiece::Escaped(text),
            '[' => GlobPiece::Class(text),
            '{' => GlobPiece::Open,
            ',' => GlobPiece::Comma,
            '}' => GlobPiece::Close,
            '/' => GlobPiece::Slash,
            _ => GlobPiece::Char(text),
        });
    }
    Some(pieces)
}

/// The name of the first POSIX class in `glob`, like `digit` in `[[:digit:]]`, see
/// [`GlobError::PosixClass`]
fn posix_class(glob: &str) -> Option<String> {
    const NAMES: [&str; 12] = [
        "alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space",
        "upper", "xdigit",
    ];
    glob_pieces(glob)?.into_iter().find_map(|piece| {
        let GlobPiece::Class(class) = piece else {
            return None;
        };
        // globset ends the class at the `]` of its `:]`
        let inside = class.strip_suffix(":]")?;
        let name = &inside[inside.rfind("[:")? + 2..];
        NAMES.contains(&name).then(|| name.to_string())
    })
}

/// The most globs [`expand_braces`] makes, a glob with more does not show hidden entries
/// (see [`Dots`])
const MAX_EXPANDED: usize = 64;

/// The globs that the `{...}` in `pieces` stand for, as a shell expands them, each without
/// braces, `None` if they are more than [`MAX_EXPANDED`], or a brace is not closed
/// It reads from `at`, up to the `,` or `}` that ends it, if it is inside braces (not `top`)
fn expand_braces<'a>(
    pieces: &[GlobPiece<'a>],
    at: &mut usize,
    top: bool,
) -> Option<Vec<Vec<GlobPiece<'a>>>> {
    let mut globs = vec![Vec::new()];
    while let Some(&piece) = pieces.get(*at) {
        let options = match piece {
            GlobPiece::Comma | GlobPiece::Close if !top => return Some(globs),
            GlobPiece::Open => {
                *at += 1;
                let mut options = Vec::new();
                loop {
                    options.extend(expand_braces(pieces, at, false)?);
                    let end = *pieces.get(*at)?;
                    *at += 1;
                    if end == GlobPiece::Close {
                        break options;
                    }
                }
            }
            piece => {
                *at += 1;
                vec![vec![piece]]
            }
        };
        if globs.len() * options.len() > MAX_EXPANDED {
            return None;
        }
        globs = (globs.iter())
            .flat_map(|glob| {
                options
                    .iter()
                    .map(move |option| [glob.as_slice(), option].concat())
            })
            .collect();
    }
    Some(globs)
}

/// A glob as its parts between `/`, to match the names of a path one by one, where some names
/// can only be matched in some ways, see [`GlobParts::follow`]
struct GlobParts {
    /// The parts of each glob its `{...}` stand for (see [`expand_braces`])
    globs: Vec<Vec<GlobPart>>,
    /// Whether the glob ends with a `/`, so it matches only dirs (see [`split_slash`])
    dirs_only: bool,
    /// See [`ignores_case`]
    any_case: bool,
}

/// A part of a glob between `/`
enum GlobPart {
    /// `**`, any number of dirs that are not hidden
    Dirs,
    /// One name, and whether the part starts with a `.`, so it can match a hidden one
    Name(Regex, bool),
}

impl GlobParts {
    /// `None` if `glob` is not read here: its `{...}` stand for over [`MAX_EXPANDED`] globs,
    /// or a class has a `/` in it
    fn new(glob: &str) -> Option<GlobParts> {
        let glob = &*composed(glob);
        let (rest, dirs_only) = split_slash(glob);
        let pieces = glob_pieces(rest)?;
        let globs = (expand_braces(&pieces, &mut 0, true)?.iter())
            .map(|pieces| GlobParts::parts(pieces))
            .collect::<Option<_>>()?;
        Some(GlobParts {
            globs,
            dirs_only,
            any_case: ignores_case(glob),
        })
    }

    /// The parts of a glob without braces, `None` if a class has a `/` in it
    fn parts(pieces: &[GlobPiece]) -> Option<Vec<GlobPart>> {
        let mut parts = vec![String::new()];
        for piece in pieces {
            match piece {
                // an escaped `/` still only matches a `/`
                GlobPiece::Slash | GlobPiece::Escaped("\\/") => parts.push(String::new()),
                GlobPiece::Class(class) if class.contains('/') => return None,
                piece => parts.last_mut().unwrap().push_str(piece.text()),
            }
        }
        (parts.iter())
            .map(|part| match part.as_str() {
                "**" => Some(GlobPart::Dirs),
                part => {
                    let glob = glob_regex(part).ok()?;
                    Some(GlobPart::Name(
                        glob,
                        part.starts_with('.') || part.starts_with("\\."),
                    ))
                }
            })
            .collect()
    }

    /// Whether the glob matches `path` (relative to its base dir), and whether it can match
    /// something inside it, if it is a dir
    /// A hidden name is matched only by a part that starts with a `.`, and the name at `shut`
    /// (an index) by any part but a `**`
    fn follow(&self, path: &Path, is_dir: bool, shut: Option<usize>) -> (bool, bool) {
        let mut names: Vec<String> = (path.components())
            .map(|c| composed(&c.as_os_str().to_string_lossy()).into_owned())
            .collect();
        if self.any_case {
            names = names.iter().map(|name| name.to_lowercase()).collect();
        }
        let enters = is_dir
            && (self.globs.iter())
                .any(|parts| GlobParts::states(parts, &names, shut)[..parts.len()].contains(&true));
        // as for [`match_text`], a dir has a `/` after it, which a `*` matches with nothing
        if is_dir && !self.dirs_only {
            names.push(String::new());
        }
        let shows = (is_dir || !self.dirs_only)
            && (self.globs.iter()).any(|parts| GlobParts::states(parts, &names, shut)[parts.len()]);
        (shows, enters)
    }

    /// Which of `parts` can come next after `names` (`parts.len()` if they all matched), see
    /// [`GlobParts::follow`]
    fn states(parts: &[GlobPart], names: &[String], shut: Option<usize>) -> Vec<bool> {
        // a `**` can match no dirs, so the part after it can come next too
        let past_dirs = |states: &mut Vec<bool>| {
            for (i, part) in parts.iter().enumerate() {
                if states[i] && matches!(part, GlobPart::Dirs) {
                    states[i + 1] = true;
                }
            }
        };
        let mut states = vec![false; parts.len() + 1];
        states[0] = true;
        past_dirs(&mut states);
        for (at, name) in names.iter().enumerate() {
            let hidden = is_hidden(name);
            let mut next = vec![false; parts.len() + 1];
            for (i, part) in parts.iter().enumerate().filter(|&(i, _)| states[i]) {
                match part {
                    GlobPart::Dirs if !hidden && shut != Some(at) => next[i] = true,
                    GlobPart::Name(glob, dot) if (*dot || !hidden) && is_glob_match(glob, name) => {
                        next[i + 1] = true;
                    }
                    _ => {}
                }
            }
            past_dirs(&mut next);
            states = next;
        }
        states
    }
}

/// Which hidden entries (names starting with `.`) a glob shows while they are not shown (see
/// [`Settings::show_hidden`]): as in a shell, a hidden name is matched only by a part of the
/// glob that starts with a `.` itself, never by a wildcard (`.*`, `.config/*`, `**/.env`),
/// and `**` does not go through hidden dirs
/// A walk of the glob then has the hidden entries too (see [`Koil::walk`]), and this says
/// which to take
struct Dots(GlobParts);

impl Dots {
    /// `None` if no part of `glob` starts with a `.`, so it shows no hidden entries, or if
    /// [`GlobParts`] can not read it
    fn new(glob: &str) -> Option<Dots> {
        let parts = GlobParts::new(glob)?;
        let has_dot =
            (parts.globs.iter().flatten()).any(|part| matches!(part, GlobPart::Name(_, true)));
        has_dot.then_some(Dots(parts))
    }

    /// Whether a walk that has hidden entries (see [`walker`]) takes `item`, in the base dir
    /// `base`: shows it, and goes inside it if it is a dir (as a walk without them does for an
    /// entry that is not hidden, nor in a hidden dir)
    fn walks(&self, item: &ignore::DirEntry, base: &Path, is_dir: bool) -> (bool, bool) {
        // a name can not start with a `.` that this hides
        if !is_hidden(item.file_name()) && hidden_attribute(item) {
            return (false, false);
        }
        let path = item.path().strip_prefix(base).unwrap_or(item.path());
        match path.components().any(is_hidden) {
            true => self.0.follow(path, is_dir, None),
            false => (true, true),
        }
    }
}

/// The user's `Library` on macOS (see [`Koil::library`]), which is searched like a hidden dir
/// while hidden entries are not shown: a pattern opened above it finds it, but goes inside only
/// where a part of it other than `**` matches its name (`~/Lib*/*`), and a regex, which has no
/// parts, never does
/// It has hundreds of thousands of files that apps keep, not the user, and macOS asks whether
/// koil can read what other apps keep there
#[derive(Clone)]
pub(crate) struct Library {
    path: PathBuf,
    /// The base dir of the pattern
    base: PathBuf,
    /// How many names are before its own in its path from `base`
    above: usize,
    /// The glob, `None` for a regex, or a glob that [`GlobParts`] can not read
    parts: Option<Arc<GlobParts>>,
}

impl Library {
    /// `None` if `pattern`, with the base dir `base`, is not opened above `path`, or is a glob
    /// with no `**`
    fn new(path: &Path, base: &Path, pattern: &Pattern) -> Option<Library> {
        let parts = match pattern {
            Pattern::Glob(glob) if !glob.contains("**") => return None,
            Pattern::Glob(glob) => GlobParts::new(glob).map(Arc::new),
            Pattern::Regex(_) | Pattern::Find(_) => None,
        };
        let names = path.strip_prefix(base).ok()?.components().count();
        Some(Library {
            path: path.to_path_buf(),
            base: base.to_path_buf(),
            above: names.checked_sub(1)?,
            parts,
        })
    }

    /// Whether a walk can show `path`, and whether it goes inside it, if it is a dir
    pub(crate) fn walks(&self, path: &Path, is_dir: bool) -> (bool, bool) {
        if !path.starts_with(&self.path) {
            return (true, true);
        }
        let inside = path.strip_prefix(&self.base).unwrap_or(path);
        let (shows, enters) = (self.parts.as_ref()).map_or((false, false), |p| {
            p.follow(inside, is_dir, Some(self.above))
        });
        // itself, it is like any other dir
        (shows || path == self.path, enters)
    }
}

/// What a walk of the open pattern leaves out, though it may match, see [`Koil::left_out`]
#[derive(Clone)]
pub(crate) struct LeftOut {
    /// The base dir of the pattern
    base: PathBuf,
    /// Whether hidden entries are not shown, and then those that are anyway
    hides: bool,
    dots: Option<Arc<Dots>>,
    library: Option<Library>,
}

impl LeftOut {
    /// Whether a walk takes `item`: shows it if it matches, and goes inside it if it is a dir
    /// Without `dots`, the walk has no hidden entries (see [`walker`])
    fn walks(&self, item: &DirEntry, is_dir: bool) -> (bool, bool) {
        let dots = (self.dots.as_ref()).map(|dots| dots.walks(item, &self.base, is_dir));
        let library = (self.library.as_ref()).map(|library| library.walks(item.path(), is_dir));
        let ((shows, enters), (library_shows, library_enters)) = (
            dots.unwrap_or((true, true)),
            library.unwrap_or((true, true)),
        );
        (shows && library_shows, enters && library_enters)
    }

    /// Whether a walk never gets to `path`, a file or a dir, which may be gone
    /// What Windows hides `path` itself by is not asked, as that may have just changed
    pub(crate) fn has(&self, path: &Path) -> bool {
        let Ok(inside) = path.strip_prefix(&self.base) else {
            return false;
        };
        if self.hides && self.in_hidden_dir(inside) {
            return true;
        }
        let takes =
            |walks: &dyn Fn(bool) -> (bool, bool)| walks(true) != (false, false) || walks(false).0;
        let hidden = self.hides
            && inside.components().any(is_hidden)
            && !(self.dots.as_ref())
                .is_some_and(|dots| takes(&|is_dir| dots.0.follow(inside, is_dir, None)));
        let in_library = (self.library.as_ref())
            .is_some_and(|library| !takes(&|is_dir| library.walks(path, is_dir)));
        hidden || in_library
    }

    /// Whether `inside` (relative to the base dir) is in a dir that Windows hides by its
    /// attributes, like the user's `AppData`, where apps write all the time: a walk does not go
    /// into one (see [`Dots::walks`]), unless its name starts with a `.`, which goes by that
    #[cfg(windows)]
    fn in_hidden_dir(&self, inside: &Path) -> bool {
        use std::os::windows::fs::MetadataExt;
        let hides = |dir: &Path| {
            !dir.file_name().is_some_and(is_hidden)
                && (crate::disk::real(&self.base.join(dir)).symlink_metadata())
                    .is_ok_and(|meta| meta.file_attributes() & HIDDEN != 0)
        };
        // from the top, as most of what changes in a home dir is in the first one
        let dirs: Vec<&Path> = inside.ancestors().skip(1).collect();
        (dirs.into_iter().rev())
            .filter(|dir| !dir.as_os_str().is_empty())
            .any(hides)
    }

    /// Only Windows hides by attributes
    #[cfg(not(windows))]
    fn in_hidden_dir(&self, _inside: &Path) -> bool {
        false
    }
}

/// The user's `Library` dir on macOS, see [`Koil::library`]
pub(crate) fn user_library() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let home = std::env::home_dir().filter(|home| !home.as_os_str().is_empty())?;
    // as the open dir is
    Some(dunce::canonicalize(home).ok()?.join("Library"))
}

/// `FILE_ATTRIBUTE_HIDDEN`
#[cfg(windows)]
const HIDDEN: u32 = 0x2;

/// Whether Windows hides `item` by its attributes, as [`walker`] does without hidden entries
#[cfg(windows)]
fn hidden_attribute(item: &ignore::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    (item.metadata()).is_ok_and(|m| m.file_attributes() & HIDDEN != 0)
}

/// Whether Windows hides `item` by its attributes, never elsewhere
#[cfg(not(windows))]
fn hidden_attribute(_item: &ignore::DirEntry) -> bool {
    false
}

/// Which dirs a walk of a pattern does not need to enter, since nothing inside them can match
#[derive(Clone)]
pub(crate) struct Prune {
    /// The base dir of the pattern
    base: PathBuf,
    matcher: Matcher,
    /// [`Matcher::dfa`], which tells when no text that starts with a dir's can match
    dfa: Option<dense::DFA<Vec<u32>>>,
}

impl Prune {
    /// `None` without a pattern, or if nothing tells which dirs to skip (its DFA would be too
    /// big, and it starts with no `(?!...)`), then every dir is entered
    pub(crate) fn new(view: &View) -> Option<Prune> {
        let matcher = view.matcher.as_ref()?;
        let prune = Prune {
            base: view.base.clone(),
            dfa: matcher.dfa(),
            matcher: matcher.clone(),
        };
        (prune.dfa.is_some() || prune.ruled_out().is_some()).then_some(prune)
    }

    /// See [`RegexMatcher::ruled_out`]
    fn ruled_out(&self) -> Option<&Regex> {
        match &self.matcher {
            Matcher::Regex(regex) => regex.ruled_out.as_ref(),
            Matcher::Glob { .. } => None,
        }
    }

    /// Whether nothing inside the dir `path` can match
    pub(crate) fn skips_inside(&self, path: &Path) -> bool {
        let Ok(path) = path.strip_prefix(&self.base) else {
            return false;
        };
        // the text of every path inside is the dir's (its `/` included), and then more
        let text = self.matcher.text(path, true);
        if let Some(ruled_out) = self.ruled_out()
            && ruled_out.is_match(&text).unwrap_or(false)
        {
            return true;
        }
        let Some(dfa) = &self.dfa else {
            return false;
        };
        let input = Input::new(&text).anchored(Anchored::Yes);
        let Ok(mut state) = dfa.start_state_forward(&input) else {
            return false;
        };
        for &byte in text.as_bytes() {
            state = dfa.next_state(state, byte);
            if dfa.is_quit_state(state) {
                return false;
            }
            if dfa.is_dead_state(state) {
                return true;
            }
        }
        (0..=u8::MAX).all(|byte| dfa.is_dead_state(dfa.next_state(state, byte)))
    }
}

/// `regex` with every `,` replaced by `[^/]` (any character except `/`), except an escaped `\,`,
/// and a `,` inside a `[...]` class or a `{...}` repetition, which keeps its usual meaning
pub(crate) fn expand_commas(regex: &str) -> String {
    let mut expanded = String::with_capacity(regex.len());
    let mut chars = regex.chars().peekable();
    // how many classes are open, they can be nested like `[a[bc]]`
    let mut classes = 0;
    let mut in_repetition = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                expanded.push(c);
                expanded.extend(chars.next());
                continue;
            }
            '[' => {
                expanded.push(c);
                classes += 1;
                // `]` right after `[` or `[^` is a literal `]`, not the end of the class
                expanded.extend(chars.next_if_eq(&'^'));
                expanded.extend(chars.next_if_eq(&']'));
                continue;
            }
            ']' if classes > 0 => classes -= 1,
            '{' if classes == 0 => in_repetition = true,
            '}' if classes == 0 => in_repetition = false,
            ',' if classes == 0 && !in_repetition => {
                expanded.push_str("[^/]");
                continue;
            }
            _ => {}
        }
        expanded.push(c);
    }
    expanded
}

/// A walk of `dir`, without hidden entries unless `show_hidden`, and without what git ignores
/// (and the `.git` dir) if `gitignore`, see [`Koil::walk`]
/// In a dir whose own `.git` is no repo ([`not_a_repo`]), `ignore` would take it for one, so
/// git ignores nothing then: what is in its dirs is to be walked apart, from each of them
pub(crate) fn walker(dir: &Path, show_hidden: bool, gitignore: bool) -> WalkBuilder {
    let mut walk = WalkBuilder::new(dir);
    set_up(&mut walk, show_hidden, gitignore);
    let ignores = gitignore && !not_a_repo(dir);
    walk.git_ignore(ignores)
        .git_global(ignores)
        .git_exclude(ignores)
        .parents(ignores && in_repo(dir));
    walk
}

/// The rest of the walk of a dir that is not a repo, though it has a `.git` (see [`walker`]):
/// what is in `dirs`, which are in it
fn walker_inside(dirs: &[PathBuf], show_hidden: bool, gitignore: bool) -> WalkBuilder {
    let mut walk = WalkBuilder::from_iter(dirs);
    set_up(&mut walk, show_hidden, gitignore);
    walk.parents(false);
    walk
}

/// See [`walker`]
fn set_up(walk: &mut WalkBuilder, show_hidden: bool, gitignore: bool) {
    walk.hidden(!show_hidden)
        // only what git ignores, not the `.ignore` files of ripgrep
        .ignore(false)
        .git_ignore(gitignore)
        .git_global(gitignore)
        .git_exclude(gitignore)
        .filter_entry(move |item| !is_git_dir(item, gitignore));
}

/// Whether `dir` is in a git repo: the closest dir it is in (or it) that has a `.git` is one
fn in_repo(dir: &Path) -> bool {
    let has_git = |dir: &&Path| dir.join(".git").exists() || dir.join(".jj").exists();
    (dir.ancestors().find(has_git)).is_some_and(|root| !not_a_repo(root))
}

/// Whether `dir` has a `.git` that git does not take for a repo, as it has no `HEAD`: a dir that
/// other programs left there (in a home dir)
/// `ignore` takes any `.git` for one, and Jujutsu's `.jj`
fn not_a_repo(dir: &Path) -> bool {
    let git = dir.join(".git");
    git.is_dir() && git.join("HEAD").symlink_metadata().is_err() && !dir.join(".jj").exists()
}

/// Whether a walk leaves out `item` as git's own dir (git never shows it), if `gitignore`
fn is_git_dir(item: &DirEntry, gitignore: bool) -> bool {
    gitignore && item.file_name() == ".git"
}

/// Runs `visit` on every entry of `walk`, in this thread: the web has no others, and
/// [`WalkBuilder::build_parallel`] always starts some
fn walk_in_order(
    mut walk: WalkBuilder,
    gitignore: bool,
    mut visit: impl FnMut(Result<DirEntry, ignore::Error>) -> WalkState,
) {
    // the last dir `visit` skipped: the walk goes depth first, so a dir's entries come right
    // after it, and leaving them out here keeps it from going further into them
    let skipped: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let in_skipped = Arc::clone(&skipped);
    walk.filter_entry(move |item| {
        let skipped = in_skipped.lock().unwrap();
        !is_git_dir(item, gitignore) && item.path().parent() != skipped.as_deref()
    });
    for item in walk.build() {
        let dir = (item.as_ref().ok())
            .filter(|item| item.file_type().is_some_and(|t| t.is_dir()))
            .map(|item| item.path().to_path_buf());
        match visit(item) {
            WalkState::Continue => {}
            WalkState::Skip => *skipped.lock().unwrap() = dir,
            WalkState::Quit => break,
        }
    }
}

/// What a thread of a walk keeps, which it hands over as the walk is done with it (see
/// [`Koil::walk_into`])
struct Handed<'a, K>(Option<K>, &'a Mutex<Vec<K>>);

impl<K> Drop for Handed<'_, K> {
    fn drop(&mut self) {
        if let Some(keeper) = self.0.take() {
            self.1.lock().unwrap().push(keeper);
        }
    }
}

impl Koil {
    /// The user's `Library` dir on macOS, if the open pattern could match something inside it,
    /// but does not search it: it is opened above it (`~/**/*.txt`), hidden entries are not
    /// shown (see [`Settings::show_hidden`]), and it does not name it (`~/Lib*/*`).
    ///
    /// A frontend can say so, as what is missing from the listing may be there.
    pub fn not_searched(&self) -> Option<PathBuf> {
        let library = self.left_out().library?;
        let enters = library.walks(&library.path, true).1;
        let matches_inside =
            || Prune::new(&self.view()).is_none_or(|p| !p.skips_inside(&library.path));
        (!enters && library.path.is_dir() && matches_inside()).then_some(library.path)
    }

    /// What a walk of the open pattern leaves out, as its settings say
    pub(crate) fn left_out(&self) -> LeftOut {
        let hides = !self.settings.show_hidden;
        LeftOut {
            base: self.current_dir.clone(),
            hides,
            // a glob with a part that starts with a `.` shows the hidden entries that part
            // matches, and so does a word to find
            dots: match &self.pattern {
                Some(Pattern::Glob(glob)) if hides => Dots::new(glob).map(Arc::new),
                Some(pattern) if hides => (pattern.find())
                    .and_then(|find| Dots::new(&find.hidden_glob()?))
                    .map(Arc::new),
                _ => None,
            },
            library: match (&self.library, &self.pattern) {
                (Some(library), Some(pattern)) if hides => {
                    Library::new(library, &self.current_dir, pattern)
                }
                _ => None,
            },
        }
    }

    /// Every path on disk that `view` shows, without hidden entries if they are not shown,
    /// and without ignored paths if [`Settings::respect_gitignore`] is on, and what is at each
    /// (`None` if it can not be read)
    /// Fails if [`Koil::current_dir`] can not be read, but dirs inside it that can not be read
    /// are skipped, or if a pattern goes over [`Limits`], or once it is to stop (see
    /// [`Koil::until`])
    pub(crate) fn walk(&self, view: &View) -> Result<Walked, OpenError> {
        let seen = self.seen_at(self.walk_items(view)?);
        self.check_stopped()?;
        Ok(seen)
    }

    /// [`Koil::walk`], without reading what is at each path
    pub(crate) fn walk_items(&self, view: &View) -> Result<Vec<DirEntry>, OpenError> {
        let keep = |found: &mut Vec<DirEntry>, item: DirEntry, _is_dir: bool| found.push(item);
        let found = self.walk_into(view, Vec::new, keep)?;
        let mut found: Vec<DirEntry> = found.into_iter().flatten().collect();
        // the walk runs on many threads (but on the web), in no order, and new IDs are given in
        // this one; a dir's own entries have no `/` after the dir's, so their bytes are in the
        // order of their parts, and comparing them so is faster (a dir of 260,000 files took
        // most of a second)
        match self.max_depth() {
            Some(1) => found.sort_unstable_by(|a, b| {
                let (a, b) = (a.path().as_os_str(), b.path().as_os_str());
                a.as_encoded_bytes().cmp(b.as_encoded_bytes())
            }),
            _ => found.sort_unstable_by(|a, b| a.path().cmp(b.path())),
        }
        Ok(found)
    }

    /// How deep a walk of the open dir or pattern goes, `None` for all the way
    fn max_depth(&self) -> Option<usize> {
        match &self.pattern {
            None => Some(1),
            // without `**`, a glob can only match paths with as many parts as it has
            Some(Pattern::Glob(glob)) if !glob.contains("**") => {
                Some(Path::new(glob).components().count())
            }
            Some(_) => None,
        }
    }

    /// Walks as [`Koil::walk_items`] does, giving each path that `view` shows to `keep`, with
    /// whether the walk takes it for a dir (a link is not one), and with what keeps them on the
    /// thread it is found on (made by `new` for each), and returns those: each thread keeps
    /// its own, as all of them taking turns at one took longer than walking, when most paths
    /// match (the first letter of words to find)
    pub(crate) fn walk_into<K: Send>(
        &self,
        view: &View,
        new: impl Fn() -> K + Sync,
        keep: impl Fn(&mut K, DirEntry, bool) + Sync,
    ) -> Result<Vec<K>, OpenError> {
        fs::read_dir(&self.current_dir)?;
        let (hidden, gitignore) = (self.settings.show_hidden, self.settings.respect_gitignore);
        let left_out = self.left_out();
        let mut walk = walker(
            &self.current_dir,
            hidden || left_out.dots.is_some(),
            gitignore,
        );
        walk.max_depth(self.max_depth());

        // what is in its dirs is walked after them, each by itself
        let apart = gitignore && self.max_depth() != Some(1) && not_a_repo(&self.current_dir);
        if apart {
            walk.max_depth(Some(1));
        }
        let (entered, inside) = (Mutex::new(Vec::new()), AtomicBool::new(false));

        let prune = Prune::new(view);
        let (pattern, limits) = (self.pattern.as_ref(), self.limits);
        let kept = Mutex::new(Vec::new());
        let (searched, matched) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let over_limit = Mutex::new(None);
        let visit = |item: Result<DirEntry, ignore::Error>, keeper: &mut K| {
            if self.stopped() {
                return WalkState::Quit;
            }
            // what can not be read is skipped
            let Ok(item) = item else {
                return WalkState::Continue;
            };
            // the walk starts with the dir itself
            if item.depth() == 0 {
                return WalkState::Continue;
            }
            let is_dir = item.file_type().is_some_and(|t| t.is_dir());
            let first = apart && !inside.load(Ordering::Relaxed);
            let dir = (is_dir && first).then(|| item.path().to_path_buf());
            let (can_show, enters) = left_out.walks(&item, is_dir);
            // Windows would read a dir like `x.` as another, `x`, whose paths it would give then
            #[cfg(windows)]
            let enters = enters
                && (!is_dir || crate::recycle::reads_as_written(Path::new(item.file_name())));
            let skip_inside =
                is_dir && (!enters || prune.as_ref().is_some_and(|p| p.skips_inside(item.path())));
            // also one that is left out, as it was read too
            let searched = searched.fetch_add(1, Ordering::Relaxed) + 1;
            let shown = match can_show {
                true => view.try_contains(item.path(), is_dir),
                false => Ok(false),
            };
            let Ok(shown) = shown else {
                *over_limit.lock().unwrap() = pattern.map(|pattern| OverLimit::Backtracking {
                    pattern: pattern.as_str().to_string(),
                    limit: BACKTRACK_LIMIT,
                });
                return WalkState::Quit;
            };
            let matches = match shown {
                true => {
                    keep(keeper, item, is_dir);
                    matched.fetch_add(1, Ordering::Relaxed) + 1
                }
                false => matched.load(Ordering::Relaxed),
            };
            if let Some(pattern) = pattern
                && let Err(error) = limits.check(pattern, matches, searched)
            {
                *over_limit.lock().unwrap() = Some(error);
                return WalkState::Quit;
            }
            if let Some(dir) = dir.filter(|_| !skip_inside) {
                entered.lock().unwrap().push(dir);
            }
            match skip_inside {
                true => WalkState::Skip,
                false => WalkState::Continue,
            }
        };
        let run = |walk: WalkBuilder| {
            if cfg!(target_os = "emscripten") {
                let mut keeper = new();
                walk_in_order(walk, gitignore, |item| visit(item, &mut keeper));
                kept.lock().unwrap().push(keeper);
            } else {
                walk.build_parallel().run(|| {
                    let (visit, mut handed) = (&visit, Handed(Some(new()), &kept));
                    Box::new(move |item| visit(item, handed.0.as_mut().unwrap()))
                });
            }
        };
        run(walk);
        let dirs = std::mem::take(&mut *entered.lock().unwrap());
        if apart && !dirs.is_empty() && over_limit.lock().unwrap().is_none() && !self.stopped() {
            inside.store(true, Ordering::Relaxed);
            let mut walk = walker_inside(&dirs, hidden || left_out.dots.is_some(), gitignore);
            walk.max_depth(self.max_depth().map(|depth| depth - 1));
            run(walk);
        }

        if let Some(error) = over_limit.into_inner().unwrap() {
            return Err(error.into());
        }
        self.check_stopped()?;
        Ok(kept.into_inner().unwrap())
    }

    /// See [`seen_at`]
    pub(crate) fn seen_at(&self, items: Vec<DirEntry>) -> Walked {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut walked = seen_at(items, self.sort().by, &self.settings, || self.stopped());
        // what `Koil::sync` finds moved files by, which the walk does not read there
        #[cfg(windows)]
        crate::sync::number(&mut walked, || self.stopped());
        walked
    }
}

/// The paths of `items`, with what is at each (see [`Walked`]), read on as many threads as
/// there are cores (but on the web), as it reads the disk again (and a dir's entries, when
/// sorting by what is in it): the walk reads a dir's entries on one thread, where a dir of
/// 260,000 files took seconds; until it is `stopped`, and then some are left out
/// The listing is sorted by `by`, and shown with `settings`
fn seen_at(
    items: Vec<DirEntry>,
    by: SortBy,
    settings: &Settings,
    stopped: impl Fn() -> bool + Sync,
) -> Walked {
    let read = |items: Vec<DirEntry>| -> Walked {
        (items.into_iter())
            .take_while(|_| !stopped())
            .map(|item| {
                let seen = (item.metadata().ok()).map(|m| Seen::new(item.path(), &m, by, settings));
                (item.into_path(), seen)
            })
            .collect()
    };
    // a thread for fewer is slower than reading them here
    const LEAST: usize = 1000;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    if cfg!(target_os = "emscripten") || threads < 2 || items.len() < 2 * LEAST {
        return read(items);
    }
    let size = items.len().div_ceil(threads).max(LEAST);
    let mut parts = Vec::new();
    let mut items = items.into_iter();
    loop {
        let part: Vec<DirEntry> = items.by_ref().take(size).collect();
        if part.is_empty() {
            break;
        }
        parts.push(part);
    }
    std::thread::scope(|scope| {
        let read = &read;
        let reads: Vec<_> = (parts.into_iter())
            .map(|part| scope.spawn(move || read(part)))
            .collect();
        (reads.into_iter())
            .flat_map(|read| read.join().unwrap())
            .collect()
    })
}
