//! What a location would list, without opening it, for a frontend to show while user writes
//! it (see [`Koil::preview`]), and a dir walked once, to show what words being typed find in it
//! at each key without walking it again ([`FindIndex`])

use crate::diff::Diff;
use crate::disk::{is_dir as is_dir_at, real};
use crate::find::Find;
use crate::pattern::{BACKTRACK_LIMIT, Pattern, View, Walked, match_text};
use crate::sort::{Metadata, OnDisk, SortBy};
use crate::spelling::composed;
use crate::sync::Seen;
use crate::{Entry, Koil, Limits, OpenError, OverLimit, Place, Preview, Settings};
use ignore::DirEntry;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A dir walked once for what words can find in it, see [`Koil::find_index`]
#[derive(Debug, Clone, Default)]
pub struct FindIndex {
    /// The dir, as [`Koil::current_dir`] has it
    dir: PathBuf,
    /// The settings it was walked with, which change what it has
    show_hidden: bool,
    respect_gitignore: bool,
    find_skip: Vec<String>,
    /// What words are matched against of each path walked (see [`match_text`]), one after
    /// another
    text: String,
    /// Where the text of each path ends in `text`, which is where the next one starts
    ends: Vec<usize>,
    /// Which paths are links (a link to a dir is a dir in the listing)
    links: Vec<bool>,
    /// The paths (relative to `dir`) whose text is not their name, as it is not Unicode, or has
    /// an accent apart from its letter
    lossy: HashMap<usize, PathBuf>,
}

impl FindIndex {
    /// The dir it has the paths of, as [`Koil::current_dir`] would be once words are found in it
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many paths it has
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether it has no paths
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Adds `path` (relative to the dir), a dir if `is_dir` (not a link), a link if `is_link`
    fn push(&mut self, path: &Path, is_dir: bool, is_link: bool) {
        if (path.to_str()).is_none_or(|path| matches!(composed(path), Cow::Owned(_))) {
            self.lossy.insert(self.len(), path.to_path_buf());
        }
        self.text += &match_text(path, is_dir);
        self.ends.push(self.text.len());
        self.links.push(is_link);
    }

    /// Adds every path of `other`, walked in the same dir
    fn append(&mut self, other: FindIndex) {
        let (len, end) = (self.len(), self.text.len());
        self.text += &other.text;
        self.ends.extend(other.ends.into_iter().map(|at| at + end));
        self.links.extend(other.links);
        (self.lossy).extend(other.lossy.into_iter().map(|(at, path)| (at + len, path)));
    }

    /// The text of the path at `at` (see [`match_text`]), which ends with a `/` for a dir
    fn text(&self, at: usize) -> &str {
        let start = at.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.text[start..self.ends[at]]
    }

    /// The path at `at`, relative to the dir, as the listing names it
    fn name(&self, at: usize) -> Cow<'_, Path> {
        match self.lossy.get(&at) {
            Some(path) => Cow::Owned(crate::with_slashes(path)),
            None => Cow::Borrowed(Path::new(self.text(at).trim_end_matches('/'))),
        }
    }

    /// The whole path at `at`, as a walk gives it (with `\` on Windows, as koil's IDs have it)
    fn path(&self, at: usize) -> PathBuf {
        let Some(path) = self.lossy.get(&at) else {
            let path = self.text(at).trim_end_matches('/');
            return match cfg!(windows) {
                true => self.dir.join(path.replace('/', "\\")),
                false => self.dir.join(path),
            };
        };
        self.dir.join(path)
    }

    /// Whether it has every path that `koil` (with words to find open) can find: it is of
    /// its dir, walked with its settings, and no word is about what it leaves out (a hidden
    /// name, or one of [`Settings::find_skip`])
    fn covers(&self, koil: &Koil) -> bool {
        let Some(find) = koil.pattern.as_ref().and_then(Pattern::find) else {
            return false;
        };
        let settings = &koil.settings;
        self.dir == koil.current_dir
            && self.show_hidden == settings.show_hidden
            && self.respect_gitignore == settings.respect_gitignore
            && self.find_skip == settings.find_skip
            && (settings.show_hidden || find.hidden_glob().is_none())
            && find
                .skipping(&settings.find_skip)
                .skips_all(&settings.find_skip)
    }
}

