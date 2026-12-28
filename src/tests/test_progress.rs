//! How far an apply or an undo says it is, and stopping it, in a real temp dir

#[cfg(target_os = "macos")]
use super::test_apply::NewDisk;
use super::test_apply::{all_changes, snapshot, temp_koil, test_temp_dir, tree};
use super::*;
use crate::progress::{FileCopy, is_stop, temps};
use std::sync::Arc;

/// A progress that stops what runs once `stops` says so
fn stopping_once(stops: fn(SoFar) -> bool) -> Arc<Progress> {
    let progress = Progress::default();
    *progress.stop_once.lock().unwrap() = Some(stops);
    Arc::new(progress)
}

/// Applies every change of `koil`, telling `progress`
fn apply(koil: &mut Koil, progress: &Arc<Progress>) -> Result<Report, KoilError> {
    let all = all_changes(koil);
    koil.with_progress(progress.clone(), |koil| koil.apply_only(&all, &[]))
}

/// What an apply that was stopped had done, of how many changes, and what it deleted a part of
fn stopped(result: Result<Report, KoilError>) -> (Vec<Action>, usize, Option<PathBuf>) {
    match result {
        Err(KoilError::ApplyStopped {
            done,
            total,
            partly,
        }) => (done, total, partly),
        result => panic!("{result:?}"),
    }
}

#[test]
fn test_temps() {
    fn temps_of(steps: &[(&str, &str)]) -> (Vec<bool>, Vec<bool>) {
        let path = |path: &'static str| (!path.is_empty()).then_some(Path::new(path));
        let steps: Vec<_> = (steps.iter())
            .map(|(from, to)| (from.to_string().leak(), to.to_string().leak()))
            .collect();
        let temps = temps(steps.into_iter().map(|(from, to)| (path(from), path(to))));
        (temps.halfway, temps.from_temp)
    }
    let (no, yes) = (false, true);
    // renames in a row: what one leaves free, the next takes
    assert_eq!(
        (vec![no; 3], vec![no; 3]),
        temps_of(&[("b", "c"), ("a", "b"), ("", "a")])
    );
    // `a` and `b` swapped, between two others
    assert_eq!(
        (vec![no, no, yes, yes, no], vec![no, no, no, yes, no]),
        temps_of(&[("x", "y"), ("a", "t"), ("b", "a"), ("t", "b"), ("z", "")])
    );
    // a cycle in one
    assert_eq!(
        (vec![no, yes, yes, yes], vec![no, no, yes, yes]),
        temps_of(&[("a", "t"), ("b", "u"), ("u", "c"), ("t", "b")])
    );
    assert_eq!((vec![], vec![]), temps_of(&[]));
}

/// What was copied is told in bytes, of what there is to copy, which only a copy has, not a
/// rename or a delete, and each change is told once, also a swap, which takes three steps
#[test]
fn test_progress_of_an_apply() {
    let temp = test_temp_dir();
    fs::write(temp.path().join("dir/x"), "x".repeat(1000)).unwrap();
    let mut koil = temp_koil(&temp);
    let entries = [
        with_id(id(&koil, "a"), "b"),
        with_id(id(&koil, "b"), "a"),
        keep(&koil, "dir/"),
        with_id(id(&koil, "dir"), "copy/"),
        without_id("new"),
    ];
    koil.update(&entries).unwrap();
    let progress = Arc::new(Progress::default());
    let report = apply(&mut koil, &progress).unwrap();
    // the steps it ran are Koil's to count
    assert_eq!(5, report.changes);
    let all = SoFar {
        done: 4,
        total: 4,
        copied: 1001,
        to_copy: 1001,
        deleted: 0,
    };
    assert_eq!(all, progress.so_far());

    // its undo starts over, and copies nothing
    koil.with_progress(progress.clone(), |koil| koil.undo())
        .unwrap();
    let undone = SoFar {
        done: 5,
        total: 5,
        ..SoFar::default()
    };
    assert_eq!(undone, progress.so_far());
    // nothing is told after
    koil.update(&[keep(&koil, "dir/")]).unwrap();
    koil.apply().unwrap();
    assert_eq!(undone, progress.so_far());
}

