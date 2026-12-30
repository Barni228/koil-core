use super::*;
use std::fs;
use tempfile::TempDir;

/// A temp dir with `from/x`, `from/y`, `from/dir/z` and the empty dirs `to` and `other`, with `to`
/// open, and the IDs of `from/x`, `from/y` and `from/dir`, none of which koil listed
fn setup() -> (TempDir, Koil, [Id; 3]) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for dir in ["from/dir", "to", "other"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for file in ["from/x", "from/y", "from/dir/z"] {
        fs::write(root.join(file), file).unwrap();
        // `sync` tells them apart
        test_sync::own_key(&root.join(file));
    }
    let mut koil = Koil::default();
    koil.open(temp.path().join("to")).unwrap();
    let from = koil.current_dir().parent().unwrap().join("from");
    let ids = koil.ids_for(vec![from.join("x"), from.join("y"), from.join("dir")]);
    let ids = ids.try_into().unwrap();
    (temp, koil, ids)
}

/// What is pending, relative to the temp dir, sorted
fn pending(koil: &Koil, temp: &TempDir) -> Vec<String> {
    // koil can write the way to it differently (macOS' is in a link)
    let name = temp.path().file_name();
    let shown = |path: &Path| {
        let inside = path
            .components()
            .skip_while(|p| Some(p.as_os_str()) != name);
        with_slashes(&inside.skip(1).collect::<PathBuf>())
            .display()
            .to_string()
    };
    let changes = koil.changes();
    let mut changes: Vec<String> = changes.iter().map(|c| c.action.message(shown)).collect();
    changes.sort();
    changes
}

const NONE: [&str; 0] = [];

#[test]
fn test_moving_id() {
    let id = Id(7);
    assert!(!id.is_moving());
    assert!(id.moving().is_moving());
    assert_ne!(id, id.moving());
    assert_eq!(id.moving(), id.moving().moving());
    assert_eq!(id, id.moving().plain());
    assert_eq!(id, id.plain());
    // a number koil never gave is not one
    assert!(!Id(u64::MAX).is_moving());
}

/// It moves what the plain ID copies, and the listing gives it again
#[test]
fn test_moves() {
    let (temp, mut koil, [x, y, dir]) = setup();
    let entries = [
        with_id(dir.moving(), "dir/"),
        with_id(x.moving(), "renamed"),
        with_id(y, "y"),
    ];
    koil.update(&entries).unwrap();
    let moves = [
        "copy from/y -> to/y",
        "move from/dir -> to/dir",
        "move from/x -> to/renamed",
    ];
    assert_eq!(moves.to_vec(), pending(&koil, &temp));
    assert_eq!(entries.to_vec(), koil.listing());
    assert_eq!(koil.path_of(x), koil.path_of(x.moving()));
    assert!(koil.is_pending(&entries[0]));

    // where it was, it is not listed
    koil.open("../from").unwrap();
    assert_eq!(vec![keep(&koil, "y")], koil.listing());
    koil.update(&koil.listing()).unwrap();
    assert_eq!(moves.to_vec(), pending(&koil, &temp));

    koil.apply().unwrap();
    assert!(!on_disk(&temp.path().join("from/x")));
    assert!(on_disk(&temp.path().join("from/y")));
    assert!(on_disk(&temp.path().join("to/dir/z")));
    koil.open("../to").unwrap();
    let plain = koil.listing().iter().all(|e| !e.id.unwrap().is_moving());
    assert!(plain && koil.listing().len() == 3);
    koil.undo().unwrap();
    assert!(on_disk(&temp.path().join("from/dir/z")));
}

/// Once no entry has it, the file stays where it is, which with a plain ID it is deleted from
/// if its own listing said so
#[test]
fn test_stays_without_an_entry() {
    let (temp, mut koil, [x, ..]) = setup();
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    assert!(koil.has_changes());
    koil.update(&[]).unwrap();
    assert_eq!(NONE.to_vec(), pending(&koil, &temp));
    assert!(!koil.has_changes());

    // after going elsewhere and back too
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    koil.open("../other").unwrap();
    koil.open("../to").unwrap();
    assert_eq!(vec![with_id(x.moving(), "x")], koil.listing());
    koil.update(&[]).unwrap();
    assert_eq!(NONE.to_vec(), pending(&koil, &temp));
    koil.open("../from").unwrap();
    let names: Vec<PathBuf> = koil.listing().into_iter().map(|e| e.name).collect();
    assert_eq!(vec![PathBuf::from("dir"), "x".into(), "y".into()], names);
}