/// A dir that words to find are looked for in, see [`Koil::find_dirs`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindDir {
    /// Relative to the dir they are found in, and empty for that one
    pub path: PathBuf,
    /// How many entries it has itself (not those in the dirs in it), but those left out
    pub entries: u64,
}

/// What a preview found: a path from a walk, or one of a [`FindIndex`]
trait Found {
    /// Its whole path
    fn path(&self) -> Cow<'_, Path>;
    /// What is at it (of a link itself, for a link)
    fn metadata(&self) -> Option<fs::Metadata>;
}

impl Found for DirEntry {
    fn path(&self) -> Cow<'_, Path> {
        Cow::Borrowed(self.path())
    }

    fn metadata(&self) -> Option<fs::Metadata> {
        DirEntry::metadata(self).ok()
    }
}

/// The path at an index of a [`FindIndex`]
struct Indexed<'a>(&'a FindIndex, usize);

impl Found for Indexed<'_> {
    fn path(&self) -> Cow<'_, Path> {
        Cow::Owned(self.0.path(self.1))
    }

    fn metadata(&self) -> Option<fs::Metadata> {
        real(&self.0.path(self.1)).symlink_metadata().ok()
    }
}

/// The first `most` of what is found, in the order of [`Koil::listing`], as they are found
/// on one thread: only those are listed, as listing all of them (200,000 for the first letter
/// of words to find) took longer than finding them, and how many were found
struct Best<'k, T> {
    koil: &'k Koil,
    /// [`Koil::ranks`], asked once
    ranks: Option<&'k Find>,
    by: SortBy,
    most: usize,
    kept: Vec<(Entry, OnDisk, T)>,
    found: usize,
}

impl<'k, T: Found> Best<'k, T> {
    fn new(koil: &'k Koil, ranks: Option<&'k Find>, most: usize) -> Best<'k, T> {
        Best {
            koil,
            ranks,
            by: koil.sort().by,
            most,
            kept: Vec::new(),
            found: 0,
        }
    }

    /// Keeps `found` (named `name`, as listed) if it is among the best so far, a dir if
    /// `is_dir` (as a walk tells, which does not follow a link)
    fn add(&mut self, found: T, name: PathBuf, is_dir: bool, is_link: bool) {
        self.found += 1;
        if self.most == 0 {
            return;
        }
        let (meta, is_dir) = match self.by.reads_metadata() {
            true => {
                let read = |m: fs::Metadata| {
                    Metadata::new(&found.path(), &m, self.by, &self.koil.settings)
                };
                let meta = found.metadata().map(read);
                (meta, meta.map_or(is_dir, |meta| meta.is_dir))
            }
            // as in `Metadata`, a link to a dir is a dir
            false => (None, is_dir || is_link && is_dir_at(&found.path())),
        };
        let (entry, disk) = self.koil.found_entry(name, is_dir, meta, self.ranks);
        self.kept.push((entry, disk, found));
        // so it takes a select now and then, which is quicker than keeping them in order
        if self.kept.len() >= 2 * self.most {
            self.cut();
        }
    }

    /// Leaves only the best `most` of what it kept
    fn cut(&mut self) {
        if self.kept.len() <= self.most {
            return;
        }
        let koil = self.koil;
        let order = |(a, a_disk, _): &(Entry, OnDisk, T), (b, b_disk, _): &(Entry, OnDisk, T)| {
            koil.order(a, a_disk, b, b_disk)
        };
        self.kept.select_nth_unstable_by(self.most - 1, order);
        self.kept.truncate(self.most);
    }

    /// The best `most` of all that `parts` kept, in no order, and how many they found
    fn join(parts: Vec<Best<'k, T>>) -> (Vec<T>, usize) {
        let mut parts = parts.into_iter();
        let Some(mut all) = parts.next() else {
            return (Vec::new(), 0);
        };
        for part in parts {
            all.found += part.found;
            all.kept.extend(part.kept);
        }
        all.cut();
        let kept = all.kept.into_iter().map(|(_, _, found)| found).collect();
        (kept, all.found)
    }
}

/// How many paths of a [`FindIndex`] a thread matches at least, as starting one for fewer
/// takes longer
const LEAST_MATCHED: usize = 10_000;

/// How many paths of a [`FindIndex`] are matched between two looks at whether to stop
const STOP_EVERY: usize = 4096;

