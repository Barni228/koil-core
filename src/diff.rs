use crate::apply::{FileId, Undo, file_id, same_entry};
use crate::serde_path::Repr;
use crate::spelling::Spelling;
use crate::{Action, disk, on_disk, planner, rebase};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};

/// The path an ID had before, and the paths it has after
type Change = (PathBuf, Vec<PathBuf>);

/// Each ID, with its change
type WithId = HashMap<usize, Change>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diff {
    /// ID, which points to the name it had before, and names that now it has after
    #[serde(with = "with_id")]
    pub with_id: WithId,
    /// A new path without ID, true if it is a directory
    #[serde(with = "without_id")]
    pub without_id: HashMap<PathBuf, bool>,
    /// The paths that an ID has after as it was written there to move it (see
    /// [`crate::Id::moving`]), so it is not at the path it had, and is again once none of them
    /// is left; or none, while something else is put there, which it waits for (see
    /// [`Diff::stay`])
    #[serde(default, with = "moving")]
    pub moving: HashMap<usize, BTreeSet<PathBuf>>,
}

/// [`Diff::with_id`], with its paths as [`crate::serde_path`] keeps them
mod with_id {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        with_id: &WithId,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let kept = with_id.iter().map(|(index, (before, afters))| {
            let afters: Vec<Repr> = afters.iter().map(|p| Repr::from(p.as_path())).collect();
            (index, (Repr::from(before.as_path()), afters))
        });
        serializer.collect_map(kept)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<WithId, D::Error> {
        let kept = HashMap::<usize, (Repr, Vec<Repr>)>::deserialize(deserializer)?;
        let paths = kept.into_iter().map(|(index, (before, afters))| {
            let afters = afters.into_iter().map(PathBuf::from).collect();
            (index, (before.into(), afters))
        });
        Ok(paths.collect())
    }
}

/// [`Diff::moving`], with its paths as [`crate::serde_path`] keeps them
mod moving {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        moving: &HashMap<usize, BTreeSet<PathBuf>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let kept = moving.iter().map(|(index, paths)| {
            let paths: Vec<Repr> = paths.iter().map(|p| Repr::from(p.as_path())).collect();
            (index, paths)
        });
        serializer.collect_map(kept)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<HashMap<usize, BTreeSet<PathBuf>>, D::Error> {
        let kept = HashMap::<usize, Vec<Repr>>::deserialize(deserializer)?;
        Ok(kept
            .into_iter()
            .map(|(index, paths)| (index, paths.into_iter().map(PathBuf::from).collect()))
            .collect())
    }
}

/// [`Diff::without_id`] as pairs, with its paths as [`crate::serde_path`] keeps them: one that
/// is not Unicode can not be a key in JSON
mod without_id {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        without_id: &HashMap<PathBuf, bool>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(
            without_id
                .iter()
                .map(|(p, is_dir)| (Repr::from(p.as_path()), is_dir)),
        )
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<HashMap<PathBuf, bool>, D::Error> {
        let kept = Vec::<(Repr, bool)>::deserialize(deserializer)?;
        Ok(kept
            .into_iter()
            .map(|(p, is_dir)| (p.into(), is_dir))
            .collect())
    }
}

impl Diff {
    /// Set the path this index had before, keeping its afters
    pub fn set_before(&mut self, index: usize, before_path: PathBuf) {
        self.with_id.entry(index).or_default().0 = before_path;
    }

    /// Add an after value for this index, if it is not there already
    pub fn push_after(&mut self, index: usize, after_path: PathBuf) {
        let afters = &mut self.with_id.entry(index).or_default().1;
        if !afters.contains(&after_path) {
            afters.push(after_path);
        }
    }

    /// Move this index to `after`, one of the paths it has after, rather than copy it there: it
    /// is not at the path it had before, for as long as `after` is one of them (see
    /// [`Diff::moving`])
    pub fn move_to(&mut self, index: usize, after: PathBuf) {
        if let Some((before, afters)) = self.with_id.get_mut(&index) {
            afters.retain(|p| p != before);
            self.moving.entry(index).or_default().insert(after);
        }
    }

    /// Whether `path` is one that the ID at `index` was written at to move it there
    pub fn is_moving_to(&self, index: usize, path: &Path) -> bool {
        self.moving.get(&index).is_some_and(|to| to.contains(path))
    }

    /// Whether the ID at `index` was written anywhere to move it there, also if it is not
    /// anymore, and waits for its place (see [`Diff::stay`])
    pub fn is_moving(&self, index: usize) -> bool {
        self.moving.contains_key(&index)
    }