/// With the plain ID in its place, it is a copy
#[test]
fn test_moved_then_copied_instead() {
    let (temp, mut koil, [x, ..]) = setup();
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    koil.update(&[with_id(x, "x")]).unwrap();
    assert_eq!(vec!["copy from/x -> to/x"], pending(&koil, &temp));
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    assert_eq!(vec!["move from/x -> to/x"], pending(&koil, &temp));
}

/// What user deleted in its own listing is gone from there, however it is written elsewhere
#[test]
fn test_cut_in_its_listing() {
    let (temp, mut koil, [x, ..]) = setup();
    koil.open("../from").unwrap();
    koil.update(&[keep(&koil, "dir/"), keep(&koil, "y")])
        .unwrap();
    koil.open("../to").unwrap();
    for _ in 0..2 {
        koil.update(&[with_id(x.moving(), "x")]).unwrap();
        assert_eq!(vec!["move from/x -> to/x"], pending(&koil, &temp));
    }
    assert_eq!(vec![with_id(x, "x")], koil.listing());
    koil.update(&[]).unwrap();
    assert_eq!(vec!["delete from/x"], pending(&koil, &temp));
}

/// Moved to one dir and copied to another, whichever was first, it is moved to the one it was
/// written to move to, and is only copied without that
#[test]
fn test_moved_and_copied() {
    for move_first in [true, false] {
        let (temp, mut koil, [x, ..]) = setup();
        let moved = [with_id(x.moving(), "x")];
        let copied = [with_id(x, "x")];
        let both = vec!["copy from/x -> other/x", "move from/x -> to/x"];
        if move_first {
            koil.update(&moved).unwrap();
            koil.open("../other").unwrap();
            koil.update(&copied).unwrap();
            assert_eq!(both, pending(&koil, &temp));
            koil.open("../to").unwrap();
        } else {
            koil.open("../other").unwrap();
            koil.update(&copied).unwrap();
            koil.open("../to").unwrap();
            koil.update(&moved).unwrap();
            assert_eq!(both, pending(&koil, &temp));
        }
        assert_eq!(moved.to_vec(), koil.listing());
        koil.update(&[]).unwrap();
        assert_eq!(vec!["copy from/x -> other/x"], pending(&koil, &temp));
    }
}

/// Written twice to move, it goes to one of them, and is copied to the other, until one is left
#[test]
fn test_moved_to_two() {
    let (temp, mut koil, [x, ..]) = setup();
    let [a, b] = [with_id(x.moving(), "a"), with_id(x.moving(), "b")];
    koil.update(&[a.clone(), b.clone()]).unwrap();
    assert_eq!(2, pending(&koil, &temp).len());
    assert_eq!(vec![a.clone(), b], koil.listing());
    koil.update(&[a]).unwrap();
    assert_eq!(vec!["move from/x -> to/a"], pending(&koil, &temp));
}

/// The listing that has it where it was and where it goes: it goes, and without an entry it is
/// not deleted
#[test]
fn test_moved_in_one_listing() {
    let (temp, mut koil, _) = setup();
    koil.open("../**").unwrap();
    let first = koil.listing();
    let x = id(&koil, "from/x");
    let mut entries = first.clone();
    entries.push(with_id(x.moving(), "x"));
    koil.update(&entries).unwrap();
    assert_eq!(vec!["move from/x -> x"], pending(&koil, &temp));
    let mut left = koil.listing();
    assert_eq!(first.len(), left.len());
    left.retain(|e| e.id.map(Id::plain) != Some(x));
    assert_eq!(first.len() - 1, left.len());
    koil.update(&left).unwrap();
    assert_eq!(NONE.to_vec(), pending(&koil, &temp));
    assert_eq!(first, koil.listing());
    // now it is
    koil.update(&left).unwrap();
    assert_eq!(vec!["delete from/x"], pending(&koil, &temp));
}

