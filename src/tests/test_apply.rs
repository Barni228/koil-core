//! These tests change a real temp dir, and move deleted paths to the system trash

use super::*;
use crate::apply::leave_home;
use crate::progress::Progress;
use std::collections::BTreeMap;
use tempfile::TempDir;

/// A temp dir with:
/// - `a` (contains "a")
/// - `b` (contains "b")
/// - `dir/x` (contains "x")
/// - `dir/sub/y` (contains "y")
pub(super) fn test_temp_dir() -> TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("dir/sub")).unwrap();
    fs::write(root.join("a"), "a").unwrap();
    fs::write(root.join("b"), "b").unwrap();
    fs::write(root.join("dir/x"), "x").unwrap();
    fs::write(root.join("dir/sub/y"), "y").unwrap();
    temp
}

/// [`crate::apply::move_across`], which nothing stops
fn move_across(src: &Path, dst: &Path) -> io::Result<()> {
    crate::apply::move_across(src, dst, &Progress::default())
}

/// [`crate::apply::delete_for_good`], which nothing stops
#[cfg(windows)]
fn delete_for_good(path: &Path) -> io::Result<()> {
    crate::apply::delete_for_good(path, &Progress::default(), &mut false)
}

/// Koil with `temp` opened
pub(super) fn temp_koil(temp: &TempDir) -> Koil {
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    koil
}

