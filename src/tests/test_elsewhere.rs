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
