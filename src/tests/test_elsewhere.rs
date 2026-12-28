use super::*;
use std::fs;
use tempfile::TempDir;

/// A temp dir with the files `a` and `b` and the dir `d`, open
fn setup() -> (TempDir, Koil) {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("a"), "a").unwrap();
    fs::write(temp.path().join("b"), "b").unwrap();
    fs::create_dir(temp.path().join("d")).unwrap();
    // `sync` tells them apart
    for name in ["a", "b", "d"] {
        test_sync::own_key(&temp.path().join(name));
    }
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    (temp, koil)
}

/// What is pending, relative to the open dir
fn pending(koil: &Koil) -> Vec<String> {
    let shown = |path: &Path| match koil.relative(path) {
        Some(path) => path.display().to_string(),
        None => path.display().to_string(),
    };
    let changes = koil.changes();
    changes.iter().map(|c| c.action.message(shown)).collect()
}

/// An undo gives `update` the listing from before something was moved out of it
#[test]
fn test_back_elsewhere() {
    let (_temp, mut koil) = setup();
    let first = koil.listing();
    assert_eq!(0, koil.keep_elsewhere());
    // into a dir that is there and one that is not, and new files in both
    let moved = [
        keep(&koil, "d"),
        with_id(id(&koil, "a"), "d/a"),
        with_id(id(&koil, "b"), "n/b"),
        without_id("d/x"),
        without_id("n/x"),
    ];
    koil.update(&moved).unwrap();
    let changes = pending(&koil);
    assert_eq!(5, changes.len(), "{changes:?}");
    assert_eq!(1, koil.keep_elsewhere());
    let second = koil.listing();
    assert_eq!(vec![keep(&koil, "d/"), without_id("n/")], second);
    // and again, with nothing new to keep
    koil.update(&second).unwrap();
    assert_eq!(changes, pending(&koil));
    assert_eq!(1, koil.keep_elsewhere());

    koil.back_elsewhere(0);
    koil.update(&first).unwrap();
    assert!(!koil.has_changes());
    assert_eq!(first, koil.listing());
    assert_eq!(0, koil.keep_elsewhere());

    koil.back_elsewhere(1);
    koil.update(&second).unwrap();
    assert_eq!(changes, pending(&koil));
    assert_eq!(second, koil.listing());
}

/// What other listings changed stays through it
#[test]
fn test_back_elsewhere_keeps_other_listings() {
    let (_temp, mut koil) = setup();
    koil.open("d").unwrap();
    koil.update(&[without_id("other")]).unwrap();
    koil.open("..").unwrap();
    koil.forget_elsewhere();
    let first = koil.listing();
    assert_eq!(0, koil.keep_elsewhere());
    let moved = [keep(&koil, "d"), with_id(id(&koil, "a"), "d/a")];
    koil.update(&moved).unwrap();
    koil.back_elsewhere(0);
    koil.update(&first).unwrap();
    assert_eq!(vec!["create d/other"], pending(&koil));
}

/// They follow what is renamed on disk, and drop what is gone
#[test]
fn test_elsewhere_follows_the_disk() {
    let (temp, mut koil) = setup();
    koil.keep_elsewhere();
    let first = koil.listing();
    let moved = [
        keep(&koil, "d"),
        with_id(id(&koil, "a"), "d/a"),
        with_id(id(&koil, "b"), "d/b"),
        without_id("d/x"),
    ];
    koil.update(&moved).unwrap();
    let kept = koil.keep_elsewhere();
    let second = koil.listing();
    koil.back_elsewhere(0);
    koil.update(&first).unwrap();
    let root = temp.path();
    fs::rename(root.join("d"), root.join("e")).unwrap();
    fs::remove_file(root.join("b")).unwrap();
    let synced = koil.sync(&first).unwrap();
    assert!(synced.conflicts.is_empty());
    koil.back_elsewhere(kept);
    let second: Vec<Entry> = (second.into_iter())
        .map(|entry| Entry {
            name: "e".into(),
            ..entry
        })
        .collect();
    koil.update(&second).unwrap();
    assert_eq!(vec!["move a -> e/a", "create e/x"], pending(&koil));
}