/// Stopped before it starts, an apply changes nothing, and all of it stays pending; and one
/// that is asked to stop only once all of it is done is not stopped
#[test]
fn test_stop_at_the_ends() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    koil.update(&[with_id(id(&koil, "a"), "a2"), keep(&koil, "dir/")])
        .unwrap();
    let changes = koil.changes();
    let progress = Arc::new(Progress::default());
    progress.stop();
    let result = apply(&mut koil, &progress);
    let message = result.as_ref().unwrap_err().to_string();
    assert_eq!("Stopped, nothing was applied", message);
    assert_eq!((vec![], 2, None), stopped(result));
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(changes, koil.changes());
    assert!(koil.history().is_empty());

    let progress = stopping_once(|so_far| so_far.done == so_far.total && so_far.total > 0);
    apply(&mut koil, &progress).unwrap();
    assert!(!koil.has_changes());
}

/// What was done before it stopped stays, and can be undone, and the rest is pending, where what
/// was done moved it, and can be applied then
#[test]
fn test_stop_between_changes() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        with_id(id(&koil, "b"), "b2"),
        with_id(id(&koil, "dir"), "dir2/"),
        without_id("new"),
    ];
    koil.update(&entries).unwrap();
    let progress = stopping_once(|so_far| so_far.done == 2);
    let result = apply(&mut koil, &progress);
    let message = result.as_ref().unwrap_err().to_string();
    assert_eq!("Stopped, 2 of 4 changes were applied", message);
    let (done, total, partly) = stopped(result);
    assert_eq!((2, 4, None), (done.len(), total, partly));
    assert_eq!(2, koil.changes().len());
    assert!(koil.changes().iter().all(|c| !done.contains(&c.action)));
    assert_eq!(2, koil.history()[0].steps.len());

    // the rest, as it is now
    koil.apply().unwrap();
    let after = tree(&[
        ("a2", Some("a")),
        ("b2", Some("b")),
        ("dir2", None),
        ("dir2/x", Some("x")),
        ("dir2/sub", None),
        ("dir2/sub/y", Some("y")),
        ("new", Some("")),
    ]);
    assert_eq!(after, snapshot(temp.path()));
    // each apply is one to undo
    koil.undo().unwrap();
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// Two names being swapped are, before it stops: halfway, one is at a temp path
#[test]
fn test_stop_never_halfway_through_a_swap() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let swap = [
        with_id(id(&koil, "a"), "b"),
        with_id(id(&koil, "b"), "a"),
        keep(&koil, "dir/"),
        without_id("new"),
    ];
    koil.update(&swap).unwrap();
    // `new` may be made before them, or after
    let progress = stopping_once(|so_far| so_far.done > 0);
    let result = apply(&mut koil, &progress);
    let swapped = match result {
        Ok(_) => true,
        result => {
            let (done, total, _) = stopped(result);
            assert_eq!(3, total);
            assert!(done.iter().all(|a| matches!(a, Action::CreateFile(_))) || done.len() == 2);
            done.len() == 2
        }
    };
    let now = snapshot(temp.path());
    let (a, b) = if swapped { ("b", "a") } else { ("a", "b") };
    assert_eq!(Some(a), now[Path::new("a")].as_deref());
    assert_eq!(Some(b), now[Path::new("b")].as_deref());
    assert!(now.keys().all(|p| !p.to_string_lossy().contains(".koil")));

    // and so is its undo
    if koil.has_changes() {
        koil.apply().unwrap();
    }
    while koil.history().len() > 1 {
        koil.undo().unwrap();
    }
    let progress = stopping_once(|so_far| so_far.done > 0);
    let result = koil.with_progress(progress, |koil| koil.undo());
    let now = snapshot(temp.path());
    assert!(
        now.keys().all(|p| !p.to_string_lossy().contains(".koil")),
        "{result:?} {now:?}"
    );
}

