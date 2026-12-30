use super::*;
use std::fs;
use tempfile::TempDir;

/// A temp dir with the files `a` and `b`, and the dir `d` with the file `d/inside`, and its
/// path as koil reads it (canonical, like `/private/var` on macOS)
fn setup() -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    write(&root.join("a"), "a");
    write(&root.join("b"), "b");
    mkdir(&root.join("d"));
    write(&root.join("d/inside"), "inside");
    (tmp, root)
}

/// Writes the file `path`, which gets a key of its own (see `own_key`)
fn write(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    own_key(path);
}

/// Makes the dir `path`, which gets a key of its own (see `own_key`)
fn mkdir(path: &Path) {
    fs::create_dir(path).unwrap();
    own_key(path);
}

/// Gives what was just made at `path` a creation time of its own on Windows, as files made in the
/// same tick of the clock get the same one, and on a filesystem that keeps no number of a file's
/// own (FAT) that is all koil can tell them by (see `FileKey`)
pub(super) fn own_key(path: &Path) {
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static MADE: AtomicU64 = AtomicU64::new(0);
        // a millisecond apart, in 2020, so nothing else made by then has it
        set_created(path, MADE.fetch_add(1, Ordering::Relaxed));
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Makes when `path` was created some `millis` after a moment in 2020
#[cfg(windows)]
fn set_created(path: &Path, millis: u64) {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    use std::time::{Duration, SystemTime};
    let created = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let times = fs::FileTimes::new().set_created(created + Duration::from_millis(millis));
    // FILE_WRITE_ATTRIBUTES, which setting its times needs, and FILE_FLAG_BACKUP_SEMANTICS,
    // which opening a dir needs
    let file = fs::OpenOptions::new()
        .access_mode(0x0100)
        .custom_flags(0x0200_0000)
        .open(path)
        .unwrap();
    file.set_times(times).unwrap();
}

/// Koil with `dir` open
fn open(dir: &Path) -> Koil {
    let mut koil = Koil::default();
    koil.open(dir).unwrap();
    koil
}

/// The unchanged listing of `setup`'s dir
fn listing(koil: &Koil) -> Vec<Entry> {
    vec![keep(koil, "d/"), keep(koil, "a"), keep(koil, "b")]
}

/// `listing` with `a` written as `entry` instead (or left out, for `None`)
fn listing_with_a(koil: &Koil, entry: Option<Entry>) -> Vec<Entry> {
    let mut entries = vec![keep(koil, "d/"), keep(koil, "b")];
    entries.extend(entry);
    entries
}

/// The actions koil would apply, with paths relative to `root`
fn actions(koil: &Koil, root: &Path) -> Vec<Action> {
    let relative = |p: &Path| p.strip_prefix(root).unwrap().to_path_buf();
    let actions = koil
        .compute_actions()
        .into_iter()
        .map(|action| match action {
            Action::DeleteDir(p) => Action::DeleteDir(relative(&p)),
            Action::DeleteFile(p) => Action::DeleteFile(relative(&p)),
            Action::Rename(a, b) => Action::Rename(relative(&a), relative(&b)),
            Action::Copy(a, b) => Action::Copy(relative(&a), relative(&b)),
            Action::CreateFile(p) => Action::CreateFile(relative(&p)),
            Action::CreateDir(p) => Action::CreateDir(relative(&p)),
        });
    actions.collect()
}

#[test]
fn test_sync_nothing_changed() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    assert_eq!(Synced::default(), koil.sync(&listing(&koil)).unwrap());
}

#[test]
fn test_sync_added() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    write(&root.join("c"), "");
    mkdir(&root.join("e"));
    let synced = koil.sync(&listing(&koil)).unwrap();
    let edits = vec![Edit::Add(keep(&koil, "c")), Edit::Add(keep(&koil, "e/"))];
    assert_eq!(edits, synced.edits);
    assert!(synced.conflicts.is_empty());
}

#[test]
fn test_sync_deleted() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = keep(&koil, "a");
    fs::remove_file(root.join("a")).unwrap();
    let synced = koil.sync(&listing(&koil)).unwrap();
    assert_eq!(vec![Edit::Remove(a)], synced.edits);
    assert!(synced.conflicts.is_empty());
    // what is left is unchanged
    koil.update(&listing_with_a(&koil, None)).unwrap();
    assert!(koil.compute_actions().is_empty());
}

