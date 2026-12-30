//! [`Koil::delete_now`], in a real temp dir

#[cfg(target_os = "macos")]
use super::test_apply::NewDisk;
use super::test_apply::{all_changes, snapshot, temp_koil, test_temp_dir, tree};
use super::*;
use crate::apply::Blocked;

const DIR: [(&str, Option<&str>); 4] = [
    ("dir", None),
    ("dir/sub", None),
    ("dir/sub/y", Some("y")),
    ("dir/x", Some("x")),
];

/// The paths of `names` in the open dir
fn paths(koil: &Koil, names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(|n| koil.current_dir().join(n)).collect()
}

/// It is gone for good, also where there is a trash, and what else is pending stays. The next
/// sync shows it, and the history has it, but can not bring it back
#[test]
fn test_delete_now() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let (b, dir) = (id(&koil, "b"), id(&koil, "dir"));
    let gone = paths(&koil, &["dir"]);
    let entries = [keep(&koil, "a"), with_id(b, "c"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    let before = all_changes(&koil);

    assert_eq!(
        vec![Action::DeleteDir(gone[0].clone())],
        koil.delete_steps(&gone).unwrap()
    );
    assert!(gone[0].exists());
    assert_eq!(1, koil.delete_now(&gone).unwrap().changes);
    let left = tree(&[("a", Some("a")), ("b", Some("b"))]);
    assert_eq!(left, snapshot(temp.path()));
    assert_eq!(before, all_changes(&koil));

    let synced = koil.sync(&entries).unwrap();
    assert_eq!(vec![Edit::Remove(with_id(dir, "dir/"))], synced.edits);
    assert!(synced.conflicts.is_empty());

    let last = koil.history().last().unwrap().clone();
    assert_eq!(vec![Undo::Lost(gone[0].clone())], last.steps);
    koil.apply().unwrap();
    koil.undo().unwrap();
    let blocked = koil.undo().unwrap_err();
    assert!(
        matches!(
            blocked,
            KoilError::UndoBlocked {
                blocked: Blocked::DeletedForGood(_),
                ..
            }
        ),
        "{blocked:?}"
    );
}

/// What user did to it goes with it, without a question, but one asked for what another program
/// deletes after it
#[test]
fn test_delete_now_what_was_changed() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let (a, b) = (id(&koil, "a"), id(&koil, "b"));
    // `a` renamed, and `dir/x` in it
    koil.open("dir").unwrap();
    let x = id(&koil, "x");
    koil.update(&[keep(&koil, "sub/"), with_id(x, "x2"), without_id("new")])
        .unwrap();
    koil.open(temp.path()).unwrap();
    let entries = [with_id(a, "a2"), with_id(b, "b2"), keep(&koil, "dir/")];
    koil.update(&entries).unwrap();
    assert_eq!(4, all_changes(&koil).len());

    let gone = paths(&koil, &["dir", "a"]);
    assert_eq!(2, koil.delete_now(&gone).unwrap().changes);
    // nor is `dir` made again for `new`
    let renamed = Action::Rename(
        paths(&koil, &["b"])[0].clone(),
        paths(&koil, &["b2"])[0].clone(),
    );
    assert_eq!(vec![renamed], all_changes(&koil));
    let synced = koil.sync(&entries).unwrap();
    let edits = vec![
        Edit::Remove(with_id(a, "a2")),
        Edit::Remove(entries[2].clone()),
    ];
    assert_eq!(edits, synced.edits);
    assert!(synced.conflicts.is_empty(), "{:?}", synced.conflicts);

    fs::remove_file(temp.path().join("b")).unwrap();
    let synced = koil.sync(&[with_id(b, "b2")]).unwrap();
    assert_eq!(1, synced.conflicts.len());
}