/// A copy that is stopped halfway leaves nothing of it, and is still to be made
#[test]
fn test_stop_a_copy() {
    let temp = test_temp_dir();
    let dir = temp.path().join("dir");
    for i in 0..20 {
        fs::write(dir.join(format!("{i}")), "0123456789").unwrap();
    }
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "b"),
        keep(&koil, "dir/"),
        with_id(id(&koil, "dir"), "copy/"),
    ];
    koil.update(&entries).unwrap();
    let progress = stopping_once(|so_far| so_far.copied >= 50);
    assert_eq!((vec![], 1, None), stopped(apply(&mut koil, &progress)));
    assert_eq!(202, progress.so_far().to_copy);
    assert!(progress.so_far().copied < 202);
    assert_eq!(before, snapshot(temp.path()));
    assert_eq!(1, koil.changes().len());

    // as is one made before the rest is applied
    let copy = koil.current_dir().join("copy");
    let progress = stopping_once(|so_far| so_far.copied >= 50);
    let result = koil.with_progress(progress, |koil| koil.create_now(&[&copy]));
    assert_eq!((vec![], 1, None), stopped(result));
    assert_eq!(before, snapshot(temp.path()));
    koil.create_now(&[&copy]).unwrap();
    assert_eq!(snapshot(&dir), snapshot(&copy));
}

/// A file moved to another volume, or a part of it, is where it was if that is stopped
#[test]
fn test_stop_a_move_across() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let (dir, moved) = (temp.path().join("dir"), temp.path().join("moved"));
    let progress = stopping_once(|so_far| so_far.copied >= 1);
    let error = crate::apply::move_across(&dir, &moved, &progress).unwrap_err();
    assert!(is_stop(&error), "{error}");
    assert_eq!(before, snapshot(temp.path()));
    // but once all of it is copied, it is moved
    let progress = stopping_once(|so_far| so_far.copied == 2);
    let result = crate::apply::move_across(&dir, &moved, &progress);
    assert_eq!(result.is_ok(), moved.exists() && !dir.exists());
    assert_eq!(result.is_err(), before == snapshot(temp.path()));
}

/// What is deleted for good stops too, and what is left of a dir stays, still to be deleted
#[test]
fn test_stop_a_delete_for_good() {
    let temp = test_temp_dir();
    let mut koil = temp_koil(&temp);
    let dir = koil.current_dir().join("dir");
    crate::trash::pretend_no_trash(koil.current_dir());
    koil.update(&[keep(&koil, "a"), keep(&koil, "b")]).unwrap();
    let all = all_changes(&koil);
    let delete = |koil: &mut Koil, progress: &Arc<Progress>| {
        let for_good = std::slice::from_ref(&dir);
        koil.with_progress(progress.clone(), |koil| koil.apply_only(&all, for_good))
    };
    let progress = stopping_once(|so_far| so_far.deleted >= 1);
    let result = delete(&mut koil, &progress);
    let message = result.as_ref().unwrap_err().message(|_| "dir".to_string());
    let said = "Stopped, nothing was applied, but a part of `dir` was permanently deleted";
    assert_eq!(said, message);
    assert_eq!((vec![], 1, Some(dir.clone())), stopped(result));
    assert!(dir.exists());
    // the file in `sub`, and maybe `sub`, or `x`
    assert!((1..=2).contains(&progress.so_far().deleted));
    assert_eq!(all, all_changes(&koil));
    assert!(koil.history().is_empty());

    let progress = Arc::new(Progress::default());
    delete(&mut koil, &progress).unwrap();
    assert!(!dir.exists() && progress.so_far().deleted > 0);
}