/// Undone as if it never ran, an apply has them again
#[test]
fn test_unapply_brings_elsewhere_back() {
    let (_temp, mut koil) = setup();
    koil.keep_elsewhere();
    let first = koil.listing();
    let moved = [
        keep(&koil, "d"),
        keep(&koil, "b"),
        with_id(id(&koil, "a"), "d/a"),
    ];
    koil.update(&moved).unwrap();
    assert_eq!(1, koil.keep_elsewhere());
    let before = koil.pending();
    let changes: Vec<Action> = koil.changes().into_iter().map(|c| c.action).collect();
    koil.apply_only(&changes, &[]).unwrap();
    assert_eq!(0, koil.keep_elsewhere());
    let applied = koil.history().last().unwrap().clone();
    koil.unapply(&applied, before, &[]).unwrap();
    koil.back_elsewhere(0);
    koil.update(&first).unwrap();
    assert!(!koil.has_changes());
}

/// Deleting a new dir takes what goes in it back, or it came back itself
#[test]
fn test_delete_new_dir() {
    let (_temp, mut koil) = setup();
    let first = koil.listing();
    let moved = [
        keep(&koil, "d"),
        keep(&koil, "b"),
        with_id(id(&koil, "a"), "n/a"),
        with_id(id(&koil, "b"), "n/m/b"),
        without_id("n/x"),
        without_id("m/"),
    ];
    koil.update(&moved).unwrap();
    // in the listing of a new dir too
    koil.open("m").unwrap();
    koil.update(&[without_id("y"), with_id(id_at(&koil, "../a"), "a")])
        .unwrap();
    koil.open("..").unwrap();
    assert_eq!(
        vec![
            keep(&koil, "d/"),
            keep(&koil, "b"),
            without_id("m/"),
            without_id("n/")
        ],
        koil.listing()
    );
    // what is left of them says that they are still there
    koil.update(&[
        keep(&koil, "d"),
        keep(&koil, "b"),
        without_id("m/z"),
        without_id("n/"),
    ])
    .unwrap();
    assert_eq!(4, koil.listing().len());
    koil.update(&[keep(&koil, "d"), keep(&koil, "b"), without_id("m/")])
        .unwrap();
    // `a` still goes in `m`, and nothing in `n`
    assert_eq!(
        vec!["create m/", "move a -> m/a", "create m/y", "create m/z"],
        pending(&koil)
    );
    koil.update(&[keep(&koil, "d"), keep(&koil, "b")]).unwrap();
    assert!(!koil.has_changes());
    assert_eq!(first, koil.listing());
}

/// The ID of `path`, relative to the open dir, which can be out of it
fn id_at(koil: &Koil, path: &str) -> Id {
    let name = path.strip_prefix("../").unwrap();
    koil.id_of(&koil.current_dir().parent().unwrap().join(name))
        .unwrap()
}

