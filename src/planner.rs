use crate::names::MAX_NAME_BYTES;
use crate::spelling::Spelling;
use crate::{Action, rebase};
use pathfinding::prelude::*;
use std::{
    cell::LazyCell,
    cmp::Ord,
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsString,
    hash::Hash,
    ops::Bound,
    path::{Path, PathBuf},
};

/// Order `actions` so they can be run one after another
/// `exists` should return true if a path is already taken on the filesystem,
/// it is used to pick a free temporary name when breaking cycles
/// `is_dir` should return true if a path that an action renames is a dir (see [`order`])
pub fn plan_actions(
    actions: &[Action],
    exists: impl Fn(&Path) -> bool,
    is_dir: impl Fn(&Path) -> bool,
) -> Vec<Action> {
    plan(actions, &exists, &is_dir, actions.len())
}

/// See [`plan_actions`], breaking at most `breaks` more cycles: each break takes an action out
/// of one, so the changes never need more, but actions that no diff makes (two renames of
/// one path) could make cycles without end
fn plan(
    actions: &[Action],
    exists: &dyn Fn(&Path) -> bool,
    is_dir: &dyn Fn(&Path) -> bool,
    breaks: usize,
) -> Vec<Action> {
    let mut result = Vec::new();
    // the paths an action creates or removes, which a temp path can not be, also in another case:
    // `a` and `A` can both need one, in one cycle
    let spelling = Spelling::default();
    let used = LazyCell::new(|| -> HashSet<PathBuf> {
        let paths = actions.iter().flat_map(|a| [a.creates(), a.removes()]);
        (paths.flatten().map(|path| spelling.key(path).into_owned())).collect()
    });
    let taken = |path: &Path| exists(path) || used.contains(&*spelling.key(path));

    for cycle in order(actions, is_dir) {
        if cycle.len() == 1 {
            result.extend(cycle);
            continue;
        }
        let Some((broken, next_to)) = break_at(&cycle, is_dir).filter(|_| breaks > 0) else {
            // the changes never make one like this, and running it fails rather than doing
            // something else
            result.extend(cycle);
            continue;
        };

        // A -> B -> C -> <loop back>
        // rename A -> tmp
        // Then the rest of the chain, which is no cycle anymore
        // C -> A
        // B -> C
        // Then rename tmp to where A goes, tmp -> B
        let tmp = temp_path(next_to, taken);
        let mut rest = cycle;
        let (first, last) = match rest.remove(broken) {
            Action::Rename(from, to) => (Action::Rename(from, tmp.clone()), to),
            Action::Copy(from, to) => (Action::Copy(from, tmp.clone()), to),
            _ => unreachable!("break_at only breaks a rename or a copy"),
        };
        // the temp path is not on disk yet, but is what is moved there
        let moved_dir = is_dir(first.path());
        // what goes in the dir that is moved there goes in it there
        if let (Action::Rename(from, _), true) = (&first, moved_dir) {
            for action in &mut rest {
                if let Action::CreateFile(to)
                | Action::CreateDir(to)
                | Action::Rename(_, to)
                | Action::Copy(_, to) = action
                    && to != from
                    && let Some(inside) = rebase(to, from, &tmp)
                {
                    *to = inside;
                }
            }
        }
        let is_dir = |path: &Path| match path == tmp {
            true => moved_dir,
            false => is_dir(path),
        };
        rest.push(Action::Rename(tmp.clone(), last));
        result.push(first);
        result.extend(plan(&rest, &taken, &is_dir, breaks - 1));
    }

    result
}