/// Every path inside `root`, relative to it, with the contents of files (`None` for dirs)
/// But the `._` files macOS keeps a file's extended attributes in, on a volume that can not
/// keep them (a share, see [`test_share`])
pub(super) fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<String>> {
    fn walk(root: &Path, dir: &Path, result: &mut BTreeMap<PathBuf, Option<String>>) {
        for item in fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if cfg!(target_os = "macos")
                && path
                    .file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b"._")
            {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                result.insert(rel, None);
                walk(root, &path, result);
            } else {
                result.insert(rel, Some(fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut result = BTreeMap::new();
    walk(root, root, &mut result);
    result
}

/// Apply `listing` to a fresh [`test_temp_dir`], check it gives `after`, then undo it
/// and check that everything is as it was
fn check_undo(listing: impl Fn(&Koil) -> Vec<Entry>, after: &[(&str, Option<&str>)]) {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    let entries = listing(&koil);
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let expected: BTreeMap<PathBuf, Option<String>> = after
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.map(str::to_string)))
        .collect();
    assert_eq!(expected, snapshot(temp.path()));

    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(None, koil.undo_steps().unwrap());
}

#[test]
fn test_undo_delete() {
    check_undo(|k| vec![keep(k, "b")], &[("b", Some("b"))]);
}

#[test]
fn test_undo_rename() {
    check_undo(
        |k| {
            vec![
                with_id(id(k, "a"), "renamed"),
                keep(k, "b"),
                with_id(id(k, "dir"), "dir2/"),
            ]
        },
        &[
            ("b", Some("b")),
            ("dir2", None),
            ("dir2/sub", None),
            ("dir2/sub/y", Some("y")),
            ("dir2/x", Some("x")),
            ("renamed", Some("a")),
        ],
    );
}

#[test]
fn test_undo_swap() {
    check_undo(
        |k| {
            vec![
                with_id(id(k, "a"), "b"),
                with_id(id(k, "b"), "a"),
                keep(k, "dir/"),
            ]
        },
        &[
            ("a", Some("b")),
            ("b", Some("a")),
            ("dir", None),
            ("dir/sub", None),
            ("dir/sub/y", Some("y")),
            ("dir/x", Some("x")),
        ],
    );
}

#[test]
fn test_undo_copy_and_create() {
    check_undo(
        |k| {
            vec![
                keep(k, "a"),
                with_id(id(k, "a"), "a2"),
                keep(k, "b"),
                keep(k, "dir/"),
                with_id(id(k, "dir"), "dir2/"),
                without_id("new"),
                without_id("new_dir/nested/file"),
            ]
        },
        &[
            ("a", Some("a")),
            ("a2", Some("a")),
            ("b", Some("b")),
            ("dir", None),
            ("dir/sub", None),
            ("dir/sub/y", Some("y")),
            ("dir/x", Some("x")),
            ("dir2", None),
            ("dir2/sub", None),
            ("dir2/sub/y", Some("y")),
            ("dir2/x", Some("x")),
            ("new", Some("")),
            ("new_dir", None),
            ("new_dir/nested", None),
            ("new_dir/nested/file", Some("")),
        ],
    );
}

#[test]
fn test_undo_move_into_other_dir() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // remove `a` here, and write it in `dir`
    let a = id(&koil, "a");
    let entries = [keep(&koil, "b"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    koil.open("dir").unwrap();
    let entries = [keep(&koil, "sub/"), keep(&koil, "x"), with_id(a, "a")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    assert!(temp.path().join("dir/a").exists());
    assert!(!temp.path().join("a").exists());

    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

#[test]
fn test_undo_move_into_renamed_dir() {
    // `a` and a copy of `b` go into the old `dir`, and with it to `dir2`, as a new file would
    check_undo(
        |koil| {
            vec![
                keep(koil, "b"),
                with_id(id(koil, "dir"), "dir2/"),
                with_id(id(koil, "a"), "dir/a"),
                with_id(id(koil, "b"), "dir/b"),
            ]
        },
        &[
            ("b", Some("b")),
            ("dir2", None),
            ("dir2/a", Some("a")),
            ("dir2/b", Some("b")),
            ("dir2/sub", None),
            ("dir2/sub/y", Some("y")),
            ("dir2/x", Some("x")),
        ],
    );
}

#[test]
fn test_undo_file_into_a_new_dir_at_its_path() {
    // `a` moved into a new dir `a`
    let mut rest = vec![("dir", None), ("dir/sub", None)];
    rest.extend([("dir/sub/y", Some("y")), ("dir/x", Some("x"))]);
    let after = [("a", None), ("a/old", Some("a")), ("b", Some("b"))];
    check_undo(
        |koil| {
            vec![
                with_id(id(koil, "a"), "a/old"),
                keep(koil, "b"),
                keep(koil, "dir/"),
            ]
        },
        &[after.as_slice(), &rest].concat(),
    );
    // and copied there, moved elsewhere: it was a copy of the new dir, not of the file
    let after = [
        ("a", None),
        ("a/in", None),
        ("a/in/old", Some("a")),
        ("b", Some("b")),
        ("c", Some("a")),
    ];
    check_undo(
        |koil| {
            vec![
                with_id(id(koil, "a"), "a/in/old"),
                with_id(id(koil, "a"), "c"),
                keep(koil, "b"),
                keep(koil, "dir/"),
            ]
        },
        &[after.as_slice(), &rest].concat(),
    );
}

#[test]
fn test_undo_swap_with_a_copy() {
    // `a` and `b` swapped, and `dir` renamed: `b` also copied to `c`, and `dir` into its new name
    check_undo(
        |koil| {
            vec![
                with_id(id(koil, "a"), "b"),
                with_id(id(koil, "b"), "a"),
                with_id(id(koil, "b"), "c"),
                with_id(id(koil, "dir"), "new/dir"),
                with_id(id(koil, "dir"), "new/"),
            ]
        },
        &[
            ("a", Some("b")),
            ("b", Some("a")),
            ("c", Some("b")),
            ("new", None),
            ("new/dir", None),
            ("new/dir/sub", None),
            ("new/dir/sub/y", Some("y")),
            ("new/dir/x", Some("x")),
            ("new/sub", None),
            ("new/sub/y", Some("y")),
            ("new/x", Some("x")),
        ],
    );
}

#[test]
fn test_create_now_dirs_copied_into_each_other() {
    let temp = test_temp_dir();
    fs::create_dir(temp.path().join("e")).unwrap();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let mut entries = koil.listing();
    entries.extend([
        with_id(id(&koil, "dir"), "e/dir"),
        with_id(id(&koil, "e"), "dir/e"),
    ]);
    koil.update(&entries).unwrap();
    let copies = ["dir/e", "e/dir"].map(|p| koil.current_dir().join(p));
    koil.create_now(&copies).unwrap();
    let mut after = before.clone();
    after.extend(tree(&[("dir/e", None), ("e/dir", None)]));
    after.extend(tree(&[("e/dir/sub", None), ("e/dir/sub/y", Some("y"))]));
    after.extend(tree(&[("e/dir/x", Some("x"))]));
    assert_eq!(after, snapshot(temp.path()));
    assert!(actions_left(&koil).is_empty());
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// Undoing an apply trashes what it made in a dir, unless that goes with the dir, which the apply
/// made too: not when the dir at that path is another one than it was made in, or was moved there
#[test]
fn test_undo_what_was_made_in_a_dir_that_moves() {
    let rest = [("a", Some("a")), ("b", Some("b"))];
    // `dir/sub/y` moves into a new dir in `dir`, `dir` is renamed, and there is a new `dir`
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    koil.open("dir/sub").unwrap();
    let y = id(&koil, "y");
    koil.update(&[]).unwrap();
    koil.open(temp.path().join("dir")).unwrap();
    let entries = [keep(&koil, "sub/"), keep(&koil, "x"), with_id(y, "new/y")];
    koil.update(&entries).unwrap();
    koil.open(temp.path()).unwrap();
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        with_id(id(&koil, "dir"), "old/"),
        without_id("dir/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let after = [
        rest.as_slice(),
        &[("dir", None), ("old", None), ("old/new", None)],
        &[("old/new/y", Some("y")), ("old/sub", None)],
        &[("old/x", Some("x"))],
    ]
    .concat();
    assert_eq!(tree(&after), snapshot(temp.path()));
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));

    // `dir` moves into a new dir, with a new file in it
    check_undo(
        |koil| {
            vec![
                keep(koil, "a"),
                keep(koil, "b"),
                with_id(id(koil, "dir"), "new/dir/"),
                without_id("new/dir/file"),
                without_id("new/other"),
            ]
        },
        &[
            rest.as_slice(),
            &[("new", None), ("new/dir", None)],
            &[("new/dir/file", Some("")), ("new/other", Some(""))],
            &[("new/dir/sub", None), ("new/dir/sub/y", Some("y"))],
            &[("new/dir/x", Some("x"))],
        ]
        .concat(),
    );

    // `dir/x` is renamed, a new file takes its name, and a new dir the one of `dir`, deleted
    let mut koil = temp_koil(&temp);
    koil.open("dir").unwrap();
    let entries = [
        keep(&koil, "sub/"),
        with_id(id(&koil, "x"), "z"),
        without_id("x"),
    ];
    koil.update(&entries).unwrap();
    koil.open(temp.path()).unwrap();
    let entries = [keep(&koil, "a"), keep(&koil, "b"), without_id("dir/")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let after = [rest.as_slice(), &[("dir", None)]].concat();
    assert_eq!(tree(&after), snapshot(temp.path()));
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// Items trashed from one path within a second, which the trash gives the same time, are each
/// restored as themselves
#[test]
fn test_trash_same_path_within_a_second() {
    let temp = tempfile::tempdir().unwrap();
    let (file, dir) = (temp.path().join("file"), temp.path().join("dir"));
    let trashed: Vec<_> = (0..5)
        .map(|i| {
            fs::write(&file, i.to_string()).unwrap();
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(i.to_string()), "").unwrap();
            [&file, &dir].map(|path| crate::trash::trash(path).unwrap())
        })
        .collect();
    for (i, [a_file, a_dir]) in trashed.iter().enumerate() {
        crate::trash::restore(a_file).unwrap();
        crate::trash::restore(a_dir).unwrap();
        assert_eq!(i.to_string(), fs::read_to_string(&file).unwrap());
        assert!(dir.join(i.to_string()).exists(), "{i}: {a_dir:?}");
        fs::remove_file(&file).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// A dir is made with those it is in, if they were deleted meanwhile, and undone with them
#[test]
fn test_undo_new_dir_in_one_that_is_gone() {
    let temp = test_temp_dir();
    let new = temp.path().join("gone/too/new");
    let undo = Action::CreateDir(new.clone()).run().unwrap();
    assert!(new.is_dir());
    assert_eq!(Some(Undo::Trash(temp.path().join("gone"))), undo);
}

#[test]
fn test_undo_new_dir_where_a_file_was() {
    // `a` is moved away, and a dir is made where it was for `a/new`
    check_undo(
        |koil| {
            vec![
                with_id(id(koil, "a"), "a2"),
                keep(koil, "b"),
                keep(koil, "dir/"),
                without_id("a/new"),
            ]
        },
        &[
            ("a", None),
            ("a/new", Some("")),
            ("a2", Some("a")),
            ("b", Some("b")),
            ("dir", None),
            ("dir/sub", None),
            ("dir/sub/y", Some("y")),
            ("dir/x", Some("x")),
        ],
    );
}

#[test]
fn test_undo_last_apply_first() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // delete `a`
    let entries = [keep(&koil, "b"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let deleted = snapshot(temp.path());
    // rename `b` to `a`, so the second apply depends on the first one
    let entries = [with_id(id(&koil, "b"), "a"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    assert_eq!(
        Some("b".to_string()),
        fs::read_to_string(temp.path().join("a")).ok()
    );

    koil.undo().unwrap();
    assert_eq!(deleted, snapshot(temp.path()));
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(None, koil.undo_steps().unwrap());
}

#[test]
fn test_undo_never_overwrites() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // rename `b` to `c`, delete `a`, then make a new `a` outside of koil
    let entries = [with_id(id(&koil, "b"), "c"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    fs::write(temp.path().join("a"), "new a").unwrap();
    let applied = snapshot(temp.path());

    // restoring `a` would fail, so nothing is undone
    let result = koil.undo();
    assert!(
        matches!(
            result,
            Err(KoilError::UndoBlocked { blocked: Blocked::Taken(ref p), .. })
                if p.ends_with("a")
        ),
        "{result:?}"
    );
    assert_eq!(applied, snapshot(temp.path()));

    // once the new `a` is gone, it can be undone
    fs::remove_file(temp.path().join("a")).unwrap();
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(None, koil.undo_steps().unwrap());
}

/// The applies of `koil`'s history that can be undone now, oldest first, by whether they are
/// blocked, and their needs
fn undoable(koil: &Koil) -> Vec<(bool, Vec<usize>)> {
    (koil.undoable().unwrap().into_iter())
        .map(|u| (u.blocked.is_none(), u.needs))
        .collect()
}

#[test]
fn test_undo_older_apply() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);

    // rename `a`, then `b`, which have nothing to do with each other
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let entries = [
        keep(&koil, "a2"),
        with_id(id(&koil, "b"), "b2"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let history = koil.history().to_vec();
    assert_eq!(2, history.len());
    assert!(history[0].time < history[1].time);
    assert_eq!(koil.current_dir(), history[0].dir);
    assert_eq!(vec![(true, vec![]), (true, vec![])], undoable(&koil));

    // the first one is undone, and the second one stays
    assert_eq!(1, koil.undo_only(&history[..1], &[]).unwrap().changes);
    assert!(temp.path().join("a").exists());
    assert!(temp.path().join("b2").exists());
    assert_eq!(&history[1..], koil.history());
}

#[test]
fn test_undo_with_newer_apply() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // delete `a`, then rename `b` to `a`, then rename `dir/x`
    let entries = [keep(&koil, "b"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let entries = [with_id(id(&koil, "b"), "a"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    koil.open("dir").unwrap();
    let entries = [keep(&koil, "sub/"), with_id(id(&koil, "x"), "x2")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    // the first one can not be undone without the second one, which put something at `a`
    assert_eq!(
        vec![(true, vec![1]), (true, vec![]), (true, vec![])],
        undoable(&koil)
    );

    // so it is not undone without it
    let history = koil.history().to_vec();
    let result = koil.undo_only(&history[..1], &[]);
    assert!(
        matches!(result, Err(KoilError::NothingToUndo)),
        "{result:?}"
    );
    assert_eq!(history, koil.history());

    // and with it, both are, the newest first
    assert_eq!(2, koil.undo_only(&history[..2], &[]).unwrap().changes);
    assert_eq!(&history[2..], koil.history());
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

#[test]
fn test_undo_blocked_by_changes_on_disk() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);

    // rename `a` to `c`, which is then deleted outside of koil
    let entries = [
        with_id(id(&koil, "a"), "c"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    fs::remove_file(temp.path().join("c")).unwrap();
    let undoable = koil.undoable().unwrap();
    let c = koil.current_dir().join("c");
    assert_eq!(
        Some(Blocked::Missing(c.clone())),
        undoable[0].blocked.clone().map(|(_, blocked)| blocked)
    );
    let history = koil.history().to_vec();
    let result = koil.undo_only(&history, &[]);
    assert!(
        matches!(result, Err(KoilError::UndoBlocked { blocked: Blocked::Missing(ref p), .. }) if *p == c),
        "{result:?}"
    );
    assert_eq!(history, koil.history());
}

/// The index of the step of `applied` that moves something to `to` (in the open dir)
fn step_to(koil: &Koil, applied: &Applied, to: &str) -> usize {
    let to = koil.current_dir().join(to);
    (applied.steps.iter())
        .position(|step| matches!(step, Undo::Rename(_, d) if *d == to))
        .unwrap()
}

#[test]
fn test_undo_one_step() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // one apply renames `a` and `b`, which have nothing to do with each other
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        with_id(id(&koil, "b"), "b2"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let history = koil.history().to_vec();
    assert_eq!(2, history[0].steps.len());
    let undoable = koil.undoable().unwrap();
    assert!(undoable[0].steps.iter().all(|step| step.needs.is_empty()));
    assert!(undoable[0].steps.iter().all(|step| step.blocked.is_none()));

    // so one is undone without the other, which its apply keeps
    let a = step_to(&koil, &history[0], "a");
    let picked = [(history[0].clone(), vec![a])];
    assert_eq!(1, koil.undo_some(&picked, &[]).unwrap().changes);
    assert!(temp.path().join("a").exists());
    assert!(temp.path().join("b2").exists());
    let left = koil.history().to_vec();
    assert_eq!(1, left.len());
    assert_eq!(history[0].time, left[0].time);
    assert_eq!(vec![history[0].steps[1 - a].clone()], left[0].steps);

    // the apply as it was is not in the history anymore, so nothing of it is undone
    let result = koil.undo_some(&picked, &[]);
    assert!(
        matches!(result, Err(KoilError::NothingToUndo)),
        "{result:?}"
    );
    // a step that is not there is left out
    let result = koil.undo_some(&[(left[0].clone(), vec![5])], &[]);
    assert!(
        matches!(result, Err(KoilError::NothingToUndo)),
        "{result:?}"
    );

    // and the rest of it is undone later
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert!(koil.history().is_empty());
}

#[test]
fn test_undo_step_with_the_steps_it_needs() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // rename `a` to `c`, then one apply renames `b` to `a`, and `c` to `d`
    let entries = [
        with_id(id(&koil, "a"), "c"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let entries = [
        with_id(id(&koil, "b"), "a"),
        with_id(id(&koil, "c"), "d"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let history = koil.history().to_vec();
    let to_b = step_to(&koil, &history[1], "b");

    // putting `a` back needs both of the newer apply's steps: `c` back from `d`, and `a`
    // free again, but neither of those needs the other
    let undoable = koil.undoable().unwrap();
    assert_eq!(vec![(1, 0), (1, 1)], undoable[0].steps[0].needs);
    assert!(undoable[1].steps.iter().all(|step| step.needs.is_empty()));
    assert!(
        undoable
            .iter()
            .all(|u| u.steps.iter().all(|s| s.blocked.is_none()))
    );

    // so it is not undone without them
    let result = koil.undo_some(&[(history[0].clone(), vec![0])], &[]);
    assert!(
        matches!(result, Err(KoilError::NothingToUndo)),
        "{result:?}"
    );
    assert_eq!(history, koil.history());

    // the newer apply's step alone is, and then the older one needs only the other
    assert_eq!(
        1,
        koil.undo_some(&[(history[1].clone(), vec![to_b])], &[])
            .unwrap()
            .changes
    );
    assert!(temp.path().join("b").exists());
    let undoable = koil.undoable().unwrap();
    assert_eq!(vec![(1, 0)], undoable[0].steps[0].needs);

    // a step blocked on disk blocks the ones that need it, but not the others
    fs::rename(temp.path().join("d"), temp.path().join("gone")).unwrap();
    let undoable = koil.undoable().unwrap();
    assert!(undoable[0].steps[0].blocked.is_some());
    assert!(undoable[1].steps[0].blocked.is_some());
    fs::rename(temp.path().join("gone"), temp.path().join("d")).unwrap();

    // with it, both are undone, the newest first
    let left = koil.history().to_vec();
    let picked = [(left[0].clone(), vec![0]), (left[1].clone(), vec![0])];
    assert_eq!(2, koil.undo_some(&picked, &[]).unwrap().changes);
    assert!(koil.history().is_empty());
    assert_eq!(before, snapshot(temp.path()));
}

/// Renumbering files is a chain of renames, where undoing each needs the one before it undone,
/// and a history can have thousands of steps: each is checked once, not again with every step
/// it needs (1000 took minutes), and neither is each name written with every change
#[test]
fn test_undo_many_renumbered() {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    let file = |i: usize| root.join(format!("{i:04}"));
    for i in 0..1000 {
        fs::write(file(i), i.to_string()).unwrap();
    }
    let before = snapshot(&root);
    let mut koil = temp_koil(&temp);
    let mut entries = koil.listing();
    for (i, entry) in entries.iter_mut().enumerate() {
        entry.name = format!("{:04}", i + 1).into();
    }
    assert_eq!(Ok(Vec::new()), koil.check(&entries));
    koil.update(&entries).unwrap();
    assert_eq!(1000, koil.apply().unwrap().changes);
    assert_eq!("999", fs::read_to_string(file(1000)).unwrap());

    // in the order they run, `0001` goes back to `0000` first
    let undoable = koil.undoable().unwrap().remove(0);
    assert_eq!(None, undoable.blocked);
    for (k, step) in undoable.steps.iter().enumerate() {
        let needs: Vec<(usize, usize)> = k.checked_sub(1).map(|k| (0, k)).into_iter().collect();
        assert_eq!((needs, None), (step.needs.clone(), step.blocked.clone()));
    }

    // one that can not run blocks every one that needs it, also through others, and is what
    // each says stops it
    fs::remove_file(file(501)).unwrap();
    let undoable = koil.undoable().unwrap().remove(0);
    let why = (
        undoable.applied.steps[500].clone(),
        Blocked::Missing(file(501)),
    );
    assert_eq!(Some(why.clone()), undoable.blocked);
    for (k, step) in undoable.steps.iter().enumerate() {
        assert_eq!((k >= 500).then(|| why.clone()), step.blocked);
    }

    // but only that one is stuck, as the others can run once it is out of the history
    let stuck: Vec<usize> = (0..1000).filter(|&k| undoable.steps[k].stuck).collect();
    assert_eq!(vec![500], stuck);

    fs::write(file(501), "500").unwrap();
    assert_eq!(1000, koil.undo().unwrap().changes);
    assert_eq!(before, snapshot(&root));

    // with all of them gone, each is
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    for i in 0..=1000 {
        let _ = fs::remove_file(file(i));
    }
    let undoable = koil.undoable().unwrap().remove(0);
    assert!(undoable.steps.iter().all(|step| step.stuck));
}

/// A step that waits for one that can not run is stuck only if it can not run without it either:
/// the ones that are stuck taken out of the history, the others can be undone
#[test]
fn test_undo_stuck_steps() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let stuck = |koil: &Koil| -> Vec<Vec<(bool, bool)>> {
        (koil.undoable().unwrap().iter())
            .map(|u| (u.steps.iter().map(|s| (s.blocked.is_some(), s.stuck))).collect())
            .collect()
    };

    // rename `dir` to `dir2`, make `dir2/new` in it, and rename `a` to `c`, then to `d`
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        with_id(id(&koil, "dir/"), "dir2/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        keep(&koil, "dir2/"),
        without_id("dir2/new"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    for (from, to) in [("a", "c"), ("c", "d")] {
        let entries = [
            with_id(id(&koil, from), to),
            keep(&koil, "b"),
            keep(&koil, "dir2/"),
        ];
        koil.update(&entries).unwrap();
        koil.apply().unwrap();
    }
    assert_eq!(vec![vec![(false, false)]; 4], stuck(&koil));

    // without `dir2/new`, `dir2` waits for it, but can be `dir` again once it is forgotten;
    // without `d`, there is no `c` either to make `a` of
    fs::remove_file(temp.path().join("dir2/new")).unwrap();
    fs::remove_file(temp.path().join("d")).unwrap();
    assert_eq!(
        vec![
            vec![(true, false)],
            vec![(true, true)],
            vec![(true, true)],
            vec![(true, true)]
        ],
        stuck(&koil)
    );

    let left = koil.history()[..1].to_vec();
    koil.set_history(left);
    assert_eq!(vec![vec![(false, false)]], stuck(&koil));
    koil.undo().unwrap();
    assert!(temp.path().join("dir").exists());
}

#[test]
fn test_undo_step_inside_a_renamed_dir() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // rename `dir/x`, then `dir` itself, in two applies
    koil.open("dir").unwrap();
    let entries = [keep(&koil, "sub/"), with_id(id(&koil, "x"), "x2")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    koil.open("..").unwrap();
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        with_id(id(&koil, "dir/"), "dir2/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();

    // the file's name can not be put back before the dir it was in is
    let undoable = koil.undoable().unwrap();
    assert_eq!(vec![(1, 0)], undoable[0].steps[0].needs);
    assert!(undoable[1].steps[0].needs.is_empty());
    let history = koil.history().to_vec();
    let picked = [(history[1].clone(), vec![0]), (history[0].clone(), vec![0])];
    assert_eq!(2, koil.undo_some(&picked, &[]).unwrap().changes);
    assert_eq!(before, snapshot(temp.path()));
}

/// Once the trash is emptied, the path of what an apply deleted is free there, and what is
/// trashed at it later must never be restored in its place
/// Only on macOS, where the trash's paths can be emptied one by one
#[cfg(target_os = "macos")]
#[test]
fn test_undo_after_the_trash_was_emptied() {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let name = format!("koil-test-{}", since.unwrap().as_nanos());
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::write(first.path().join(&name), "first").unwrap();
    fs::write(second.path().join(&name), "second").unwrap();
    let mut koil = Koil::default();
    koil.open(first.path()).unwrap();
    koil.update(&[]).unwrap();
    koil.apply().unwrap();

    // the trash emptied (of this test's file only), then the other one trashed at its path
    let in_trash = std::env::home_dir().unwrap().join(".Trash").join(&name);
    assert_eq!("first", fs::read_to_string(&in_trash).unwrap());
    fs::remove_file(&in_trash).unwrap();
    let other = crate::trash::trash(&second.path().join(&name)).unwrap();
    assert_eq!("second", fs::read_to_string(&in_trash).unwrap());

    let undoable = koil.undoable().unwrap();
    let undone = koil.undo();
    // out of the trash before anything fails
    crate::trash::restore(&other).unwrap();
    assert!(
        matches!(undoable[0].blocked, Some((_, Blocked::NotInTrash(_)))),
        "{undoable:?}"
    );
    assert!(undone.is_err());
    assert!(!first.path().join(&name).exists());
}

/// The trash koil keeps on the web (`trash::home`), here in a temp dir: what goes in has an info
/// file that says where it came from, and comes back from it there, without it
#[test]
fn test_web_trash() {
    use crate::trash::home;
    let temp = test_temp_dir();
    let trash = temp.path().join("Trash");
    let named = temp.path().join("a b é");
    fs::write(&named, "named").unwrap();
    let (id, stamp) = home::trash(&trash, &named).unwrap();
    assert_eq!(trash.join("files/a b é"), id);
    assert!(!on_disk(&named));
    assert_eq!("named", fs::read_to_string(&id).unwrap());
    let info = fs::read_to_string(trash.join("info/a b é.trashinfo")).unwrap();
    let lines: Vec<&str> = info.lines().collect();
    assert_eq!("[Trash Info]", lines[0]);
    // absolute, and escaped as in a URI: on Windows, where only the tests run it, with its
    // `\` as `%5C`
    let (start, separator) = if cfg!(windows) {
        ("Path=", "%5C")
    } else {
        ("Path=/", "/")
    };
    assert!(lines[1].starts_with(start), "{info}");
    assert!(
        lines[1].ends_with(&format!("{separator}a%20b%20%C3%A9")),
        "{info}"
    );
    assert_eq!(format!("DeletionDate={stamp}"), lines[2]);
    assert!(home::has(&id, Some(&stamp)));

    home::put_back(&id, &named).unwrap();
    assert_eq!("named", fs::read_to_string(&named).unwrap());
    assert!(!on_disk(&id));
    assert!(!on_disk(&trash.join("info/a b é.trashinfo")));
    assert!(!home::has(&id, None));

    // a dir, with what is in it
    let (dir, _) = home::trash(&trash, &temp.path().join("dir")).unwrap();
    assert_eq!("y", fs::read_to_string(dir.join("sub/y")).unwrap());
    home::put_back(&dir, &temp.path().join("dir")).unwrap();
    assert_eq!(
        "y",
        fs::read_to_string(temp.path().join("dir/sub/y")).unwrap()
    );
}

/// When an item was trashed, as its info file says it: in UTC, also on a leap day, around the end
/// of a year, and in a century's year, which is a leap year only every 400 years
#[test]
fn test_web_trash_date() {
    use std::time::{Duration, UNIX_EPOCH};
    let date = |seconds| crate::trash::home::date(UNIX_EPOCH + Duration::from_secs(seconds));
    assert_eq!("1970-01-01T00:00:00", date(0));
    assert_eq!("1999-12-31T23:59:59", date(946_684_799));
    assert_eq!("2000-02-29T00:00:00", date(951_782_400));
    assert_eq!("2000-03-01T00:00:00", date(951_868_800));
    assert_eq!("2024-12-31T12:34:56", date(1_735_648_496));
    assert_eq!("2100-02-28T23:59:59", date(4_107_542_399));
    assert_eq!("2100-03-01T00:00:00", date(4_107_542_400));
}

/// An item trashed with the name of one in the trash gets the next name free, and comes back
/// never over what is there, making the dirs it goes in
#[test]
fn test_web_trash_same_name() {
    use crate::trash::home;
    let temp = test_temp_dir();
    let trash = temp.path().join("Trash");
    let a = temp.path().join("a");
    let (first, _) = home::trash(&trash, &a).unwrap();
    fs::write(&a, "again").unwrap();
    let (second, _) = home::trash(&trash, &a).unwrap();
    assert_eq!(trash.join("files/a"), first);
    assert_eq!(trash.join("files/a.2"), second);
    assert!(on_disk(&trash.join("info/a.2.trashinfo")));
    // something in `files` without an info file keeps its name too
    fs::write(trash.join("files/a.3"), "stray").unwrap();
    fs::write(&a, "third").unwrap();
    let (third, _) = home::trash(&trash, &a).unwrap();
    assert_eq!(trash.join("files/a.4"), third);
    assert!(!on_disk(&trash.join("info/a.3.trashinfo")));

    let b = temp.path().join("b");
    let err = home::put_back(&second, &b).unwrap_err();
    assert_eq!(io::ErrorKind::AlreadyExists, err.kind());
    assert_eq!("again", fs::read_to_string(&second).unwrap());
    assert_eq!("b", fs::read_to_string(&b).unwrap());

    let gone = temp.path().join("gone/dir/a");
    home::put_back(&second, &gone).unwrap();
    assert_eq!("again", fs::read_to_string(&gone).unwrap());
    home::put_back(&first, &a).unwrap();
    assert_eq!("a", fs::read_to_string(&a).unwrap());
}

/// Once the web's trash is emptied, what is trashed at the path of what an apply deleted is
/// not taken for it: its info file says it was trashed at another time
#[test]
fn test_web_trash_emptied() {
    use crate::trash::home;
    let temp = test_temp_dir();
    let trash = temp.path().join("Trash");
    let a = temp.path().join("a");
    let (id, stamp) = home::trash(&trash, &a).unwrap();
    fs::remove_dir_all(&trash).unwrap();
    fs::write(&a, "other").unwrap();
    let (other, its) = home::trash(&trash, &a).unwrap();
    assert_eq!(id, other);
    // most likely trashed in the same second here, so its time is made another
    let info = trash.join("info/a.trashinfo");
    let later = fs::read_to_string(&info)
        .unwrap()
        .replace(&its, "2001-02-03T04:05:06");
    fs::write(&info, later).unwrap();
    assert!(!home::has(&id, Some(&stamp)));
    assert!(home::has(&id, Some("2001-02-03T04:05:06")));
    assert!(home::has(&id, None));
}

/// A dir the web's trash is in can not go into it: it would be copied into itself, as the
/// trash is on a file system of its own there
#[test]
fn test_web_trash_never_into_itself() {
    use crate::trash::home;
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let trash = temp.path().join("dir/sub/Trash");
    let err = home::trash(&trash, &temp.path().join("dir")).unwrap_err();
    assert_eq!(io::ErrorKind::InvalidInput, err.kind());
    assert_eq!(before, snapshot(temp.path()));
}

#[test]
fn test_history_in_another_session() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // delete `a` and make `dir/new`
    let entries = [keep(&koil, "b"), keep(&koil, "dir/"), without_id("dir/new")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();

    // a new koil, somewhere else, undoes it
    let history = koil.history().to_vec();
    let saved = serde_json::to_string(&history).unwrap();
    let mut other = Koil::default();
    other.open(temp.path().join("dir/sub")).unwrap();
    other.set_history(serde_json::from_str(&saved).unwrap());
    assert_eq!(history, other.history());
    other.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert!(other.history().is_empty());
}

/// What an apply or an undo did is recorded as it goes, so the history can be had from that when
/// koil is stopped halfway
#[test]
fn test_recording() {
    use std::sync::{Arc, Mutex};
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let ran: Arc<Mutex<Vec<Ran>>> = Arc::default();
    let record = || {
        let ran = ran.clone();
        move |step: &Ran| ran.lock().unwrap().push(step.clone())
    };
    // `a` renamed, `b` deleted, and a new file in a new dir
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        keep(&koil, "dir/"),
        without_id("new/x"),
    ];
    koil.update(&entries).unwrap();
    koil.recording(record(), |koil| koil.apply()).unwrap();
    let applied = std::mem::take(&mut *ran.lock().unwrap());
    // the delete only once it is done
    assert_eq!(3 + 4, applied.len());
    // kept in a file, as text
    let kept = serde_json::to_string(&applied).unwrap();
    let applied: Vec<Ran> = serde_json::from_str(&kept).unwrap();
    let history = koil.history().to_vec();
    assert_eq!(history, Ran::recover(Vec::new(), applied.clone()));
    // nothing changes if it was kept
    assert_eq!(history, Ran::recover(history.clone(), applied.clone()));

    // only a part was done, which then is all there is in the history: for one that was about
    // to be, the disk says whether it was, and here all were
    let is_done = |ran: &&Ran| matches!(ran, Ran::Applied { .. } | Ran::Undone { .. });
    for len in 1..=applied.len() {
        let recovered = Ran::recover(Vec::new(), applied[..len].to_vec());
        let steps: Vec<Undo> = (applied[..len].iter().filter(is_done))
            .chain(applied[len - 1..len].iter().filter(|ran| !is_done(ran)))
            .map(|ran| match ran {
                Ran::Applied { undo, .. } | Ran::Applying { undo, .. } => undo.clone(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            vec![Applied::new(history[0].time, history[0].dir.clone(), steps)],
            recovered
        );
    }

    // an undo that was stopped after two steps leaves the others
    koil.recording(record(), |koil| koil.undo()).unwrap();
    let undone = std::mem::take(&mut *ran.lock().unwrap());
    assert_eq!(2 * history[0].steps.len(), undone.len());
    let left = Ran::recover(history.clone(), undone[..4].to_vec());
    assert_eq!(history[0].steps[2..], left[0].steps);
    // or once it did the second, before it could say so
    assert_eq!(left, Ran::recover(history.clone(), undone[..3].to_vec()));
    // what was about to be applied is not there now, so it was not done
    for ran in applied.into_iter().filter(|ran| !is_done(&ran)) {
        assert!(Ran::recover(Vec::new(), vec![ran]).is_empty());
    }
    assert!(Ran::recover(history, undone).is_empty());
    assert_eq!(before, snapshot(temp.path()));

    // and nothing is recorded after
    koil.update(&[keep(&koil, "a")]).unwrap();
    koil.apply().unwrap();
    assert!(ran.lock().unwrap().is_empty());
}

#[test]
fn test_never_into_itself() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let dir = temp.path().join("dir");
    // a copy would copy itself again, until the path is too long
    let actions = [
        Action::Copy(dir.clone(), dir.join("copy")),
        Action::Rename(dir.clone(), dir.join("sub/moved")),
    ];
    for action in actions {
        let error = action.run().unwrap_err();
        assert_eq!(io::ErrorKind::InvalidInput, error.kind(), "{action}");
    }
    assert_eq!(before, snapshot(temp.path()));

    // a symlink to a dir is copied as a link, so it can go in that dir
    #[cfg(unix)]
    {
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        Action::Copy(link, dir.join("link")).run().unwrap();
        assert!(dir.join("link").symlink_metadata().unwrap().is_symlink());
    }
}

#[test]
fn test_undo_failed_apply() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // delete `a` and create `new`, but `new` appears before it is applied
    let entries = [keep(&koil, "b"), keep(&koil, "dir/"), without_id("new")];
    koil.update(&entries).unwrap();
    fs::write(temp.path().join("new"), "new").unwrap();
    assert!(matches!(
        koil.apply(),
        Err(KoilError::ApplyFailed {
            done: 1,
            total: 2,
            ..
        })
    ));
    assert!(!temp.path().join("a").exists());

    // the delete that did run can be undone, and the new file is left alone
    fs::remove_file(temp.path().join("new")).unwrap();
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// Apply only the changes `pick` picks, of what `koil` (on `temp`) would apply, check it gives
/// `after`, and that what is left to apply is `left`, unapply it and check that it is as if it
/// never ran, apply it again, then take what is left back, and undo the apply
fn check_picked(
    temp: &TempDir,
    mut koil: Koil,
    pick: impl Fn(&Action) -> bool,
    after: &[(&str, Option<&str>)],
    left: &[Action],
) {
    let before = snapshot(temp.path());
    let picked: Vec<Action> = (koil.changes().into_iter())
        .map(|c| c.action)
        .filter(|a| pick(a))
        .collect();
    let (pending, all) = (koil.pending(), actions_left(&koil));
    koil.apply_only(&picked, &[]).unwrap();
    assert_eq!(expected(after), snapshot(temp.path()));
    assert_eq!(sorted(left), actions_left(&koil));

    let applied = koil.history().last().unwrap().clone();
    koil.unapply(&applied, pending, &[]).unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(all, actions_left(&koil));
    assert!(!koil.history().contains(&applied));
    koil.apply_only(&picked, &[]).unwrap();
    assert_eq!(expected(after), snapshot(temp.path()));
    assert_eq!(sorted(left), actions_left(&koil));

    let all: Vec<Action> = koil.changes().into_iter().map(|c| c.action).collect();
    assert_eq!(left.len(), koil.discard_only(&all).unwrap().changes);
    assert!(!koil.has_changes());
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// [`check_picked`] of the changes of `listing`, on a fresh [`test_temp_dir`]
fn check_apply_only(
    listing: impl Fn(&Koil) -> Vec<Entry>,
    pick: impl Fn(&Action) -> bool,
    after: &[(&str, Option<&str>)],
    left: &[Action],
) {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    koil.update(&listing(&koil)).unwrap();
    check_picked(&temp, koil, pick, after, left);
}

/// `paths` as [`snapshot`] gives them
fn expected(paths: &[(&str, Option<&str>)]) -> BTreeMap<PathBuf, Option<String>> {
    (paths.iter())
        .map(|(p, c)| (PathBuf::from(p), c.map(str::to_string)))
        .collect()
}

fn sorted(actions: &[Action]) -> Vec<Action> {
    let mut actions = actions.to_vec();
    actions.sort();
    actions
}

/// What applying would do, with paths relative to the open dir, as [`rename`] and the like
/// write them, sorted
fn actions_left(koil: &Koil) -> Vec<Action> {
    let relative = |p: &PathBuf| p.strip_prefix(koil.current_dir()).unwrap().to_path_buf();
    let left: Vec<Action> = (koil.compute_actions().iter())
        .map(|action| match action {
            Action::CreateFile(p) => Action::CreateFile(relative(p)),
            Action::CreateDir(p) => Action::CreateDir(relative(p)),
            Action::DeleteFile(p) => Action::DeleteFile(relative(p)),
            Action::DeleteDir(p) => Action::DeleteDir(relative(p)),
            Action::Rename(s, d) => Action::Rename(relative(s), relative(d)),
            Action::Copy(s, d) => Action::Copy(relative(s), relative(d)),
        })
        .collect();
    sorted(&left)
}

/// Everything in [`test_temp_dir`] that is in `dir`
const DIR: [(&str, Option<&str>); 4] = [
    ("dir", None),
    ("dir/sub", None),
    ("dir/sub/y", Some("y")),
    ("dir/x", Some("x")),
];

#[test]
fn test_apply_only_some() {
    // the rename, but not the delete, which stays
    check_apply_only(
        |k| vec![with_id(id(k, "a"), "renamed"), keep(k, "dir/")],
        |a| matches!(a, Action::Rename(..)),
        &[[("b", Some("b")), ("renamed", Some("a"))].as_slice(), &DIR].concat(),
        &[delete("b")],
    );
}

#[test]
fn test_apply_only_with_what_it_needs() {
    // `a` goes to `a2` and is copied to `b`, and `b` to `a`; without `b -> a`, `b` is still
    // taken, so the copy onto it is left out too
    check_apply_only(
        |k| {
            vec![
                with_id(id(k, "a"), "b"),
                with_id(id(k, "b"), "a"),
                with_id(id(k, "a"), "a2"),
                keep(k, "dir/"),
            ]
        },
        |a| !matches!(a, Action::Rename(s, _) if s.ends_with("b")),
        &[[("a2", Some("a")), ("b", Some("b"))].as_slice(), &DIR].concat(),
        // `a` is at `a2` now, which the copy is of
        &[copy("a2", "b"), rename("b", "a")],
    );
}

#[test]
fn test_apply_only_new_dir() {
    // the new dir, but not what goes in it
    check_apply_only(
        |k| {
            vec![
                keep(k, "a"),
                keep(k, "b"),
                keep(k, "dir/"),
                without_id("new/nested/file"),
                without_id("new/file"),
            ]
        },
        |a| {
            matches!(a, Action::CreateDir(p) if p.ends_with("new"))
                || matches!(a, Action::CreateFile(p) if p.ends_with("nested/file"))
        },
        &[
            [("a", Some("a")), ("b", Some("b")), ("new", None)].as_slice(),
            &DIR,
        ]
        .concat(),
        &[
            add("new/file"),
            add_dir("new/nested"),
            add("new/nested/file"),
        ],
    );
}

#[test]
fn test_apply_only_follows_a_renamed_dir() {
    // what user changed inside `dir` goes with it, and so does what was written in it from
    // outside, but `a` goes where `dir` was, which the rename freed
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    koil.open(temp.path().join("dir")).unwrap();
    let inside = [with_id(id(&koil, "x"), "x2"), keep(&koil, "sub/")];
    koil.update(&inside).unwrap();
    koil.open(temp.path()).unwrap();
    let outside = [
        with_id(id(&koil, "dir"), "renamed/"),
        with_id(id(&koil, "a"), "dir"),
        keep(&koil, "b"),
        without_id("dir/new"),
    ];
    koil.update(&outside).unwrap();
    check_picked(
        &temp,
        koil,
        |a| matches!(a, Action::Rename(s, _) if s.ends_with("dir")),
        &[
            ("a", Some("a")),
            ("b", Some("b")),
            ("renamed", None),
            ("renamed/sub", None),
            ("renamed/sub/y", Some("y")),
            ("renamed/x", Some("x")),
        ],
        &[
            add("renamed/new"),
            rename("a", "dir"),
            rename("renamed/x", "renamed/x2"),
        ],
    );
}

#[test]
fn test_apply_only_swap() {
    // a swap goes through a temp path, which nothing is left at
    check_apply_only(
        |k| {
            vec![
                with_id(id(k, "a"), "b"),
                with_id(id(k, "b"), "a"),
                with_id(id(k, "dir/"), "dir2/"),
            ]
        },
        |a| !matches!(a, Action::Rename(s, _) if s.ends_with("dir")),
        &[[("a", Some("b")), ("b", Some("a"))].as_slice(), &DIR].concat(),
        &[rename("dir", "dir2")],
    );
}

#[test]
fn test_apply_only_deleted_dir() {
    // what user changed inside a dir that is deleted goes to the trash with it, and what was
    // moved into it stays where it is, but what is outside stays pending
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let b = id(&koil, "b");
    koil.open(temp.path().join("dir")).unwrap();
    let inside = [
        with_id(id(&koil, "x"), "x2"),
        keep(&koil, "sub/"),
        without_id("new"),
        with_id(b, "b"),
    ];
    koil.update(&inside).unwrap();
    koil.open(temp.path()).unwrap();
    koil.update(&[with_id(id(&koil, "a"), "a2")]).unwrap();
    check_picked(
        &temp,
        koil,
        |a| matches!(a, Action::DeleteDir(_)),
        &[("a", Some("a")), ("b", Some("b"))],
        &[rename("a", "a2")],
    );
}

#[test]
fn test_apply_only_file_replaced_by_a_dir() {
    // what goes in a new dir made where a file was is not inside the file, so it stays pending
    // where it is when only the file is deleted, or renamed
    let listing = |new_name: Option<&str>| {
        let new_name = new_name.map(str::to_string);
        move |koil: &Koil| {
            let mut entries = vec![
                with_id(id(koil, "a"), "b/a"),
                keep(koil, "dir/"),
                without_id("b/new/"),
            ];
            entries.extend((new_name.iter()).map(|name| with_id(id(koil, "b"), name)));
            entries
        }
    };
    let left = [add_dir("b"), rename("a", "b/a"), add_dir("b/new")];
    check_apply_only(
        listing(None),
        |a| matches!(a, Action::DeleteFile(_)),
        &[[("a", Some("a"))].as_slice(), &DIR].concat(),
        &left,
    );
    check_apply_only(
        listing(Some("c")),
        |a| matches!(a, Action::Rename(_, to) if to.ends_with("c")),
        &[[("a", Some("a")), ("c", Some("b"))].as_slice(), &DIR].concat(),
        &left,
    );
    // and all of it is applied, with nothing left: `b` goes in the dir made at its path
    check_apply_only(
        listing(Some("b/b")),
        |_| true,
        &[
            [("b", None), ("b/a", Some("a")), ("b/b", Some("b"))].as_slice(),
            &[("b/new", None)],
            &DIR,
        ]
        .concat(),
        &[],
    );
}

#[test]
fn test_apply_only_keeps_what_failed() {
    // the create fails, as `new` appeared, but it stays, with what did not run after it
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let entries = [
        keep(&koil, "b"),
        keep(&koil, "dir/"),
        without_id("new"),
        without_id("new2"),
    ];
    koil.update(&entries).unwrap();
    fs::write(temp.path().join("new"), "new").unwrap();
    let all: Vec<Action> = koil.changes().into_iter().map(|c| c.action).collect();
    assert!(matches!(
        koil.apply_only(&all, &[]),
        Err(KoilError::ApplyFailed { done: 1, .. })
    ));
    assert!(!temp.path().join("a").exists());
    assert_eq!(sorted(&[add("new"), add("new2")]), actions_left(&koil));
}

#[test]
fn test_unapply_last_first() {
    // two applies picked from the same changes are unapplied newest first, each with the
    // changes as they were before it, which a frontend keeps serialized
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        with_id(id(&koil, "b"), "b2"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    let all = actions_left(&koil);
    let kept = |koil: &Koil| serde_json::to_string(&koil.pending()).unwrap();
    let pending = |json: &str| serde_json::from_str::<Pending>(json).unwrap();
    let renaming = |koil: &Koil, name: &str| -> Vec<Action> {
        (koil.changes().into_iter())
            .map(|c| c.action)
            .filter(|a| matches!(a, Action::Rename(s, _) if s.ends_with(name)))
            .collect()
    };

    let first_pending = kept(&koil);
    koil.apply_only(&renaming(&koil, "a"), &[]).unwrap();
    let first = koil.history().last().unwrap().clone();
    let left = actions_left(&koil);
    assert_eq!(vec![rename("b", "b2")], left);
    let second_pending = kept(&koil);
    koil.apply_only(&renaming(&koil, "b"), &[]).unwrap();
    let second = koil.history().last().unwrap().clone();
    let applied = snapshot(temp.path());

    let result = koil.unapply(&first, pending(&first_pending), &[]);
    assert!(matches!(result, Err(KoilError::AppliedSince)), "{result:?}");
    assert_eq!(applied, snapshot(temp.path()));
    koil.unapply(&second, pending(&second_pending), &[])
        .unwrap();
    assert_eq!(left, actions_left(&koil));
    koil.unapply(&first, pending(&first_pending), &[]).unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(all, actions_left(&koil));
    let result = koil.unapply(&first, pending(&first_pending), &[]);
    assert!(
        matches!(result, Err(KoilError::NothingToUndo)),
        "{result:?}"
    );
}

#[test]
fn test_discard_only() {
    // the rename of `a` is taken back, and the copy onto `a`, which needs it, goes with it;
    // the other copy and the new file stay
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let entries = [
        with_id(id(&koil, "a"), "c"),
        keep(&koil, "b"),
        with_id(id(&koil, "b"), "a"),
        with_id(id(&koil, "b"), "b2"),
        keep(&koil, "dir/"),
        without_id("new"),
    ];
    koil.update(&entries).unwrap();
    let before = snapshot(temp.path());
    let renamed = (koil.changes().into_iter())
        .map(|c| c.action)
        .find(|a| matches!(a, Action::Rename(..)))
        .unwrap();
    assert_eq!(2, koil.discard_only(&[renamed]).unwrap().changes);
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(sorted(&[add("new"), copy("b", "b2")]), actions_left(&koil));
    // the listing shows them as they are again
    let mut names: Vec<PathBuf> = koil.listing().into_iter().map(|e| e.name).collect();
    names.sort();
    let expected: Vec<PathBuf> = ["a", "b", "b2", "dir", "new"].map(PathBuf::from).into();
    assert_eq!(expected, names);

    // a rename with a copy is the copy alone without it (the last path is the rename's)
    let mut koil = temp_koil(&temp);
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        with_id(id(&koil, "a"), "a3"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    let renamed = (koil.changes().into_iter())
        .map(|c| c.action)
        .find(|a| matches!(a, Action::Rename(..)))
        .unwrap();
    koil.discard_only(&[renamed]).unwrap();
    assert_eq!(vec![copy("a", "a2")], actions_left(&koil));
}

#[test]
fn test_create_now() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let dir = koil.current_dir().to_path_buf();
    let a = id(&koil, "a");

    // `new/file` is created with its new dir, and the other changes stay
    let entries = [
        with_id(a, "renamed"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
        without_id("new/file"),
        without_id("other"),
    ];
    koil.update(&entries).unwrap();
    let new = dir.join("new/file");
    let created = vec![
        Action::CreateDir(dir.join("new")),
        Action::CreateFile(new.clone()),
    ];
    assert_eq!(created, koil.create_steps(&[&new]).unwrap());
    assert_eq!(2, koil.create_now(&[&new]).unwrap().changes);
    let expected: BTreeMap<PathBuf, Option<String>> = [
        [("a", Some("a")), ("b", Some("b"))].as_slice(),
        &DIR,
        &[("new", None), ("new/file", Some(""))],
    ]
    .concat()
    .iter()
    .map(|(p, c)| (PathBuf::from(p), c.map(str::to_string)))
    .collect();
    assert_eq!(expected, snapshot(temp.path()));
    let mut pending = koil.compute_actions();
    pending.sort();
    let mut expected = vec![
        Action::Rename(dir.join("a"), dir.join("renamed")),
        Action::CreateFile(dir.join("other")),
    ];
    expected.sort();
    assert_eq!(expected, pending);
    // the new dir is on disk now, with an ID
    assert!(koil.listing().contains(&keep(&koil, "new/")));

    // undone like an apply, once nothing else is pending
    assert!(matches!(koil.undo(), Err(KoilError::PendingChanges)));
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
        keep(&koil, "new/"),
    ];
    koil.update(&entries).unwrap();
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

#[test]
fn test_create_now_needs_other_changes() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let dir = koil.current_dir().to_path_buf();

    // a new `a` where `a` is moved away from, and a new file in a renamed dir
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        without_id("a"),
        keep(&koil, "b"),
        with_id(id(&koil, "dir"), "dir2/"),
        without_id("dir2/new"),
    ];
    koil.update(&entries).unwrap();
    let actions = koil.compute_actions();
    for name in ["a", "dir2/new"] {
        let result = koil.create_now(&[dir.join(name)]);
        assert!(matches!(result, Err(KoilError::NeedsChanges(_))));
    }
    let result = koil.create_now(&[dir.join("b")]);
    assert!(matches!(result, Err(KoilError::NotNew(_))));
    // nothing changed
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(actions, koil.compute_actions());
}

/// What [`snapshot`] gives for `paths`
pub(super) fn tree(paths: &[(&str, Option<&str>)]) -> BTreeMap<PathBuf, Option<String>> {
    (paths.iter())
        .map(|(p, c)| (PathBuf::from(p), c.map(str::to_string)))
        .collect()
}

#[test]
fn test_copy_now() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let dir = koil.current_dir().to_path_buf();
    let a = id(&koil, "a");

    // `a` is copied to `copy` and `new/a`, and renamed to `renamed` (the last of its lines)
    let entries = [
        with_id(a, "copy"),
        with_id(a, "new/a"),
        with_id(a, "renamed"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
    ];
    koil.update(&entries).unwrap();
    let copy = dir.join("copy");
    assert_eq!(Some(dir.join("a")), koil.copied_from(&copy));
    assert_eq!(None, koil.copied_from(&dir.join("renamed")));
    assert_eq!(None, koil.copied_from(&dir.join("b")));
    assert_eq!(
        vec![copy.clone(), dir.join("new/a")],
        koil.copies_of(&dir.join("a"))
    );
    assert!(koil.copies_of(&dir.join("b")).is_empty());

    // a copy is made on its own, with the new dir it goes in
    let steps = vec![
        Action::CreateDir(dir.join("new")),
        Action::Copy(dir.join("a"), dir.join("new/a")),
    ];
    assert_eq!(steps, koil.create_steps(&[dir.join("new/a")]).unwrap());
    assert_eq!(1, koil.create_now(&[&copy]).unwrap().changes);
    assert_eq!(None, koil.copied_from(&copy));
    assert_eq!(vec![dir.join("new/a")], koil.copies_of(&dir.join("a")));
    let mut pending = koil.compute_actions();
    pending.sort();
    let mut expected = vec![
        Action::CreateDir(dir.join("new")),
        Action::Copy(dir.join("a"), dir.join("new/a")),
        Action::Rename(dir.join("a"), dir.join("renamed")),
    ];
    expected.sort();
    assert_eq!(expected, pending);

    // it is a file of its own, with an ID of its own: what changes in `a` it does not get
    let listing = koil.listing();
    assert!(listing.contains(&keep(&koil, "copy")));
    assert_ne!(Some(a), koil.id_of(&copy));
    fs::write(dir.join("a"), "changed").unwrap();
    koil.apply().unwrap();
    let after = [
        [
            ("b", Some("b")),
            ("copy", Some("a")),
            ("new", None),
            ("new/a", Some("changed")),
            ("renamed", Some("changed")),
        ]
        .as_slice(),
        &DIR,
    ]
    .concat();
    assert_eq!(tree(&after), snapshot(temp.path()));

    // undone like two applies
    fs::write(dir.join("renamed"), "a").unwrap();
    fs::write(dir.join("new/a"), "a").unwrap();
    koil.undo().unwrap();
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// Thousands of copies can be made at once, each found by its path, with the new dirs they go in
/// and the copies of a dir they go in, each once
#[test]
fn test_create_steps_of_many() {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    for i in 0..1000 {
        fs::write(root.join(format!("{i:04}")), "").unwrap();
    }
    fs::create_dir(root.join("dir")).unwrap();
    let mut koil = temp_koil(&temp);
    let (dir, file) = (id(&koil, "dir"), |i: usize| format!("{i:04}"));
    // each file is copied into `new/` and into `dir/`, which is copied twice
    let mut entries = koil.listing();
    entries.extend([with_id(dir, "dir2/"), with_id(dir, "dir3/")]);
    for i in 0..1000 {
        let file_id = id(&koil, &file(i));
        entries.push(with_id(file_id, &format!("new/{}", file(i))));
        entries.push(with_id(file_id, &format!("dir/{}", file(i))));
    }
    entries.push(without_id("other"));
    koil.update(&entries).unwrap();

    let copies =
        |to: &str| -> Vec<PathBuf> { (0..1000).map(|i| root.join(to).join(file(i))).collect() };
    let sorted = |paths: &[PathBuf]| {
        let mut steps = koil.create_steps(paths).unwrap();
        steps.sort();
        steps
    };
    let copy_of =
        |to: &str, i: usize| Action::Copy(root.join(file(i)), root.join(to).join(file(i)));
    let mut expected: Vec<Action> = (0..1000).map(|i| copy_of("new", i)).collect();
    expected.push(Action::CreateDir(root.join("new")));
    expected.sort();
    assert_eq!(expected, sorted(&copies("new")));
    let mut expected: Vec<Action> = (0..1000).map(|i| copy_of("dir", i)).collect();
    expected.extend(["dir2", "dir3"].map(|to| Action::Copy(root.join("dir"), root.join(to))));
    expected.sort();
    assert_eq!(expected, sorted(&copies("dir")));
    // one that is not made fails them all
    let mut paths = copies("new");
    paths.push(root.join("0000"));
    let result = koil.create_steps(&paths);
    assert!(matches!(result, Err(KoilError::NotNew(path)) if path == root.join("0000")));

    assert_eq!(1001, koil.create_now(&copies("new")).unwrap().changes);
    assert!(copies("new").iter().all(|path| path.exists()));
    assert_eq!(1000 + 2 + 1, koil.changes().len());
}

#[test]
fn test_copy_dir_now() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let dir = koil.current_dir().to_path_buf();

    // `dir/x` is renamed, and a new file goes in `dir`, which is copied
    koil.open("dir").unwrap();
    let entries = [
        with_id(id(&koil, "x"), "x2"),
        keep(&koil, "sub/"),
        without_id("new"),
    ];
    koil.update(&entries).unwrap();
    koil.open(temp.path()).unwrap();
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
        with_id(id(&koil, "dir"), "dir2/"),
    ];
    koil.update(&entries).unwrap();
    // a file in `dir`, or in a dir in it, goes into the copy as it is now
    let copies = vec![dir.join("dir2")];
    assert_eq!(copies, koil.copies_of(&dir.join("dir/x")));
    assert_eq!(copies, koil.copies_of(&dir.join("dir/sub/y")));
    assert_eq!(copies, koil.copies_of(&dir.join("dir")));
    // creating `new` now makes the copy first, which applying would make without it
    let steps = vec![
        Action::Copy(dir.join("dir"), dir.join("dir2")),
        Action::CreateFile(dir.join("dir/new")),
    ];
    assert_eq!(steps, koil.create_steps(&[dir.join("dir/new")]).unwrap());

    // the copy is of `dir` as it is on disk, without the changes inside it
    koil.apply().unwrap();
    let after = [
        [("a", Some("a")), ("b", Some("b"))].as_slice(),
        &[("dir", None), ("dir/new", Some("")), ("dir/x2", Some("x"))],
        &[("dir/sub", None), ("dir/sub/y", Some("y"))],
        &[
            ("dir2", None),
            ("dir2/sub", None),
            ("dir2/sub/y", Some("y")),
        ],
        &[("dir2/x", Some("x"))],
    ]
    .concat();
    assert_eq!(tree(&after), snapshot(temp.path()));
}

#[test]
fn test_copy_to_a_path_moved_into_it() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);

    // `b` goes into `dir`, which is copied to `b`
    let entries = [
        keep(&koil, "a"),
        with_id(id(&koil, "b"), "dir/b"),
        keep(&koil, "dir/"),
        with_id(id(&koil, "dir"), "b/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let after = [
        [("a", Some("a")), ("b", None), ("b/x", Some("x"))].as_slice(),
        &[("b/sub", None), ("b/sub/y", Some("y"))],
        &DIR,
        &[("dir/b", Some("b"))],
    ]
    .concat();
    assert_eq!(tree(&after), snapshot(temp.path()));
}

#[test]
fn test_dir_goes_in_one_that_leaves_what_goes_in_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b/x")).unwrap();
    fs::write(root.join("a/in_a"), "").unwrap();
    fs::write(root.join("b/in_b"), "").unwrap();
    fs::write(root.join("b/x/in_x"), "").unwrap();
    let mut koil = Koil::default();
    koil.open(root.join("b")).unwrap();
    let [x, in_b] = ["x", "in_b"].map(|name| id(&koil, name));
    koil.update(&[with_id(in_b, "in_b")]).unwrap();
    koil.open(root).unwrap();
    let [a, b] = ["a", "b"].map(|name| id(&koil, name));
    koil.update(&[with_id(a, "b/x/a"), with_id(b, "a/b"), with_id(x, "c")])
        .unwrap();
    koil.apply().unwrap();
    for file in ["c/in_x", "c/a/in_a", "c/a/b/in_b"] {
        assert!(root.join(file).exists(), "{file}");
    }
    koil.undo().unwrap();
    for file in ["b/x/in_x", "a/in_a", "b/in_b"] {
        assert!(root.join(file).exists(), "{file}");
    }
}

/// Whether applying all of `koil` fails before anything runs, and leaves `root` as it is
fn is_refused_whole(koil: &mut Koil, root: &Path) -> bool {
    let before = snapshot(root);
    let refused = matches!(
        koil.apply(),
        Err(KoilError::ApplyFailed { done: 0, .. }) if !koil.changes().is_empty()
    );
    refused && before == snapshot(root)
}

#[test]
fn test_create_where_something_is() {
    // Windows says that access is denied, for a file where a dir is
    let temp = tempfile::tempdir().unwrap();
    let (file, dir) = (temp.path().join("file"), temp.path().join("dir"));
    fs::write(&file, "").unwrap();
    fs::create_dir(&dir).unwrap();
    for (action, path) in [
        (Action::CreateFile(dir.clone()), dir),
        (Action::CreateFile(file.clone()), file.clone()),
        (Action::CreateDir(file.clone()), file),
    ] {
        let error = action.run().unwrap_err();
        assert_eq!(io::ErrorKind::AlreadyExists, error.kind());
        assert_eq!(
            format!("`{}` already exists", shown(&path)),
            error.to_string()
        );
    }
}

#[test]
fn test_refused_before_a_copy_into_itself() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("a")).unwrap();
    fs::write(root.join("b"), "").unwrap();
    let mut koil = Koil::default();
    koil.open(root).unwrap();
    // a copy in a new dir, which the copied one is by now
    let entries = [
        keep(&koil, "a/"),
        with_id(id(&koil, "a"), "c/a"),
        with_id(id(&koil, "b"), "b2"),
        without_id("new"),
    ];
    koil.update(&entries).unwrap();
    fs::rename(root.join("a"), root.join("c")).unwrap();
    koil.sync(&entries).unwrap();
    assert!(is_refused_whole(&mut koil, root));
    // the rest can be applied without it
    let rest: Vec<Action> = (koil.compute_actions().into_iter())
        .filter(|action| !matches!(action, Action::Copy(..)))
        .collect();
    assert_eq!(2, rest.len());
    koil.apply_only(&rest, &[]).unwrap();
}

#[test]
fn test_refused_before_something_goes_in_a_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("a")).unwrap();
    fs::write(root.join("b"), "").unwrap();
    let mut koil = Koil::default();
    koil.open(root).unwrap();
    // what is written in `a` goes with it, so there can be a file at its name
    let entries = [
        with_id(id(&koil, "a"), "moved/"),
        without_id("a"),
        with_id(id(&koil, "b"), "b2"),
    ];
    koil.update(&entries).unwrap();
    koil.open("a").unwrap();
    koil.update(&[without_id("new")]).unwrap();
    let mut whole = koil.clone();
    whole.apply().unwrap();
    assert!(root.join("moved/new").exists() && root.join("a").is_file());
    whole.undo().unwrap();
    // it is gone, so nothing takes `a/new` along
    fs::remove_dir(root.join("a")).unwrap();
    koil.open(root).unwrap();
    assert!(is_refused_whole(&mut koil, root));
}

#[test]
fn test_refused_before_a_copy_has_what_goes_there() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for dir in ["a", "z"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    for file in ["a/e", "x", "y"] {
        fs::write(root.join(file), file).unwrap();
    }
    let mut koil = Koil::default();
    koil.open(root).unwrap();
    let a = id(&koil, "a");
    koil.open("a").unwrap();
    let e = id(&koil, "e");
    koil.open(root).unwrap();
    // `a/e` goes away, so there is room for `x` in what `a` is renamed to
    koil.update(&[
        with_id(a, "b"),
        keep(&koil, "z/"),
        with_id(e.moving(), "f"),
        with_id(id(&koil, "x"), "b/e"),
        with_id(id(&koil, "y"), "y2"),
    ])
    .unwrap();
    let mut whole = koil.clone();
    whole.apply().unwrap();
    assert_eq!("x", fs::read_to_string(root.join("b/e")).unwrap());
    whole.undo().unwrap();
    // but `b` is a copy once `a` goes somewhere else, with all that is in it now
    koil.open("z").unwrap();
    koil.update(&[with_id(a.moving(), "a")]).unwrap();
    assert!(is_refused_whole(&mut koil, root));
}

#[test]
fn test_dir_replaced_by_one_inside() {
    for renamed in [false, true] {
        let temp = test_temp_dir();
        let before = snapshot(temp.path());
        let mut koil = temp_koil(&temp);

        // `dir/sub` moves out of `dir`, takes its name, and `dir` is deleted or renamed
        koil.open("dir").unwrap();
        let sub = id(&koil, "sub");
        let entries = [keep(&koil, "x")];
        koil.update(&entries).unwrap();
        koil.open(temp.path()).unwrap();
        let mut entries = vec![keep(&koil, "a"), keep(&koil, "b"), with_id(sub, "dir/")];
        if renamed {
            entries.push(with_id(id(&koil, "dir"), "old/"));
        }
        koil.update(&entries).unwrap();
        koil.apply().unwrap();
        let mut after = vec![
            ("a", Some("a")),
            ("b", Some("b")),
            ("dir", None),
            ("dir/y", Some("y")),
        ];
        if renamed {
            after.extend([("old", None), ("old/x", Some("x"))]);
        }
        let after: BTreeMap<PathBuf, Option<String>> = (after.into_iter())
            .map(|(p, c)| (PathBuf::from(p), c.map(str::to_string)))
            .collect();
        assert_eq!(after, snapshot(temp.path()));
        koil.undo().unwrap();
        assert_eq!(before, snapshot(temp.path()));
    }
}

#[test]
fn test_undo_in_renamed_dir() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // `dir/x` moves out of `dir`, which is renamed: undo puts `x` back in a dir that one of
    // its own steps moves
    koil.open("dir").unwrap();
    let x = id(&koil, "x");
    let entries = [keep(&koil, "sub/")];
    koil.update(&entries).unwrap();
    koil.open(temp.path()).unwrap();
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        with_id(id(&koil, "dir"), "dir2/"),
        with_id(x, "x"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    assert!(temp.path().join("dir2/sub").exists());
    assert!(temp.path().join("x").exists());
    assert_eq!(vec![(true, vec![])], undoable(&koil));
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// When what is at `path` (a link itself) was modified, in seconds
fn modified(path: &Path) -> i64 {
    let time = path.symlink_metadata().unwrap().modified().unwrap();
    time.duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Have what is at `path` accessed and modified `time` seconds after 1970
fn set_time(path: &Path, time: i64) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(time as u64);
    let mut open = fs::OpenOptions::new();
    // a dir can only be opened to be read, and on Windows only so, which sets the times of both
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        open.access_mode(0x100).custom_flags(0x0200_0000);
    }
    #[cfg(not(windows))]
    open.read(true);
    let times = fs::FileTimes::new().set_accessed(time).set_modified(time);
    open.open(path).unwrap().set_times(times).unwrap();
}

/// Make everything in a [`test_temp_dir`] at `root` modified at times of its own, long ago,
/// the dirs after what is in them, as a file made in a dir changes when it was modified
fn set_old_times(root: &Path) -> Vec<(&'static str, i64)> {
    let times = [
        ("a", 1_000_000_000),
        ("dir/sub/y", 1_100_000_000),
        ("dir/sub", 1_200_000_000),
        ("dir/x", 1_300_000_000),
        ("dir", 1_400_000_000),
    ];
    for (path, time) in times {
        set_time(&root.join(path), time);
    }
    times.to_vec()
}

#[test]
fn test_move_across() {
    // what a move to another filesystem does, here within one: a copy, then the source removed
    let temp = test_temp_dir();
    let root = temp.path();
    let times = set_old_times(root);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // a link is moved as a link, and a dir keeps its permissions
        std::os::unix::fs::symlink("x", root.join("dir/link")).unwrap();
        fs::set_permissions(root.join("dir/sub"), fs::Permissions::from_mode(0o700)).unwrap();
        // the link changed when `dir` was modified
        set_old_times(root);
    }
    let before = snapshot(&root.join("dir"));

    move_across(&root.join("dir"), &root.join("moved")).unwrap();
    assert!(!root.join("dir").exists());
    assert_eq!(before, snapshot(&root.join("moved")));
    for (path, time) in times {
        if let Some(rest) = path.strip_prefix("dir") {
            let moved = format!("moved{rest}");
            assert_eq!(time, modified(&root.join(&moved)), "{moved}");
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let link = root.join("moved/link");
        assert_eq!(Path::new("x"), fs::read_link(link).unwrap());
        let mode = root.join("moved/sub").metadata().unwrap().permissions();
        assert_eq!(0o700, mode.mode() & 0o777);
    }

    // a file, with the time it had
    move_across(&root.join("a"), &root.join("moved/a")).unwrap();
    assert!(!root.join("a").exists());
    assert_eq!("a", fs::read_to_string(root.join("moved/a")).unwrap());
    assert_eq!(1_000_000_000, modified(&root.join("moved/a")));
}

/// What a dir has besides what is in it: its permissions, and on macOS its attributes (tags),
/// ACL and flags, by running `ls`
#[cfg(unix)]
fn kept_with(dir: &Path) -> String {
    let show = |args: &[&str]| {
        let done = std::process::Command::new("ls")
            .args(args)
            .arg(dir)
            .output()
            .unwrap();
        let text = String::from_utf8(done.stdout).unwrap();
        // not when, how big, or where it is
        let mut lines = text.lines();
        let first = lines.next().unwrap();
        let first: Vec<&str> = first.split_whitespace().collect();
        let flags = if args.contains(&"-ldeO") {
            first[4]
        } else {
            ""
        };
        let rest: Vec<&str> = lines.collect();
        format!("{} {flags} {rest:?}", first[0])
    };
    match cfg!(target_os = "macos") {
        true => show(&["-ldeO"]) + &show(&["-ld@"]),
        false => show(&["-ld"]),
    }
}

/// A copy of a dir is as private as it is, and has what else is kept with it on macOS, as the
/// copy of a file has, and a moved one is as it was
#[cfg(unix)]
#[test]
fn test_copy_keeps_what_is_with_a_dir() {
    use std::os::unix::fs::PermissionsExt;
    let temp = test_temp_dir();
    let root = temp.path();
    let (dir, sub) = (root.join("dir"), root.join("dir/sub"));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    if cfg!(target_os = "macos") {
        for args in [
            ["xattr", "-w", "com.example.tag", "red"].as_slice(),
            &["chflags", "hidden"],
            &["chmod", "+a", "everyone allow list"],
        ] {
            let run = std::process::Command::new(args[0])
                .args(&args[1..])
                .args([&dir, &sub])
                .status();
            assert!(run.unwrap().success(), "{args:?}");
        }
    }
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o500)).unwrap();
    let kept = [&dir, &sub].map(|dir| kept_with(dir));
    let has = |to: &str| [root.join(to), root.join(to).join("sub")].map(|dir| kept_with(&dir));

    Action::Copy(dir.clone(), root.join("copy")).run().unwrap();
    assert_eq!(kept, has("copy"));
    assert_eq!("y", fs::read_to_string(root.join("copy/sub/y")).unwrap());
    fs::set_permissions(root.join("copy/sub"), fs::Permissions::from_mode(0o700)).unwrap();

    // what is in `sub` can be removed again, so it is moved
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o750)).unwrap();
    let kept = [&dir, &sub].map(|dir| kept_with(dir));
    move_across(&dir, &root.join("moved")).unwrap();
    assert_eq!(kept, has("moved"));
}

/// What is read-only is moved to another drive on Windows, where a read-only dir can not be
/// removed (one with an icon of its own is one), and stays so: the copy was made, and the source
/// emptied, but for its dirs
#[cfg(windows)]
#[test]
fn test_move_across_of_what_is_read_only() {
    let temp = test_temp_dir();
    let root = temp.path();
    let parts = ["", "sub", "sub/y"];
    let read_only = |path: &Path| path.metadata().unwrap().permissions().readonly();
    for part in parts {
        let path = root.join("dir").join(part);
        let mut permissions = path.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
    }
    let before = snapshot(&root.join("dir"));
    move_across(&root.join("dir"), &root.join("moved")).unwrap();
    assert!(!root.join("dir").exists());
    assert_eq!(before, snapshot(&root.join("moved")));
    for part in parts {
        assert!(read_only(&root.join("moved").join(part)), "{part}");
    }

    // and is as it was if it can not be removed, as it is open, not to be deleted
    let y = root.join("moved/sub/y");
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        let mut open = fs::OpenOptions::new();
        open.read(true).share_mode(1).open(&y).unwrap()
    };
    delete_for_good(&root.join("moved/sub")).unwrap_err();
    drop(held);
    assert!(read_only(&root.join("moved/sub")) && read_only(&y));
    delete_for_good(&root.join("moved")).unwrap();
}

/// A junction is copied and moved to another drive as one on Windows, also in a dir, and to a dir
/// that is gone; it takes no right, as a symbolic link does, which failed with nothing said of it
#[cfg(windows)]
#[test]
fn test_copy_a_junction() {
    let temp = test_temp_dir();
    let root = temp.path();
    let junction = |at: &str, to: &str| {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([root.join(at), root.join(to)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    };
    fs::create_dir(root.join("gone")).unwrap();
    junction("dir\\in", "dir\\sub");
    junction("dir\\broken", "gone");
    fs::remove_dir(root.join("gone")).unwrap();
    let goes_to = |path: &str| fs::read_link(root.join(path)).unwrap();
    let links = ["in", "broken"].map(|name| goes_to(&format!("dir/{name}")));

    Action::Copy(root.join("dir"), root.join("copy"))
        .run()
        .unwrap();
    assert_eq!(
        links,
        ["in", "broken"].map(|name| goes_to(&format!("copy/{name}")))
    );
    assert_eq!("y", fs::read_to_string(root.join("copy/in/y")).unwrap());
    move_across(&root.join("dir/in"), &root.join("moved")).unwrap();
    assert_eq!(links[0], goes_to("moved"));
    // and never what it goes to
    assert!(root.join("dir/sub/y").exists() && !root.join("dir/in").exists());
}

/// Where a symbolic link can not be made (without an admin or developer mode), a link to a file
/// is copied as the file, and any other says why it can not be
#[cfg(windows)]
#[test]
fn test_copy_a_link_without_the_right_to() {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let temp = test_temp_dir();
    // where a link can be made there is nothing to test, and else there is no link to copy, but
    // in the dir `KOIL_TEST_LINKS` names, which an admin put `filelink`, `dirlink` and `broken` in
    let Some(links) = std::env::var_os("KOIL_TEST_LINKS").map(PathBuf::from) else {
        return;
    };
    assert!(symlink_file("a", temp.path().join("link")).is_err());
    assert!(symlink_dir("dir", temp.path().join("link")).is_err());
    let copy = |name: &str| Action::Copy(links.join(name), temp.path().join("copy")).run();
    copy("filelink").unwrap();
    let copied = temp.path().join("copy");
    assert!(copied.symlink_metadata().unwrap().is_file());
    fs::remove_file(&copied).unwrap();
    for name in ["dirlink", "broken"] {
        let error = copy(name).unwrap_err();
        assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
        let said = error.to_string();
        assert!(
            said.contains(name) && said.contains("developer mode"),
            "{said}"
        );
        assert!(!copied.exists());
    }
}

/// What is moved to another drive on Windows keeps when it was made, and the permissions it was
/// given itself, and a copy of a dir those, or anyone could read what is in a private one
#[cfg(windows)]
#[test]
fn test_move_across_keeps_what_windows_does() {
    let temp = test_temp_dir();
    let root = temp.path();
    let icacls = |path: &str, args: &[&str]| {
        let done = std::process::Command::new("icacls")
            .arg(root.join(path))
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        // the path is before the first of them
        said.split_once(&*root.join(path).to_string_lossy())
            .unwrap()
            .1
            .trim_start()
            .to_string()
    };
    // `dir` is private, and everyone may read `dir/x`, by its number, as its name is in the
    // system's language
    let user = format!("{}:(OI)(CI)F", std::env::var("USERNAME").unwrap());
    icacls("dir", &["/inheritance:r", "/grant", &user]);
    icacls("dir/x", &["/grant", "*S-1-1-0:R"]);
    let lines = |path: &str| {
        let said = icacls(path, &[]);
        let lines = said.lines().map(|line| line.trim().to_string());
        lines.filter(|line| line.contains(":(")).collect::<Vec<_>>()
    };
    let parts = ["", "/x", "/sub", "/sub/y"];
    let permissions = |dir: &str| parts.map(|part| lines(&format!("{dir}{part}")));
    let made = |dir: &str| {
        parts.map(|part| {
            root.join(format!("{dir}{part}"))
                .metadata()
                .unwrap()
                .created()
                .unwrap()
        })
    };
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    for part in parts {
        use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
        let file = fs::OpenOptions::new()
            .write(true)
            .custom_flags(0x0200_0000)
            .open(root.join(format!("dir{part}")))
            .unwrap();
        file.set_times(fs::FileTimes::new().set_created(old))
            .unwrap();
    }
    let was = permissions("dir");

    Action::Copy(root.join("dir"), root.join("copy"))
        .run()
        .unwrap();
    assert_eq!(was[0], lines("copy"));
    assert_ne!([old; 4], made("copy"));
    move_across(&root.join("dir"), &root.join("moved")).unwrap();
    assert_eq!(was, permissions("moved"));
    assert_eq!([old; 4], made("moved"));
}

/// What Windows refuses as it is open elsewhere is said so, with its path, for a dir too, of
/// which it only says that access is denied
#[cfg(windows)]
#[test]
fn test_says_what_is_open() {
    let temp = test_temp_dir();
    let dir = temp.path().join("dir");
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        let mut open = fs::OpenOptions::new();
        open.read(true).share_mode(1).open(dir.join("x")).unwrap()
    };
    let actions = [
        Action::Rename(dir.clone(), temp.path().join("moved")),
        Action::DeleteDir(dir.clone()),
        Action::DeleteFile(dir.join("x")),
    ];
    // at once, as each waits for a while first
    std::thread::scope(|scope| {
        for action in &actions {
            scope.spawn(|| {
                let error = action.run().unwrap_err();
                assert_eq!(io::ErrorKind::ResourceBusy, error.kind(), "{error}");
                let path = shown(action.removes().unwrap());
                let said = error.to_string();
                assert!(said.starts_with(&format!("`{path}`")), "{said}");
                assert!(said.contains("open in another program"), "{said}");
            });
        }
    });
    drop(held);
}

/// A move across of a dir with something open in it changes nothing on Windows: what was not open
/// was removed from it, and the copy stayed
#[cfg(windows)]
#[test]
fn test_move_across_of_a_dir_that_is_in_use() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let (dir, moved) = (temp.path().join("dir"), temp.path().join("moved"));
    let held = fs::File::open(dir.join("sub/y")).unwrap();
    let error = move_across(&dir, &moved).unwrap_err();
    assert!(!error.to_string().contains("was copied"), "{error}");
    assert_eq!(before, snapshot(temp.path()));
    drop(held);
    // also one with as long a name as one can be
    let long = temp.path().join("n".repeat(255));
    move_across(&dir, &long).unwrap();
    assert!(!dir.exists() && long.join("sub/y").exists());
    move_across(&long, &moved).unwrap();
    assert!(!long.exists() && moved.join("sub/y").exists());
}

/// A move across that can remove nothing of what it copied leaves no copy, also of a locked file,
/// whose copy is locked too
#[cfg(target_os = "macos")]
#[test]
fn test_move_across_of_a_locked_file() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let lock = |flag: &str| {
        let locked = std::process::Command::new("chflags")
            .args([flag, "dir/sub/y", "dir/sub", "a"])
            .current_dir(temp.path())
            .status();
        assert!(locked.unwrap().success());
    };
    lock("uchg");
    for path in ["a", "dir/sub"] {
        let (from, to) = (temp.path().join(path), temp.path().join("moved"));
        let error = move_across(&from, &to).unwrap_err();
        assert_eq!(io::ErrorKind::PermissionDenied, error.kind(), "{path}");
        assert!(!error.to_string().contains("was copied"), "{error}");
        assert_eq!(before, snapshot(temp.path()));
    }
    lock("nouchg");
}

/// What comes where something is renamed or copied to, right after that was checked, stays: each
/// tries to make the path at the same moment, and only one of them can
#[test]
fn test_never_overwrites_what_just_came() {
    let temp = tempfile::tempdir().unwrap();
    let (from, to) = (temp.path().join("from"), temp.path().join("to"));
    for copy in [true, false] {
        for _ in 0..200 {
            fs::write(&from, "ours").unwrap();
            let start = std::sync::Barrier::new(2);
            let (theirs, ours) = std::thread::scope(|s| {
                let theirs = s.spawn(|| {
                    start.wait();
                    fs::File::create_new(&to)
                        .and_then(|mut file| io::Write::write_all(&mut file, b"theirs"))
                });
                start.wait();
                let action = match copy {
                    true => Action::Copy(from.clone(), to.clone()),
                    false => Action::Rename(from.clone(), to.clone()),
                };
                let ours = action.run();
                (theirs.join().unwrap(), ours)
            });
            assert!(theirs.is_ok() != ours.is_ok(), "{theirs:?} {ours:?}");
            let expected = if ours.is_ok() { "ours" } else { "theirs" };
            assert_eq!(expected, fs::read_to_string(&to).unwrap());
            fs::remove_file(&to).unwrap();
        }
    }
}

#[test]
fn test_move_across_never_overwrites() {
    let temp = test_temp_dir();
    let root = temp.path();
    let before = snapshot(root);
    for (src, dst) in [("a", "b"), ("a", "dir"), ("dir", "b"), ("dir/sub", "dir/x")] {
        let error = move_across(&root.join(src), &root.join(dst)).unwrap_err();
        assert_eq!(io::ErrorKind::AlreadyExists, error.kind(), "{src} -> {dst}");
    }
    assert_eq!(before, snapshot(root));
}

/// Failures that take permissions to make, which only Unix has (and root ignores)
#[cfg(unix)]
#[test]
fn test_move_across_fails_whole() {
    use std::os::unix::fs::PermissionsExt;
    let temp = test_temp_dir();
    let root = temp.path();
    let before = snapshot(root);
    let set_mode = |path: &str, mode| {
        fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).unwrap()
    };

    // `dir/x` is copied, then `dir/sub/y` can not be read: what was copied is removed
    set_mode("dir/sub/y", 0o000);
    let error = move_across(&root.join("dir"), &root.join("moved")).unwrap_err();
    assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
    set_mode("dir/sub/y", 0o644);
    assert_eq!(before, snapshot(root));

    // `dir/sub/y` is copied, but nothing can be removed from `dir/sub`: the copy is removed
    set_mode("dir/sub", 0o555);
    let error = move_across(&root.join("dir/sub/y"), &root.join("y")).unwrap_err();
    assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
    set_mode("dir/sub", 0o755);
    assert_eq!(before, snapshot(root));

    // `dir/x` is removed, then `dir/sub/y` can not be: the copy stays, as it is all of it now
    // But if the disk lists `dir/sub` first, nothing is removed, so the copy is
    set_mode("dir/sub", 0o555);
    let first = fs::read_dir(root.join("dir")).unwrap().next().unwrap();
    let after = snapshot(&root.join("dir"));
    let error = move_across(&root.join("dir"), &root.join("moved")).unwrap_err();
    set_mode("dir/sub", 0o755);
    if first.unwrap().file_name() == "sub" {
        assert_eq!(before, snapshot(root));
        return;
    }
    assert!(error.to_string().contains("was copied to"), "{error}");
    set_mode("moved/sub", 0o755);
    assert_eq!(after, snapshot(&root.join("moved")));
    assert!(root.join("dir/sub/y").exists());
}

/// A copy that fails halfway leaves nothing, so the dir it made is not taken for what it copies,
/// and it can be made again once nothing stops it
#[cfg(unix)]
#[test]
fn test_copy_fails_whole() {
    use std::os::unix::fs::PermissionsExt;
    let temp = test_temp_dir();
    let root = temp.path();
    let before = snapshot(root);
    let set_mode = |path: &str, mode| {
        fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).unwrap()
    };
    let mut koil = temp_koil(&temp);
    let mut entries = koil.listing();
    entries.push(with_id(id(&koil, "dir"), "copy/"));
    koil.update(&entries).unwrap();
    let picked = all_changes(&koil);

    // `dir/x` is copied, or `dir/sub` made, before `dir/sub/y` can not be read
    set_mode("dir/sub/y", 0o000);
    let error = koil.apply_only(&picked, &[]).unwrap_err();
    assert!(
        matches!(error, KoilError::ApplyFailed { done: 0, .. }),
        "{error:?}"
    );
    set_mode("dir/sub/y", 0o644);
    assert_eq!(before, snapshot(root));
    assert!(koil.history().is_empty());

    // it is still pending, and the listing has it once
    assert_eq!(Ok(Vec::new()), koil.check(&koil.listing()));
    assert_eq!(picked, all_changes(&koil));
    koil.apply_only(&picked, &[]).unwrap();
    assert_eq!(snapshot(&root.join("dir")), snapshot(&root.join("copy")));

    // a path that is taken is not what was copied, so it stays
    let error = Action::Copy(root.join("a"), root.join("b")).run();
    assert_eq!(io::ErrorKind::AlreadyExists, error.unwrap_err().kind());
    assert_eq!("b", fs::read_to_string(root.join("b")).unwrap());
}

/// A temp dir on another filesystem than [`test_temp_dir`]'s, which nothing there can be
/// renamed to: one in `KOIL_TEST_OTHER_FILESYSTEM`, in `/dev/shm` (memory, on Linux), or next
/// to the build (on CI's Windows, another drive than the temp dir's)
/// `None` if they are all on the same one, or not there
fn other_filesystem() -> Option<TempDir> {
    let temp = tempfile::tempdir().unwrap();
    let probe = temp.path().join("probe");
    let dirs = [
        std::env::var_os("KOIL_TEST_OTHER_FILESYSTEM").map(PathBuf::from),
        Some(PathBuf::from("/dev/shm")),
        Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")),
    ];
    (dirs.into_iter().flatten())
        .filter_map(|dir| tempfile::tempdir_in(dir).ok())
        .find(|other| {
            fs::write(&probe, "").unwrap();
            fs::rename(&probe, other.path().join("probe"))
                .is_err_and(|error| error.kind() == io::ErrorKind::CrossesDevices)
        })
}

#[test]
fn test_undo_move_to_another_filesystem() {
    let Some(other) = other_filesystem() else {
        return;
    };
    let temp = test_temp_dir();
    let times = set_old_times(temp.path());
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // remove `a` and `dir` here, and write them in the other dir
    let (a, dir) = (id(&koil, "a"), id(&koil, "dir"));
    koil.update(&[keep(&koil, "b")]).unwrap();
    koil.open(other.path()).unwrap();
    koil.update(&[with_id(a, "a"), with_id(dir, "moved/")])
        .unwrap();
    koil.apply().unwrap();
    assert_eq!(tree(&[("b", Some("b"))]), snapshot(temp.path()));
    let moved = [
        ("a", Some("a")),
        ("moved", None),
        ("moved/sub", None),
        ("moved/sub/y", Some("y")),
        ("moved/x", Some("x")),
    ];
    assert_eq!(tree(&moved), snapshot(other.path()));
    assert_eq!(1_000_000_000, modified(&other.path().join("a")));
    assert_eq!(1_100_000_000, modified(&other.path().join("moved/sub/y")));
    assert_eq!(1_400_000_000, modified(&other.path().join("moved")));

    // and back, as they were
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(tree(&[]), snapshot(other.path()));
    for (path, time) in times {
        assert_eq!(time, modified(&temp.path().join(path)), "{path}");
    }
}

/// Opens the file at `path` as another program would for a moment (OneDrive to sync it, an
/// antivirus to scan it), until [`let_go`]
/// `share` is what it lets others do with the file meanwhile (`FILE_SHARE_*`)
#[cfg(windows)]
fn hold(path: &Path, share: u32) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(path)
        .unwrap()
}

/// Lets go of what [`hold`] opened in a thread, a while after
/// The while starts here, not at `hold`, as a check in between that Windows refuses a step can
/// take longer than it: the shell, on a busy machine, trashed what was let go of by then
#[cfg(windows)]
fn let_go(held: fs::File) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(held);
    })
}

/// `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`, as most programs that read a file
/// for a moment open it, which still keeps the dir it is in from being renamed
#[cfg(windows)]
const SHARE_ALL: u32 = 1 | 2 | 4;

/// Windows refuses to rename, trash or restore a dir while something in it is open, which
/// programs that watch the disk do for a moment, right after it changed: the step is tried
/// again, until it works
#[cfg(windows)]
#[test]
fn test_retry_while_open() {
    let temp = test_temp_dir();
    let root = temp.path();
    let before = snapshot(root);
    let (dir, moved) = (root.join("dir"), root.join("moved"));

    let held = hold(&dir.join("sub/y"), SHARE_ALL);
    let refused = fs::rename(&dir, &moved).unwrap_err();
    assert_eq!(Some(5), refused.raw_os_error(), "{refused}");
    let held = let_go(held);
    let renamed = Action::Rename(dir.clone(), moved.clone()).run().unwrap();
    held.join().unwrap();

    let held = hold(&moved.join("sub/y"), SHARE_ALL);
    let refused = ::trash::delete(&moved).unwrap_err();
    assert!(matches!(refused, ::trash::Error::Os { .. }), "{refused}");
    let held = let_go(held);
    let trashed = Action::DeleteDir(moved.clone()).run().unwrap();
    held.join().unwrap();
    assert!(!moved.exists());

    // what was trashed, which is held in the trash
    let root = fs::canonicalize(root).unwrap();
    let in_trash = (::trash::os_limited::list().unwrap().into_iter())
        .filter(|item| {
            item.name == "moved" && fs::canonicalize(&item.original_parent).is_ok_and(|p| p == root)
        })
        .max_by_key(|item| item.time_deleted)
        .unwrap();
    let held = let_go(hold(&Path::new(&in_trash.id).join("sub/y"), SHARE_ALL));
    trashed.unwrap().run().unwrap();
    held.join().unwrap();
    renamed.unwrap().run().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// A rename tried again never replaces what came at its path while it waited, which
/// `fs::rename` does to a file
#[cfg(windows)]
#[test]
fn test_retry_never_overwrites() {
    let temp = test_temp_dir();
    let root = temp.path().to_path_buf();
    // `a` is open by a program that keeps it from being renamed (no `FILE_SHARE_DELETE`),
    // which makes `c` and then lets go of `a`
    let held = hold(&root.join("a"), 1 | 2);
    let c = root.join("c");
    let maker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(c, "c").unwrap();
        // only now, as `a` would be renamed if it was let go of before `c` is there
        let_go(held).join().unwrap();
    });
    let error = Action::Rename(root.join("a"), root.join("c"))
        .run()
        .unwrap_err();
    maker.join().unwrap();
    assert_eq!(io::ErrorKind::AlreadyExists, error.kind(), "{error}");
    assert_eq!("a", fs::read_to_string(root.join("a")).unwrap());
    assert_eq!("c", fs::read_to_string(root.join("c")).unwrap());
}

/// Every change applying would make, as [`Koil::apply_only`] takes them
pub(super) fn all_changes(koil: &Koil) -> Vec<Action> {
    koil.changes().into_iter().map(|c| c.action).collect()
}

/// Where there is no trash (a network share), a delete is refused before anything runs, and
/// nothing is forgotten, unless user said it may be deleted for good: Windows' shell would
/// delete it for good, unasked
#[test]
fn test_delete_where_there_is_no_trash() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let root = koil.current_dir().to_path_buf();
    crate::trash::pretend_no_trash(&root);
    // `a` deleted, `b` renamed
    let entries = [with_id(id(&koil, "b"), "c"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    let left = actions_left(&koil);
    let all = all_changes(&koil);
    let deleting: Vec<&Path> = all.iter().filter_map(Action::deletes_for_good).collect();
    assert_eq!(vec![root.join("a").as_path()], deleting);

    let result = koil.apply();
    assert!(
        matches!(&result, Err(KoilError::NoTrash(p)) if *p == root.join("a")),
        "{result:?}"
    );
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(left, actions_left(&koil));
    // nor when it is said of another path
    let result = koil.apply_only(&all, &[root.join("b")]);
    assert!(matches!(result, Err(KoilError::NoTrash(_))), "{result:?}");
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(left, actions_left(&koil));
    assert!(koil.history().is_empty());

    // nor is it tried, as a step of its own
    let error = Action::DeleteFile(root.join("a")).run().unwrap_err();
    assert_eq!(io::ErrorKind::Unsupported, error.kind(), "{error}");
    assert!(root.join("a").exists());
}

/// What user says may be deleted for good, where there is no trash, is: its undo step says it
/// can not come back, and the other steps of its apply can still be undone
#[test]
fn test_delete_for_good() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let root = koil.current_dir().to_path_buf();
    crate::trash::pretend_no_trash(&root);
    // `a` and `dir` deleted, `b` renamed
    koil.update(&[with_id(id(&koil, "b"), "c")]).unwrap();
    let for_good = [root.join("a"), root.join("dir")];
    koil.apply_only(&all_changes(&koil), &for_good).unwrap();
    assert_eq!(tree(&[("c", Some("b"))]), snapshot(temp.path()));

    let applied = koil.history().last().unwrap().clone();
    assert!(applied.steps.contains(&Undo::Lost(root.join("a"))));
    assert!(applied.steps.contains(&Undo::Lost(root.join("dir"))));
    let undoable = koil.undoable().unwrap();
    assert!(
        matches!(&undoable[0].blocked, Some((_, Blocked::DeletedForGood(_)))),
        "{undoable:?}"
    );
    let result = koil.undo();
    assert!(
        matches!(
            result,
            Err(KoilError::UndoBlocked {
                blocked: Blocked::DeletedForGood(_),
                ..
            })
        ),
        "{result:?}"
    );

    // the rename alone
    let k = (applied.steps.iter())
        .position(|step| matches!(step, Undo::Rename(..)))
        .unwrap();
    assert_eq!(None, undoable[0].steps[k].blocked);
    koil.undo_some(&[(applied, vec![k])], &[]).unwrap();
    assert_eq!(tree(&[("b", Some("b"))]), snapshot(temp.path()));
}

/// Undoing a create or a copy trashes what it made, which where there is no trash, is deleted
/// for good only if user says so (it is not blocked for a frontend, which asks), else nothing
/// is undone
#[test]
fn test_undo_what_was_made_where_there_is_no_trash() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let root = koil.current_dir().to_path_buf();
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        with_id(id(&koil, "b"), "b2"),
        keep(&koil, "dir/"),
        without_id("new"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    crate::trash::pretend_no_trash(&root);
    let applied = koil.history().last().unwrap().clone();
    let mut deleting: Vec<&Path> = (applied.steps.iter())
        .filter_map(Undo::deletes_for_good)
        .collect();
    deleting.sort();
    assert_eq!(vec![root.join("b2"), root.join("new")], deleting);
    assert_eq!(None, koil.undoable().unwrap()[0].blocked);

    let result = koil.undo();
    assert!(
        matches!(
            result,
            Err(KoilError::UndoBlocked {
                blocked: Blocked::NoTrash(_),
                ..
            })
        ),
        "{result:?}"
    );
    assert!(root.join("new").exists() && root.join("b2").exists());
    let for_good: Vec<PathBuf> = deleting.iter().map(|p| p.to_path_buf()).collect();
    koil.undo_only(&[applied], &for_good).unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// If something in a dir that an undo deletes for good can not be deleted, it says that a part of
/// the dir is gone, as an apply does
#[cfg(unix)]
#[test]
fn test_undo_fails_halfway_where_there_is_no_trash() {
    use std::os::unix::fs::PermissionsExt;
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let root = koil.current_dir().to_path_buf();
    let mut entries = koil.listing();
    entries.push(with_id(id(&koil, "dir"), "copy"));
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    crate::trash::pretend_no_trash(&root);
    let (copy, sub) = (root.join("copy"), root.join("copy/sub"));
    let allow = |mode| fs::set_permissions(&sub, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    // root can anyway
    if fs::write(sub.join("z"), "").is_ok() {
        return;
    }
    let applied = koil.history().last().unwrap().clone();
    let result = koil.undo_only(&[applied], std::slice::from_ref(&copy));
    allow(0o755);
    let Err(KoilError::UndoFailed { done, partly, .. }) = &result else {
        panic!("{result:?}");
    };
    // whether `x` or `sub` comes first is up to the disk
    let x_left = copy.join("x").exists();
    assert_eq!((0, !x_left), (*done, *partly));
    let said = result.unwrap_err().to_string();
    assert_eq!(
        !x_left,
        said.ends_with(", but a part of it was permanently deleted")
    );
    assert_eq!(1, koil.history().len());
}

/// A new disk (an image, mounted out of Finder's sight), unmounted once dropped, with the dir it
/// is mounted at
#[cfg(target_os = "macos")]
pub(super) struct NewDisk(TempDir);

#[cfg(target_os = "macos")]
impl NewDisk {
    pub(super) fn new() -> NewDisk {
        let temp = tempfile::tempdir().unwrap();
        let image = temp.path().join("disk.dmg");
        let run = |args: &[&str], path: &Path| {
            let done = std::process::Command::new("hdiutil")
                .args(args)
                .arg(path)
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        run(&["create", "-quiet", "-size", "5m", "-fs", "HFS+"], &image);
        let disk = NewDisk(temp);
        fs::create_dir(disk.path()).unwrap();
        let at = disk.path().display().to_string();
        run(
            &["attach", "-quiet", "-nobrowse", "-mountpoint", &at],
            &image,
        );
        disk
    }

    pub(super) fn path(&self) -> PathBuf {
        self.0.path().join("disk")
    }
}

#[cfg(target_os = "macos")]
impl Drop for NewDisk {
    fn drop(&mut self) {
        let _ = std::process::Command::new("hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(self.path())
            .status();
    }
}

/// A disk nothing was trashed on yet has a trash, which trashing there makes: it was taken for
/// one that has none, and what was deleted there was deleted for good
#[cfg(target_os = "macos")]
#[test]
fn test_trash_of_a_new_disk() {
    let disk = NewDisk::new();
    fs::write(disk.path().join("a"), "a").unwrap();
    let mut koil = Koil::default();
    koil.open(disk.path()).unwrap();
    koil.update(&[]).unwrap();
    let all = all_changes(&koil);
    assert_eq!(None, all[0].deletes_for_good());
    koil.apply().unwrap();
    assert!(!disk.path().join("a").exists());
    koil.undo().unwrap();
    assert_eq!(
        Some("a".to_string()),
        fs::read_to_string(disk.path().join("a")).ok()
    );
}

/// What was trashed can be restored in another session once its disk was ejected and came back
/// with another device number, which a history kept in a file still has
#[cfg(target_os = "macos")]
#[test]
fn test_undo_delete_on_a_disk_that_came_back() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    koil.update(&[keep(&koil, "b")]).unwrap();
    koil.apply().unwrap();
    let kept = serde_json::to_string(koil.history()).unwrap();
    // each stamp starts with the device
    use std::os::unix::fs::MetadataExt;
    let device = |n: u64| format!("\"stamp\":[{n},");
    let now = temp.path().metadata().unwrap().dev();
    assert_eq!(2, kept.matches(&device(now)).count(), "{kept}");
    let kept = kept.replace(&device(now), &device(now + 1));

    let mut koil = temp_koil(&temp);
    koil.set_history(serde_json::from_str(&kept).unwrap());
    assert_eq!(None, koil.undoable().unwrap()[0].blocked);
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// A dir on a network share (SMB) in the dir `KOIL_TEST_SHARE` names, which CI's Windows makes
/// on itself (`\\localhost\...`), or one mounted on macOS; `None` if it is not set
fn share() -> Option<TempDir> {
    let dir = std::env::var_os("KOIL_TEST_SHARE")?;
    Some(tempfile::tempdir_in(dir).unwrap())
}

/// A share has no trash on macOS and Windows, where a delete is refused (Windows' shell would
/// delete it for good, unasked) unless user says it may be deleted for good; on Linux, the
/// freedesktop trash makes one at its top dir. What is moved there from another disk, and back,
/// is as it was
#[test]
fn test_share() {
    let Some(share) = share() else {
        return;
    };
    let no_trash = cfg!(any(target_os = "macos", windows));
    assert_eq!(!no_trash, crate::trash::has_trash(share.path()));
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);

    // `a` and `dir` moved to the share, and back
    let (a, dir) = (id(&koil, "a"), id(&koil, "dir"));
    koil.update(&[keep(&koil, "b")]).unwrap();
    koil.open(share.path()).unwrap();
    koil.update(&[with_id(a, "a"), with_id(dir, "dir/")])
        .unwrap();
    koil.apply().unwrap();
    assert_eq!(tree(&[("b", Some("b"))]), snapshot(temp.path()));
    let mut moved = vec![("a", Some("a"))];
    moved.extend(DIR);
    assert_eq!(tree(&moved), snapshot(share.path()));
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(tree(&[]), snapshot(share.path()));

    // and deleted there
    fs::write(share.path().join("gone"), "gone").unwrap();
    koil.open(share.path()).unwrap();
    let gone = koil.current_dir().join("gone");
    koil.update(&[]).unwrap();
    if !no_trash {
        koil.apply().unwrap();
        assert!(!gone.exists());
        koil.undo().unwrap();
        assert!(gone.exists());
        return;
    }
    let result = koil.apply();
    assert!(matches!(result, Err(KoilError::NoTrash(_))), "{result:?}");
    assert!(gone.exists());
    koil.apply_only(&all_changes(&koil), std::slice::from_ref(&gone))
        .unwrap();
    assert!(!gone.exists());
    let undoable = koil.undoable().unwrap();
    assert!(
        matches!(
            undoable.last().unwrap().blocked,
            Some((_, Blocked::DeletedForGood(_)))
        ),
        "{undoable:?}"
    );
}

/// On Windows only a fixed drive has a recycle bin: a share's path (`\\server\share`) has none,
/// which is told by the path alone, so a server that does not answer is not waited on
#[cfg(windows)]
#[test]
fn test_no_recycle_bin_on_shares() {
    use crate::trash::has_trash;
    assert!(!has_trash(Path::new(r"\\nowhere-koil\share\x")));
    assert!(!has_trash(Path::new(r"\\?\UNC\nowhere-koil\share\x")));
    assert!(has_trash(&std::env::temp_dir()));
}

/// What is deleted in `dir`, all that is in it, as an apply that is not let delete it for good
/// has it: refused before anything runs, and still there, also when each is trashed alone;
/// and gone once it may be
#[cfg(windows)]
fn check_refused_by_the_bin(dir: &Path) {
    let mut koil = Koil::default();
    koil.open(dir).unwrap();
    let before = snapshot(dir);
    assert!(!before.is_empty());
    koil.update(&[]).unwrap();
    let all = all_changes(&koil);
    let for_good: Vec<PathBuf> = (all.iter())
        .filter_map(|a| Some(a.deletes_for_good()?.to_path_buf()))
        .collect();
    assert_eq!(all.len(), for_good.len(), "{all:?}");
    let result = koil.apply();
    assert!(matches!(result, Err(KoilError::NoTrash(_))), "{result:?}");
    for action in &all {
        let error = action.run().unwrap_err();
        assert_eq!(io::ErrorKind::Unsupported, error.kind(), "{error}");
    }
    assert_eq!(before, snapshot(dir));

    koil.apply_only(&all, &for_good).unwrap();
    assert!(snapshot(dir).is_empty());
}

/// The permissions of what is at `path`, and in it, as text
#[cfg(windows)]
fn permissions(path: &Path) -> String {
    let said = std::process::Command::new("icacls")
        .arg(path)
        .arg("/t")
        .output()
        .unwrap();
    assert!(said.status.success(), "{said:?}");
    String::from_utf8_lossy(&said.stdout).into_owned()
}

/// What comes back from Windows' bin has the permissions it had, which the shell takes away as it
/// trashes it: those its dir gives it, also in a dir, and its own
#[cfg(windows)]
#[test]
fn test_undo_delete_keeps_permissions() {
    let temp = test_temp_dir();
    let root = temp.path();
    let set = |path: &Path, how: &[&str]| {
        let done = (std::process::Command::new("icacls").arg(path).args(how))
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    // everyone, by its number, as its name is in the system's language
    set(root, &["/grant", "*S-1-1-0:(OI)(CI)R"]);
    set(&root.join("b"), &["/inheritance:d", "/remove", "*S-1-1-0"]);
    let before = permissions(root);
    for name in ["a", "b", "dir"] {
        let undo = Action::DeleteFile(root.join(name)).run().unwrap().unwrap();
        undo.run().unwrap();
        assert_eq!(before, permissions(root), "{name}");
    }
}

/// Windows' bin takes no path of 260 characters or more, but by the short names a drive can keep:
/// its shell deleted those for good, unasked, and koil said it failed. Where it takes one, it
/// comes back, which the shell can not do
#[cfg(windows)]
#[test]
fn test_recycle_bin_and_long_paths() {
    use crate::trash::has_trash;
    // a drive without short names, for the other half of this
    let temp = match std::env::var_os("KOIL_TEST_NO_BIN") {
        Some(dir) => tempfile::tempdir_in(dir).unwrap(),
        None => test_temp_dir(),
    };
    let root = fs::canonicalize(temp.path()).unwrap();
    // without the `\\?\` before it
    let len = |path: &Path| path.as_os_str().len() - 4;
    let long = root.join("d".repeat(199 - len(&root))).join("e".repeat(50));
    fs::create_dir_all(long.join("dir")).unwrap();
    let (longest, dir) = (long.join("seven.t"), long.join("dir"));
    fs::write(&longest, "longest").unwrap();
    fs::write(dir.join("in it is longer"), "longer").unwrap();
    assert_eq!(259, len(&longest));

    // it takes those, and a dir with longer paths in it
    for path in [&longest, &dir] {
        assert!(has_trash(path), "{path:?}");
        let undo = Action::DeleteFile(path.clone()).run().unwrap().unwrap();
        assert!(!path.exists());
        undo.run().unwrap();
        assert!(path.exists());
    }
    assert!(has_trash(&long));
    fs::remove_file(&longest).unwrap();
    fs::remove_dir_all(&dir).unwrap();

    fs::write(long.join("eight.tx"), "eight").unwrap();
    assert_eq!(260, len(&long.join("eight.tx")));
    fs::create_dir(long.join("a dir as long")).unwrap();
    fs::write(long.join("a dir as long/in"), "in").unwrap();
    if !has_trash(&long.join("eight.tx")) {
        return check_refused_by_the_bin(&long);
    }
    let before = snapshot(&long);
    let mut koil = Koil::default();
    koil.open(&long).unwrap();
    koil.update(&[]).unwrap();
    koil.apply().unwrap();
    assert!(snapshot(&long).is_empty());
    koil.undo().unwrap();
    assert_eq!(before, snapshot(&long));
}

/// Nor a name that Windows' shell can not be given: it reads `x.` as `x`, and `aux` as a device
#[cfg(windows)]
#[test]
fn test_no_recycle_bin_for_names_the_shell_reads_otherwise() {
    use crate::trash::has_trash;
    let temp = test_temp_dir();
    let dir = temp.path().join("odd");
    fs::create_dir(&dir).unwrap();
    // only a `\\?\` path can have them
    let as_written = fs::canonicalize(&dir).unwrap();
    for name in ["x", "x.", "aux", "nul.txt"] {
        fs::write(as_written.join(name), name).unwrap();
    }
    for name in ["x.", "x ", "aux", "nul.txt", "Com1.log", "dir./x", "con/x"] {
        assert!(!has_trash(&dir.join(name)), "{name}");
    }
    for name in ["x", "auxiliary", "a.aux", "com", ".x", "x.y", "dir/x"] {
        assert!(has_trash(&dir.join(name)), "{name}");
    }
    for name in ["x.", "aux"] {
        let error = Action::DeleteFile(as_written.join(name)).run().unwrap_err();
        assert_eq!(io::ErrorKind::Unsupported, error.kind(), "{error}");
    }
    let names = || -> Vec<_> {
        let items = fs::read_dir(&as_written).unwrap();
        let mut names: Vec<_> = items.map(|item| item.unwrap().file_name()).collect();
        names.sort();
        names
    };
    assert_eq!(["aux", "nul.txt", "x", "x."].as_slice(), names());

    // for good it is that one, not the one Windows reads its path as
    for name in ["aux", "nul.txt"] {
        fs::remove_file(as_written.join(name)).unwrap();
    }
    let mut koil = Koil::default();
    koil.open(&dir).unwrap();
    koil.update(&[keep(&koil, "x")]).unwrap();
    let all = all_changes(&koil);
    let dotted = koil.current_dir().join("x.");
    let deleting: Vec<&Path> = all.iter().filter_map(Action::deletes_for_good).collect();
    assert_eq!(vec![dotted.as_path()], deleting);
    koil.apply_only(&all, std::slice::from_ref(&dotted))
        .unwrap();
    assert_eq!(["x"].as_slice(), names());
}

/// How much a bin may hold until user sets it, as Windows wrote it for disks of these sizes
#[cfg(windows)]
#[test]
fn test_default_capacity_of_the_recycle_bin() {
    use crate::recycle::default_capacity;
    let sizes = [
        (104_853_504, 9),
        (314_568_704, 29),
        (532_676_608, 50),
        (1_073_737_728, 102),
        (10_737_414_144, 1_023),
        (1_000_169_668_608, 49_739),
    ];
    for (size, most) in sizes {
        assert_eq!(most, default_capacity(size), "{size}");
    }
}

/// Nor anything on a drive whose bin is turned off, or what is larger than it may hold: in the
/// dir `KOIL_TEST_NO_BIN` names, on such a drive (what is made there has 40 MB, twice). Without
/// it nothing is tested
#[cfg(windows)]
#[test]
fn test_no_recycle_bin_where_it_is_off_or_small() {
    let Some(dir) = std::env::var_os("KOIL_TEST_NO_BIN") else {
        return;
    };
    let temp = tempfile::tempdir_in(dir).unwrap();
    fs::create_dir(temp.path().join("dir")).unwrap();
    for (name, len) in [("large", 40), ("dir/1", 20), ("dir/2", 20)] {
        let file = fs::File::create(temp.path().join(name)).unwrap();
        file.set_len(len * 1_000_000).unwrap();
    }
    check_refused_by_the_bin(temp.path());
}

/// What the bin keeps with an item on Windows is read as the shell's list of it says, which koil
/// did for each item before, listing all of the bins each time
#[cfg(windows)]
#[test]
fn test_records_of_the_recycle_bin() {
    use crate::recycle::Record;
    let temp = test_temp_dir();
    let undos = ["a", "b", "dir"].map(|name| {
        let undo = Action::DeleteFile(temp.path().join(name)).run();
        undo.unwrap().unwrap()
    });
    let listed = ::trash::os_limited::list().unwrap();
    for undo in &undos {
        let Undo::Restore(trashed) = undo else {
            panic!("{undo:?}");
        };
        let kept = serde_json::to_value(trashed).unwrap();
        let id = kept["id"].as_str().unwrap();
        let item = listed.iter().find(|item| item.id == id).unwrap();
        let record = Record::of(Path::new(id)).unwrap();
        assert_eq!(item.original_path(), record.original);
        assert_eq!(item.time_deleted, record.time);
        assert_eq!(kept["stamp"], record.time);
        undo.run().unwrap();
        // nothing is left of it there
        assert!(Record::of(Path::new(id)).is_none());
        assert!(!Path::new(&id.replace("$R", "$I")).exists());
    }
}

/// The trash names a file as Explorer shows it, without an extension it hides (always a
/// shortcut's, and by default each it knows), so what was trashed was not found there: the
/// apply failed on it, and it could not be undone
#[cfg(windows)]
#[test]
fn test_trash_a_file_whose_extension_is_hidden() {
    let temp = test_temp_dir();
    for name in ["short.lnk", "web.url", "notes.txt"] {
        let path = temp.path().join(name);
        fs::write(&path, name).unwrap();
        let undo = Action::DeleteFile(path.clone()).run().unwrap().unwrap();
        assert!(!path.exists());
        undo.run().unwrap();
        assert_eq!(name, fs::read_to_string(&path).unwrap());
    }
}

/// A frontend copies what no listing showed, by the IDs it gives it
#[test]
fn test_ids_for() {
    let (temp, other) = (test_temp_dir(), tempfile::tempdir().unwrap());
    fs::create_dir(other.path().join("made")).unwrap();
    fs::write(other.path().join("made/f"), "f").unwrap();
    fs::write(other.path().join("g"), "g").unwrap();
    let mut koil = temp_koil(&temp);
    let paths = ["made", "g"].map(|name| other.path().join(name));
    let ids = koil.ids_for(paths.to_vec());
    assert_eq!(ids, paths.clone().map(|path| koil.id_of(&path).unwrap()));
    // the same again, also next to one koil has from its listing
    let (a, g) = (id(&koil, "a"), paths[1].clone());
    let again = koil.ids_for(vec![koil.path_of(a).unwrap().to_path_buf(), g]);
    assert_eq!(vec![a, ids[1]], again);

    let mut entries = koil.listing();
    entries.extend([with_id(ids[0], "made/"), with_id(ids[1], "dir/g2")]);
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let after = [
        [
            ("a", Some("a")),
            ("b", Some("b")),
            ("dir/g2", Some("g")),
            ("made", None),
            ("made/f", Some("f")),
        ]
        .as_slice(),
        &DIR,
    ]
    .concat();
    assert_eq!(tree(&after), snapshot(temp.path()));
    // copied, not moved
    assert!(paths.iter().all(|path| path.exists()));
}

/// A frontend shows the paths in a message its own way, and as text it has them in full
#[test]
fn test_messages() {
    let (dir, other) = (Path::new("/dir"), Path::new("/other"));
    let show = |path: &Path| match path.strip_prefix(dir) {
        Ok(inside) => format!("<{}>", inside.display()),
        Err(_) => "<elsewhere>".to_string(),
    };
    let copy = Action::Copy(other.join("a"), dir.join("a"));
    assert_eq!("copy <elsewhere> -> <a>", copy.message(show));
    assert_eq!("copy /other/a -> /dir/a", copy.to_string());

    let failed = KoilError::ApplyFailed {
        action: copy,
        done: 1,
        total: 3,
        partly: false,
        source: io::Error::other("why"),
    };
    let said = "Failed to copy <elsewhere> -> <a>, 1 of 3 changes were applied";
    assert_eq!(said, failed.message(show));
    let blocked = KoilError::UndoBlocked {
        step: Undo::Rename(dir.join("b"), dir.join("a")),
        blocked: Blocked::Taken(dir.join("a")),
    };
    let said = "Can't move <b> -> <a>, `<a>` already exists";
    assert_eq!(said, blocked.message(show));
    let said = "Can't move /dir/b -> /dir/a, `/dir/a` already exists";
    assert_eq!(said, blocked.to_string());

    let gone = EntryErrorKind::NotOnDisk(other.join("a"));
    assert_eq!("`<elsewhere>` is no longer on disk", gone.message(show));
    // what is wrong with it would not show otherwise
    let absolute = EntryErrorKind::InvalidName(dir.join("a"));
    assert_eq!(absolute.to_string(), absolute.message(show));
    let opened = Warning::DirNotFound {
        requested: dir.join("a/b"),
        opened: dir.join("a"),
    };
    let said = "`<a/b>` isn't a directory, opened `<a>` instead";
    assert_eq!(said, opened.message(|path| show(&with_slashes(path))));

    // it says all there is to say, so a frontend that adds what caused it does not say it twice
    let limit = OverLimit::Matches {
        pattern: "*".to_string(),
        limit: 1,
    };
    let error = OpenError::from(limit.clone());
    assert_eq!(limit.to_string(), error.to_string());
    assert!(std::error::Error::source(&error).is_none());
}

/// On the web, the home dir and what it is in stay where they are, and all else can go
#[test]
fn test_leave_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home/web_user");
    fs::create_dir_all(home.join("dir")).unwrap();
    fs::create_dir(temp.path().join("tmp")).unwrap();
    fs::write(temp.path().join("home/file"), "").unwrap();
    let error = |path: &str| {
        let left = leave_home(&temp.path().join(path), &home);
        left.map_err(|e| e.to_string()).err()
    };
    let stays = Some(format!("`{}` has to stay where it is", shown(&home)));
    assert_eq!(["home", "home/web_user"].map(error), [stays.clone(), stays]);
    assert_eq!(
        ["tmp", "home/file", "home/web_user/dir", "none"].map(error),
        [None, None, None, None]
    );
}