    /// The paths that the ID at `index` was written at to move it there, none if it was not
    pub fn moving(&self, index: usize) -> impl Iterator<Item = &PathBuf> {
        self.moving.get(&index).into_iter().flatten()
    }

    /// Whether the ID at `index` is gone from the path it had for another reason than that it
    /// was written somewhere to move it: its entry was deleted there
    pub fn is_taken_away(&self, index: usize) -> bool {
        (self.with_id.get(&index)).is_some_and(|(before, afters)| !afters.contains(before))
            && !self.is_moving(index)
    }

    /// Have each ID in `indexes` at the path it had, as no path it was moved to is left (see
    /// [`Diff::moving`]), but where something else is put there (or, for a file, in a dir made
    /// there), or where a dir it is in takes it, which takes its place: it is deleted then, for as
    /// long as that is there
    pub fn stay(&mut self, indexes: &[usize]) {
        if indexes.is_empty() {
            return;
        }
        let spelling = Spelling::default();
        let afters = self.with_id.values().flat_map(|(_, afters)| afters);
        // once, as thousands can be moved at once
        let put: HashSet<PathBuf> = (self.without_id.keys().chain(afters))
            .map(|path| spelling.key(path).into_owned())
            .collect();
        let mut around: HashSet<&Path> = HashSet::new();
        for path in &put {
            for dir in path.ancestors().skip(1) {
                // if it was added already, so were the dirs it is in
                if !around.insert(dir) {
                    break;
                }
            }
        }
        // where the dirs they are in take them, those of them that are renamed
        let outcome = self.outcome();
        let taken_along: HashSet<usize> = (indexes.iter().copied())
            .filter(|index| {
                self.with_id.get(index).is_some_and(|(before, _)| {
                    let way = outcome.way(before);
                    way.deleted.is_none()
                        && way.to != *before
                        && put.contains(spelling.key(&way.to).as_ref())
                })
            })
            .collect();
        for index in indexes {
            self.moving.remove(index);
            let Some(change) = self.with_id.get_mut(index) else {
                continue;
            };
            let (before, afters) = change;
            if !afters.contains(before) {
                let key = spelling.key(before);
                let is_put_in = || around.contains(key.as_ref()) && !disk::is_dir(before);
                if put.contains(key.as_ref()) || is_put_in() || taken_along.contains(index) {
                    self.moving.insert(*index, BTreeSet::new());
                    continue;
                }
                afters.push(before.clone());
            }
            if unchanged(change) {
                self.with_id.remove(index);
            }
        }
    }

    /// Take the change of `index` back
    pub fn forget(&mut self, index: usize) {
        self.with_id.remove(&index);
        self.moving.remove(&index);
    }

    /// Have each ID in [`Diff::moving`] only at paths it still has after, and none that is at
    /// the path it had: it was moved there already, or was put back there
    pub fn tidy(&mut self) {
        let with_id = &self.with_id;
        self.moving.retain(|index, paths| {
            let Some((before, afters)) = with_id.get(index) else {
                return false;
            };
            let waits = paths.is_empty();
            paths.retain(|path| afters.contains(path));
            (waits || !paths.is_empty()) && !afters.contains(before)
        });
    }

    /// Have every path of this diff that is `from`, or inside it, follow what was there to `to`,
    /// but not where something else is put at `from` itself: it goes there, not where what was
    /// there went
    pub fn repoint(&mut self, from: &Path, to: &Path) {
        let followed = |path: PathBuf, stays: bool| match rebase(&path, from, to) {
            Some(new) if !stays || path != from => new,
            _ => path,
        };
        self.without_id = (std::mem::take(&mut self.without_id).into_iter())
            .map(|(path, is_dir)| (followed(path, true), is_dir))
            .collect();
        for (index, (before, afters)) in &mut self.with_id {
            let is_other = before != from;
            for path in std::iter::once(before).chain(afters) {
                *path = followed(std::mem::take(path), is_other);
            }
            if let Some(paths) = self.moving.get_mut(index) {
                *paths = (std::mem::take(paths).into_iter())
                    .map(|path| followed(path, is_other))
                    .collect();
            }
        }
    }

    /// This diff with the change of each ID under the index that `index` gives for it
    pub fn rekeyed(self, index: impl Fn(usize) -> usize) -> Diff {
        fn rekey<T>(map: HashMap<usize, T>, index: impl Fn(usize) -> usize) -> HashMap<usize, T> {
            map.into_iter().map(|(i, what)| (index(i), what)).collect()
        }
        Diff {
            with_id: rekey(self.with_id, &index),
            without_id: self.without_id,
            moving: rekey(self.moving, &index),
        }
    }