/// The steps of an undo that did not run once it is stopped can be undone later
#[test]
fn test_stop_an_undo() {
    let temp = test_temp_dir();
    let before = snapshot(temp.path());
    let mut koil = temp_koil(&temp);
    let entries = [
        with_id(id(&koil, "a"), "a2"),
        with_id(id(&koil, "b"), "b2"),
        with_id(id(&koil, "dir"), "dir2/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    let after = snapshot(temp.path());
    let undo = |koil: &mut Koil, progress| koil.with_progress(progress, |koil| koil.undo());

    let progress = Arc::new(Progress::default());
    progress.stop();
    let error = undo(&mut koil, progress).unwrap_err();
    assert_eq!("Stopped, nothing was undone", error.to_string());
    assert_eq!(after, snapshot(temp.path()));

    let progress = stopping_once(|so_far| so_far.done == 1);
    let error = undo(&mut koil, progress).unwrap_err();
    assert_eq!("Stopped, 1 of 3 changes were undone", error.to_string());
    assert_eq!(2, koil.history()[0].steps.len());
    koil.undo().unwrap();
    assert_eq!(before, snapshot(temp.path()));
}

/// Another disk, where files are copied, not cloned or renamed: what is moved there counts as to
/// copy, stops halfway through a file, and fails once the disk is full, rather than try forever
#[cfg(target_os = "macos")]
#[test]
fn test_progress_to_another_disk() {
    let disk = NewDisk::new();
    let temp = tempfile::tempdir().unwrap();
    let (big, too_big) = (temp.path().join("big"), temp.path().join("too big"));
    let megabytes = |n: usize| "0123456789abcdef".repeat(n * 65536);
    fs::write(&big, megabytes(3)).unwrap();
    fs::write(&too_big, megabytes(8)).unwrap();
    for (name, value) in [
        ("com.example.tag", "red"),
        ("com.apple.quarantine", "0081;0;x;"),
    ] {
        let set = std::process::Command::new("xattr")
            .args(["-w", name, value])
            .arg(&big)
            .status();
        assert!(set.unwrap().success());
    }
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    let (big_id, too_big_id) = (id(&koil, "big"), id(&koil, "too big"));
    koil.update(&[keep(&koil, "too big")]).unwrap();
    koil.open(disk.path()).unwrap();
    // what else a new disk has (`.fseventsd`) is hidden
    koil.update(&[with_id(big_id, "moved")]).unwrap();

    // halfway through the only file
    let progress = stopping_once(|so_far| so_far.copied > 0);
    assert_eq!((vec![], 1, None), stopped(apply(&mut koil, &progress)));
    let so_far = progress.so_far();
    assert_eq!(3 << 20, so_far.to_copy);
    assert!(so_far.copied < so_far.to_copy, "{so_far:?}");
    assert!(big.exists() && !disk.path().join("moved").exists());

    // all of it, with what is kept with it
    let xattrs = |path: &Path| {
        let shown = std::process::Command::new("xattr").arg(path).output();
        let shown = String::from_utf8(shown.unwrap().stdout).unwrap();
        let mut names: Vec<String> = shown.lines().map(str::to_string).collect();
        names.sort();
        names
    };
    let kept = xattrs(&big);
    let progress = Arc::new(Progress::default());
    apply(&mut koil, &progress).unwrap();
    assert_eq!(3 << 20, progress.so_far().copied);
    let moved = disk.path().join("moved");
    assert!(!big.exists() && fs::read_to_string(&moved).unwrap() == megabytes(3));
    assert_eq!(kept, xattrs(&moved));

    // back again, by its undo
    koil.with_progress(progress.clone(), |koil| koil.undo())
        .unwrap();
    assert_eq!(3 << 20, progress.so_far().copied);
    assert!(big.exists() && !moved.exists());

    // no room for it
    koil.update(&[with_id(too_big_id, "copy")]).unwrap();
    let error = apply(&mut koil, &Arc::new(Progress::default())).unwrap_err();
    let KoilError::ApplyFailed { source, .. } = error else {
        panic!("{error:?}");
    };
    assert_eq!(io::ErrorKind::StorageFull, source.kind(), "{source}");
    assert!(!disk.path().join("copy").exists());
}

/// What is copied of a file grows, and is told once, also if its copy says less than before
#[test]
fn test_file_copy() {
    let progress = Progress::default();
    let mut first = FileCopy::new(&progress);
    assert!(first.reached(10) && first.reached(5) && first.reached(30));
    let mut second = FileCopy::new(&progress);
    assert!(second.reached(7));
    assert_eq!(37, progress.so_far().copied);
    progress.stop();
    assert!(!second.reached(8));
    // while something is at a temp path, it goes on
    progress.set_halfway(true);
    assert!(second.reached(9));
}
