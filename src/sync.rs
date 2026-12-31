//! Following what changes on disk while koil has a dir open, see [`Koil::sync`]

use crate::apply::Undo;
use crate::diff::Diff;
use crate::disk;
use crate::pattern::{LeftOut, Prune, View};
use crate::sort::is_in_cloud;
use crate::spelling::Spelling;
use crate::{
    Entry, Id, Koil, Metadata, Settings, SortBy, Warning, on_disk, rebase, to_id, with_slashes,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::{fs, io};

/// What tells a file on disk apart from the others, and stays the same when it is renamed or
/// moved within its filesystem: its device and inode on Unix, and when it was created, as a
/// new file can get the inode of one that was just deleted; and on Windows when it was created,
/// whether it is a dir, and its number, which is 0 where a file has none of its own (see
/// [`FileKey::is_its_own`])
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct FileKey(u64, u64, u64);

impl FileKey {
    /// The key of what is at `path` (of the link itself, for a link)
    pub(crate) fn at(path: &Path) -> Option<FileKey> {
        let key = FileKey::of(&disk::real(path).symlink_metadata().ok()?)?;
        #[cfg(windows)]
        let key = key.numbered(crate::numbers::number_at(path));
        Some(key)
    }

    /// [`FileKey::at`] the dir `path`, to find it by once it is gone from there
    /// `None` if nothing tells it apart from another dir where it is (see
    /// [`FileKey::is_its_own`])
    pub(crate) fn of_dir(path: &Path) -> Option<FileKey> {
        let key = FileKey::at(path)?;
        let has_twin = |dir: &Path| read_keys(dir).filter(|(other, _)| *other == key).count() > 1;
        (key.is_its_own() || !path.parent().is_some_and(has_twin)).then_some(key)
    }

    /// Whether no other file can have this key: not on a disk where Windows keeps no number with a
    /// file (FAT, exFAT, some shares), as then all that were made in the same tick of the clock (by
    /// a checkout, an unzip) have one
    fn is_its_own(self) -> bool {
        cfg!(not(windows)) || self.2 != 0
    }

    /// This key, of a file with the number `number`, which its metadata does not have
    #[cfg(windows)]
    fn numbered(self, number: Option<u64>) -> FileKey {
        FileKey(self.0, self.1, number.unwrap_or(0))
    }

    #[cfg(unix)]
    fn of(meta: &fs::Metadata) -> Option<FileKey> {
        use std::os::unix::fs::MetadataExt;
        // not every filesystem keeps when a file was created
        let created = (meta.created().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64);
        Some(FileKey(meta.dev(), meta.ino(), created))
    }

    #[cfg(windows)]
    fn of(meta: &fs::Metadata) -> Option<FileKey> {
        use std::os::windows::fs::MetadataExt;
        // some filesystems keep no creation time, and then nothing can be told apart
        let created = meta.creation_time();
        (created != 0).then_some(FileKey(created, u64::from(meta.is_dir()), 0))
    }

    /// Whether what has this key is what had `other` on the same disk, maybe before the disk was
    /// ejected and came back: its device is another number then
    #[cfg(target_os = "macos")]
    pub(crate) fn same_on_disk(self, other: FileKey) -> bool {
        // ExFAT keeps no inode for an empty file, and macOS makes one up, from the highest down,
        // each time
        let made_up = |inode: u64| inode > u64::MAX / 2;
        let FileKey(_, inode, created) = self;
        let FileKey(_, other_inode, other_created) = other;
        created == other_created && (inode == other_inode || made_up(inode) && made_up(other_inode))
    }

    #[cfg(not(any(unix, windows)))]
    fn of(_meta: &fs::Metadata) -> Option<FileKey> {
        None
    }
}

/// What koil saw at a path on disk
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Seen {
    key: Option<FileKey>,
    /// What the listing can be sorted by, and whether it is a dir
    pub(crate) meta: Metadata,
}

impl Seen {
    /// What is at `path`, whose metadata (of the link itself, for a link) is `meta`, read for
    /// a listing shown with `settings`, sorted by `by`
    pub(crate) fn new(path: &Path, meta: &fs::Metadata, by: SortBy, settings: &Settings) -> Seen {
        Seen {
            key: FileKey::of(meta),
            meta: Metadata::new(path, meta, by, settings),
        }
    }
}

/// Gives the key of each of `walked` the number of its file, which the walk did not read, until
/// `stopped`: each dir they are in is read for it, on threads if there are many
#[cfg(windows)]
pub(crate) fn number(walked: &mut crate::pattern::Walked, stopped: impl Fn() -> bool + Sync) {
    let mut by_dir: HashMap<&Path, Vec<usize>> = HashMap::new();
    for (i, (path, _)) in walked.iter().enumerate() {
        if let Some(dir) = path.parent() {
            by_dir.entry(dir).or_default().push(i);
        }
    }
    let by_dir: Vec<(&Path, Vec<usize>)> = by_dir.into_iter().collect();
    let read = |dirs: &[(&Path, Vec<usize>)]| -> Vec<(usize, u64)> {
        let mut found = Vec::new();
        for (dir, items) in dirs.iter().take_while(|_| !stopped()) {
            let numbers = crate::numbers::numbers_in(dir);
            let number = |&i: &usize| Some((i, *numbers.get(walked[i].0.file_name()?)?));
            found.extend(items.iter().filter_map(number));
        }
        found
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let size = by_dir.len().div_ceil(threads).max(16);
    let found: Vec<(usize, u64)> = match by_dir.len() <= size {
        true => read(&by_dir),
        false => std::thread::scope(|scope| {
            let read = &read;
            let reads: Vec<_> = (by_dir.chunks(size))
                .map(|dirs| scope.spawn(move || read(dirs)))
                .collect();
            (reads.into_iter())
                .flat_map(|read| read.join().unwrap())
                .collect()
        }),
    };
    for (i, number) in found {
        if let Some(seen) = &mut walked[i].1 {
            seen.key = seen.key.map(|key| key.numbered(Some(number)));
        }
    }
}

/// What [`Koil::sync`] found changed on disk
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Synced {
    /// How to change the entries given to `sync`, so the listing shows what is on disk now,
    /// with what user changed in it kept
    pub edits: Vec<Edit>,
    /// What changed on disk against what user changed, which a frontend should ask user
    /// about: each is left as its [`ConflictKind`] says, until [`Koil::resolve`] takes the
    /// other way
    pub conflicts: Vec<Conflict>,
    /// Whether the listing shows other entries now, so it must be shown as a new one, and
    /// `edits` are of no use: the open dir is gone, or its pattern goes over
    /// [`Limits`](crate::Limits) now (see `warning`)
    pub moved: bool,
    /// Why something else than what was open is open now
    pub warning: Option<Warning>,
}

/// A change to the entries of a listing, so it shows what changed on disk (see
/// [`Koil::sync`]).
///
/// The entries it is about are found by their ID and name (and whether they are dirs, for new
/// ones), as they were given to `sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Edit {
    /// Add this entry: it is new on disk, or came back, or was moved into the open dir
    Add(Entry),
    /// Remove the entries like this one: they are gone from disk, or moved out of the open dir
    Remove(Entry),
    /// The entries like `from` become `to`: renamed on disk, or new ones that are on disk now
    Change { from: Entry, to: Entry },
}

/// What changed on disk against what user changed in a listing, see [`Koil::sync`]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Conflict {
    pub kind: ConflictKind,
    /// The ID it is about
    pub id: Id,
    /// Its path before it changed on disk
    #[serde(with = "crate::serde_path")]
    pub from: PathBuf,
    /// Its path on disk now, `None` if it is gone
    #[serde(with = "crate::serde_path::option")]
    pub to: Option<PathBuf>,
    pub is_dir: bool,
    /// Its entries in the listing, as they were given to `sync`, but the ones that are still at
    /// `from` (for [`ConflictKind::Taken`], the entries user wrote at its path)
    pub listed: Vec<Entry>,
    /// The paths user put it at in the listings of other dirs
    #[serde(with = "crate::serde_path::many")]
    pub elsewhere: Vec<PathBuf>,
}