    /// Has the path that each ID in `indexes` is renamed to last, if it has several and does not
    /// stay, as [`Diff::actions`] and the rest take the last one for it, and the others for
    /// copies: the path that is the one it had in another case, on a filesystem that ignores
    /// it, as nothing can be copied there; else one that it was written at to move it there, if
    /// there is any (see [`Diff::moving`]); and of those the one in `was`, which it was renamed to
    /// before, or it would change with each update that lists its paths in another order
    /// (what changes inside a dir goes with the rename, not the copies)
    pub fn renamed_last(
        &mut self,
        indexes: impl IntoIterator<Item = usize>,
        was: &HashMap<usize, PathBuf>,
    ) {
        for index in indexes {
            let Some((before, afters)) = self.with_id.get_mut(&index) else {
                continue;
            };
            if afters.len() < 2 || afters.contains(before) {
                continue;
            }
            let moving = self.moving.get(&index).filter(|to| !to.is_empty());
            let itself = afters
                .iter()
                .position(|a| on_disk(a) && same_entry(before, a).unwrap_or(false));
            let picked = || {
                let can = |a: &PathBuf| moving.is_none_or(|to| to.contains(a));
                let was = was.get(&index).filter(|was| can(was));
                was.and_then(|was| afters.iter().position(|a| a == was))
                    .or_else(|| moving.and_then(|_| afters.iter().rposition(can)))
            };
            if let Some(i) = itself.or_else(picked) {
                let to = afters.remove(i);
                afters.push(to);
            }
        }
    }

    /// Where the IDs that have several paths, and not the one they had, are renamed to (see
    /// [`Diff::renamed_last`])
    pub fn renamed_and_copied(&self) -> HashMap<usize, PathBuf> {
        (self.with_id.iter())
            .filter(|(_, (before, afters))| afters.len() > 1 && !afters.contains(before))
            .filter_map(|(&index, (_, afters))| Some((index, afters.last()?.clone())))
            .collect()
    }

    /// Whether this diff changes nothing: every ID is only at the path it had (or not in it at
    /// all), and nothing is new
    pub fn is_empty(&self) -> bool {
        self.without_id.is_empty() && self.with_id.values().all(unchanged)
    }

    /// Takes `changes` (actions of [`Diff::actions`]) out of this diff, as if user never made
    /// them (see [`crate::Koil::discard_only`]): what they create or copy is not made, and what
    /// they delete or rename stays where it is
    pub fn without(&mut self, changes: &[Action]) {
        // the ID that is at each path, as there can be thousands of changes
        let ids: HashMap<PathBuf, usize> = (self.with_id.iter())
            .map(|(&index, (before, _))| (before.clone(), index))
            .collect();
        for change in changes {
            match change {
                Action::CreateFile(path) | Action::CreateDir(path) => {
                    // a missing parent is not in the diff, it goes with what is inside it
                    self.without_id.remove(path);
                }
                Action::DeleteFile(path) | Action::DeleteDir(path) => {
                    if let Some(index) = ids.get(path) {
                        self.with_id.remove(index);
                    }
                }
                Action::Copy(from, to) | Action::Rename(from, to) => {
                    let copied = ids.get(from).and_then(|i| self.with_id.get_mut(i));
                    if let Some((_, afters)) = copied {
                        afters.retain(|p| p != to);
                        // not moved, so it stays where it is
                        if matches!(change, Action::Rename(..)) {
                            afters.push(from.clone());
                        }
                    }
                }
            }
        }
        self.with_id.retain(|_, change| !unchanged(change));
        self.tidy();
    }