#[test]
fn test_sync_renamed() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = keep(&koil, "a");
    let d = keep(&koil, "d/");
    fs::rename(root.join("a"), root.join("z")).unwrap();
    fs::rename(root.join("d"), root.join("e")).unwrap();
    let synced = koil.sync(&listing(&koil)).unwrap();
    let edits = vec![
        Edit::Change {
            from: a.clone(),
            to: with_id(a.id.unwrap(), "z"),
        },
        Edit::Change {
            from: d.clone(),
            to: with_id(d.id.unwrap(), "e/"),
        },
    ];
    assert_eq!(edits, synced.edits);
    assert!(synced.conflicts.is_empty());
    // the IDs follow their files
    assert_eq!(Some(root.join("z").as_path()), koil.path_of(a.id.unwrap()));
    assert_eq!(Some(root.join("e").as_path()), koil.path_of(d.id.unwrap()));
}

#[test]
fn test_sync_copied() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    fs::copy(root.join("a"), root.join("a2")).unwrap();
    let synced = koil.sync(&listing(&koil)).unwrap();
    assert_eq!(vec![Edit::Add(keep(&koil, "a2"))], synced.edits);
    assert_ne!(a, id(&koil, "a2"));
}

#[test]
fn test_sync_renamed_but_deleted() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, None);
    fs::rename(root.join("a"), root.join("z")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    // kept until user says otherwise
    assert_eq!(vec![Edit::Add(with_id(a, "z"))], synced.edits);
    let conflict = Conflict {
        kind: ConflictKind::Deleted,
        id: a,
        from: root.join("a"),
        to: Some(root.join("z")),
        is_dir: false,
        listed: vec![],
        elsewhere: vec![],
    };
    assert_eq!(vec![conflict.clone()], synced.conflicts);
    assert_eq!(vec![Edit::Remove(with_id(a, "z"))], koil.resolve(&conflict));
    koil.update(&entries).unwrap();
    assert_eq!(vec![Action::DeleteFile("z".into())], actions(&koil, &root));
}

#[test]
fn test_sync_renamed_both() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, Some(with_id(a, "c")));
    fs::rename(root.join("a"), root.join("z")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    assert!(synced.edits.is_empty());
    let conflict = Conflict {
        kind: ConflictKind::Renamed,
        id: a,
        from: root.join("a"),
        to: Some(root.join("z")),
        is_dir: false,
        listed: vec![with_id(a, "c")],
        elsewhere: vec![],
    };
    assert_eq!(vec![conflict.clone()], synced.conflicts);
    // user's name is kept
    koil.check(&entries).unwrap();
    let mut kept = koil.clone();
    kept.update(&entries).unwrap();
    assert_eq!(vec![rename("z", "c")], actions(&kept, &root));
    // or the one on disk
    let edits = vec![Edit::Change {
        from: with_id(a, "c"),
        to: with_id(a, "z"),
    }];
    assert_eq!(edits, koil.resolve(&conflict));
}

#[test]
fn test_sync_renamed_the_same() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let entries = listing_with_a(&koil, Some(with_id(id(&koil, "a"), "z")));
    fs::rename(root.join("a"), root.join("z")).unwrap();
    assert_eq!(Synced::default(), koil.sync(&entries).unwrap());
    koil.update(&entries).unwrap();
    assert!(koil.compute_actions().is_empty());
}

#[test]
fn test_sync_gone_but_renamed() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, Some(with_id(a, "c")));
    fs::remove_file(root.join("a")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    // dropped until user says otherwise
    assert_eq!(vec![Edit::Remove(with_id(a, "c"))], synced.edits);
    let conflict = Conflict {
        kind: ConflictKind::Gone,
        id: a,
        from: root.join("a"),
        to: None,
        is_dir: false,
        listed: vec![with_id(a, "c")],
        elsewhere: vec![],
    };
    assert_eq!(vec![conflict.clone()], synced.conflicts);
    assert_eq!(vec![Edit::Add(without_id("c"))], koil.resolve(&conflict));
    // its ID is of nothing now
    let error = koil.check(&entries).unwrap_err();
    let kind = EntryErrorKind::NotOnDisk("a".into());
    assert_eq!(vec![EntryError { entry: 2, kind }], error.errors);
}