/// Not what a change still has to copy, or move out of it, which would be gone for good before
/// that is applied
#[test]
fn test_delete_now_what_is_taken_from() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    koil.open("dir").unwrap();
    let x = id(&koil, "x");
    koil.update(&[keep(&koil, "sub/")]).unwrap();
    koil.open(temp.path()).unwrap();
    let a = id(&koil, "a");
    let mut entries = koil.listing();
    entries.extend([with_id(x, "x"), with_id(a, "a2")]);
    koil.update(&entries).unwrap();
    let [from, dir, to, a, a2] =
        ["dir/x", "dir", "x", "a", "a2"].map(|name| koil.current_dir().join(name));

    for (path, taken) in [
        (&dir, Action::Rename(from.clone(), to)),
        (&a, Action::Copy(a.clone(), a2.clone())),
    ] {
        let error = koil.delete_now(&[path]).unwrap_err();
        assert!(
            matches!(&error, KoilError::TakenFrom(action) if *action == taken),
            "{error:?}"
        );
    }
    let said = koil.delete_steps(&[&a]).unwrap_err();
    let named = said.message(|path| path.file_name().unwrap().display().to_string());
    assert_eq!("`copy a -> a2` has to be applied first", named);
    assert_eq!(before, snapshot(temp.path()));
    assert!(koil.history().is_empty());
    // itself, where it is moved from
    koil.delete_now(&[&from]).unwrap();
    assert!(dir.exists() && !from.exists());
}

/// What is in a dir that goes too is deleted with it, each once, and of a link, only the link
#[test]
fn test_delete_now_in_order() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let given = paths(&koil, &["dir/x", "a", "dir", "a"]);
    let steps = vec![
        Action::DeleteFile(given[1].clone()),
        Action::DeleteDir(given[2].clone()),
    ];
    assert_eq!(steps, koil.delete_steps(&given).unwrap());

    #[cfg(unix)]
    {
        let before = snapshot(temp.path());
        let link = temp.path().join("link");
        std::os::unix::fs::symlink("dir", &link).unwrap();
        let steps = koil.delete_steps(&[&link]).unwrap();
        assert_eq!(vec![Action::DeleteFile(link.clone())], steps);
        koil.delete_now(&[&link]).unwrap();
        assert_eq!(before, snapshot(temp.path()));
    }
    koil.delete_now(&given).unwrap();
    assert_eq!(tree(&[("b", Some("b"))]), snapshot(temp.path()));
}

/// Never the home dir, nor a dir it is in, but a link to it is only a link
#[test]
fn test_delete_now_not_home() {
    let Some(home) = std::env::home_dir() else {
        return;
    };
    let koil = Koil::default();
    // only what it would delete is asked
    for dir in home.ancestors() {
        let error = koil.delete_steps(&[dir]).unwrap_err();
        assert!(matches!(error, KoilError::HasHome(_)), "{error:?}");
    }
    #[cfg(target_os = "macos")]
    {
        let twin = Path::new("/System/Volumes/Data").join(home.strip_prefix("/").unwrap());
        if twin.exists() {
            let error = koil.delete_steps(&[&twin]).unwrap_err();
            assert!(matches!(error, KoilError::HasHome(_)), "{error:?}");
        }
    }
    #[cfg(unix)]
    {
        let temp = test_temp_dir();
        let link = temp.path().join("home");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let steps = koil.delete_steps(&[&link]).unwrap();
        assert_eq!(vec![Action::DeleteFile(link)], steps);
    }
}

/// Never a disk, nor what is on one that is mounted in a dir it deletes, where it stops
#[cfg(target_os = "macos")]
#[test]
fn test_delete_now_not_a_disk() {
    let disk = NewDisk::new();
    let kept = disk.path().join("kept");
    fs::write(&kept, "kept").unwrap();
    let mut koil = Koil::default();
    let error = koil.delete_now(&[disk.path()]).unwrap_err();
    assert!(matches!(error, KoilError::IsDisk(_)), "{error:?}");
    let error = koil.delete_now(&[disk.path().parent().unwrap()]);
    let Err(KoilError::ApplyFailed { source, .. }) = error else {
        panic!("{error:?}");
    };
    assert!(
        source.to_string().starts_with("another disk is mounted at"),
        "{source}"
    );
    assert_eq!("kept", fs::read_to_string(&kept).unwrap());
    // something on it can be
    koil.delete_now(&[&kept]).unwrap();
    assert!(!kept.exists());
}