/// A listing as it was read needs no update, which would ask the disk (and wait for a share that
/// does not answer), unless something is pending in it
#[test]
fn test_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    fs::create_dir_all(root.join("dir/sub")).unwrap();
    fs::create_dir(root.join("other")).unwrap();
    for file in ["dir/a", "dir/b", "other/c"] {
        fs::write(root.join(file), "").unwrap();
    }
    let mut koil = Koil::default();
    koil.open(root.join("dir")).unwrap();
    let read = koil.listing();
    assert!(koil.is_untouched(&read));
    // edited: one gone, one renamed, one there twice, a new one
    assert!(!koil.is_untouched(&read[1..]));
    let edited = |edit: &dyn Fn(&mut Vec<Entry>)| {
        let mut entries = read.clone();
        edit(&mut entries);
        entries
    };
    assert!(!koil.is_untouched(&edited(&|e| e[1].name = "new".into())));
    assert!(!koil.is_untouched(&edited(&|e| e[2] = e[1].clone())));
    assert!(!koil.is_untouched(&edited(&|e| e.push(without_id("new")))));
    assert!(!koil.is_untouched(&edited(&|e| e[1].id = None)));

    // something pending in another listing is of no matter
    koil.open(root.join("other")).unwrap();
    let c = id(&koil, "c");
    koil.update(&[with_id(c, "d"), without_id("new/")]).unwrap();
    koil.open(root.join("dir")).unwrap();
    assert!(koil.is_untouched(&koil.listing()));
    assert_eq!(koil.compute_actions().len(), 2);
    let listing = koil.listing();
    koil.update(&listing).unwrap();
    assert_eq!(koil.compute_actions().len(), 2);

    // but what goes in this one is, also in a dir in it, and though its line may be gone
    for (name, shown) in [("sub/c", 3), ("c", 4)] {
        let moved: Vec<Entry> = read.iter().cloned().chain([with_id(c, name)]).collect();
        koil.update(&moved).unwrap();
        assert_eq!(koil.listing().len(), shown);
        assert!(!koil.is_untouched(&read));
        assert!(!koil.is_untouched(&koil.listing()));
    }

    // nor is one whose deleted or renamed entry is put back as it was
    let renamed = edited(&|e| e[1].name = "new".into());
    for edited in [&read[1..], &renamed] {
        koil.update(edited).unwrap();
        assert!(!koil.is_untouched(&read));
        koil.update(&read).unwrap();
        let actions = koil.compute_actions();
        assert!(
            !actions
                .iter()
                .any(|a| a.path().starts_with(root.join("dir"))),
            "{actions:?}"
        );
    }
}

/// What was moved in a new dir whose entry is deleted then stays where it is, but where something
/// else was put there since (or in a dir made there): that takes its place until it is gone, as
/// applying would fail halfway with both
#[test]
fn test_taken_back_where_something_else_is() {
    for put in ["c", "c/in"] {
        let (temp, mut koil) = setup();
        fs::write(temp.path().join("d/c"), "c").unwrap();
        koil.open("d").unwrap();
        let c = id(&koil, "c");
        koil.update(&[]).unwrap();
        koil.open("..").unwrap();
        let first = koil.listing();
        let mut moved = first.clone();
        moved.push(with_id(c, "new/c"));
        koil.update(&moved).unwrap();
        // read again without the new dir, it is where it was
        let mut free = koil.clone();
        free.update(&first).unwrap();
        assert!(!free.has_changes());

        let a = id(&koil, "a");
        koil.open("d").unwrap();
        koil.update(&[with_id(a, put)]).unwrap();
        koil.open("..").unwrap();
        assert_eq!(first.len() + 1, koil.listing().len());
        koil.update(&first).unwrap();
        let changes = pending(&koil);
        assert!(changes.contains(&"delete d/c".to_string()), "{changes:?}");
        assert!(
            changes.contains(&format!("copy a -> d/{put}")),
            "{changes:?}"
        );
        let mut applied = koil.clone();
        applied.apply().unwrap();
        assert_eq!(
            "a",
            fs::read_to_string(temp.path().join("d").join(put)).unwrap()
        );
        applied.undo().unwrap();
        assert_eq!("c", fs::read_to_string(temp.path().join("d/c")).unwrap());

        // it is there again once that is not
        koil.open("d").unwrap();
        koil.update(&[]).unwrap();
        assert_eq!(Vec::<String>::new(), pending(&koil), "{put}");
        assert_eq!(vec![keep(&koil, "c")], koil.listing());
    }
}

/// A listing of the dir `d`, which is deleted, with what was changed in it before: `a` renamed
/// to `z`, and a new file `new`
fn setup_deleted() -> (TempDir, Koil, Vec<Entry>) {
    let (temp, mut koil) = setup();
    for name in ["d/a", "d/b"] {
        fs::write(temp.path().join(name), name).unwrap();
        test_sync::own_key(&temp.path().join(name));
    }
    koil.open("d").unwrap();
    let changed = [
        with_id(id(&koil, "a"), "z"),
        keep(&koil, "b"),
        without_id("new"),
    ];
    koil.update(&changed).unwrap();
    koil.open("..").unwrap();
    let rest = [keep(&koil, "a"), keep(&koil, "b")];
    koil.update(&rest).unwrap();
    koil.open("d").unwrap();
    koil.forget_elsewhere();
    assert_eq!(0, koil.keep_elsewhere());
    let listing = koil.listing();
    assert_eq!(3, listing.len());
    (temp, koil, listing)
}