/// What was changed in an update already, and then goes from disk, is not a change to apply: it
/// became a delete of nothing, which stopped the next apply
#[test]
fn test_sync_gone_with_a_pending_change() {
    for name in [None, Some("c")] {
        let (_tmp, root) = setup();
        let mut koil = open(&root);
        let a = id(&koil, "a");
        let mut entries = listing_with_a(&koil, name.map(|name| with_id(a, name)));
        entries[1] = with_id(id(&koil, "b"), "b2");
        koil.update(&entries).unwrap();
        fs::remove_file(root.join("a")).unwrap();
        let synced = koil.sync(&koil.listing()).unwrap();
        assert_eq!(usize::from(name.is_some()), synced.conflicts.len());
        entries.truncate(2);
        koil.update(&entries).unwrap();
        assert_eq!(vec![rename("b", "b2")], actions(&koil, &root));
        koil.apply().unwrap();
    }
}

#[test]
fn test_sync_gone_but_copied() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let mut entries = listing(&koil);
    entries.push(with_id(a, "a2"));
    fs::remove_file(root.join("a")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    let edits = vec![
        Edit::Remove(with_id(a, "a")),
        Edit::Remove(with_id(a, "a2")),
    ];
    assert_eq!(edits, synced.edits);
    assert_eq!(1, synced.conflicts.len());
    assert_eq!(ConflictKind::Gone, synced.conflicts[0].kind);
    assert_eq!(vec![with_id(a, "a2")], synced.conflicts[0].listed);
}

// A key that two files share tells neither apart, so it is never taken for a move: on Windows,
// where it is when the file was created, files made in the same tick of the clock (by a
// checkout, say) share one; here hard links, which share it everywhere
#[test]
fn test_sync_shared_key() {
    let (_tmp, root) = setup();
    fs::hard_link(root.join("a"), root.join("a2")).unwrap();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = koil.listing();
    // one that koil does not know, near where `a` was
    fs::hard_link(root.join("a"), root.join("d/x")).unwrap();
    fs::remove_file(root.join("a")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    // gone, not moved to `d/x`
    assert_eq!(vec![Edit::Remove(with_id(a, "a"))], synced.edits);
    assert_eq!(Some(root.join("a").as_path()), koil.path_of(a));
}

#[test]
fn test_sync_created_what_user_wrote() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let mut entries = listing(&koil);
    entries.push(without_id("c"));
    entries.push(without_id("e/"));
    write(&root.join("c"), "");
    // a file, where user wrote a dir
    write(&root.join("e"), "");
    let synced = koil.sync(&entries).unwrap();
    let edits = vec![
        Edit::Change {
            from: without_id("c"),
            to: keep(&koil, "c"),
        },
        Edit::Add(keep(&koil, "e")),
    ];
    assert_eq!(edits, synced.edits);
    let conflict = Conflict {
        kind: ConflictKind::Taken,
        id: id(&koil, "e"),
        from: root.join("e"),
        to: Some(root.join("e")),
        is_dir: false,
        listed: vec![without_id("e/")],
        elsewhere: vec![],
    };
    assert_eq!(vec![conflict], synced.conflicts);
}

#[test]
fn test_sync_taken() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, Some(with_id(a, "c")));
    write(&root.join("c"), "");
    let synced = koil.sync(&entries).unwrap();
    let c = id(&koil, "c");
    assert_eq!(vec![Edit::Add(with_id(c, "c"))], synced.edits);
    assert_eq!(1, synced.conflicts.len());
    let conflict = &synced.conflicts[0];
    assert_eq!((ConflictKind::Taken, c), (conflict.kind, conflict.id));
    assert_eq!(vec![with_id(a, "c")], conflict.listed);
    // replaced: the new one is deleted, and user's renamed there
    assert_eq!(vec![Edit::Remove(with_id(c, "c"))], koil.resolve(conflict));
    koil.update(&entries).unwrap();
    let actions = actions(&koil, &root);
    assert_eq!(vec![delete("c"), rename("a", "c")], actions);
}

#[test]
fn test_sync_kind_changed() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let b = keep(&koil, "b");
    fs::remove_file(root.join("b")).unwrap();
    mkdir(&root.join("b"));
    let synced = koil.sync(&listing(&koil)).unwrap();
    let edits = vec![Edit::Change {
        from: b.clone(),
        to: with_id(b.id.unwrap(), "b/"),
    }];
    assert_eq!(edits, synced.edits);
}