impl Koil {
    /// A copy to preview what it would list with `settings` in, until `stop` is set: without
    /// what only an open listing needs (the undo history, what was seen on disk, the listing),
    /// as copying it at each key took longer the longer koil had run, and with no limit on how
    /// many paths match (see [`Koil::preview`])
    fn preview_copy(&self, settings: Settings, stop: Arc<AtomicBool>) -> Koil {
        Koil {
            settings,
            ignore: self.ignore.clone(),
            limits: Limits {
                matches: usize::MAX,
                ..self.limits
            },
            ids: self.ids.clone(),
            current_listing: HashSet::new(),
            current_dir: self.current_dir.clone(),
            pattern: self.pattern.clone(),
            diff: self.diff.clone(),
            elsewhere: Vec::new(),
            taken_out: Diff::default(),
            deleted_now: HashSet::new(),
            put_back: BTreeSet::new(),
            undo: Vec::new(),
            seen: HashMap::new(),
            dirs_seen: Vec::new(),
            stop: Some(stop),
            record: None,
            progress: None,
            library: self.library.clone(),
        }
    }

    /// See [`Koil::preview`]
    pub(crate) fn preview_at(
        &self,
        place: Place,
        settings: Settings,
        most: usize,
        stop: Arc<AtomicBool>,
    ) -> Result<Preview, OpenError> {
        let mut koil = self.preview_copy(settings, stop);
        let view = koil.go_to(place)?;
        // else there is nothing to walk, see `read_view`
        if koil.pattern.is_none() || !koil.current_dir.is_dir() {
            let paths = koil.read_view(&view)?;
            koil.list_in(paths, &view);
            return koil.previewed(&view, most, 0);
        }
        let ranks = koil.ranks();
        let new = || Best::new(&koil, ranks.as_ref(), most);
        let keep = |best: &mut Best<DirEntry>, item: DirEntry, is_dir: bool| {
            let (name, is_link) = (koil.name(item.path()), item.path_is_symlink());
            best.add(item, name, is_dir, is_link);
        };
        let parts = koil.walk_into(&view, new, keep)?;
        let (mut found, count) = Best::join(parts);
        // new IDs are given in this order, as a walk gives them
        found.sort_unstable_by(|a, b| a.path().cmp(b.path()));
        let cut = count - found.len();
        let seen = koil.seen_at(found);
        koil.check_stopped()?;
        koil.list_in(seen, &view);
        koil.previewed(&view, most, cut)
    }

    /// What it lists once it read what a preview found (see [`Koil::preview_at`]): the first
    /// `most` entries, and how many there are, with `cut` more that were found
    fn previewed(&self, view: &View, most: usize, cut: usize) -> Result<Preview, OpenError> {
        self.check_stopped()?;
        let mut entries = self.listing_in(view, |_| None);
        let count = entries.len() + cut;
        let not_searched = (count == 0).then(|| self.not_searched()).flatten();
        entries.truncate(most);
        entries.iter_mut().for_each(|entry| entry.id = None);
        Ok(Preview {
            entries,
            count,
            not_searched,
        })
    }

    /// See [`Koil::find_index`]
    pub(crate) fn index_find(
        &self,
        dir: &Path,
        settings: Settings,
        stop: Arc<AtomicBool>,
    ) -> Result<FindIndex, OpenError> {
        let mut koil = self.preview_copy(settings, stop);
        // words to find, which have nothing to say about what is walked (but `find_skip`)
        koil.go_to(Place::Find(dir, ""))?;
        let mut index = FindIndex {
            dir: koil.current_dir.clone(),
            show_hidden: koil.settings.show_hidden,
            respect_gitignore: koil.settings.respect_gitignore,
            find_skip: koil.settings.find_skip.clone(),
            ..FindIndex::default()
        };
        // a new dir, which is not on disk yet
        if !koil.current_dir.is_dir() {
            return Ok(index);
        }
        let view = koil.all_found()?;
        let keep = |index: &mut FindIndex, item: DirEntry, is_dir: bool| {
            let path = item.path().strip_prefix(&koil.current_dir).unwrap();
            index.push(path, is_dir, item.path_is_symlink());
        };
        for part in koil.walk_into(&view, FindIndex::default, keep)? {
            index.append(part);
        }
        Ok(index)
    }

    /// Every path in the open dir that any words can find, whatever they are
    fn all_found(&self) -> Result<View, OpenError> {
        let skip = Pattern::Regex(Find::skip_regex(&self.settings.find_skip));
        Ok(View {
            base: self.current_dir.clone(),
            matcher: Some(skip.matcher(&[])?),
        })
    }