/// How something changed on disk against what user changed, see [`Conflict`]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictKind {
    /// User deleted it, but it was renamed or moved on disk.
    /// It is kept for now, so it is not deleted under a name that user never saw; resolving
    /// deletes it.
    Deleted,
    /// User renamed or moved it, but it was renamed or moved somewhere else on disk.
    /// User's paths are kept for now; resolving keeps it where it is on disk, and makes the
    /// rest of user's paths copies of it.
    Renamed,
    /// User renamed, moved or copied it, but it is gone from disk (deleted, or moved where koil
    /// does not see it go), so that can not be done.
    /// What user wrote is dropped for now; resolving creates it as new, empty files or dirs.
    Gone,
    /// It is new on disk (or was renamed or moved there), at a path user wrote for another
    /// entry, so the listing has that path twice, which `update` rejects.
    /// Both are kept for now; resolving deletes it, so user's entry can be there.
    Taken,
}

/// What a frontend should watch on disk, to call [`Koil::sync`] when something there
/// changes, see [`Koil::watched`]
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct Watched {
    /// Each dir to watch, and whether to watch what is inside its dirs too
    pub dirs: Vec<(PathBuf, bool)>,
    /// The open dir
    open: PathBuf,
    view: Option<View>,
    prune: Option<Prune>,
    /// What a pattern does not search (see [`LeftOut`])
    left_out: Option<LeftOut>,
    /// The dirs of paths changed in the listings of other dirs
    others: HashSet<PathBuf>,
}

impl Watched {
    /// Whether something created, removed or renamed at `path` on disk can change what
    /// [`Koil::sync`] finds, so a frontend does not sync for what can not
    pub fn affects(&self, path: &Path) -> bool {
        let Some(view) = &self.view else {
            return false;
        };
        // the open dir, or a dir it is in
        if self.open.starts_with(path) {
            return true;
        }
        let parent = path.parent();
        if parent.is_some_and(|p| self.others.contains(p)) {
            return true;
        }
        match &view.matcher {
            None => parent == Some(self.open.as_path()),
            // a dir that has matches inside can be renamed, it is matched with a `/`
            // what is not searched is skipped, as apps write to `~/Library` and to hidden dirs
            // all the time, and each sync reads all of the open dir
            Some(_) => {
                path.starts_with(&self.open)
                    && !self.left_out.as_ref().is_some_and(|l| l.has(path))
                    && (view.contains(path, false)
                        || view.contains(path, true)
                        || self.prune.as_ref().is_none_or(|p| !p.skips_inside(path)))
            }
        }
    }
}