#[test]
fn test_sync_moved_out() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = keep(&koil, "a");
    fs::rename(root.join("a"), root.join("d/a")).unwrap();
    let synced = koil.sync(&listing(&koil)).unwrap();
    assert_eq!(vec![Edit::Remove(a.clone())], synced.edits);
    assert_eq!(
        Some(root.join("d/a").as_path()),
        koil.path_of(a.id.unwrap())
    );
}

/// What is gone is not looked for in a dir that is in a cloud still, which reading would download
#[test]
fn test_sync_moved_into_cloud() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let (a, b) = (keep(&koil, "a"), keep(&koil, "b"));
    mkdir(&root.join("here"));
    crate::sort::pretend_in_cloud(&root.join("d"));
    fs::rename(root.join("a"), root.join("d/a")).unwrap();
    fs::rename(root.join("b"), root.join("here/b")).unwrap();
    koil.sync(&listing(&koil)).unwrap();
    assert_eq!(Some(root.join("a").as_path()), koil.path_of(a.id.unwrap()));
    // the others are looked in as ever
    assert_eq!(
        Some(root.join("here/b").as_path()),
        koil.path_of(b.id.unwrap())
    );
}

#[test]
fn test_sync_moved_out_but_renamed() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, Some(with_id(a, "c")));
    fs::rename(root.join("a"), root.join("d/a")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    assert!(synced.edits.is_empty());
    assert_eq!(1, synced.conflicts.len());
    assert_eq!(ConflictKind::Renamed, synced.conflicts[0].kind);
    // moved back here, not copied
    koil.update(&entries).unwrap();
    assert_eq!(vec![rename("d/a", "c")], actions(&koil, &root));
}

#[test]
fn test_sync_moved_in() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    // a hidden name is not listed, but the file is found in the dir it was in
    let a = keep(&koil, "a");
    fs::rename(root.join("a"), root.join(".a")).unwrap();
    let synced = koil.sync(&listing(&koil)).unwrap();
    assert_eq!(vec![Edit::Remove(a.clone())], synced.edits);
    assert_eq!(Some(root.join(".a").as_path()), koil.path_of(a.id.unwrap()));
    // and back, where nothing has it anymore
    fs::rename(root.join(".a"), root.join("a")).unwrap();
    let synced = koil.sync(&listing_with_a(&koil, None)).unwrap();
    assert_eq!(vec![Edit::Add(keep(&koil, "a"))], synced.edits);
}

#[test]
fn test_sync_open_dir_renamed() {
    let (_tmp, root) = setup();
    let mut koil = open(&root.join("d"));
    let inside = id(&koil, "inside");
    let entries = vec![with_id(inside, "renamed")];
    fs::rename(root.join("d"), root.join("e")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    assert_eq!(Synced::default(), synced);
    assert_eq!(root.join("e"), koil.current_dir());
    assert_eq!(Some(root.join("e/inside").as_path()), koil.path_of(inside));
    koil.update(&entries).unwrap();
    assert_eq!(vec![rename("e/inside", "e/renamed")], actions(&koil, &root));
}

#[test]
fn test_sync_open_dir_deleted() {
    let (_tmp, root) = setup();
    let mut koil = open(&root.join("d"));
    fs::remove_dir_all(root.join("d")).unwrap();
    let synced = koil.sync(&[keep(&koil, "inside")]).unwrap();
    assert!(synced.moved);
    let warning = Warning::DirNotFound {
        requested: root.join("d"),
        opened: root.clone(),
    };
    assert_eq!(Some(warning), synced.warning);
    assert_eq!(root, koil.current_dir());
    assert_eq!(vec![keep(&koil, "a"), keep(&koil, "b")], koil.listing());
}

#[test]
fn test_sync_elsewhere_renamed_both() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, Some(with_id(a, "c")));
    koil.update_and_open(&entries, Settings::default(), Some(Path::new("d")))
        .unwrap();
    fs::rename(root.join("a"), root.join("z")).unwrap();
    let synced = koil.sync(&[keep(&koil, "inside")]).unwrap();
    assert!(synced.edits.is_empty());
    let conflict = Conflict {
        kind: ConflictKind::Renamed,
        id: a,
        from: root.join("a"),
        to: Some(root.join("z")),
        is_dir: false,
        listed: vec![],
        elsewhere: vec![root.join("c")],
    };
    assert_eq!(vec![conflict.clone()], synced.conflicts);
    assert_eq!(vec![rename("z", "c")], actions(&koil, &root));
    // it stays where it is on disk
    assert!(koil.resolve(&conflict).is_empty());
    assert!(koil.compute_actions().is_empty());
}