/// Something new where it was takes its place, so it can't be there again until that is gone
#[test]
fn test_place_taken() {
    let (temp, mut koil, [x, ..]) = setup();
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    koil.open("../from").unwrap();
    let mut entries = koil.listing();
    entries.push(without_id("x"));
    koil.update(&entries).unwrap();
    koil.open("../to").unwrap();
    koil.update(&[]).unwrap();
    let replaced = vec!["create from/x", "delete from/x"];
    assert_eq!(replaced, pending(&koil, &temp));
    // for as long as that takes, and also if it is moved again
    koil.update(&[]).unwrap();
    assert_eq!(replaced, pending(&koil, &temp));
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    let moved = vec!["create from/x", "move from/x -> to/x"];
    assert_eq!(moved, pending(&koil, &temp));
    koil.update(&[]).unwrap();

    koil.open("../from").unwrap();
    let mut entries = koil.listing();
    entries.retain(|entry| entry.id.is_some());
    koil.update(&entries).unwrap();
    assert_eq!(NONE.to_vec(), pending(&koil, &temp));
    assert!(koil.listing().contains(&keep(&koil, "x")));
    // and deleted there, it is deleted
    koil.update(&entries).unwrap();
    assert_eq!(vec!["delete from/x"], pending(&koil, &temp));
}

/// It stays in a dir that is moved, where something else was put since: as with its own path, that
/// takes its place
#[test]
fn test_place_taken_in_a_moved_dir() {
    let (temp, mut koil, [x, y, _]) = setup();
    let from = koil.ids_for(vec![koil.current_dir().parent().unwrap().join("from")])[0];
    koil.update(&[with_id(y.moving(), "y")]).unwrap();
    koil.open(temp.path().join("other")).unwrap();
    // where `y` would be, if it was not moved
    koil.update(&[
        with_id(from.moving(), "from/"),
        with_id(x.moving(), "from/y"),
    ])
    .unwrap();
    koil.open(temp.path().join("to")).unwrap();
    koil.update(&[]).unwrap();
    assert_eq!(
        vec![
            "delete from/y",
            "move from -> other/from",
            "move from/x -> other/from/y"
        ],
        pending(&koil, &temp)
    );
    let before = fs::read_to_string(temp.path().join("from/x")).unwrap();
    koil.apply().unwrap();
    let moved = temp.path().join("other/from/y");
    assert_eq!(before, fs::read_to_string(&moved).unwrap());
    koil.undo().unwrap();
    for file in ["from/x", "from/y", "from/dir/z"] {
        assert_eq!(file, fs::read_to_string(temp.path().join(file)).unwrap());
    }
}

/// A file that is written back where a dir was to go is one, so nothing can go in it
#[test]
fn test_back_where_a_dir_was() {
    let (_temp, mut koil, _) = setup();
    koil.open("../from").unwrap();
    let (x, y, dir) = (id(&koil, "x"), id(&koil, "y"), keep(&koil, "dir/"));
    let other = koil.current_dir().parent().unwrap().join("other");
    let other = koil.ids_for(vec![other])[0].moving();
    // `y` goes in `other`, which takes the place of the file `x`
    let entries = [with_id(y, "x/y"), with_id(other, "x/"), dir.clone()];
    koil.update(&entries).unwrap();
    for x in [x, x.moving()] {
        for entries in [
            vec![with_id(y, "x/y"), with_id(x, "x"), dir.clone()],
            vec![with_id(x, "x"), with_id(y, "x/y"), dir.clone()],
        ] {
            let refused = koil.clone().update(&entries).unwrap_err();
            let expected = EntryErrorKind::NotADirectory("x".into());
            assert!(refused.errors.iter().any(|e| e.kind == expected));
        }
    }
    // read again, `y` is no line here, but `other`'s, and is where it was once `x` is
    for x in [x, x.moving()] {
        koil.update(&entries).unwrap();
        koil.open("../from").unwrap();
        assert_eq!(vec![dir.clone(), with_id(other, "x/")], koil.listing());
        koil.update(&[dir.clone(), with_id(x, "x")]).unwrap();
        assert!(!koil.has_changes());
        assert_eq!(3, koil.listing().len());
    }
}