/// Where to break `cycle` (a group of [`order`] with more than one action): the index of the
/// rename or copy to run through a temp path first, and the path to put the temp path next to
/// (see [`temp_next_to`])
/// A copy, if it has one, as copying what is on disk can always run first, and what goes
/// before the copy then only goes before the rename from the temp path: what frees its path
/// (`B` copied to `A`, renamed to `C`, and `A` renamed to `B`), what makes the dir it goes in
/// (`A` renamed to `N`, and copied to `N/A`), and what changes inside the dir it copies
/// Else, one whose source is inside a path another one removes (like moving `a/x` to `a` while
/// `a` is deleted, or renamed) goes out of that path first, so it can be removed: the deepest
/// such source, so nothing else in the cycle is inside it
/// Else, its first rename whose source something in the cycle takes the place of, and nothing
/// goes in: a cycle of renames (like swapping two names), or a file moved into the new dir made
/// at its path
/// `None` for a cycle that can not be broken this way, which no diff makes
fn break_at<'a>(cycle: &'a [Action], is_dir: &dyn Fn(&Path) -> bool) -> Option<(usize, &'a Path)> {
    // of these, the first action (the cycle's order is not)
    let first = |found: &mut dyn Iterator<Item = usize>| {
        found.min_by(|&i: &usize, &j: &usize| cycle[i].cmp(&cycle[j]))
    };
    let mut copies = (0..cycle.len()).filter(|&i| matches!(cycle[i], Action::Copy(..)));
    if let Some(i) = first(&mut copies) {
        return Some((i, temp_next_to(cycle, i)));
    }

    let source = |i: usize| match &cycle[i] {
        Action::Rename(from, _) => Some(from.as_path()),
        _ => None,
    };
    let removes_around = |from: &Path| {
        (cycle.iter().filter_map(Action::removes))
            .any(|removed| removed != from && from.starts_with(removed))
    };
    let deepest = (0..cycle.len())
        .filter_map(|i| Some((i, source(i)?)))
        .filter(|&(_, from)| removes_around(from))
        .map(|(i, from)| (from.components().count(), i))
        .max_by(|&(a, i), &(b, j)| a.cmp(&b).then_with(|| cycle[j].cmp(&cycle[i])));
    if let Some((_, i)) = deepest {
        return Some((i, temp_next_to(cycle, i)));
    }

    // what goes in a dir that is renamed goes in the old one, before it, not in the temp path
    let goes_in = |from: &Path| {
        is_dir(from)
            && (cycle.iter().filter_map(Action::creates)).any(|p| p != from && p.starts_with(from))
    };
    let spelling = Spelling::default();
    let made: HashSet<_> = (cycle.iter().filter_map(Action::creates))
        .map(|path| spelling.key(path))
        .collect();
    let mut renames = (0..cycle.len())
        .filter(|&i| source(i).is_some_and(|p| made.contains(&spelling.key(p)) && !goes_in(p)));
    first(&mut renames).map(|i| (i, temp_next_to(cycle, i)))
}

/// The path to put the temp path of action `i` of `cycle` next to, a rename or a copy: where a
/// copy goes (what it makes stays in one place), else where its source is, if that dir is there
/// while the cycle runs, and nothing in the cycle moves, deletes or copies it, which would take
/// the temp path along (two dirs copied into each other left one in a copy). Else the closest
/// dir around it that is so
fn temp_next_to(cycle: &[Action], i: usize) -> &Path {
    let stays = |path: &Path| {
        !path.ancestors().skip(1).any(|dir| {
            (cycle.iter().enumerate()).any(|(j, action)| {
                action.creates() == Some(dir)
                    || action.removes() == Some(dir)
                    || j != i && matches!(action, Action::Copy(source, _) if source == dir)
            })
        })
    };
    let (Action::Rename(from, to) | Action::Copy(from, to)) = &cycle[i] else {
        unreachable!("break_at only breaks a rename or a copy");
    };
    let first = match &cycle[i] {
        Action::Copy(..) => to,
        _ => from,
    };
    ([first.as_path(), from].into_iter())
        .chain(first.ancestors())
        .find(|path| stays(path))
        .unwrap_or(from)
}

