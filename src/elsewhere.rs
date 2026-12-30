//! What is pending elsewhere than in the open listing, which [`Koil::update`] leaves as it is, see
//! [`Koil::keep_elsewhere`]

use crate::Koil;
use crate::diff::Diff;
use crate::disk;
use crate::pattern::View;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

impl Koil {
    /// Keep the changes that are pending elsewhere than in the open listing (in other listings,
    /// or in this one under names that it does not show, like `dir/a`) for
    /// [`Koil::back_elsewhere`], and give their number: the one of those kept that are the
    /// same, if there are
    ///
    /// What an update moves out of the listing is not in it anymore, so the next one leaves it
    /// where it is, also when user's undo gave the listing the entry back: then it was a copy,
    /// and a new file made so stayed with nothing to show it. A frontend whose undo gives
    /// `update` an older listing keeps them after each update, with the text it shows then,
    /// and goes back to those of the text that is shown after an undo or a redo
    ///
    /// They follow what [`Koil::sync`] finds, and are forgotten by what applies or undoes
    /// changes (but [`Koil::unapply`] has those of its [`Pending`](crate::Pending) again)
    pub fn keep_elsewhere(&mut self) -> usize {
        let now = disk::once(|| self.diff_elsewhere(&self.view()));
        if let Some(kept) = self.elsewhere.iter().rposition(|kept| *kept == now) {
            return kept;
        }
        self.elsewhere.push(now);
        self.elsewhere.len() - 1
    }

    /// Have the changes that [`Koil::keep_elsewhere`] kept as `kept` pending elsewhere, in place
    /// of those that are now. What is pending in the open listing is what the next
    /// [`Koil::update`] reads
    pub fn back_elsewhere(&mut self, kept: usize) {
        if let Some(kept) = self.elsewhere.get(kept) {
            let old = std::mem::replace(&mut self.diff, kept.clone());
            self.keep_taken_out(&old);
        }
    }

    /// Forget what [`Koil::keep_elsewhere`] kept, as a listing is shown that no older one can
    /// come back in the place of
    pub fn forget_elsewhere(&mut self) {
        self.elsewhere.clear();
        self.taken_out = Diff::default();
    }

    /// Keep what `old`, the diff until now, has in a dir that is deleted and the diff does not
    /// have anymore: user's undo can bring it back, and [`Koil::update`] then takes it, as when
    /// it was still there. What is new in such a dir is an error, which it was too, so a
    /// listing that user's undo gave back could not be read, nor left
    pub(crate) fn keep_taken_out(&mut self, old: &Diff) {
        // no dir is deleted: almost every update
        let deletes = |diff: &Diff| diff.with_id.values().any(|(_, afters)| afters.is_empty());
        if !deletes(old) && !deletes(&self.diff) {
            return;
        }
        let has = |index: &usize, path: &PathBuf| {
            (self.diff.with_id.get(index)).is_some_and(|(_, afters)| afters.contains(path))
        };
        let with_id: Vec<(usize, &PathBuf, &PathBuf)> = (old.with_id.iter())
            .flat_map(|(&index, (before, afters))| afters.iter().map(move |p| (index, before, p)))
            .filter(|(index, _, path)| !has(index, path))
            .collect();
        let without_id: Vec<(&PathBuf, bool)> = (old.without_id.iter())
            .filter(|(path, _)| !self.diff.without_id.contains_key(*path))
            .map(|(path, is_dir)| (path, *is_dir))
            .collect();
        if with_id.is_empty() && without_id.is_empty() {
            return;
        }
        // what the open listing deletes is only in the old one, where back_elsewhere left it out
        let outcomes = [old.outcome(), self.diff.outcome()];
        let in_deleted = |path: &Path| outcomes.iter().any(|o| o.way(path).deleted.is_some());
        for (index, before, path) in with_id {
            if in_deleted(path) {
                let kept = self.taken_out.with_id.entry(index);
                let (_, afters) = kept.or_insert_with(|| (before.clone(), Vec::new()));
                if !afters.contains(path) {
                    afters.push(path.clone());
                }
            }
        }
        for (path, is_dir) in without_id {
            if in_deleted(path) {
                self.taken_out.without_id.insert(path.clone(), is_dir);
            }
        }
    }