/// Moved in a new dir, whose entry is deleted then, it stays, also if it is copied elsewhere
#[test]
fn test_moved_in_a_dir_not_made() {
    for copied in [false, true] {
        let (temp, mut koil, [x, ..]) = setup();
        if copied {
            koil.open("../other").unwrap();
            koil.update(&[with_id(x, "x")]).unwrap();
            koil.open("../to").unwrap();
        }
        koil.update(&[with_id(x.moving(), "new/x")]).unwrap();
        assert!(pending(&koil, &temp).contains(&"move from/x -> to/new/x".to_string()));
        assert_eq!(vec![without_id("new/")], koil.listing());
        koil.update(&[]).unwrap();
        let left: &[&str] = if copied {
            &["copy from/x -> other/x"]
        } else {
            &[]
        };
        assert_eq!(left.to_vec(), pending(&koil, &temp));
    }
}

/// An undo of a frontend's text gives the listing from before, and nothing is pending elsewhere
/// for what is only moved here
#[test]
fn test_undone() {
    let (temp, mut koil, [x, ..]) = setup();
    assert_eq!(0, koil.keep_elsewhere());
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    assert_eq!(0, koil.keep_elsewhere());
    koil.update(&[with_id(x.moving(), "new/x")]).unwrap();
    assert_eq!(1, koil.keep_elsewhere());
    koil.back_elsewhere(0);
    koil.update(&[]).unwrap();
    assert_eq!(NONE.to_vec(), pending(&koil, &temp));
    koil.back_elsewhere(1);
    koil.update(&[without_id("new/")]).unwrap();
    assert_eq!(vec!["move from/x -> to/new/x"], pending(&koil, &temp)[1..]);
}

/// Discarded, it stays where it is, and a copy of it is still made
#[test]
fn test_discarded() {
    let (temp, mut koil, [x, y, _]) = setup();
    koil.open("../other").unwrap();
    koil.update(&[with_id(x, "x")]).unwrap();
    koil.open("../to").unwrap();
    let entries = [with_id(x.moving(), "x"), with_id(y.moving(), "y")];
    koil.update(&entries).unwrap();
    let moves: Vec<Action> = (koil.changes().into_iter())
        .map(|c| c.action)
        .filter(|a| matches!(a, Action::Rename(from, _) if from.ends_with("x")))
        .collect();
    koil.discard_only(&moves).unwrap();
    assert_eq!(vec![with_id(y.moving(), "y")], koil.listing());
    let left = ["copy from/x -> other/x", "move from/y -> to/y"];
    assert_eq!(left.to_vec(), pending(&koil, &temp));
}

/// Applied one at a time, each left is still moved, from where it is now, and one that was moved
/// is not again by what is left of it
#[test]
fn test_applied_in_parts() {
    let (temp, mut koil, [x, y, _]) = setup();
    koil.open("../other").unwrap();
    koil.update(&[with_id(x, "x")]).unwrap();
    koil.open("../to").unwrap();
    let entries = [with_id(x.moving(), "x"), with_id(y.moving(), "y")];
    koil.update(&entries).unwrap();
    let is_x = |a: &Action| matches!(a, Action::Rename(from, _) if from.ends_with("x"));
    let picked: Vec<Action> = (koil.changes().into_iter())
        .map(|c| c.action)
        .filter(is_x)
        .collect();
    koil.apply_only(&picked, &[]).unwrap();
    let left = ["copy to/x -> other/x", "move from/y -> to/y"];
    assert_eq!(left.to_vec(), pending(&koil, &temp));
    assert!((koil.listing().iter()).any(|e| *e == with_id(y.moving(), "y")));
    koil.apply().unwrap();
    for path in ["to/x", "to/y", "other/x"] {
        assert!(on_disk(&temp.path().join(path)), "{path}");
    }
    assert!(!on_disk(&temp.path().join("from/x")));
}

/// It goes with a dir it is moved in, which is renamed first, and still stays without an entry
#[test]
fn test_moved_in_a_renamed_dir() {
    let (temp, mut koil, [x, ..]) = setup();
    koil.open("..").unwrap();
    let mut entries = koil.listing();
    let to = entries.iter_mut().find(|e| e.name == Path::new("to"));
    to.unwrap().name = "renamed".into();
    entries.push(with_id(x.moving(), "to/x"));
    koil.update(&entries).unwrap();
    let is_dir = |a: &Action| matches!(a, Action::Rename(from, _) if from.ends_with("to"));
    let picked: Vec<Action> = (koil.changes().into_iter())
        .map(|c| c.action)
        .filter(is_dir)
        .collect();
    koil.apply_only(&picked, &[]).unwrap();
    assert_eq!(vec!["move from/x -> renamed/x"], pending(&koil, &temp));
    koil.open("renamed").unwrap();
    assert_eq!(vec![with_id(x.moving(), "x")], koil.listing());
    koil.update(&[]).unwrap();
    assert_eq!(NONE.to_vec(), pending(&koil, &temp));
}