    /// See [`Koil::find_dirs`]
    pub(crate) fn dirs_to_find_in(
        &self,
        dir: &Path,
        settings: Settings,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<FindDir>, OpenError> {
        let mut koil = self.preview_copy(settings, stop);
        koil.limits.searched = usize::MAX;
        koil.go_to(Place::Find(dir, ""))?;
        if !koil.current_dir.is_dir() {
            return Ok(Vec::new());
        }
        // each thread has some of a dir's entries, or all but the dir itself
        let keep = |dirs: &mut HashMap<PathBuf, u64>, item: DirEntry, is_dir: bool| {
            let parent = item.path().parent().unwrap();
            match dirs.get_mut(parent) {
                Some(entries) => *entries += 1,
                None => drop(dirs.insert(parent.to_path_buf(), 1)),
            }
            if is_dir {
                dirs.entry(item.into_path()).or_default();
            }
        };
        let mut dirs = HashMap::from([(koil.current_dir.clone(), 0)]);
        for part in koil.walk_into(&koil.all_found()?, HashMap::new, keep)? {
            for (dir, entries) in part {
                *dirs.entry(dir).or_default() += entries;
            }
        }
        let relative = |dir: PathBuf| dir.strip_prefix(&koil.current_dir).unwrap().to_path_buf();
        let mut dirs: Vec<FindDir> = (dirs.into_iter())
            .map(|(dir, entries)| FindDir {
                path: relative(dir),
                entries,
            })
            .collect();
        dirs.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(dirs)
    }

    /// See [`Koil::preview_find_in`]
    pub(crate) fn preview_in(
        &self,
        index: &FindIndex,
        dir: &Path,
        words: &str,
        settings: Settings,
        most: usize,
        stop: Arc<AtomicBool>,
    ) -> Result<Preview, OpenError> {
        let mut koil = self.preview_copy(settings.clone(), Arc::clone(&stop));
        let view = koil.go_to(Place::Find(dir, words))?;
        if !index.covers(&koil) {
            return self.preview_at(Place::Find(dir, words), settings, most, stop);
        }
        let matcher = view.matcher.as_ref().expect("words to find have a matcher");
        let too_slow = || OverLimit::Backtracking {
            pattern: words.to_string(),
            limit: BACKTRACK_LIMIT,
        };
        let ranks = koil.ranks();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let size = index.len().div_ceil(threads).max(LEAST_MATCHED);
        let parts: Vec<Range<usize>> = (0..index.len())
            .step_by(size)
            .map(|start| start..(start + size).min(index.len()))
            .collect();
        let best = |part: Range<usize>| {
            let mut best = Best::new(&koil, ranks.as_ref(), most);
            for at in part {
                if at % STOP_EVERY == 0 && koil.stopped() {
                    break;
                }
                let text = index.text(at);
                if !matcher.is_match_text(text).map_err(|_| too_slow())? {
                    continue;
                }
                let (is_dir, is_link) = (text.ends_with('/'), index.links[at]);
                let name = index.name(at).into_owned();
                best.add(Indexed(index, at), name, is_dir, is_link);
            }
            Ok(best)
        };
        // a thread is of no use for one part, and the web has none
        let here = parts.len() < 2 || cfg!(target_os = "emscripten");
        let parts: Result<Vec<Best<Indexed>>, OverLimit> = match here {
            true => parts.into_iter().map(best).collect(),
            false => std::thread::scope(|scope| {
                let best = &best;
                let threads: Vec<_> = (parts.into_iter())
                    .map(|part| scope.spawn(move || best(part)))
                    .collect();
                (threads.into_iter())
                    .map(|thread| thread.join().unwrap())
                    .collect()
            }),
        };
        let (found, count) = Best::join(parts?);
        koil.check_stopped()?;
        // what is gone since it was walked is not listed, nor counted
        let by = koil.sort().by;
        let kept = found.len();
        let seen: Walked = (found.into_iter())
            .filter_map(|Indexed(index, at)| {
                let path = index.path(at);
                let meta = real(&path).symlink_metadata().ok()?;
                let seen = Seen::new(&path, &meta, by, &koil.settings);
                Some((path, Some(seen)))
            })
            .collect();
        let cut = count - kept;
        koil.list_in(seen, &view);
        koil.previewed(&view, most, cut)
    }
}