    /// What is left of this diff once `steps` ran, what [`planner::plan_actions`] made of some
    /// of its actions, in the order they ran (see [`crate::Koil::apply_only`]), each with
    /// whether it moved or deleted a dir: what they made is not new anymore, what they deleted
    /// is gone with what was inside it, and the rest follows what they moved: an ID's path, and
    /// a path written inside a renamed dir, which goes with it (see [`Outcome::way`]), but
    /// not one written where the dir was, which the rename freed for it, nor one written inside
    /// a file, which has nothing inside: it goes in the new dir made there
    pub fn after_steps<'a>(&mut self, steps: impl IntoIterator<Item = (&'a Action, bool)>) {
        let mut paths = Paths::of(self);
        let mut back = Vec::new();
        // the temp paths copies were made at first, by the IDs they copy, to go where they go
        let mut temps: HashMap<&Path, usize> = HashMap::new();
        for (step, is_dir) in steps {
            match step {
                Action::CreateFile(path) | Action::CreateDir(path) => {
                    self.without_id.remove(path);
                    paths.remove(path, At::New);
                }
                Action::DeleteFile(path) | Action::DeleteDir(path) => {
                    self.deleted(path, is_dir, &mut paths, &mut back);
                }
                Action::Copy(from, to) => {
                    if let Some(index) = paths.id_at(from)
                        && !self.drop_after(index, to, &mut paths)
                    {
                        temps.insert(to, index);
                    }
                }
                Action::Rename(from, to) => match temps.remove(from.as_path()) {
                    Some(index) => {
                        self.drop_after(index, to, &mut paths);
                    }
                    None => self.follow(from, to, is_dir, &mut paths),
                },
            }
        }
        self.stay(&back);
        self.with_id.retain(|_, change| !unchanged(change));
        self.tidy();
    }

    /// What is left of this diff once the undo `steps` ran, in the order they ran (see
    /// [`crate::Koil::unapply`], when one fails), each with whether it moved or trashed a dir:
    /// as [`Diff::after_steps`] has it, what they trashed is gone with what was inside it, and
    /// the rest follows what they moved; a path they restored is not new anymore
    pub fn after_undo<'a>(&mut self, steps: impl IntoIterator<Item = (&'a Undo, bool)>) {
        let mut paths = Paths::of(self);
        let mut back = Vec::new();
        for (step, is_dir) in steps {
            match step {
                Undo::Trash(path) => self.deleted(path, is_dir, &mut paths, &mut back),
                Undo::Restore(trashed) => {
                    self.without_id.remove(&trashed.original);
                    paths.remove(&trashed.original, At::New);
                }
                Undo::Rename(from, to) => self.follow(from, to, is_dir, &mut paths),
                // never runs: what it brings back was deleted for good
                Undo::Lost(_) => {}
            }
        }
        self.stay(&back);
        self.with_id.retain(|_, change| !unchanged(change));
        self.tidy();
    }

    /// Takes `after` out of the paths the ID at `index` has after, and says whether it was one
    /// (else a copy went to a temp path first)
    fn drop_after(&mut self, index: usize, after: &Path, paths: &mut Paths) -> bool {
        let Some((_, afters)) = self.with_id.get_mut(&index) else {
            return false;
        };
        let had = afters.len();
        afters.retain(|p| p != after);
        paths.remove(after, At::After(index));
        afters.len() != had
    }

    /// What is left once `path` is deleted: what was inside it (if `is_dir`) went to the trash
    /// with it, and a path written inside it would make a new dir there, so what is put there is
    /// left where it is (as the trash has what applying it all would put there): what was only
    /// put there goes in `back`, for [`Diff::stay`]
    fn deleted(&mut self, path: &Path, is_dir: bool, paths: &mut Paths, back: &mut Vec<usize>) {
        for (at, what) in paths.take(path, is_dir) {
            match what {
                At::Before(index) => {
                    // with where it goes
                    for after in self.with_id.remove(&index).into_iter().flat_map(|c| c.1) {
                        paths.remove(&after, At::After(index));
                    }
                }
                // what is put at the path itself is still to be made
                _ if at == path => {
                    let gone = matches!(what, At::After(i) if !self.with_id.contains_key(&i));
                    if !gone {
                        paths.add(at, what);
                    }
                }
                At::After(index) => {
                    self.drop_after(index, &at, paths);
                    let left = self.with_id.get(&index);
                    if left.is_some_and(|(_, afters)| afters.is_empty()) {
                        back.push(index);
                    }
                }
                At::New => {
                    self.without_id.remove(&at);
                }
            }
        }
    }

    /// What is left once `from` is renamed to `to`: an ID that was at it, or inside it (if
    /// `is_dir`), is where it went, and so is a path written inside it
    fn follow(&mut self, from: &Path, to: &Path, is_dir: bool, paths: &mut Paths) {
        for (at, what) in paths.take(from, is_dir) {
            // what is put at the path itself goes where it was
            if at == from && !matches!(what, At::Before(_)) {
                paths.add(at, what);
                continue;
            }
            let new = rebase(&at, from, to).unwrap();
            match what {
                At::Before(index) => {
                    if let Some((before, _)) = self.with_id.get_mut(&index) {
                        *before = new.clone();
                    }
                }
                At::After(index) => {
                    let afters = self.with_id.get_mut(&index).map(|(_, afters)| afters);
                    for after in afters.into_iter().flatten().filter(|p| **p == at) {
                        *after = new.clone();
                    }
                    if let Some(paths) = self.moving.get_mut(&index)
                        && paths.remove(&at)
                    {
                        paths.insert(new.clone());
                    }
                }
                At::New => {
                    if let Some(is_dir) = self.without_id.remove(&at) {
                        self.without_id.insert(new.clone(), is_dir);
                    }
                }
            }
            paths.add(new, what);
        }
    }

    /// What this diff copies to `path`, as [`Diff::actions`] does, if it copies anything there
    pub fn copied_from(&self, path: &Path) -> Option<&Path> {
        self.with_id.values().find_map(|(before, afters)| {
            let copied = before != path
                && afters.iter().any(|a| a == path)
                // else its last path is where it is renamed to
                && (afters.contains(before) || afters.last().is_some_and(|a| a != path));
            copied.then_some(before.as_path())
        })
    }

    /// Return true if `path` is a dir that does not exist yet, but will after this diff
    /// Either it is created, or something new is placed inside it
    pub fn creates_dir(&self, path: &Path) -> bool {
        let afters = self.with_id.values().flat_map(|(_, afters)| afters);
        self.without_id.get(path) == Some(&true)
            || (self.without_id.keys().chain(afters)).any(|p| p != path && p.starts_with(path))
    }

    /// Dirs that are neither on disk nor created in this diff, but something new is placed
    /// inside them, so they must be created too
    /// A file that is moved away or deleted is not on disk then, so a dir is made where it was
    pub fn missing_parents(&self) -> BTreeSet<PathBuf> {
        // a set, as thousands of paths can be moved into a new dir
        let afters: HashSet<&Path> = (self.with_id.values())
            .flat_map(|(_, a)| a.iter().map(PathBuf::as_path))
            .collect();
        let spelling = Spelling::default();
        let gone = self.gone_files(&spelling);
        let mut missing = BTreeSet::new();
        for path in self
            .without_id
            .keys()
            .map(PathBuf::as_path)
            .chain(afters.iter().copied())
        {
            for parent in path.ancestors().skip(1) {
                let exists = parent.as_os_str().is_empty()
                    || on_disk(parent) && !gone.contains(spelling.key(parent).as_ref())
                    || self.without_id.contains_key(parent)
                    // a dir that was renamed or copied to this path
                    || afters.contains(parent);
                // if it was added already, so were its parents
                if exists || !missing.insert(parent.to_path_buf()) {
                    break;
                }
            }
        }
        missing
    }

    /// The files this diff moves away or deletes, which have nothing inside, so what is put
    /// inside one goes in a new dir made there (see [`planner::order`]), by their keys
    fn gone_files(&self, spelling: &Spelling) -> HashSet<PathBuf> {
        (self.with_id.values())
            .filter(|(before, afters)| !afters.contains(before) && !disk::is_dir(before))
            .map(|(before, _)| spelling.key(before).into_owned())
            .collect()
    }

    /// Compute actions required to resolve this diff, in the order they can run
    pub fn compute_actions(self) -> Vec<Action> {
        planner::plan_actions(&self.actions(), on_disk, disk::is_dir)
    }

    /// The actions required to resolve this diff, in no particular order, and with rename
    /// cycles not broken yet (see [`planner::plan_actions`])
    pub fn actions(self) -> Vec<Action> {
        let mut actions: Vec<Action> = self
            .missing_parents()
            .into_iter()
            .map(Action::CreateDir)
            .collect();

        // Creates
        for (path, is_dir) in self.without_id {
            if is_dir {
                actions.push(Action::CreateDir(path))
            } else {
                actions.push(Action::CreateFile(path))
            }
        }

        for (_id, (before, mut after)) in self.with_id {
            // Deletes
            // if this id no longer has a path, then it was removed
            if after.is_empty() {
                if disk::is_dir(&before) {
                    actions.push(Action::DeleteDir(before.clone()));
                } else {
                    actions.push(Action::DeleteFile(before.clone()));
                }
                continue;
            }

            // Renames / Copy
            // if the old path still exists, remove it, to avoid copy(A, A)
            if let Some(i) = after.iter().position(|p| p == &before) {
                after.swap_remove(i);
            // if the original name no longer exists, then there was a rename
            } else {
                // the last one, see `renamed_last`
                let renamed_to = after.pop().unwrap();
                actions.push(Action::Rename(before.clone(), renamed_to));
            }

            // every name that is not original must be a copy
            for path in after {
                actions.push(Action::Copy(before.clone(), path));
            }
        }

        actions
    }
}