/// `actions` in the order they can run, in groups: an action alone, or a cycle (like rename A
/// to B and B to A, or delete `a` and move `a/x` to `a`), which can only run through a temp
/// path (see [`plan_actions`])
/// `is_dir` says whether a path that an action renames is a dir (a deleted one's kind is in its
/// action): what is put inside a dir that is removed is inside the old one, so it goes first,
/// and moves (or goes to the trash) with it, but a file has nothing inside, so what is put
/// inside one that is removed is inside the new dir made there, after it
pub fn order(actions: &[Action], is_dir: impl Fn(&Path) -> bool) -> Vec<Vec<Action>> {
    let successors = Successors::new(actions, is_dir);
    // detect all cycles (like rename A to B and B to A)
    // every action that is not in a cycle is its own group of 1
    let mut groups = scc(actions, |a| successors.of(a));
    // when nothing else decides the order, cycles go first
    groups.sort_by_key(|group| group.len() == 1);
    let group_of: HashMap<&Action, usize> = groups
        .iter()
        .enumerate()
        .flat_map(|(i, group)| group.iter().map(move |a| (a, i)))
        .collect();

    // sort the groups topologically, so a cycle runs at the right time relative to everything else
    let indexes: Vec<usize> = (0..groups.len()).collect();
    let order = topo_sort(&indexes, |&i| {
        let mut next: Vec<usize> = groups[i]
            .iter()
            .flat_map(|a| successors.of(a))
            .map(|a| group_of[&a])
            .filter(|&j| j != i)
            .collect();
        next.sort_unstable();
        next.dedup();
        next
    })
    .unwrap();

    order
        .into_iter()
        .map(|i| std::mem::take(&mut groups[i]))
        .collect()
}

/// For each of `actions`, the indexes of the others it can not run without: the one that
/// removes the path it creates (which is taken until then), also where that is in a dir that is
/// renamed (`a` renamed to `b`, `a/x` deleted, and a new `b/x`), and the ones that create a new
/// dir it creates something in, as [`plan_actions`] runs them first
/// Only what each needs directly, so in a chain of renames, the first needs only the second
/// A rename also needs a copy that would go into its own source without it: a dir renamed to `n`
/// and copied to `n/x`, which is a copy of `n` into itself once it is renamed
/// `is_dir` says whether a path that an action renames is a dir (see [`order`])
pub fn needs(actions: &[Action], is_dir: impl Fn(&Path) -> bool) -> Vec<Vec<usize>> {
    let spelling = Spelling::default();
    let key = |path: &Path| spelling.key(path).into_owned();
    let files = removed_files(actions, is_dir, &spelling);
    // at most one action removes or creates a path, as an ID has one path, and update rejects
    // two entries with one name
    let removed: HashMap<PathBuf, usize> = (actions.iter().enumerate())
        .filter_map(|(i, a)| Some((key(a.removes()?), i)))
        .collect();
    // if a created path is also removed, paths inside it refer to the old one, unless it is a
    // file, which has nothing inside
    let created: HashMap<PathBuf, usize> = (actions.iter().enumerate())
        .filter_map(|(i, a)| Some((key(a.creates()?), i)))
        .filter(|(path, _)| !removed.contains_key(path) || files.contains(path))
        .collect();
    let mut needs: Vec<Vec<usize>> = (actions.iter().enumerate())
        .map(|(i, action)| {
            let Some(path) = action.creates().map(key) else {
                return Vec::new();
            };
            let in_dirs = || {
                let dirs = path.ancestors().skip(1);
                dirs.filter_map(|dir| Some((dir, created.get(dir)?)))
            };
            // what is there in the dir it goes in, which is renamed, has to go first
            let brought = in_dirs().next().and_then(|(dir, &j)| match &actions[j] {
                Action::Rename(from, _) => removed.get(&rebase(&path, dir, &key(from))?),
                _ => None,
            });
            (removed.get(&path).into_iter().chain(brought))
                .chain(in_dirs().map(|(_, j)| j))
                .copied()
                .filter(|&j| j != i)
                .collect()
        })
        .collect();
    for (i, action) in actions.iter().enumerate() {
        let Action::Copy(source, to) = action else {
            continue;
        };
        let (source, to) = (key(source), key(to));
        // where a rename puts something
        let put = |j: usize| match &actions[j] {
            Action::Rename(_, to) => Some(key(to)),
            _ => None,
        };
        let inside = |path: &Path, dir: &Path| path != dir && path.starts_with(dir);
        // its source goes to a dir around where the copy goes
        if let Some(&j) = removed.get(&source)
            && put(j).is_some_and(|dir| inside(&to, &dir))
        {
            needs[j].push(i);
        }
        // or the dir the copy goes in goes into its source
        for &j in to.ancestors().skip(1).filter_map(|dir| removed.get(dir)) {
            if put(j).is_some_and(|dir| inside(&dir, &source)) {
                needs[j].push(i);
            }
        }
    }
    for needs in &mut needs {
        needs.sort_unstable();
        needs.dedup();
    }
    needs
}