/// A session continued by another process still moves it, and one saved before there was such a
/// thing is read
#[test]
fn test_saved() {
    let (temp, mut koil, [x, ..]) = setup();
    koil.update(&[with_id(x.moving(), "x")]).unwrap();
    let state = koil.save_state();
    let mut loaded = Koil::load_state(&state).unwrap();
    assert_eq!(koil.listing(), loaded.listing());
    loaded.update(&[]).unwrap();
    assert_eq!(NONE.to_vec(), pending(&loaded, &temp));

    let mut old: serde_json::Value = serde_json::from_str(&state).unwrap();
    old["diff"]
        .as_object_mut()
        .unwrap()
        .remove("moving")
        .unwrap();
    let old = Koil::load_state(&old.to_string()).unwrap();
    assert_eq!(vec!["move from/x -> to/x"], pending(&old, &temp));
}

/// Renamed on disk by another program, it is moved from there, read already or not; and it
/// stays there if its entry is gone
#[test]
fn test_renamed_on_disk() {
    for read in [false, true] {
        let (temp, mut koil, [x, ..]) = setup();
        let entries = [with_id(x.moving(), "x")];
        // koil saw it there
        koil.open("../from").unwrap();
        koil.open("../to").unwrap();
        if read {
            koil.update(&entries).unwrap();
        }
        fs::rename(temp.path().join("from/x"), temp.path().join("from/w")).unwrap();
        koil.sync(&entries).unwrap();
        koil.update(&entries).unwrap();
        let from = pending(&koil, &temp);
        // one that is not in the diff is only looked for by the entries
        assert_eq!(vec!["move from/w -> to/x"], from, "read: {read}");
        koil.sync(&[]).unwrap();
        koil.update(&[]).unwrap();
        assert_eq!(NONE.to_vec(), pending(&koil, &temp), "read: {read}");
    }
}

/// Nothing changed on disk: its entry stays as it is
#[test]
fn test_sync_unchanged() {
    let (temp, mut koil, [x, ..]) = setup();
    let entries = [with_id(x.moving(), "x")];
    for _ in 0..2 {
        assert_eq!(Synced::default(), koil.sync(&entries).unwrap());
        koil.update(&entries).unwrap();
        assert_eq!(vec!["move from/x -> to/x"], pending(&koil, &temp));
    }
}

/// Gone from disk, there is nothing to move
#[test]
fn test_gone_from_disk() {
    let (temp, mut koil, [x, ..]) = setup();
    let entries = [with_id(x.moving(), "x")];
    koil.update(&entries).unwrap();
    fs::remove_file(temp.path().join("from/x")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    assert_eq!(vec![Edit::Remove(entries[0].clone())], synced.edits);
    assert_eq!(1, synced.conflicts.len());
    assert_eq!(ConflictKind::Gone, synced.conflicts[0].kind);
    koil.update(&[]).unwrap();
    assert_eq!(NONE.to_vec(), pending(&koil, &temp));
}

/// Thousands at once take no longer each than a few
#[test]
fn test_many() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("from")).unwrap();
    fs::create_dir_all(temp.path().join("to")).unwrap();
    let mut koil = Koil::default();
    koil.open(temp.path().join("to")).unwrap();
    let from = koil.current_dir().parent().unwrap().join("from");
    let paths: Vec<PathBuf> = (0..3000).map(|i| from.join(format!("{i:04}"))).collect();
    for path in &paths {
        fs::write(path, "").unwrap();
    }
    let ids = koil.ids_for(paths.clone());
    let entries: Vec<Entry> = (ids.iter().zip(&paths))
        .map(|(id, path)| with_id(id.moving(), path.file_name().unwrap().to_str().unwrap()))
        .collect();
    let start = std::time::Instant::now();
    koil.update(&entries).unwrap();
    koil.update(&entries).unwrap();
    assert_eq!(entries, koil.listing());
    koil.update(&[]).unwrap();
    assert!(!koil.has_changes());
    let took = start.elapsed();
    assert!(took.as_secs() < 5, "{took:?}");
}