/// The paths of a [`Diff`], each with what it has there, in order, so what is inside a dir comes
/// right after it: what a step changes is found without going through all of them, as thousands
/// can run (applying 8,000 renames took 16 s, nearly all of it in that)
struct Paths(BTreeMap<PathBuf, Vec<At>>);

/// What a [`Diff`] has at a path
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// It is where the ID at this index was before
    Before(usize),
    /// It is one of the paths that ID has after
    After(usize),
    /// It is a new path, without an ID
    New,
}

impl Paths {
    fn of(diff: &Diff) -> Paths {
        let mut paths = Paths(BTreeMap::new());
        for (&index, (before, afters)) in &diff.with_id {
            paths.add(before.clone(), At::Before(index));
            for after in afters {
                paths.add(after.clone(), At::After(index));
            }
        }
        for path in diff.without_id.keys() {
            paths.add(path.clone(), At::New);
        }
        paths
    }

    fn add(&mut self, path: PathBuf, what: At) {
        self.0.entry(path).or_default().push(what);
    }

    fn remove(&mut self, path: &Path, what: At) {
        if let Some(there) = self.0.get_mut(path) {
            there.retain(|&w| w != what);
            if there.is_empty() {
                self.0.remove(path);
            }
        }
    }

    /// The index of the ID that was at `path` before
    fn id_at(&self, path: &Path) -> Option<usize> {
        self.0.get(path)?.iter().find_map(|what| match what {
            At::Before(index) => Some(*index),
            _ => None,
        })
    }