/// A free path next to `from`, to temporarily move it out of the way
/// Tries `.name.koil0`, `.name.koil1`, ... until a path that is not `taken` (on the filesystem,
/// or by an action that creates or removes it) is found
/// Without the name (`.koil0`) if that would be longer than a name can be, which two long names
/// could not be swapped for
fn temp_path(from: &Path, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let dir = from.parent().unwrap_or(Path::new(""));
    // as it is, which may not be Unicode
    let name = from.file_name().unwrap();
    let temp = |i: usize| {
        let end = format!(".koil{i}");
        let mut temp = OsString::new();
        if 1 + name.len() + end.len() <= MAX_NAME_BYTES {
            temp.push(".");
            temp.push(name);
        }
        temp.push(end);
        dir.join(temp)
    };
    (0..).map(temp).find(|path| !taken(path)).unwrap()
}

/// What actions should happen after each one, found by their paths rather than by comparing
/// every two actions (which took 14 s to order 10,000 deletes)
/// Every path is looked up by its [`Spelling::key`], as `B` renamed to `c` makes room for `a`
/// renamed to `b` where case is ignored
struct Successors<'a> {
    actions: &'a [Action],
    spelling: Spelling,
    /// The indexes of the actions that remove each path, in order, so the paths inside a dir
    /// come right after it
    removes: BTreeMap<PathBuf, Vec<usize>>,
    /// The indexes of the actions that create each path, in order, like `removes`
    creates: BTreeMap<PathBuf, Vec<usize>>,
    /// The paths of `removes` that are files, see [`removed_files`]
    files: HashSet<PathBuf>,
}

impl<'a> Successors<'a> {
    fn new(actions: &'a [Action], is_dir: impl Fn(&Path) -> bool) -> Self {
        let spelling = Spelling::default();
        let mut removes: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
        let mut creates: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
        let key = |path: &Path| spelling.key(path).into_owned();
        for (i, action) in actions.iter().enumerate() {
            if let Some(path) = action.removes() {
                removes.entry(key(path)).or_default().push(i);
            }
            if let Some(path) = action.creates() {
                creates.entry(key(path)).or_default().push(i);
            }
        }
        Successors {
            actions,
            files: removed_files(actions, is_dir, &spelling),
            spelling,
            removes,
            creates,
        }
    }