/// If something in a dir can not be deleted, it says that a part of the dir is gone, and what
/// comes after it stays
#[cfg(unix)]
#[test]
fn test_delete_now_fails_halfway() {
    use std::os::unix::fs::PermissionsExt;
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let (sub, dir) = (temp.path().join("dir/sub"), temp.path().join("dir"));
    let allow = |mode| fs::set_permissions(&sub, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    // root can anyway
    if fs::write(sub.join("z"), "").is_ok() {
        return;
    }
    let entries = koil.listing();
    let result = koil.delete_now(&paths(&koil, &["b", "dir", "a"]));
    allow(0o755);
    let Err(KoilError::ApplyFailed { done, partly, .. }) = &result else {
        panic!("{result:?}");
    };
    // whether `x` or `sub` comes first is up to the disk
    let x_left = dir.join("x").exists();
    assert_eq!((1, !x_left), (*done, *partly));
    assert!(sub.join("y").exists() && temp.path().join("a").exists());
    assert!(!temp.path().join("b").exists());
    let said = result
        .unwrap_err()
        .message(|path| path.file_name().unwrap().display().to_string());
    assert_eq!(
        !x_left,
        said.ends_with(", but a part of it was permanently deleted")
    );
    let synced = koil.sync(&entries).unwrap();
    assert_eq!(1, synced.edits.len());
    assert_eq!(1, koil.history().len());
}

/// It is told how far it is, and stopped as an apply is
#[test]
fn test_stop_delete_now() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let progress = std::sync::Arc::new(Progress::default());
    *progress.stop_once.lock().unwrap() = Some(|so_far| so_far.done == 1);
    let given = paths(&koil, &["a", "b"]);
    let result = koil.with_progress(progress.clone(), |koil| koil.delete_now(&given));
    assert!(
        matches!(&result, Err(KoilError::ApplyStopped { done, total: 2, partly: None }) if done.len() == 1),
        "{result:?}"
    );
    assert_eq!(1, progress.so_far().deleted);
    let mut left = tree(&DIR);
    left.extend(tree(&[("b", Some("b"))]));
    assert_eq!(left, snapshot(temp.path()));
    assert_eq!(1, koil.history().len());
}

/// What was to go in a dir that is deleted stays where it is, and the next sync lists it there
/// again, or the next update would delete it: it is not gone with the dir
#[test]
fn test_delete_now_where_something_goes() {
    for moving in [true, false] {
        let temp = test_temp_dir();
        let mut koil = temp_koil(&temp);
        let [a, b] = ["a", "b"].map(|name| id(&koil, name));
        if !moving {
            // as user cuts it
            koil.update(&[keep(&koil, "b"), keep(&koil, "dir/")])
                .unwrap();
        }
        koil.open("dir").unwrap();
        let mut entries = koil.listing();
        entries.push(with_id(if moving { a.moving() } else { a }, "a"));
        koil.update(&entries).unwrap();
        koil.open(temp.path()).unwrap();
        let entries = koil.listing();
        assert_eq!(vec![keep(&koil, "dir/"), with_id(b, "b")], entries);

        koil.delete_now(&paths(&koil, &["dir"])).unwrap();
        assert!(!koil.has_changes());
        let synced = koil.sync(&entries).unwrap();
        let edits = vec![Edit::Remove(entries[0].clone()), Edit::Add(with_id(a, "a"))];
        assert_eq!(edits, synced.edits);
        assert!(synced.conflicts.is_empty(), "{:?}", synced.conflicts);
        koil.update(&[with_id(a, "a"), with_id(b, "b")]).unwrap();
        assert!(!koil.has_changes());
        // only once
        assert_eq!(Synced::default(), koil.sync(&koil.listing()).unwrap());
    }
}

/// Where something else takes its place, that still can: it is deleted, as it is in a new dir that
/// user deletes
#[test]
fn test_delete_now_where_something_goes_whose_place_is_taken() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let [a, b] = ["a", "b"].map(|name| id(&koil, name));
    koil.open("dir").unwrap();
    let mut entries = koil.listing();
    entries.push(with_id(a.moving(), "a"));
    koil.update(&entries).unwrap();
    koil.open(temp.path()).unwrap();
    let entries = [keep(&koil, "dir/"), with_id(b, "a")];
    koil.update(&entries).unwrap();

    let [dir, a, b] = ["dir", "a", "b"].map(|name| koil.current_dir().join(name));
    koil.delete_now(&[&dir]).unwrap();
    let left = vec![Action::DeleteFile(a.clone()), Action::Rename(b, a)];
    assert_eq!(left, koil.compute_actions());
    let synced = koil.sync(&entries).unwrap();
    assert_eq!(vec![Edit::Remove(entries[0].clone())], synced.edits);
    koil.apply().unwrap();
    assert_eq!(tree(&[("a", Some("b"))]), snapshot(temp.path()));
}