    /// Takes out what is at `path`, and inside it if it `is_dir`
    fn take(&mut self, path: &Path, is_dir: bool) -> Vec<(PathBuf, At)> {
        let from_it = (Bound::Included(path), Bound::Unbounded);
        let there: Vec<PathBuf> = (self.0.range::<Path, _>(from_it))
            .take_while(|(p, _)| {
                if is_dir {
                    p.starts_with(path)
                } else {
                    *p == path
                }
            })
            .map(|(p, _)| p.clone())
            .collect();
        (there.into_iter())
            .flat_map(|p| {
                let what = self.0.remove(&p).unwrap_or_default();
                what.into_iter().map(move |what| (p.clone(), what))
            })
            .collect()
    }
}

/// Whether an ID's change (its path before, and those after) changes nothing: it is only at
/// the path it had
fn unchanged((before, afters): &Change) -> bool {
    afters.as_slice() == [before.as_path()]
}

/// What a [`Diff`] does to the paths it changes, to check a path written in a listing against
/// the rest of it (see [`Diff::outcome`])
pub struct Outcome<'a> {
    /// The paths it makes or leaves a file at, by their [`Spelling::key`]
    files: HashSet<PathBuf>,
    spelling: Spelling,
    /// The files it moves away or deletes, see [`Diff::gone_files`]
    gone: HashSet<PathBuf>,
    /// The dirs it deletes
    deleted: HashSet<&'a Path>,
    /// Where each dir it renames goes, as [`Diff::actions`] picks it
    renamed: HashMap<&'a Path, &'a Path>,
    /// The dirs it renames or copies, by where to, and whether it is a copy
    brings: HashMap<&'a Path, (&'a Path, bool)>,
    diff: &'a Diff,
    /// Its changes by the files they are of, only read for a path that none of them has (see
    /// [`Outcome::frees`])
    by_file: OnceCell<HashMap<FileId, Vec<&'a Change>>>,
}

impl Diff {
    /// See [`Outcome`]
    pub fn outcome(&self) -> Outcome<'_> {
        let spelling = Spelling::default();
        let mut files: HashSet<PathBuf> = (self.without_id.iter())
            .filter(|(_, is_dir)| !**is_dir)
            .map(|(path, _)| spelling.key(path).into_owned())
            .collect();
        let mut deleted = HashSet::new();
        let mut renamed = HashMap::new();
        let mut brings = HashMap::new();
        for (before, afters) in self.with_id.values() {
            if !disk::is_dir(before) {
                files.extend(afters.iter().map(|path| spelling.key(path).into_owned()));
                continue;
            }
            let moved = afters.last().filter(|_| !afters.contains(before));
            for after in afters.iter().filter(|after| *after != before) {
                brings.insert(after.as_path(), (before.as_path(), Some(after) != moved));
            }
            match afters.last() {
                None => {
                    deleted.insert(before.as_path());
                }
                Some(to) if !afters.contains(before) => {
                    renamed.insert(before.as_path(), to.as_path());
                }
                _ => {}
            }
        }
        let gone = self.gone_files(&spelling);
        Outcome {
            files,
            spelling,
            gone,
            deleted,
            renamed,
            brings,
            diff: self,
            by_file: OnceCell::new(),
        }
    }
}