#[test]
fn test_sync_elsewhere_renamed_but_deleted() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, None);
    koil.update_and_open(&entries, Settings::default(), Some(Path::new("d")))
        .unwrap();
    fs::rename(root.join("a"), root.join("z")).unwrap();
    let synced = koil.sync(&[keep(&koil, "inside")]).unwrap();
    assert_eq!(1, synced.conflicts.len());
    assert_eq!(
        (ConflictKind::Deleted, a),
        (synced.conflicts[0].kind, synced.conflicts[0].id)
    );
    // kept until user says otherwise
    assert!(koil.compute_actions().is_empty());
    assert!(koil.resolve(&synced.conflicts[0]).is_empty());
    assert_eq!(vec![delete("z")], actions(&koil, &root));
}

#[test]
fn test_sync_dir_with_changes_renamed() {
    let (_tmp, root) = setup();
    let mut koil = open(&root.join("d"));
    let inside = id(&koil, "inside");
    let entries = [with_id(inside, "renamed")];
    koil.update_and_open(&entries, Settings::default(), Some(Path::new("..")))
        .unwrap();
    let d = keep(&koil, "d/");
    fs::rename(root.join("d"), root.join("e")).unwrap();
    let synced = koil.sync(&listing(&koil)).unwrap();
    let edits = vec![Edit::Change {
        from: d.clone(),
        to: with_id(d.id.unwrap(), "e/"),
    }];
    assert_eq!(edits, synced.edits);
    // the change inside it follows it
    assert_eq!(vec![rename("e/inside", "e/renamed")], actions(&koil, &root));
}

#[test]
fn test_sync_new_dir() {
    let (_tmp, root) = setup();
    let mut koil = open(&root.join("d"));
    // a dir that is not created yet, inside one that is gone
    let entries = [keep(&koil, "inside"), without_id("new/")];
    koil.update_and_open(&entries, Settings::default(), Some(Path::new("new")))
        .unwrap();
    let before = koil.save_state();
    let synced = koil.sync(&[]).unwrap();
    assert_eq!(Synced::default(), synced);
    assert_eq!(before, koil.save_state());
}

#[test]
fn test_not_on_disk() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let a = id(&koil, "a");
    koil.open("d").unwrap();
    fs::remove_file(root.join("a")).unwrap();
    // moved here from the dir it was in, but it is gone
    let entries = [keep(&koil, "inside"), with_id(a, "a")];
    let error = koil.update(&entries).unwrap_err();
    let kind = EntryErrorKind::NotOnDisk(with_slashes(&root.join("a")));
    assert_eq!(vec![EntryError { entry: 1, kind }], error.errors);
}

#[test]
fn test_watched() {
    let (_tmp, root) = setup();
    let koil = open(&root);
    let watched = koil.watched();
    let parent = root.parent().unwrap().to_path_buf();
    assert_eq!(
        vec![(parent.clone(), false), (root.clone(), false)],
        watched.dirs
    );
    assert!(watched.affects(&root.join("new")));
    assert!(watched.affects(&root));
    assert!(!watched.affects(&root.join("d/new")));
    assert!(!watched.affects(&parent.join("sibling")));

    let mut koil = open(&root);
    koil.open("**/*.rs").unwrap();
    let watched = koil.watched();
    assert_eq!(vec![(parent, false), (root.clone(), true)], watched.dirs);
    assert!(watched.affects(&root.join("d/main.rs")));
    // a dir can have matches inside
    assert!(watched.affects(&root.join("d/e")));

    koil.open(&root).unwrap();
    koil.open("*.rs").unwrap();
    let watched = koil.watched();
    assert!(watched.affects(&root.join("main.rs")));
    assert!(!watched.affects(&root.join("notes.txt")));
    assert!(!watched.affects(&root.join("d/main.rs")));
}