/// What was in a deleted dir's listing, and was taken out of it, can come back, as user's undo
/// has it: it was refused, as what is new there is, and nothing else left the listing
#[test]
fn test_back_in_a_deleted_dir() {
    let (_temp, mut koil, listing) = setup_deleted();
    let changes = pending(&koil);
    assert_eq!(3, changes.len(), "{changes:?}");
    for left in 0..8 {
        let some: Vec<Entry> = (listing.iter().enumerate())
            .filter(|(i, _)| left & (1 << i) != 0)
            .map(|(_, entry)| entry.clone())
            .collect();
        koil.update(&some).unwrap();
        koil.update(&listing).unwrap();
        assert_eq!(changes, pending(&koil), "after {some:?}");
        assert_eq!(listing, koil.listing());
    }
    // but nothing else, nor what was there under another name
    let b = listing
        .iter()
        .position(|entry| entry.name == Path::new("b"));
    let b = b.unwrap();
    let mut renamed = listing.clone();
    renamed[b].name = "c".into();
    let mut more = listing.clone();
    more.push(without_id("other"));
    let dir = with_slashes(koil.current_dir());
    for (entry, listing) in [(3, more), (b, renamed)] {
        let error = (entry, EntryErrorKind::IntoDeleted(dir.clone()));
        let refused = koil.update(&listing).unwrap_err().errors;
        let refused: Vec<_> = refused.into_iter().map(|e| (e.entry, e.kind)).collect();
        assert_eq!(vec![error], refused);
    }
}

/// So can what was in a listing that something was moved out of, which goes back to what was
/// pending elsewhere then
#[test]
fn test_back_elsewhere_in_a_deleted_dir() {
    let (_temp, mut koil, _) = setup_deleted();
    koil.open("..").unwrap();
    koil.open("*/*").unwrap();
    koil.forget_elsewhere();
    assert_eq!(0, koil.keep_elsewhere());
    let (listing, changes) = (koil.listing(), pending(&koil));
    assert_eq!(3, listing.len());
    let mut moved = listing.clone();
    let b = listing.iter().position(|e| e.name == Path::new("d/b"));
    moved[b.unwrap()].name = "out".into();
    koil.update(&moved).unwrap();
    assert_eq!(1, koil.keep_elsewhere());
    koil.back_elsewhere(0);
    koil.update(&listing).unwrap();
    assert_eq!(changes, pending(&koil));
}

/// It follows what is renamed on disk, and an apply that is undone has it again
#[test]
fn test_back_in_a_deleted_dir_after_more() {
    let (temp, mut koil, listing) = setup_deleted();
    let without_new: Vec<Entry> = (listing.iter())
        .filter(|entry| entry.name != Path::new("new"))
        .cloned()
        .collect();
    koil.update(&without_new).unwrap();
    // applied and undone, with all that was pending
    let kept = koil.pending();
    let kept = serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
    let rename: Vec<Action> = (koil.changes().into_iter())
        .map(|change| change.action)
        .filter(|action| matches!(action, Action::Rename(..)))
        .collect();
    assert_eq!(1, rename.len());
    koil.apply_only(&rename, &[]).unwrap();
    let applied = koil.history().last().unwrap().clone();
    koil.unapply(&applied, kept, &[]).unwrap();
    let mut again = koil.clone();
    again.update(&listing).unwrap();
    assert_eq!(listing, again.listing());
    // and renamed by another program
    fs::rename(temp.path().join("d"), temp.path().join("e")).unwrap();
    koil.sync(&without_new).unwrap();
    assert!(koil.current_dir().ends_with("e"));
    koil.update(&listing).unwrap();
    assert_eq!(listing, koil.listing());
}