/// What user wants done with an ID, from the listing and the changes made in others
struct Intent {
    /// Its path before anything moved on disk
    path: PathBuf,
    /// Whether it was a dir when koil last read it
    is_dir: bool,
    /// Its entries in the listing
    listed: Vec<Entry>,
    /// Whether one of them moves it there (see [`Id::moving`])
    moves: bool,
    /// Whether it stays where it is (maybe with copies elsewhere)
    stays: bool,
    /// Every other path user put it at
    targets: Vec<PathBuf>,
}

impl Koil {
    /// Read the open dir (or pattern) from disk again, to follow what changed there since koil
    /// read it, and in the dirs of the changes made in other listings (see
    /// [`Koil::watched`]), and return how `entries` should change to show it: the listing as
    /// user has it now, maybe edited, but not given to [`Koil::update`] yet.
    ///
    /// A path that is gone, whose file is now somewhere else in the view or in the dir it was
    /// in (the same device and inode on Unix, or number on Windows), was renamed or moved there,
    /// and its ID follows it, with what is inside it and every change made to it.
    /// A new path gets a new ID, and a path that is gone keeps its ID, which `update` rejects
    /// then ([`EntryErrorKind::NotOnDisk`](crate::EntryErrorKind::NotOnDisk)).
    /// The open dir is followed too, if it (or a dir it is in) was renamed or moved within the
    /// dir it was in; if it is gone, its closest parent is opened ([`Synced::moved`]).
    /// What changed against what user changed is returned in [`Synced::conflicts`], and stays
    /// as its [`ConflictKind`] says until [`Koil::resolve`].
    /// In the drives (see [`Koil::shows_drives`]), it adds the drives that came, and removes
    /// the entries of those that went.
    /// If reading fails, nothing changes.
    pub fn sync(&mut self, entries: &[Entry]) -> io::Result<Synced> {
        if self.current_dir.as_os_str().is_empty() {
            return Ok(Synced::default());
        }
        if self.shows_drives() {
            return Ok(self.sync_drives(entries));
        }
        self.atomically(|koil| koil.sync_with(entries))
    }

    /// Take the other way in `conflict`, which [`Koil::sync`] returned (see
    /// [`ConflictKind`]), and return how the listing should change for it
    pub fn resolve(&mut self, conflict: &Conflict) -> Vec<Edit> {
        let Some(index) = self.index_of(conflict.id) else {
            return Vec::new();
        };
        let in_listing = self.current_listing.contains(&index);
        let entry = |path: &Path| {
            Some(Entry {
                id: Some(conflict.id),
                name: self.relative(path)?,
                is_dir: conflict.is_dir,
            })
        };
        let edits = match (conflict.kind, &conflict.to) {
            (ConflictKind::Deleted, Some(to)) if in_listing => {
                entry(to).map(Edit::Remove).into_iter().collect()
            }
            (ConflictKind::Deleted, Some(to)) => {
                self.diff.with_id.insert(index, (to.clone(), Vec::new()));
                Vec::new()
            }
            (ConflictKind::Renamed, Some(to)) => self.keep_on_disk(index, to, conflict),
            (ConflictKind::Gone, _) => {
                for path in &conflict.elsewhere {
                    self.diff.without_id.insert(path.clone(), conflict.is_dir);
                }
                let new = |e: &Entry| Entry {
                    id: None,
                    name: e.name.clone(),
                    is_dir: conflict.is_dir,
                };
                conflict.listed.iter().map(|e| Edit::Add(new(e))).collect()
            }
            (ConflictKind::Taken, Some(to)) => entry(to).map(Edit::Remove).into_iter().collect(),
            _ => Vec::new(),
        };
        self.diff.tidy();
        edits
    }

    /// What a frontend should watch, to call [`Koil::sync`] when something there changes on
    /// disk: the open dir (and what is inside its dirs, for a pattern), the dir it is in (so
    /// its rename is seen), and the dirs of the changes made in other listings.
    ///
    /// Nothing in the drives (see [`Koil::shows_drives`]): a drive that comes or goes is no
    /// change in a dir.
    pub fn watched(&self) -> Watched {
        if self.current_dir.as_os_str().is_empty() || self.shows_drives() {
            return Watched::default();
        }
        let view = self.view();
        let left_out = self.pattern.as_ref().map(|_| self.left_out());
        let others: HashSet<PathBuf> = disk::once(|| {
            (self.diff.with_id.iter())
                .filter(|&(&index, (before, _))| {
                    !view.contains(before, disk::is_dir(&self.ids[index]))
                        || left_out.as_ref().is_some_and(|l| l.has(before))
                })
                .filter_map(|(_, (before, _))| Some(before.parent()?.to_path_buf()))
                .collect()
        });
        let mut dirs: BTreeMap<PathBuf, bool> = others.iter().map(|d| (d.clone(), false)).collect();
        if let Some(parent) = self.current_dir.parent() {
            dirs.insert(parent.to_path_buf(), false);
        }
        dirs.insert(self.current_dir.clone(), self.pattern.is_some());
        Watched {
            dirs: dirs.into_iter().collect(),
            open: self.current_dir.clone(),
            prune: Prune::new(&view),
            view: Some(view),
            left_out,
            others,
        }
    }
}