/// What is in a dir that Windows hides by its attributes is not searched, so what apps write
/// there (`AppData`, in a home dir) changes nothing
#[cfg(windows)]
#[test]
fn test_watched_hidden_by_attribute() {
    let (_tmp, root) = setup();
    fs::create_dir_all(root.join("app/deep")).unwrap();
    fs::write(root.join("app/deep/main.rs"), "").unwrap();
    let attrib = |flag: &str| {
        let mut command = std::process::Command::new("attrib");
        assert!(
            command
                .arg(flag)
                .arg(root.join("app"))
                .status()
                .unwrap()
                .success()
        );
    };
    let inside = root.join("app/deep/main.rs");
    let mut koil = open(&root);
    for pattern in ["**/*.rs", "{**/*.rs,**/.env}"] {
        attrib("-h");
        koil.open(&root).unwrap();
        koil.open(pattern).unwrap();
        assert!(koil.watched().affects(&inside), "{pattern}");
        assert_eq!(1, koil.listing().len(), "{pattern}");

        attrib("+h");
        // the dir itself may have been hidden just now
        assert!(koil.watched().affects(&root.join("app")), "{pattern}");
        assert!(!koil.watched().affects(&inside), "{pattern}");
        // also once it is gone
        assert!(!koil.watched().affects(&root.join("app/gone/x.rs")));
        assert!(koil.watched().affects(&root.join("d/x.rs")));
        koil.refresh().unwrap();
        assert_eq!(0, koil.listing().len(), "{pattern}");
    }
    let settings = Settings {
        show_hidden: true,
        ..Settings::default()
    };
    koil.set_settings(settings).unwrap();
    assert!(koil.watched().affects(&inside));
}

#[test]
fn test_sync_follows_applied() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    // `b` renamed to `c` and applied, then `c` renamed to `z` on disk
    let entries = [
        keep(&koil, "d/"),
        keep(&koil, "a"),
        with_id(id(&koil, "b"), "c"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    fs::rename(root.join("c"), root.join("z")).unwrap();
    let entries = [keep(&koil, "d/"), keep(&koil, "a"), keep(&koil, "c")];
    let c = keep(&koil, "c");
    let synced = koil.sync(&entries).unwrap();
    // followed, though koil saw the same file at `b` before the apply
    let edits = vec![Edit::Change {
        from: c.clone(),
        to: with_id(c.id.unwrap(), "z"),
    }];
    assert_eq!(edits, synced.edits);
    // undo moves it back from where it is now
    let steps = vec![Undo::Rename(root.join("z"), root.join("b"))];
    assert_eq!(steps, koil.history()[0].steps);
}

/// What was put where something else was, which is renamed on disk, does not go where that went
#[test]
fn test_sync_renamed_where_something_else_goes() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    // `b` goes where `a` was, and `d` is a new file, both kept by an update of another listing
    let entries = [with_id(id(&koil, "b"), "a"), without_id("d")];
    koil.update(&entries).unwrap();
    koil.open("..").unwrap();
    fs::rename(root.join("a"), root.join("y")).unwrap();
    fs::rename(root.join("d"), root.join("z")).unwrap();
    koil.sync(&koil.listing()).unwrap();
    let actions: Vec<Action> = koil.changes().into_iter().map(|c| c.action).collect();
    assert!(actions.contains(&Action::Rename(root.join("b"), root.join("a"))));
    assert!(actions.contains(&Action::CreateFile(root.join("d"))));
}