impl Outcome<'_> {
    /// Whether it deletes or moves away what is at `path` on disk, so something else can be
    /// there: also if it has it at another path, as a name that only differs in case is on a
    /// filesystem that ignores case. That is asked of the disk for each change once, not for
    /// each path (a thousand files renamed to each other's names took a second)
    pub fn frees(&self, path: &Path) -> bool {
        if self.takes_file(path) || self.deleted.contains(path) || self.renamed.contains_key(path) {
            return true;
        }
        let Ok(file) = file_id(path) else {
            return false;
        };
        let by_file = self.by_file.get_or_init(|| {
            let mut by_file: HashMap<FileId, Vec<&Change>> = HashMap::new();
            for change in self.diff.with_id.values() {
                if let Ok(file) = file_id(&change.0) {
                    by_file.entry(file).or_default().push(change);
                }
            }
            by_file
        });
        // not another name (a hard link) of the file, which stays
        (by_file.get(&file).into_iter().flatten())
            .filter(|(before, _)| same_entry(before, path).unwrap_or(false))
            .any(|(before, afters)| {
                // it stays there under its own name, or under this one
                !afters.iter().any(|a| a == path || a == before)
            })
    }

    /// Whether it moves away or deletes the file at `path`
    pub fn takes_file(&self, path: &Path) -> bool {
        self.gone.contains(self.spelling.key(path).as_ref())
    }

    /// Whether it makes or leaves a file at `path`
    pub fn has_file(&self, path: &Path) -> bool {
        self.files.contains(self.spelling.key(path).as_ref())
    }

    /// Where the rename of `path` takes it, `None` if it is not renamed
    pub fn renamed_to(&self, path: &Path) -> Option<&Path> {
        self.renamed.get(path).copied()
    }

    /// Where what is written at `path` goes while the changes are applied: a path inside a dir
    /// that is renamed is inside the old one, so it goes with it (see
    /// [`planner::plan_actions`]), and again with a dir that is renamed around where that goes,
    /// as it was before: what is there after is another one
    pub fn way(&self, path: &Path) -> Way<'_> {
        let mut way = Way {
            by: Vec::new(),
            deleted: None,
            to: path.to_path_buf(),
        };
        let mut at = path;
        // the closest dir around it that goes somewhere takes it along
        while let Some(dir) = (at.ancestors().skip(1))
            .find(|dir| self.deleted.contains(dir) || self.renamed.contains_key(dir))
        {
            let Some((&dir, &to)) = self.renamed.get_key_value(dir) else {
                way.deleted = self.deleted.get(dir).copied();
                break;
            };
            // dirs moved into each other go round
            if way.by.contains(&dir) {
                break;
            }
            way.by.push(dir);
            way.to = rebase(&way.to, dir, to).unwrap();
            at = to;
        }
        way
    }

    /// Whether anything is brought anywhere in a dir that is renamed or copied, see
    /// [`Outcome::brought`]
    pub fn brings_any(&self) -> bool {
        !self.brings.is_empty()
    }

    /// The dir around `path` that is renamed or copied there, so what it has is there too
    pub fn brought_in(&self, path: &Path) -> Option<&Path> {
        let around = || path.ancestors().skip(1);
        let dir = around().find(|dir| self.brings.contains_key(dir))?;
        // what is written in a dir that is there now goes in that one
        let there = around().find(|p| disk::is_dir(p));
        match there.is_some_and(|there| there.starts_with(dir)) {
            true => None,
            false => self.brings.get_key_value(dir).map(|(dir, _)| *dir),
        }
    }

    /// What is on disk that will be at `path`, as a dir around it is renamed or copied there with
    /// it, unless the changes move or delete it (which a copy is made before)
    pub fn brought(&self, path: &Path) -> Option<PathBuf> {
        let dir = self.brought_in(path)?;
        let (source, copied) = self.brings[dir];
        let there = rebase(path, dir, source)?;
        let goes = |p: &Path| self.deleted.contains(p) || self.renamed.contains_key(p);
        let around = |there: &Path| {
            (there.ancestors().skip(1))
                .take_while(|p| *p != source)
                .any(goes)
        };
        let stays = |there: &Path| copied || !(around(there) || self.frees(there));
        (on_disk(&there) && stays(&there)).then_some(there)
    }
}

/// Where a path written in a listing goes, see [`Outcome::way`]
pub struct Way<'a> {
    /// The dirs that take it along, in order
    pub by: Vec<&'a Path>,
    /// The deleted dir it is in at the end, if it is in one
    pub deleted: Option<&'a Path>,
    /// Where it is at the end
    pub to: PathBuf,
}