    /// The actions that should happen AFTER `action`, in the order of the actions
    fn of(&self, action: &Action) -> Vec<Action> {
        let mut after: Vec<usize> = Vec::new();
        let [removed, created, depend] = [action.removes(), action.creates(), action.depends_on()]
            .map(|path| path.map(|path| self.spelling.key(path)));
        // what I put inside a file that `other` removes goes in the new dir made there
        let in_new = |dir: &Path| {
            self.files.contains(dir)
                && (created.as_deref()).is_some_and(|c| c != dir && c.starts_with(dir))
        };
        // If I depend on something, and `other` removes that (or a dir it is in), I go first: what
        // I move or copy is the file itself, but the dir something new goes in may be a new one
        let is_new = matches!(action, Action::CreateFile(_) | Action::CreateDir(_));
        if let Some(depend) = &depend {
            for dir in (depend.ancestors()).filter(|dir| !(is_new && in_new(dir))) {
                after.extend(self.removes.get(dir).into_iter().flatten());
            }
        }
        // If I put something inside a dir that `other` removes, I go first: it is inside the old
        // dir, which takes it along (as a new file's parent, which it depends on, does above)
        if let Some(created) = &created {
            for dir in created.ancestors().skip(1).filter(|dir| !in_new(dir)) {
                after.extend(self.removes.get(dir).into_iter().flatten());
            }
        }
        // If I remove something and `other` creates it, I should remove it first
        if let Some(removed) = &removed {
            after.extend(self.creates.get(removed.as_ref()).into_iter().flatten());
        }
        // If I create something new and `other` creates something inside it, I go first
        // (if `created` is also removed, paths inside it refer to the old one, unless it is a
        // file, which has nothing inside)
        if let Some(created) = created.as_deref()
            && (!self.removes.contains_key(created) || self.files.contains(created))
        {
            after.extend(inside(&self.creates, created));
        }
        // If I copy a dir and `other` changes what is inside it, I go first: a copy is of its
        // source as it is on disk, which is what a frontend can make it from before the rest
        // is applied (see `Koil::create_now`), not as the changes leave it, which depends on
        // what the user did first
        if let Action::Copy(..) = action
            && let Some(source) = depend.as_deref()
        {
            after.extend(inside(&self.removes, source));
            after.extend(inside(&self.creates, source));
        }
        after.sort_unstable();
        after.dedup();
        (after.into_iter().map(|i| &self.actions[i]))
            .filter(|&other| other != action)
            .cloned()
            .collect()
    }
}

/// The paths that `actions` remove that are files, by the action that deletes one, and by
/// `is_dir` for one that is renamed, by their keys
fn removed_files(
    actions: &[Action],
    is_dir: impl Fn(&Path) -> bool,
    spelling: &Spelling,
) -> HashSet<PathBuf> {
    (actions.iter())
        .filter_map(|action| match action {
            Action::DeleteFile(path) => Some(path.as_path()),
            Action::Rename(path, _) if !is_dir(path) => Some(path.as_path()),
            _ => None,
        })
        .map(|path| spelling.key(path).into_owned())
        .collect()
}

/// The indexes of the actions in `paths` (`Successors::removes` or `creates`) at a path inside
/// `dir`, not `dir` itself
fn inside<'a>(
    paths: &'a BTreeMap<PathBuf, Vec<usize>>,
    dir: &'a Path,
) -> impl Iterator<Item = usize> + 'a {
    let after_it = (Bound::Excluded(dir), Bound::Unbounded);
    (paths.range::<Path, _>(after_it))
        .take_while(move |(path, _)| path.starts_with(dir))
        .flat_map(|(_, actions)| actions.iter().copied())
}

/// A deterministic version of `pathfinding` `topological_sort`
fn topo_sort<N, FN, IN>(roots: &[N], successors: FN) -> Result<Vec<N>, ()>
where
    N: Eq + Hash + Clone + Ord,
    FN: FnMut(&N) -> IN,
    IN: IntoIterator<Item = N>,
{
    Ok(topological_sort_into_groups(roots, successors)
        .map_err(|_| ())?
        .into_iter()
        .flat_map(|mut g| {
            g.sort_unstable();
            g
        })
        .collect())
}

/// A deterministic version of `pathfinding` `strongly_connected_components`
fn scc<N, FN, IN>(nodes: &[N], successors: FN) -> Vec<Vec<N>>
where
    N: Clone + Hash + Eq + Ord,
    FN: FnMut(&N) -> IN,
    IN: IntoIterator<Item = N>,
{
    let mut cycles = strongly_connected_components(nodes, successors);
    for cycle in cycles.iter_mut() {
        // rotate the chain, so first element is always the smallest
        // So the output is always consistent
        // B -> C -> A -> <loop back>, rotate so the smallest element is first (A)
        // A -> B -> C -> <loop back>
        let (min_i, _) = cycle.iter().enumerate().min_by_key(|&(_, s)| s).unwrap();
        cycle.rotate_left(min_i);
    }
    // sort after rotating, since the order `pathfinding` returns is not deterministic
    cycles.sort_unstable();

    cycles
}