/// Nor does what undo puts back there
#[test]
fn test_sync_renamed_where_undo_puts_something() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let entries = [
        keep(&koil, "d/"),
        keep(&koil, "a"),
        with_id(id(&koil, "b"), "c"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    write(&root.join("b"), "another");
    koil.sync(&koil.listing()).unwrap();
    fs::rename(root.join("b"), root.join("z")).unwrap();
    koil.sync(&koil.listing()).unwrap();
    assert_eq!(Some(root.join("z").as_path()), koil.path_of(id(&koil, "z")));
    koil.undo().unwrap();
    assert_eq!("b", fs::read_to_string(root.join("b")).unwrap());
    assert_eq!("another", fs::read_to_string(root.join("z")).unwrap());
}

/// What another koil applied, whose history this one has, is no rename by something else: the
/// applies before it are undone after it is
#[test]
fn test_undo_after_another_koils_apply() {
    let (_tmp, root) = setup();
    let mut koil = open(&root);
    let mut other = open(&root);
    let a = id(&koil, "a");
    let renamed = |koil: &Koil, from: &str, to: &str| -> Vec<Entry> {
        (koil.listing().into_iter())
            .map(|entry| match entry.name == Path::new(from) {
                true => with_id(entry.id.unwrap(), to),
                false => entry,
            })
            .collect()
    };
    let entries = renamed(&koil, "a", "a1");
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    other.set_history(koil.history().to_vec());
    let entries = other.listing();
    other.sync(&entries).unwrap();
    let entries = renamed(&other, "a1", "a2");
    other.update(&entries).unwrap();
    other.apply().unwrap();
    koil.set_history(other.history().to_vec());
    let entries = koil.listing();
    koil.sync(&entries).unwrap();
    assert_eq!(other.history(), koil.history());
    // but what something else renamed after both is followed by both
    fs::rename(root.join("b"), root.join("b1")).unwrap();
    koil.sync(&koil.listing()).unwrap();
    let blocked = koil.undoable().unwrap();
    assert!(blocked.iter().all(|undoable| undoable.blocked.is_none()));
    koil.undo().unwrap();
    koil.undo().unwrap();
    assert!(root.join("a").exists() && koil.history().is_empty());
    assert!(koil.path_of(a).is_some());
}

/// Files made in the same tick of the clock (by a checkout, an unzip) have one creation time on
/// Windows: one that is gone is not another that was near it all along, and one that is renamed is
/// still found
#[cfg(windows)]
#[test]
fn test_sync_same_tick() {
    let (_tmp, root) = setup();
    write(&root.join("d/twin"), "d/twin");
    let same = 50_000_000;
    for name in ["a", "d/twin"] {
        set_created(&root.join(name), same);
    }
    let mut koil = open(&root);
    let a = id(&koil, "a");
    let entries = listing_with_a(&koil, Some(with_id(a, "mine")));
    fs::remove_file(root.join("a")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    assert_eq!(1, synced.conflicts.len());
    assert_eq!(ConflictKind::Gone, synced.conflicts[0].kind);
    assert_eq!(None, synced.conflicts[0].to);

    let mut koil = open(&root);
    write(&root.join("new"), "new");
    for name in ["b", "new"] {
        set_created(&root.join(name), same + 1);
    }
    koil.refresh().unwrap();
    fs::rename(root.join("b"), root.join("b2")).unwrap();
    let entries = koil.listing();
    let b = keep(&koil, "b");
    let synced = koil.sync(&entries).unwrap();
    let renamed = Edit::Change {
        to: with_id(b.id.unwrap(), "b2"),
        from: b,
    };
    assert_eq!(vec![renamed], synced.edits);
}

/// Nor is the open dir, once it is gone, another dir that was made with it
#[cfg(windows)]
#[test]
fn test_sync_same_tick_open_dir() {
    let (_tmp, root) = setup();
    fs::create_dir(root.join("twin")).unwrap();
    write(&root.join("twin/a"), "twin/a");
    write(&root.join("d/a"), "d/a");
    for name in ["d", "twin"] {
        set_created(&root.join(name), 60_000_000);
    }
    let mut koil = open(&root.join("d"));
    let entries = koil.listing();
    let mut other = open(&root.join("d"));
    let changed = [with_id(id(&other, "a"), "mine"), keep(&other, "inside")];
    other.update(&changed).unwrap();
    fs::remove_dir_all(root.join("d")).unwrap();
    assert!(koil.sync(&entries).unwrap().moved);
    assert_eq!(root, koil.current_dir());
    // with a change in it, it stays, but what was to be renamed is gone, and not the other's
    let synced = other.sync(&changed).unwrap();
    assert_eq!(ConflictKind::Gone, synced.conflicts[0].kind);
    assert_eq!(root.join("d"), other.current_dir());

    // renamed, it is still followed
    fs::create_dir(root.join("d")).unwrap();
    for name in ["d", "twin"] {
        set_created(&root.join(name), 60_000_000);
    }
    let mut koil = open(&root.join("d"));
    fs::rename(root.join("d"), root.join("d2")).unwrap();
    assert!(!koil.sync(&[]).unwrap().moved);
    assert_eq!(root.join("d2"), koil.current_dir());
}

/// What the walk read is not asked of the disk again, for each entry one after another, which took
/// nearly all of a sync: 0.7 s for 20,000 files on Windows, where reading them took 0.04
/// Shown by a dir that Windows reads as another when it is asked by its path
#[cfg(windows)]
#[test]
fn test_sync_asks_nothing_twice() {
    let (_tmp, root) = setup();
    fs::create_dir(crate::recycle::as_written(&root.join("y."))).unwrap();
    let mut koil = open(&root);
    let entries = koil.listing();
    let y = keep(&koil, "y./");
    assert!(y.is_dir && entries.contains(&y));
    let synced = koil.sync(&entries).unwrap();
    assert_eq!(Vec::<Edit>::new(), synced.edits);
}