// Private functions
impl Koil {
    /// See [`Koil::sync`], which runs it on a copy, as it is left half done if it fails
    fn sync_with(&mut self, entries: &[Entry]) -> io::Result<Synced> {
        self.follow_dir();
        let (old_view, old_listing) = (self.view(), self.current_listing.clone());
        let (paths, warning) = self.read_or_fall_back()?;
        // something else than what was open is open now
        let moved = warning.is_some();
        let dir = self.current_dir.clone();

        // what user wrote in the listing, unless it is of what is not open anymore
        let mut written: BTreeMap<usize, Vec<Entry>> = BTreeMap::new();
        let mut created: HashMap<PathBuf, Entry> = HashMap::new();
        for entry in entries.iter().filter(|_| !moved) {
            match entry.id {
                Some(id) => {
                    if let Some(index) = self.index_of(id) {
                        written.entry(index).or_default().push(entry.clone());
                    }
                }
                None => {
                    (created.entry(dir.join(&entry.name))).or_insert_with(|| entry.clone());
                }
            }
        }
        let listed_before = |index: usize| !moved && old_listing.contains(&index);
        let tracked: BTreeSet<usize> = (old_listing.iter().filter(|_| !moved))
            .chain(written.keys())
            .chain(self.diff.with_id.keys())
            .copied()
            .collect();
        let intents: BTreeMap<usize, Intent> = (tracked.iter())
            .map(|&index| {
                let intent = self.intent(index, &written, &old_view, listed_before(index), moved);
                (index, intent)
            })
            .collect();

        // the IDs whose own file moved, not just a dir they are in
        let mut direct = HashSet::new();
        for (index, to) in self.find_moved(&tracked, &paths, listed_before) {
            let from = self.ids[index].clone();
            if from != to {
                self.repoint(&from, &to, Some(index));
                direct.insert(index);
            }
        }
        // on disk, as the walk just read them
        let walked: HashSet<PathBuf> = paths.iter().map(|(p, _)| p.clone()).collect();
        self.list(paths);
        // a changed entry stays, even if it is out of the view now (like one that git ignores
        // now), so it is not taken for deleted in the next update
        let view = self.view();
        for (&index, intent) in &intents {
            let path = &self.ids[index];
            let changed = !intent.stays || !intent.targets.is_empty();
            if listed_before(index)
                && changed
                && *path == intent.path
                && view.contains(path, intent.is_dir)
                && on_disk(path)
            {
                self.current_listing.insert(index);
            }
        }

        let mut edits = Vec::new();
        let mut conflicts = Vec::new();
        for (&index, intent) in &intents {
            let path = self.ids[index].clone();
            let exists = walked.contains(&path) || on_disk(&path);
            let now = exists.then_some(path);
            let in_listing = self.current_listing.contains(&index);
            // the paths user put it at elsewhere, which follow what moved on disk
            let elsewhere: Vec<PathBuf> = (self.diff.with_id.get(&index).into_iter())
                .flat_map(|(_, afters)| afters)
                .filter(|p| moved || !old_view.contains(p, intent.is_dir))
                .filter(|p| now.as_ref() != Some(*p))
                .cloned()
                .collect();
            let wants = |path: &PathBuf| {
                elsewhere.contains(path) || intent.listed.iter().any(|e| dir.join(&e.name) == *path)
            };
            // its entries that still have the path it had, and the ones user changed
            let (same, changed): (Vec<&Entry>, Vec<&Entry>) =
                (intent.listed.iter()).partition(|e| dir.join(&e.name) == intent.path);
            let remove = |entries: &[&Entry]| -> Vec<Edit> {
                entries.iter().map(|&e| Edit::Remove(e.clone())).collect()
            };
            let conflict = |kind, to: Option<PathBuf>| Conflict {
                kind,
                id: to_id(index),
                from: intent.path.clone(),
                is_dir: to.as_ref().map_or(intent.is_dir, |to| disk::is_dir(to)),
                to,
                listed: changed.iter().map(|&e| e.clone()).collect(),
                elsewhere: elsewhere.clone(),
            };
            match now {
                None => {
                    edits.extend(remove(&same));
                    if !intent.targets.is_empty() {
                        edits.extend(remove(&changed));
                        // user deleted it (see `delete_now`), whatever they did to it before
                        let mut dirs = intent.path.ancestors();
                        if !dirs.any(|dir| self.deleted_now.contains(dir)) {
                            conflicts.push(conflict(ConflictKind::Gone, None));
                        }
                    }
                    self.forget_change(index);
                    // nor listed, as a changed entry is, or the next update would delete it
                    self.current_listing.remove(&index);
                }
                Some(now) if intent.stays => {
                    if in_listing {
                        let to = self.entry_on_disk(index);
                        let renamed = now != intent.path || to.is_dir != intent.is_dir;
                        for &e in same.iter().filter(|_| renamed) {
                            let from = e.clone();
                            edits.push(Edit::Change {
                                from,
                                to: to.clone(),
                            });
                        }
                        // else the next update would delete it
                        if same.is_empty() && !changed.iter().any(|e| dir.join(&e.name) == now) {
                            edits.push(Edit::Add(to));
                        }
                    } else {
                        edits.extend(remove(&same));
                        // it stays where it is now, and what user wrote are copies of it
                        if let Some((_, afters)) = self.diff.with_id.get_mut(&index)
                            && !afters.contains(&now)
                        {
                            afters.push(now);
                        }
                    }
                }
                // only a dir it is in moved, and what user wrote moved with it, or user put it
                // where it is now
                Some(now) if !direct.contains(&index) || wants(&now) => {}
                Some(now) if intent.targets.is_empty() => {
                    if in_listing {
                        edits.push(Edit::Add(self.entry_on_disk(index)));
                    }
                    self.forget_change(index);
                    conflicts.push(conflict(ConflictKind::Deleted, Some(now)));
                }
                Some(now) => {
                    // the next update renames it from where it is now, not copies it, as it does
                    // one that its entries move anyway
                    if !in_listing && !intent.moves {
                        self.diff.set_before(index, now.clone());
                    }
                    conflicts.push(conflict(ConflictKind::Renamed, Some(now)));
                }
            }
        }

        // what is new in the listing
        if !moved {
            let mut appeared: Vec<usize> = (self.current_listing.iter().copied())
                .filter(|index| !old_listing.contains(index) && !intents.contains_key(index))
                .collect();
            appeared.sort_by(|&a, &b| self.ids[a].cmp(&self.ids[b]));
            for index in appeared {
                let path = &self.ids[index];
                let entry = self.entry_on_disk(index);
                match created.get(path) {
                    // the new entry user wrote is on disk now
                    Some(new) if new.is_dir == entry.is_dir => edits.push(Edit::Change {
                        from: new.clone(),
                        to: entry,
                    }),
                    _ => edits.push(Edit::Add(entry)),
                }
            }
        }
        // what `delete_now` left where it was, which user took from there, or the next update would
        // delete it
        for index in std::mem::take(&mut self.put_back) {
            let id = to_id(index);
            let is_added = |edit: &Edit| matches!(edit, Edit::Add(e) if e.id == Some(id));
            if self.current_listing.contains(&index)
                && !written.contains_key(&index)
                && !edits.iter().any(is_added)
                && on_disk(&self.ids[index])
            {
                edits.push(Edit::Add(self.entry_on_disk(index)));
            }
        }

        // an edit that puts something at a path user wrote for another entry
        let mut wrote: HashMap<PathBuf, Vec<&Entry>> = HashMap::new();
        for entry in written.values().flatten().chain(created.values()) {
            wrote.entry(dir.join(&entry.name)).or_default().push(entry);
        }
        for edit in &edits {
            let to = match edit {
                Edit::Add(to) => to,
                Edit::Change { from, to } if from.id.is_some() => to,
                _ => continue,
            };
            let path = dir.join(&to.name);
            let others: Vec<Entry> = (wrote.get(&path).into_iter().flatten())
                .filter(|e| e.id.map(Id::plain) != to.id.map(Id::plain))
                .map(|&e| e.clone())
                .collect();
            if let (Some(id), false) = (to.id, others.is_empty()) {
                conflicts.push(Conflict {
                    kind: ConflictKind::Taken,
                    id,
                    from: path.clone(),
                    to: Some(path),
                    is_dir: to.is_dir,
                    listed: others,
                    elsewhere: Vec::new(),
                });
            }
        }

        self.deleted_now.clear();
        Ok(Synced {
            edits,
            conflicts,
            moved,
            warning,
        })
    }