/// The first of `actions` (see [`Diff::actions`]) that moves a dir into itself, by moving it
/// into another that is moved into it, in any listing, or copies one into itself: `update` rejects
/// it in the listing where one of them is written, but what was a copy into the other is a move
/// once the entry it is of is deleted in another listing, where there is no entry to say it of, and
/// another program can rename a dir to one that its copy goes in
pub fn goes_into_itself(actions: &[Action]) -> Option<&Action> {
    // a file takes nothing along: what goes in it goes in the new dir made at its path
    let renamed: HashMap<&Path, &Path> = (actions.iter())
        .filter_map(|action| match action {
            Action::Rename(from, to) if disk::is_dir(from) => Some((from.as_path(), to.as_path())),
            _ => None,
        })
        .collect();
    let spelling = Spelling::default();
    (actions.iter()).find(|action| {
        let (from, to) = match action {
            Action::Rename(from, to) => (from, to),
            Action::Copy(from, to) => {
                let (from_key, to_key) = (spelling.key(from), spelling.key(to));
                return to_key != from_key && to_key.starts_with(&from_key) && disk::is_dir(from);
            }
            _ => return false,
        };
        let mut at = to.as_path();
        // each takes it along once at most
        for _ in 0..renamed.len() {
            let Some(dir) = at.ancestors().skip(1).find(|dir| renamed.contains_key(dir)) else {
                return false;
            };
            if dir == from {
                return true;
            }
            at = renamed[dir];
        }
        false
    })
}

/// The first of `actions` that puts something in a path where others put a file, and that file:
/// `update` rejects it in the listing where that is written, but not where a dir was at its path,
/// which was renamed and took along what goes in it, once another program deletes that dir
pub fn goes_in_a_file(actions: &[Action]) -> Option<(&Action, &Path)> {
    let spelling = Spelling::default();
    let files: HashMap<PathBuf, &Path> = (actions.iter())
        .filter_map(|action| match action {
            Action::CreateFile(to) => Some(to),
            Action::Rename(from, to) | Action::Copy(from, to) if !disk::is_dir(from) => Some(to),
            _ => None,
        })
        .map(|to| (spelling.key(to).into_owned(), to.as_path()))
        .collect();
    (actions.iter()).find_map(|action| {
        let key = spelling.key(action.creates()?);
        let file = (key.ancestors().skip(1)).find_map(|dir| files.get(dir))?;
        // a dir that is there still goes away for the file, with what is put in it before that
        (!disk::is_dir(file)).then_some((action, *file))
    })
}

/// The first of `actions` that puts something where a dir that others copy or rename brings
/// something with it: `update` rejects it in the listing where one of them is written (see
/// `Koil::clashes`), but a dir can become a copy, which has all that is in it, in another listing,
/// where it is moved to after
pub fn goes_where_brought(actions: &[Action]) -> Option<&Action> {
    let spelling = Spelling::default();
    let key = |path: &Path| spelling.key(path).into_owned();
    // each dir by where it goes, and whether it stays where it is too
    let brings: HashMap<PathBuf, (&Path, bool)> = (actions.iter())
        .filter_map(|action| match action {
            Action::Rename(from, to) => Some((from, to, false)),
            Action::Copy(from, to) => Some((from, to, true)),
            _ => None,
        })
        .filter(|(from, ..)| disk::is_dir(from))
        .map(|(from, to, copied)| (key(to), (from.as_path(), copied)))
        .collect();
    if brings.is_empty() {
        return None;
    }
    let removed: HashSet<PathBuf> = actions
        .iter()
        .filter_map(Action::removes)
        .map(key)
        .collect();
    (actions.iter()).find(|action| {
        let Some(path) = action.creates() else {
            return false;
        };
        let around = || path.ancestors().skip(1);
        let Some((dir, &(source, copied))) =
            around().find_map(|dir| Some((dir, brings.get(&*spelling.key(dir))?)))
        else {
            return false;
        };
        // what is written in a dir that is there now goes in that one
        if around()
            .find(|p| disk::is_dir(p))
            .is_some_and(|p| p.starts_with(dir))
        {
            return false;
        }
        let there = rebase(path, dir, source).expect("the dir is around it");
        // a copy is made before anything in it changes
        let goes = || {
            (there.ancestors().take_while(|p| *p != source))
                .any(|p| removed.contains(&*spelling.key(p)))
        };
        // `mkdir -p` does nothing to a dir that is already there
        let is_same = matches!(action, Action::CreateDir(_)) && disk::is_dir(&there);
        on_disk(&there) && !is_same && (copied || !goes())
    })
}