    /// The changes made in other listings, or in this one as names that it does not show (like
    /// `dir/a`): the diff without the open one's (which shows `view`)
    /// What only this one has an entry for to move it here (see [`crate::Id::moving`]) is not
    /// gone from where it was in any other, so it stays there
    pub(crate) fn diff_elsewhere(&self, view: &View) -> Diff {
        let mut elsewhere = self.diff.clone();
        let mut stay = Vec::new();
        elsewhere.with_id.retain(|&index, (before, afters)| {
            let is_dir = disk::is_dir(&self.ids[index]);
            let moved = self.diff.is_moving(index);
            afters.retain(|p| !view.contains(p, is_dir));
            let from_here = view.contains(before, is_dir);
            if moved && !from_here && !afters.iter().any(|p| self.diff.is_moving_to(index, p)) {
                stay.push(index);
            }
            // not if before and after are from this listing, nor if they are the same
            (!afters.is_empty() || !from_here) && afters.as_slice() != [before.as_path()]
        });
        (elsewhere.without_id).retain(|p, &mut is_dir| !view.contains(p, is_dir));
        elsewhere.stay(&stay);
        elsewhere.tidy();
        elsewhere
    }

    /// Take back what goes in the new dirs that the listing had with `old` as the diff, and that
    /// have no entry anymore, nor anything in them, in `written` (paths): user deleted them. A
    /// dir that is only there for what goes in it came back at each update otherwise, as
    /// deleting its entry changed nothing. What moves in it stays where it is, as deleting it
    /// with the dir would lose more than the entry says, but where something else is put there in
    /// another listing, which takes its place (see [`Diff::stay`]): applying both would fail
    /// halfway
    /// So is what goes in another dir that was to be at one of `files_back`, the files of the
    /// listing that are where they were again: moved there, it has no entry anymore either
    /// Gives the indexes of those that stay now, which have no entry either
    pub(crate) fn take_back(
        &mut self,
        old: &Diff,
        view: &View,
        written: impl Iterator<Item = PathBuf>,
        files_back: Vec<PathBuf>,
    ) -> HashSet<usize> {
        let mut stay = HashSet::new();
        // nothing goes anywhere else
        if self.diff.without_id.is_empty() && self.diff.with_id.values().all(|c| c.1.is_empty()) {
            return stay;
        }
        let new = old.without_id.iter().filter(|(_, is_dir)| **is_dir);
        let mut gone: BTreeSet<PathBuf> = new.map(|(path, _)| path.clone()).collect();
        gone.extend(old.missing_parents());
        gone.retain(|dir| view.contains(dir, true));
        gone.extend(files_back);
        if gone.is_empty() {
            return stay;
        }
        for path in written {
            for dir in path.ancestors() {
                gone.remove(dir);
            }
        }
        if gone.is_empty() {
            return stay;
        }
        let in_gone = |path: &PathBuf| gone.iter().any(|dir| path.starts_with(dir));
        self.diff.without_id.retain(|path, _| !in_gone(path));
        // not moved there then, though it can be copied to another dir as well
        let mut not_moved = Vec::new();
        for (&index, (_, afters)) in &self.diff.with_id {
            let mut to = self.diff.moving(index).peekable();
            if to.peek().is_some() && to.all(in_gone) && !afters.iter().all(in_gone) {
                not_moved.push(index);
            }
        }
        self.diff.with_id.retain(|&index, (before, afters)| {
            let count = afters.len();
            afters.retain(|path| !in_gone(path));
            let taken = afters.len() < count && (afters.is_empty() || *afters == [before.clone()]);
            // what is put at the path of one in this listing is in it too, and checked there
            if taken && self.current_listing.contains(&index) {
                stay.insert(index);
                return false;
            }
            if taken {
                not_moved.push(index);
            }
            true
        });
        self.diff.stay(&not_moved);
        self.diff.tidy();
        stay
    }
}