    /// The entry of `index` in the listing, as it is on disk now: whether it is a dir is known from
    /// the walk that listed it, as asking the disk for each takes most of a [`Koil::sync`]
    fn entry_on_disk(&self, index: usize) -> Entry {
        let path = &self.ids[index];
        Entry {
            id: Some(to_id(index)),
            name: with_slashes(path.strip_prefix(&self.current_dir).unwrap_or(path)),
            is_dir: self.is_dir_at(index),
        }
    }

    /// The diff, and what is kept of those before it for user's undo
    pub(crate) fn diffs_mut(&mut self) -> impl Iterator<Item = &mut Diff> {
        [&mut self.diff, &mut self.taken_out]
            .into_iter()
            .chain(&mut self.elsewhere)
    }

    /// Take the change of `index` back, also where [`Koil::keep_elsewhere`] kept it
    fn forget_change(&mut self, index: usize) {
        for diff in self.diffs_mut() {
            diff.forget(index);
        }
    }

    /// What user wants done with `index` (see [`Intent`]), from what they `written` in the
    /// listing of `view` (if it was `listed` there before, and it is still open, so not
    /// `moved`), and the diff
    fn intent(
        &self,
        index: usize,
        written: &BTreeMap<usize, Vec<Entry>>,
        view: &View,
        listed: bool,
        moved: bool,
    ) -> Intent {
        let path = self.ids[index].clone();
        let is_dir = self
            .seen
            .get(&index)
            .map_or_else(|| disk::is_dir(&path), |s| s.meta.is_dir);
        let entries = written.get(&index).cloned().unwrap_or_default();
        // the diff's paths in the listing are of when it was last read, and `entries` are
        // what it has now
        let others: Vec<PathBuf> = match self.diff.with_id.get(&index) {
            Some((_, afters)) => (afters.iter())
                .filter(|p| moved || !view.contains(p, is_dir))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        let mut targets: Vec<PathBuf> = (entries.iter())
            .map(|e| self.current_dir.join(&e.name))
            .chain(others.iter().cloned())
            .collect();
        let moves_here = |e: &Entry| e.id.is_some_and(Id::is_moving);
        let is_moved = entries.iter().any(moves_here)
            || others.iter().any(|p| self.diff.is_moving_to(index, p));
        // written in this listing from another dir, so it stays there (see `update`)
        let is_from_elsewhere = !listed && !self.diff.with_id.contains_key(&index);
        let was_moved = self.diff.moving(index).next().is_some();
        if !is_moved && (is_from_elsewhere || was_moved) {
            targets.push(path.clone());
        }
        let stays = targets.contains(&path) && (listed || !is_moved);
        targets.retain(|t| *t != path);
        Intent {
            path,
            is_dir,
            moves: entries.iter().any(moves_here),
            listed: entries,
            stays,
            targets,
        }
    }

    /// Where each of the `tracked` IDs that is not where it was went on disk, by its key (see
    /// [`FileKey`]): to a new path in `paths` (the open view, as it is now), or else near the
    /// dir it was in (see [`near`]). One that was `listed` before is not where it was if it is
    /// not in `paths`
    /// A key that two files share (see [`shared`]) is never followed, as it can be either, nor is
    /// one that others can have (see [`FileKey::is_its_own`]) out of the view: what is found there
    /// may have been there all along
    fn find_moved(
        &self,
        tracked: &BTreeSet<usize>,
        paths: &[(PathBuf, Option<Seen>)],
        listed: impl Fn(usize) -> bool,
    ) -> Vec<(usize, PathBuf)> {
        let in_view: HashSet<&Path> = paths.iter().map(|(p, _)| p.as_path()).collect();
        // a path koil knows is always the same entry, even if its file was replaced
        let known: HashSet<&Path> = self.ids.iter().map(PathBuf::as_path).collect();
        let missing: Vec<usize> = (tracked.iter().copied())
            .filter(|&index| {
                let path = self.ids[index].as_path();
                !in_view.contains(path) && (listed(index) || !on_disk(path))
            })
            .collect();
        // what koil saw when it last read, and the new paths in the view
        let ambiguous = shared(self.seen.values().filter_map(|s| s.key));
        let key_of = |index: &usize| (self.seen.get(index)?.key).filter(|k| !ambiguous.contains(k));
        let by_key: HashMap<FileKey, usize> = (missing.iter())
            .filter_map(|index| Some((key_of(index)?, *index)))
            .collect();
        let new: Vec<(&PathBuf, Option<FileKey>)> = (paths.iter())
            .filter(|(path, _)| !known.contains(path.as_path()) && !self.ignore.contains(path))
            .map(|(path, seen)| (path, seen.and_then(|s| s.key)))
            .collect();
        let new_ambiguous = shared(new.iter().filter_map(|&(_, key)| key));

        let mut moves = Vec::new();
        let mut found = HashSet::new();
        let mut claimed = HashSet::new();
        for (path, key) in new {
            let key = key.filter(|key| !new_ambiguous.contains(key));
            let index = key.and_then(|key| by_key.get(&key));
            if let Some(&index) = index
                && found.insert(index)
            {
                claimed.insert(path.clone());
                moves.push((index, path.clone()));
            }
        }
        // a hidden name, or one that the pattern does not match, is not in the view
        let mut dirs: HashMap<PathBuf, HashMap<FileKey, PathBuf>> = HashMap::new();
        let mut nears: HashMap<&Path, Vec<PathBuf>> = HashMap::new();
        for &index in missing.iter().filter(|index| !found.contains(index)) {
            let path = &self.ids[index];
            // still there, but out of the view now
            if on_disk(path) {
                continue;
            }
            let key = key_of(&index).filter(|key| key.is_its_own());
            let (Some(key), Some(parent)) = (key, path.parent()) else {
                continue;
            };
            for dir in nears.entry(parent).or_insert_with(|| near(parent)) {
                let keys = (dirs.entry(dir.clone())).or_insert_with_key(|dir| keys_in(dir, &known));
                if let Some(to) = keys.get(&key) {
                    if claimed.insert(to.clone()) {
                        moves.push((index, to.clone()));
                    }
                    break;
                }
            }
        }
        moves
    }

    /// If [`Koil::current_dir`] (or a dir it is in) is gone from disk, but was renamed or
    /// moved within the dir it was in, follow it there (see [`Koil::repoint`])
    fn follow_dir(&mut self) {
        for _ in 0..self.dirs_seen.len() {
            // from the root down, as the first that is gone takes the rest with it
            let first_gone = (self.dirs_seen.iter().rev())
                .find(|(dir, _)| !on_disk(dir))
                .cloned();
            let Some((gone, key)) = first_gone else {
                return;
            };
            let to = gone
                .parent()
                .and_then(|p| keys_in(p, &HashSet::new()).remove(&key));
            let Some(to) = to else {
                return;
            };
            self.repoint(&gone, &to, None);
        }
    }

    /// Has the changes follow what they are of to how it is written on disk now, in `paths`, which
    /// were just read, and in the open dir, where another program renamed it only in case (see
    /// [`Spelling`]). It is still there by the path it had, so nothing else tells that it was
    /// renamed, and the listing would have it as a new entry, next to a change that it does not
    /// show, which moves or deletes that same file
    /// The steps of undo stay as they are: they find what they are of however it is written, and
    /// one that puts back the case of the open dir, which koil itself renamed, has to say both
    pub(crate) fn respell(&mut self, paths: &[PathBuf]) {
        let spelling = Spelling::default();
        let dir = self.current_dir.clone();
        let (dir_key, depth) = (spelling.key(&dir).into_owned(), dir.components().count());
        // the open dir, by how what was changed in it was written then
        let dirs: BTreeSet<PathBuf> = (self.diff.with_id.keys())
            .map(|&index| &self.ids[index])
            .chain(self.diff.without_id.keys())
            .filter(|path| !path.starts_with(&dir))
            .map(|path| path.components().take(depth).collect::<PathBuf>())
            .filter(|was| *spelling.key(was) == *dir_key)
            .collect();
        for was in dirs {
            self.repoint_changes(&was, &dir, None);
        }
        let mut changed: HashMap<&Path, usize> = (self.diff.with_id.keys())
            .map(|&index| (self.ids[index].as_path(), index))
            .filter(|(path, _)| path.starts_with(&dir))
            .collect();
        // most are written as they were, which takes no keys to tell
        for path in paths {
            if changed.is_empty() {
                return;
            }
            changed.remove(path.as_path());
        }
        let changed: HashMap<PathBuf, usize> = (changed.into_iter())
            .map(|(path, index)| (spelling.key(path).into_owned(), index))
            .collect();
        let mut respelled: HashMap<&Path, (usize, Option<usize>)> = (paths.iter())
            .filter(|_| !changed.is_empty())
            .filter_map(|path| Some((&**path, (*changed.get(&*spelling.key(path))?, None))))
            .collect();
        for (known, path) in self.ids.iter().enumerate() {
            if let Some((_, id)) = respelled.get_mut(path.as_path()) {
                *id = Some(known);
            }
        }
        for (to, (index, known)) in respelled {
            let from = self.ids[index].clone();
            match known {
                None => self.repoint_changes(&from, to, Some(index)),
                // a path koil knows is always its own ID
                Some(known) if !self.diff.with_id.contains_key(&known) => {
                    let mut diff = std::mem::take(&mut self.diff);
                    diff.repoint(&from, to);
                    self.rekey(diff);
                }
                Some(_) => {}
            }
        }
    }

    /// `from` was renamed or moved to `to` on disk: every path koil keeps that is `from` or
    /// inside it follows it there (the IDs, the open dir, the changes, and the steps of undo),
    /// but an ID whose new path another ID has already, and the steps before an apply of the
    /// history that did it (another koil's, whose history a frontend shares): undoing that one
    /// puts it back at `from`, where those before it have it
    /// `from` is the path of the ID `index`, if it is one: if that was a file, no other ID can
    /// be inside it, so they are not all looked at (a thousand files renamed at once took a
    /// second)
    fn repoint(&mut self, from: &Path, to: &Path, index: Option<usize>) {
        self.repoint_changes(from, to, index);
        self.repoint_steps(from, to);
    }

    /// [`Koil::repoint`], but for the steps of undo
    fn repoint_changes(&mut self, from: &Path, to: &Path, index: Option<usize>) {
        let follow = |path: &mut PathBuf| {
            if let Some(new) = rebase(path, from, to) {
                *path = new;
            }
        };
        match index.filter(|i| self.seen.get(i).is_some_and(|s| !s.meta.is_dir)) {
            Some(index) => self.ids[index] = to.to_path_buf(),
            None => {
                let taken: HashSet<PathBuf> = (self.ids.iter())
                    .filter(|p| p.starts_with(to))
                    .cloned()
                    .collect();
                for path in &mut self.ids {
                    if let Some(new) = rebase(path, from, to)
                        && !taken.contains(&new)
                    {
                        *path = new;
                    }
                }
            }
        }
        follow(&mut self.current_dir);
        for (dir, _) in &mut self.dirs_seen {
            follow(dir);
        }
        for diff in self.diffs_mut() {
            diff.repoint(from, to);
        }
    }

    /// [`Koil::repoint`], for the steps of undo alone
    fn repoint_steps(&mut self, from: &Path, to: &Path) {
        let follow = |path: &mut PathBuf| {
            if let Some(new) = rebase(path, from, to) {
                *path = new;
            }
        };
        let undoes =
            |step: &Undo| matches!(step, Undo::Rename(at, back) if at == to && back == from);
        let by = (self.undo.iter()).rposition(|applied| applied.steps.iter().any(undoes));
        // as undo runs them, until one takes what was renamed away from `from`, or puts something
        // else there: for those after it, that is what is there
        let mut is_there = true;
        for applied in self.undo[by.map_or(0, |i| i + 1)..].iter_mut().rev() {
            follow(&mut applied.dir);
            for step in &mut applied.steps {
                if !is_there {
                    break;
                }
                is_there = step.paths_mut().iter().all(|path| *path != from);
                let puts = match step {
                    Undo::Trash(path) => {
                        follow(path);
                        continue;
                    }
                    Undo::Rename(at, back) => {
                        follow(at);
                        back
                    }
                    Undo::Restore(trashed) => &mut trashed.original,
                    Undo::Lost(path) => path,
                };
                if puts != from {
                    follow(puts);
                }
            }
        }
    }

    /// Resolve a [`ConflictKind::Renamed`]: it stays where it is on disk (`to`), and the rest
    /// of the paths user put it at are copies of it
    fn keep_on_disk(&mut self, index: usize, to: &Path, conflict: &Conflict) -> Vec<Edit> {
        let in_listing = self.current_listing.contains(&index);
        let entry = self.relative(to).map(|name| Entry {
            id: Some(conflict.id),
            name,
            is_dir: conflict.is_dir,
        });
        match (conflict.listed.first(), entry) {
            // user's first entry in the listing becomes it
            (Some(first), Some(entry)) if in_listing => vec![Edit::Change {
                from: first.clone(),
                to: entry,
            }],
            (Some(first), _) => {
                let (_, afters) = (self.diff.with_id.entry(index))
                    .or_insert_with(|| (to.to_path_buf(), Vec::new()));
                afters.push(to.to_path_buf());
                vec![Edit::Remove(first.clone())]
            }
            // the path it is renamed to is the last (see `Diff::compute_actions`)
            (None, entry) => {
                if let Some((before, afters)) = self.diff.with_id.get_mut(&index) {
                    afters.pop();
                    if !afters.iter().any(|a| a == to) {
                        afters.push(to.to_path_buf());
                    }
                    if afters.as_slice() == [before.as_path()] {
                        self.diff.with_id.remove(&index);
                    }
                }
                entry
                    .filter(|_| in_listing)
                    .map(Edit::Add)
                    .into_iter()
                    .collect()
            }
        }
    }
}

/// How many dirs inside a dir [`near`] looks in, so a gone path in a dir with thousands of them
/// is not looked for in each
const NEAR_DIRS: usize = 256;

/// Where to look for what is gone from `dir`, as a file manager moves it: in `dir` (renamed), in
/// a dir inside it (moved into it, if it has at most [`NEAR_DIRS`]), or in the dir it is in
/// (moved up)
fn near(dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(items) = read_here(dir) {
        let inside = (items.flatten())
            .filter(|item| item.file_type().is_ok_and(|t| t.is_dir()))
            .map(|item| dir.join(item.file_name()))
            .take(NEAR_DIRS + 1);
        let inside: Vec<PathBuf> = inside.collect();
        if inside.len() <= NEAR_DIRS {
            dirs.extend(inside);
        }
    }
    dirs.extend(dir.parent().map(Path::to_path_buf));
    dirs
}

/// The key of each path in `dir` (not inside its dirs) that is not in `known`, but the keys
/// that several share (see [`shared`])
fn keys_in(dir: &Path, known: &HashSet<&Path>) -> HashMap<FileKey, PathBuf> {
    let keys: Vec<(FileKey, PathBuf)> = read_keys(dir)
        .filter(|(_, path)| !known.contains(path.as_path()))
        .collect();
    let ambiguous = shared(keys.iter().map(|&(key, _)| key));
    (keys.into_iter())
        .filter(|(key, _)| !ambiguous.contains(key))
        .collect()
}

/// What is in `dir`, to look there for what is gone; `None` if it can not be read, or if it is in a
/// cloud still, as reading it would download what it has, only as something near it is gone
fn read_here(dir: &Path) -> Option<fs::ReadDir> {
    match is_in_cloud(dir) {
        true => None,
        false => fs::read_dir(disk::real(dir)).ok(),
    }
}

/// Each path in `dir` (not inside its dirs), with its key; none if it is not read (see
/// [`read_here`])
fn read_keys(dir: &Path) -> impl Iterator<Item = (FileKey, PathBuf)> {
    let items = read_here(dir);
    #[cfg(windows)]
    let numbers = (items.as_ref())
        .map(|_| crate::numbers::numbers_in(dir))
        .unwrap_or_default();
    let dir = dir.to_path_buf();
    (items.into_iter().flatten().flatten()).filter_map(move |item| {
        let key = FileKey::of(&item.metadata().ok()?)?;
        #[cfg(windows)]
        let key = key.numbered(numbers.get(&item.file_name()).copied());
        Some((key, dir.join(item.file_name())))
    })
}

/// The keys that more than one of `keys` has, which tell no file apart: hard links share one,
/// and where Windows keeps no number with a file, so do those made in the same tick of the clock
/// (see [`FileKey::is_its_own`])
fn shared(keys: impl IntoIterator<Item = FileKey>) -> HashSet<FileKey> {
    let mut once = HashSet::new();
    keys.into_iter().filter(|&key| !once.insert(key)).collect()
}
