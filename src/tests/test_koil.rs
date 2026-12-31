use super::*;
use diff::Diff;
use std::ffi::OsString;

/// Path to `s` inside `test_dir`, after a `/`, which a pattern's base dir needs on Windows
fn test_path(s: &str) -> PathBuf {
    PathBuf::from(format!("{}/test_dir/{s}", env!("CARGO_MANIFEST_DIR")))
}

/// Path to `s` inside `dir`, after a `/`, which a pattern's base dir needs on Windows
fn inside(dir: &Path, s: &str) -> PathBuf {
    PathBuf::from(format!("{}/{s}", dir.display()))
}

/// Koil with `test_dir` opened
fn test_koil() -> Koil {
    let mut koil = Koil::default();
    koil.open("test_dir").unwrap();
    koil
}

/// The unchanged `test_dir` listing
fn test_dir_listing(koil: &Koil) -> Vec<Entry> {
    vec![
        keep(koil, "dir/"),
        keep(koil, "file"),
        keep(koil, "file2"),
        keep(koil, "qwerty"),
    ]
}

/// Open `test_dir`, and update it with the unchanged listing + new entries `extra`
fn update_test_dir(extra: &[&str]) -> Result<Koil, UpdateError> {
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries.extend(extra.iter().map(|name| without_id(name)));
    koil.update(&entries)?;
    Ok(koil)
}

/// The ID of `s` inside `test_dir`
fn test_id(koil: &Koil, s: &str) -> Id {
    koil.id_of(&test_path(s)).unwrap()
}

/// A diff, with paths relative to `test_dir`
/// `with_id` has the path before and the paths after, and in `without_id` a trailing `/`
/// marks a dir
fn diff<const A: usize, const B: usize>(
    koil: &Koil,
    with_id: [(&str, &[&str]); A],
    without_id: [&str; B],
) -> Diff {
    Diff {
        with_id: with_id
            .into_iter()
            .map(|(before, afters)| {
                (
                    test_id(koil, before).0 as usize,
                    (
                        test_path(before),
                        afters.iter().map(|&p| test_path(p)).collect(),
                    ),
                )
            })
            .collect(),
        without_id: without_id
            .into_iter()
            .map(|s| {
                let (name, is_dir) = split_dir(s);
                (test_path(name.to_str().unwrap()), is_dir)
            })
            .collect(),
        ..Diff::default()
    }
}

/// The error of each entry, as (entry, kind)
fn errors(result: Result<Koil, UpdateError>) -> Vec<(usize, EntryErrorKind)> {
    let err = result.expect_err("the update should fail");
    err.errors.into_iter().map(|e| (e.entry, e.kind)).collect()
}

#[test]
fn test_generated_diff_no_change() {
    let koil = update_test_dir(&[]).unwrap();
    assert_eq!(Diff::default(), koil.diff);
}

#[test]
fn test_generated_diff_add() {
    let koil = update_test_dir(&["new"]).unwrap();
    assert_eq!(diff(&koil, [], ["new"]), koil.diff);
}

#[test]
fn test_generated_diff_delete() {
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(diff(&koil, [("qwerty", &[])], []), koil.diff);
}

#[test]
fn test_generated_diff_rename() {
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        with_id(id(&koil, "qwerty"), "qwerty1"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(diff(&koil, [("qwerty", &["qwerty1"])], []), koil.diff);
}

#[test]
fn test_generated_diff_copy() {
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
        with_id(id(&koil, "qwerty"), "qwerty2"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(
        diff(&koil, [("qwerty", &["qwerty", "qwerty2"])], []),
        koil.diff
    );
}

#[test]
fn test_generated_diff_undo() {
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        with_id(id(&koil, "file2"), "file3"),
        with_id(id(&koil, "qwerty"), "poppy"),
        with_id(id(&koil, "qwerty"), "another"),
        without_id("new"),
    ];
    koil.update(&entries).unwrap();

    assert_eq!(
        diff(
            &koil,
            [
                ("file2", &["file3"]),
                ("file", &[]),
                ("qwerty", &["poppy", "another"])
            ],
            ["new"]
        ),
        koil.diff
    );
    // undo what I just did, and diff clears
    koil.update(&test_dir_listing(&koil)).unwrap();
    assert_eq!(Diff::default(), koil.diff);
}

#[test]
fn test_generated_diff_copy_cross_dir() {
    // open test_dir, to load all the IDs
    let mut koil = test_koil();
    let qwerty = id(&koil, "qwerty");
    // open the dir, to also load all of its IDs
    koil.open("dir").unwrap();
    koil.update(&[keep(&koil, "inside")]).unwrap();
    assert_eq!(Diff::default(), koil.diff);

    koil.update(&[keep(&koil, "inside"), with_id(qwerty, "qwerty")])
        .unwrap();
    assert_eq!(
        diff(&koil, [("qwerty", &["qwerty", "dir/qwerty"])], []),
        koil.diff
    );

    koil.update(&[keep(&koil, "inside")]).unwrap();
    assert_eq!(Diff::default(), koil.diff);
}

#[test]
fn test_copy_then_delete_original() {
    let mut koil = test_koil();
    let qwerty = id(&koil, "qwerty");
    koil.open("dir").unwrap();
    koil.update(&[keep(&koil, "inside"), with_id(qwerty, "qwerty")])
        .unwrap();
    assert_eq!(
        diff(&koil, [("qwerty", &["qwerty", "dir/qwerty"])], []),
        koil.diff
    );

    koil.open("..").unwrap();
    // delete qwerty
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
    ];
    koil.update(&entries).unwrap();

    assert_eq!(diff(&koil, [("qwerty", &["dir/qwerty"])], []), koil.diff);
}

#[test]
fn test_enter_new_dir() {
    let mut koil = update_test_dir(&["newdir/"]).unwrap();
    let qwerty = id(&koil, "qwerty");
    koil.open("newdir").unwrap();
    assert_eq!(test_path("newdir"), koil.current_dir);
    assert_eq!(Vec::<Entry>::new(), koil.listing());
    assert_eq!(diff(&koil, [], ["newdir/"]), koil.diff);

    // copy qwerty into the new dir
    koil.update(&[with_id(qwerty, "qwerty")]).unwrap();
    assert_eq!(vec![with_id(qwerty, "qwerty")], koil.listing());
    assert_eq!(
        diff(
            &koil,
            [("qwerty", &["qwerty", "newdir/qwerty"])],
            ["newdir/"]
        ),
        koil.diff
    );

    // go back, and delete the original, so it becomes a move
    koil.open("..").unwrap();
    let mut listing = test_dir_listing(&koil);
    listing.push(without_id("newdir/"));
    assert_eq!(listing, koil.listing());
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        without_id("newdir/"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(
        diff(&koil, [("qwerty", &["newdir/qwerty"])], ["newdir/"]),
        koil.diff
    );
}

#[test]
fn test_open_made_up_dir() {
    let mut koil = test_koil();
    // `made/up` does not exist, and is not in the listing, so it fails at `made`
    assert!(matches!(
        koil.open(test_path("dir/made/up")),
        Err(OpenError::NotFound(path)) if path == test_path("dir/made")
    ));
    // nothing changed
    assert_eq!(test_path(""), koil.current_dir);
    assert_eq!(Diff::default(), koil.diff);
}

#[test]
fn test_open_made_up_dir_in_new_dir() {
    // a new dir can be entered, but a made up dir inside it is not created
    let mut koil = update_test_dir(&["newdir/"]).unwrap();
    assert!(matches!(
        koil.open(test_path("newdir/made/up")),
        Err(OpenError::NotFound(path)) if path == test_path("newdir/made")
    ));
    assert_eq!(test_path(""), koil.current_dir);
    assert_eq!(diff(&koil, [], ["newdir/"]), koil.diff);
}

#[test]
fn test_open_file() {
    let mut koil = test_koil();
    assert!(matches!(
        koil.open("file"),
        Err(OpenError::NotADirectory(path)) if path == test_path("file")
    ));
    // a path inside a file fails at the file
    assert!(matches!(
        koil.open("file/inside/*"),
        Err(OpenError::NotADirectory(path)) if path == test_path("file")
    ));
    assert_eq!(test_path(""), koil.current_dir);
}

#[test]
fn test_open_new_file() {
    // a new file is not a dir either
    let mut koil = update_test_dir(&["newfile"]).unwrap();
    assert!(matches!(
        koil.open("newfile"),
        Err(OpenError::NotADirectory(path)) if path == test_path("newfile")
    ));
}

// ── nested paths ─────────────────────────────────────────────────────────────

#[test]
fn test_nested_create_with_parent() {
    let koil = update_test_dir(&["newdir/", "newdir/A"]).unwrap();
    assert_eq!(diff(&koil, [], ["newdir/", "newdir/A"]), koil.diff);
}

#[test]
fn test_nested_create_without_parent() {
    // `newdir/` is created too, and shown, but it is not written in the diff
    let koil = update_test_dir(&["newdir/A"]).unwrap();
    assert_eq!(diff(&koil, [], ["newdir/A"]), koil.diff);
    let mut listing = test_dir_listing(&koil);
    listing.push(without_id("newdir/"));
    assert_eq!(listing, koil.listing());
    assert_eq!(
        vec![
            Action::CreateDir(test_path("newdir")),
            Action::CreateFile(test_path("newdir/A")),
        ],
        koil.compute_actions()
    );
}

#[test]
fn test_nested_create_removed_with_parent() {
    let mut koil = update_test_dir(&["newdir/A"]).unwrap();
    koil.open("newdir").unwrap();
    // without `A`, nothing is inside `newdir`, so it is not created
    koil.update(&[]).unwrap();
    assert_eq!(Vec::<Action>::new(), koil.compute_actions());
    koil.open("..").unwrap();
    assert_eq!(test_dir_listing(&koil), koil.listing());
}

#[test]
fn test_nested_create_many() {
    let mut koil = update_test_dir(&["newdir/A", "newdir/B"]).unwrap();
    assert_eq!(diff(&koil, [], ["newdir/A", "newdir/B"]), koil.diff);

    // `newdir/` is shown here, and its files are shown inside it
    let mut listing = test_dir_listing(&koil);
    listing.push(without_id("newdir/"));
    assert_eq!(listing, koil.listing());
    koil.open("newdir").unwrap();
    assert_eq!(vec![without_id("A"), without_id("B")], koil.listing());

    assert_eq!(
        vec![
            Action::CreateDir(test_path("newdir")),
            Action::CreateFile(test_path("newdir/A")),
            Action::CreateFile(test_path("newdir/B")),
        ],
        koil.compute_actions()
    );
}

#[test]
fn test_nested_create_deep() {
    let koil = update_test_dir(&["a/b/c/"]).unwrap();
    assert_eq!(diff(&koil, [], ["a/b/c/"]), koil.diff);
    assert_eq!(
        vec![
            Action::CreateDir(test_path("a")),
            Action::CreateDir(test_path("a/b")),
            Action::CreateDir(test_path("a/b/c")),
        ],
        koil.compute_actions()
    );
}

#[test]
fn test_nested_create_in_existing_dir() {
    // `dir/` already exists, so only the file is created
    let koil = update_test_dir(&["dir/A"]).unwrap();
    assert_eq!(diff(&koil, [], ["dir/A"]), koil.diff);
}

#[test]
fn test_nested_move() {
    let mut koil = test_koil();
    // move qwerty into newdir
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        with_id(id(&koil, "qwerty"), "newdir/qwerty"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(diff(&koil, [("qwerty", &["newdir/qwerty"])], []), koil.diff);
    assert_eq!(
        vec![
            Action::CreateDir(test_path("newdir")),
            Action::Rename(test_path("qwerty"), test_path("newdir/qwerty")),
        ],
        koil.compute_actions()
    );

    // the same entries again do not change anything
    koil.update(&entries).unwrap();
    assert_eq!(diff(&koil, [("qwerty", &["newdir/qwerty"])], []), koil.diff);
}

#[test]
fn test_nested_create_in_renamed_dir() {
    let mut koil = test_koil();
    let entries = [
        with_id(id(&koil, "dir"), "dir2/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
        without_id("dir2/A"),
    ];
    koil.update(&entries).unwrap();
    // `dir2/` comes from the rename, so it is not created
    assert_eq!(diff(&koil, [("dir", &["dir2"])], ["dir2/A"]), koil.diff);
}

#[test]
fn test_nested_create_inside_file_fails() {
    // `file` exists, and is not a dir
    assert_eq!(
        vec![(4, EntryErrorKind::NotADirectory("file".into()))],
        errors(update_test_dir(&["file/A"]))
    );
    // `new` is a new file, and is not a dir
    assert_eq!(
        vec![(5, EntryErrorKind::NotADirectory("new".into()))],
        errors(update_test_dir(&["new", "new/A"]))
    );
    // `X` is a file renamed or copied there
    let not_a_dir = |name: &str| EntryErrorKind::NotADirectory(name.into());
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "X");
    entries.push(without_id("X/A"));
    assert_eq!(
        vec![(4, not_a_dir("X"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    let mut entries = test_dir_listing(&koil);
    entries.push(with_id(id(&koil, "file"), "X"));
    entries[3] = with_id(id(&koil, "qwerty"), "X/qwerty");
    assert_eq!(
        vec![(3, not_a_dir("X"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    // `file` is moved away, but another file is moved there
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "f2");
    entries[2] = with_id(id(&koil, "file2"), "file");
    entries.push(without_id("file/A"));
    assert_eq!(
        vec![(4, not_a_dir("file"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
}

#[test]
fn test_nested_create_where_a_file_was() {
    // `file` is moved away or deleted, so a dir is made there for what is inside it
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "f2");
    entries.push(without_id("file/A"));
    koil.update(&entries).unwrap();
    assert_eq!(
        vec![
            Action::Rename(test_path("file"), test_path("f2")),
            Action::CreateDir(test_path("file")),
            Action::CreateFile(test_path("file/A")),
        ],
        koil.compute_actions()
    );
    // which the listing shows as a new dir
    let new_dir = koil
        .listing()
        .into_iter()
        .find(|e| e.name == Path::new("file"));
    assert_eq!(Some(without_id("file/")), new_dir);

    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries.remove(1);
    entries[2] = with_id(id(&koil, "qwerty"), "file/qwerty");
    koil.update(&entries).unwrap();
    assert_eq!(
        vec![
            Action::DeleteFile(test_path("file")),
            Action::CreateDir(test_path("file")),
            Action::Rename(test_path("qwerty"), test_path("file/qwerty")),
        ],
        koil.compute_actions()
    );
}

#[test]
fn test_nested_create_inside_file_written_elsewhere() {
    let not_a_dir = |name: &str| EntryErrorKind::NotADirectory(name.into());
    // the file is written first, and what is inside it after
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "dir/sub");
    koil.update(&entries).unwrap();
    let mut entries = koil.listing();
    entries.push(without_id("dir/sub/A"));
    assert_eq!(
        vec![(3, not_a_dir("dir/sub"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );

    // what is inside it first, and the file after, which the error is about then
    let mut koil = update_test_dir(&["dir/sub/A"]).unwrap();
    let mut entries = koil.listing();
    entries.push(without_id("dir/sub"));
    assert_eq!(
        vec![(4, not_a_dir("dir/sub"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    let mut entries = koil.listing();
    entries[1] = with_id(id(&koil, "file"), "dir/sub");
    assert_eq!(
        vec![(1, not_a_dir("dir/sub"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    // but it can be a dir
    let mut entries = koil.listing();
    entries.push(without_id("dir/sub/"));
    koil.update(&entries).unwrap();
}

/// A dir is made where a file was moved away or deleted, for what goes in it, so nothing else can
/// be there, though the file still is on disk: applying failed halfway
#[test]
fn test_file_where_a_file_becomes_a_dir() {
    for deleted in [false, true] {
        let mut koil = test_koil();
        let (file, qwerty) = (id(&koil, "file"), id(&koil, "qwerty"));
        let mut entries = test_dir_listing(&koil);
        if deleted {
            entries[1] = without_id("file/A");
        } else {
            entries[1] = with_id(file, "file/A");
        }
        koil.update(&entries).unwrap();
        // the new dir's entry is last
        let listing = koil.listing();
        assert_eq!(Some(&without_id("file/")), listing.last());
        for other in [with_id(qwerty, "file"), without_id("file")] {
            let mut entries = listing.clone();
            entries[3] = other;
            assert_eq!(
                vec![(3, EntryErrorKind::NotADirectory("file".into()))],
                errors(koil.update(&entries).map(|_| koil.clone())),
                "deleted: {deleted}"
            );
        }
        // but the dir itself, or a dir, can
        koil.update(&listing).unwrap();
        let mut entries = listing.clone();
        entries[3] = with_id(id(&koil, "dir"), "file");
        entries.remove(0);
        koil.update(&entries).unwrap();
    }
}

#[test]
fn test_invalid_names_fail() {
    let mut names = vec!["..", ".", "../A", "/A", "./A", "a/../b", "a/./b", ""];
    // `\` is a separator there too, and `C:` a drive
    if cfg!(windows) {
        names.extend([r"..\A", r"\A", r"a\.\b", "C:A", "C:/A"]);
        // in the middle too, where it would take the place of all before it
        names.extend(["a/C:/b", "a/C:b", r"a\C:", "file:///C:/dir/A"]);
    }
    for name in names {
        assert_eq!(
            vec![(4, EntryErrorKind::InvalidName(name.into()))],
            errors(update_test_dir(&[name])),
            "{name} should be invalid"
        );
    }
}

#[test]
fn test_nested_duplicates_fail() {
    let duplicate = |path: &str, first| EntryErrorKind::Duplicate {
        path: path.into(),
        first,
    };
    assert_eq!(
        vec![(5, duplicate("new", 4))],
        errors(update_test_dir(&["new/", "new"]))
    );
    assert_eq!(
        vec![(5, duplicate("new/A", 4))],
        errors(update_test_dir(&["new/A", "new/A"]))
    );
    // `dir/` is already the first entry
    assert_eq!(
        vec![(4, duplicate("dir", 0))],
        errors(update_test_dir(&["dir"]))
    );
}

#[test]
fn test_unknown_ids_fail() {
    // `dir/inside` has an ID only once `dir` is opened
    for unknown in [Id(4), Id(999), Id(u64::MAX)] {
        let mut koil = test_koil();
        let mut entries = test_dir_listing(&koil);
        entries.push(with_id(unknown, "new"));
        assert_eq!(
            vec![(4, EntryErrorKind::UnknownId(unknown))],
            errors(koil.update(&entries).map(|_| koil.clone()))
        );
    }
}

#[test]
fn test_every_error_is_reported() {
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        with_id(Id(999), "x"),
        without_id("../a"),
        without_id("dir"),
        keep(&koil, "file"),
        without_id("file/B"),
        keep(&koil, "qwerty"),
    ];
    assert_eq!(
        vec![
            (1, EntryErrorKind::UnknownId(Id(999))),
            (2, EntryErrorKind::InvalidName("../a".into())),
            (
                3,
                EntryErrorKind::Duplicate {
                    path: "dir".into(),
                    first: 0
                }
            ),
            (5, EntryErrorKind::NotADirectory("file".into())),
        ],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
}

#[test]
fn test_listing_ids_point_to_paths() {
    let koil = test_koil();
    for entry in koil.listing() {
        let path = koil.path_of(entry.id.unwrap()).unwrap();
        assert_eq!(test_path(entry.name.to_str().unwrap()), path);
        assert_eq!(entry.id, koil.id_of(path));
    }
    assert_eq!(None, koil.path_of(Id(999)));
    assert_eq!(None, koil.id_of(&test_path("made/up")));
}

#[test]
fn test_path_of_renamed_is_the_original() {
    let mut koil = test_koil();
    let qwerty = id(&koil, "qwerty");
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        with_id(qwerty, "renamed"),
    ];
    koil.update(&entries).unwrap();
    assert!(koil.listing().contains(&with_id(qwerty, "renamed")));
    assert_eq!(Some(test_path("qwerty").as_path()), koil.path_of(qwerty));
}

// ── name warnings and errors ─────────────────────────────────────────────────

/// Update `test_dir` with its unchanged listing + new entries `extra`, and return what it gives
fn update_with(extra: &[&str]) -> Result<Vec<EntryWarning>, UpdateError> {
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries.extend(extra.iter().map(|name| without_id(name)));
    koil.update(&entries)
}

fn entry_warning(entry: usize, kind: EntryWarningKind) -> EntryWarning {
    EntryWarning { entry, kind }
}

#[test]
fn test_name_warnings() {
    assert_eq!(
        vec![
            entry_warning(
                4,
                EntryWarningKind::ShellCharacter {
                    name: "a$b".into(),
                    chars: "$".into()
                }
            ),
            entry_warning(6, EntryWarningKind::LeadingDash { name: "-x".into() }),
        ],
        update_with(&["a$b", "fine", "-x"]).unwrap()
    );
}

#[test]
fn test_windows_names() {
    let kind = EntryWarningKind::WindowsCharacter {
        name: "a<b".into(),
        chars: "<".into(),
    };
    match cfg!(windows) {
        // which Windows can not create
        true => assert_eq!(
            vec![(4, EntryErrorKind::WindowsName(kind))],
            errors(update_test_dir(&["a<b"]))
        ),
        false => assert_eq!(vec![entry_warning(4, kind)], update_with(&["a<b"]).unwrap()),
    }
}

#[test]
fn test_name_warnings_for_new_dirs() {
    // every part that does not exist yet is checked, but `dir` exists
    assert_eq!(
        vec![entry_warning(
            4,
            EntryWarningKind::LeadingDash { name: "-x".into() }
        )],
        update_with(&["dir/-x"]).unwrap()
    );
    assert_eq!(
        vec![
            entry_warning(4, EntryWarningKind::LeadingDash { name: "-y".into() }),
            entry_warning(4, EntryWarningKind::LeadingDash { name: "-x".into() }),
        ],
        update_with(&["-x/-y"]).unwrap()
    );
}

#[test]
fn test_rename_warnings() {
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        with_id(id(&koil, "file2"), "dir/file2"),
        with_id(id(&koil, "qwerty"), "q$"),
    ];
    assert_eq!(
        vec![entry_warning(
            3,
            EntryWarningKind::ShellCharacter {
                name: "q$".into(),
                chars: "$".into()
            }
        )],
        koil.update(&entries).unwrap()
    );
}

#[test]
fn test_existing_names_do_not_warn() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("-a$b"), "").unwrap();
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    assert_eq!(
        Vec::<EntryWarning>::new(),
        koil.update(&koil.listing()).unwrap()
    );
    // a copy has a new name, but its name is fine
    let mut entries = koil.listing();
    entries.push(with_id(id(&koil, "-a$b"), "fine"));
    assert_eq!(Vec::<EntryWarning>::new(), koil.update(&entries).unwrap());
}

#[test]
fn test_name_errors() {
    let errors = |result: Result<Vec<EntryWarning>, UpdateError>| {
        let err = result.expect_err("the update should fail");
        err.errors
            .into_iter()
            .map(|e| (e.entry, e.kind))
            .collect::<Vec<_>>()
    };
    let control = |name: &str| EntryErrorKind::ControlCharacter {
        name: name.into(),
        char: '\t',
    };
    assert_eq!(vec![(4, control("a\tb"))], errors(update_with(&["a\tb"])));
    assert_eq!(vec![(4, control("a\tb"))], errors(update_with(&["a\tb/x"])));
}

#[test]
fn test_update_error_has_warnings() {
    let err = update_with(&["-x", "a\tb"]).unwrap_err();
    assert_eq!(1, err.errors.len());
    assert_eq!(
        vec![entry_warning(
            4,
            EntryWarningKind::LeadingDash { name: "-x".into() }
        )],
        err.warnings
    );
}

#[test]
fn test_check_changes_nothing() {
    let koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries.push(without_id("-x"));
    assert_eq!(1, koil.check(&entries).unwrap().len());
    assert_eq!(Diff::default(), koil.diff);

    entries.push(without_id("a\tb"));
    assert!(koil.check(&entries).is_err());
}

#[test]
fn test_already_exists() {
    let exists = |name: &str| EntryErrorKind::AlreadyExists(name.into());
    // `.hidden` is not shown, but it is there
    assert_eq!(
        vec![(4, exists(".hidden"))],
        errors(update_test_dir(&[".hidden"]))
    );
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        with_id(id(&koil, "qwerty"), ".hidden"),
    ];
    assert_eq!(
        vec![(3, exists(".hidden"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );

    // a glob only shows some files, but the others are still there
    let mut koil = glob_koil("file*");
    let entries = [keep(&koil, "file"), with_id(id(&koil, "file2"), "qwerty")];
    assert_eq!(
        vec![(1, exists("qwerty"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
}

#[test]
fn test_already_written_elsewhere() {
    let exists = |name: &str| EntryErrorKind::AlreadyExists(name.into());
    // `dir/A` is new, but the listing of `test_dir` does not show it, so it can be written
    // again, which would make two things at one path, and fail halfway through an apply
    let mut koil = update_test_dir(&["dir/A"]).unwrap();
    let entries = [
        keep(&koil, "dir/"),
        with_id(id(&koil, "file"), "dir/A"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
    ];
    assert_eq!(
        vec![(1, exists("dir/A"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    // the same with a rename first, and something new written after
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        with_id(id(&koil, "file"), "dir/A"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
    ];
    koil.update(&entries).unwrap();
    let mut entries = test_dir_listing(&koil);
    entries.retain(|e| e.name != Path::new("file"));
    entries.push(without_id("dir/A"));
    assert_eq!(
        vec![(3, exists("dir/A"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );

    // and in the listing of `dir`, which shows it
    let mut koil = update_test_dir(&["dir/A"]).unwrap();
    koil.open(test_path("dir")).unwrap();
    let entries = [keep(&koil, "inside"), without_id("A")];
    assert_eq!(koil.listing(), entries);
    koil.update(&entries).unwrap();

    // what was already written there, written again
    let mut koil = update_test_dir(&["dir/A"]).unwrap();
    let mut entries = test_dir_listing(&koil);
    entries.push(without_id("dir/A"));
    koil.update(&entries).unwrap();
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "dir/A");
    koil.update(&entries).unwrap();
    koil.update(&entries).unwrap();
}

#[test]
fn test_not_already_exists() {
    // deleted, then created again
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
        without_id("file"),
    ];
    koil.update(&entries).unwrap();

    // swapped
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        with_id(id(&koil, "file"), "file2"),
        with_id(id(&koil, "file2"), "file"),
        keep(&koil, "qwerty"),
    ];
    koil.update(&entries).unwrap();

    // a dir that is already there (but hidden), since `mkdir -p` does nothing to it
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join(".cache")).unwrap();
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    koil.update(&[without_id(".cache/")]).unwrap();
    // nor is it pending, or listed twice once hidden entries are shown
    assert!(!koil.has_changes());
    koil.set_settings(Settings {
        show_hidden: true,
        ..Settings::default()
    })
    .unwrap();
    assert_eq!(vec![keep(&koil, ".cache/")], koil.listing());
    koil.set_settings(Settings::default()).unwrap();
    // but not a file
    assert_eq!(
        vec![(0, EntryErrorKind::AlreadyExists(".cache".into()))],
        errors(koil.update(&[without_id(".cache")]).map(|_| koil.clone()))
    );
}

/// A dir written in a listing that shows it, once something else made it
#[test]
fn test_new_dir_made_by_others() {
    let (temp, mut koil) = koil_with(&["d/", "e/", "e/x"]);
    koil.update(&[
        keep(&koil, "d/"),
        with_id(id(&koil, "e"), "f"),
        without_id("e/"),
        without_id("n/"),
        without_id("n/a"),
    ])
    .unwrap();
    koil.open("d").unwrap();
    fs::create_dir(temp.path().join("n")).unwrap();
    koil.open("..").unwrap();
    // the new `e` stays, as the one there is renamed
    assert_eq!(
        vec!["move e -> f", "create n/a", "create e/"],
        changes(&koil)
    );
    let listing = koil.listing();
    koil.update(&listing).unwrap();
    assert_eq!(listing, koil.listing());
}

/// Names are one on Windows where the disk says so, by its own table: what Unicode takes for two
/// cases of a letter can be two names there, which were refused as one
#[cfg(windows)]
#[test]
fn test_names_that_only_unicode_takes_for_one() {
    for (a, b) in [
        ("ß", "ẞ"),
        ("Σ", "ς"),
        ("ǆ", "ǅ"),
        ("𐐀", "𐐨"),
        ("É", "é"),
        ("σ", "Σ"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let names = [a, b].map(|letter| format!("t{letter}.txt"));
        fs::write(temp.path().join(&names[0]), "").unwrap();
        let one = temp.path().join(&names[1]).exists();
        assert_eq!(["É", "σ"].contains(&a), one, "{a} {b}");
        fs::remove_file(temp.path().join(&names[0])).unwrap();

        let mut koil = Koil::default();
        koil.open(temp.path()).unwrap();
        let entries = names.each_ref().map(|name| without_id(name));
        assert_eq!(one, koil.update(&entries).is_err(), "{a} {b}");
        if !one {
            koil.apply().unwrap();
            assert!(names.iter().all(|name| temp.path().join(name).exists()));
        }
    }
}

#[test]
fn test_already_exists_ignoring_case() {
    // only on filesystems that ignore case, like the default one on macOS
    if !test_path("FILE").exists() {
        return;
    }
    let exists = EntryErrorKind::AlreadyExists("FILE".into());
    assert_eq!(vec![(4, exists)], errors(update_test_dir(&["FILE"])));

    // but a rename that only changes the case is fine
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        with_id(id(&koil, "file"), "FILE"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
    ];
    koil.update(&entries).unwrap();
}

/// The changes of `koil`, with names in its open dir
fn changes(koil: &Koil) -> Vec<String> {
    (koil.changes().iter())
        .map(|c| (c.action).message(|p| koil.relative(p).unwrap().display().to_string()))
        .collect()
}

/// A temp dir with `files` (dirs end with `/`), and Koil with it open
fn koil_with(files: &[&str]) -> (tempfile::TempDir, Koil) {
    let temp = tempfile::tempdir().unwrap();
    for file in files {
        match file.strip_suffix('/') {
            Some(dir) => fs::create_dir_all(temp.path().join(dir)).unwrap(),
            None => fs::write(temp.path().join(file), file).unwrap(),
        }
    }
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    (temp, koil)
}

/// Whether names that only differ in case are one in `koil`'s open dir, where it has `a`
fn ignores_case(koil: &Koil) -> bool {
    koil.current_dir().join("A").exists()
}

#[test]
fn test_case_changed_and_copied() {
    // `a` in another case is `a` itself, so the other path is the copy, whichever is last
    let (_temp, mut koil) = koil_with(&["a", "b"]);
    if !ignores_case(&koil) {
        return;
    }
    let (a, b) = (id(&koil, "a"), keep(&koil, "b"));
    for names in [["A", "c"], ["c", "A"]] {
        let entries = [with_id(a, names[0]), with_id(a, names[1]), b.clone()];
        koil.update(&entries).unwrap();
        assert_eq!(vec!["copy a -> c", "move a -> A"], changes(&koil));
        assert_eq!(None, koil.copied_from(&koil.current_dir().join("A")));
    }
    koil.apply().unwrap();
    assert_eq!(vec!["A", "b", "c"], names(&koil));
    koil.undo().unwrap();
    assert_eq!(vec!["a", "b"], names(&koil));
}

#[test]
fn test_case_taken_by_one_that_is_copied() {
    // `D` stays where it is, so nothing can be renamed to `d`
    let (_temp, mut koil) = koil_with(&["a", "D"]);
    if !ignores_case(&koil) {
        return;
    }
    let entries = [
        with_id(id(&koil, "a"), "d"),
        keep(&koil, "D"),
        with_id(id(&koil, "D"), "e"),
    ];
    assert_eq!(
        vec![(0, EntryErrorKind::AlreadyExists("d".into()))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
}

#[test]
fn test_names_that_are_one_on_disk() {
    let (_temp, mut koil) = koil_with(&["a", "dir/", "dir/x"]);
    if !ignores_case(&koil) {
        return;
    }
    let duplicate = |path: &str, first| EntryErrorKind::Duplicate {
        path: path.into(),
        first,
    };
    // written twice, in one listing
    let mut entries = koil.listing();
    entries.extend([without_id("New"), without_id("new")]);
    let written_twice = vec![(3, duplicate("new", 2))];
    assert_eq!(
        written_twice,
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    // on macOS, also with an accent written in another way (`é`, and `e` with the accent)
    if cfg!(target_os = "macos") {
        let mut entries = koil.listing();
        entries.extend([without_id("caf\u{e9}"), without_id("cafe\u{301}")]);
        let written_twice = vec![(3, duplicate("cafe\u{301}", 2))];
        assert_eq!(
            written_twice,
            errors(koil.update(&entries).map(|_| koil.clone()))
        );
    }
    // or in another
    let mut entries = koil.listing();
    entries.push(without_id("dir/New"));
    koil.update(&entries).unwrap();
    koil.open("dir").unwrap();
    let mut entries = koil.listing();
    entries.push(without_id("other"));
    entries[1].name = "NEW".into();
    koil.update(&entries).unwrap();
    assert_eq!(vec!["x", "NEW", "other"], names(&koil));
}

#[test]
fn test_case_of_a_copy_and_of_a_file_with_something_in_it() {
    let (_temp, mut koil) = koil_with(&["a", "b"]);
    if !ignores_case(&koil) {
        return;
    }
    // `a` stays, so it can not be copied to `A`
    let (a, b) = (keep(&koil, "a"), keep(&koil, "b"));
    let copied = [a.clone(), b.clone(), with_id(a.id.unwrap(), "A")];
    assert_eq!(
        vec![(2, EntryErrorKind::AlreadyExists("A".into()))],
        errors(koil.update(&copied).map(|_| koil.clone()))
    );
    // nothing goes in a file, whose name is written in another case
    let not_a_dir = |name: &str| EntryErrorKind::NotADirectory(name.into());
    let new = [a.clone(), b.clone(), without_id("d/N/x"), without_id("d/n")];
    assert_eq!(
        vec![(2, not_a_dir("d/N"))],
        errors(koil.update(&new).map(|_| koil.clone()))
    );
    let renamed = [with_id(a.id.unwrap(), "A"), b, without_id("a/x")];
    assert_eq!(
        vec![(2, not_a_dir("a"))],
        errors(koil.update(&renamed).map(|_| koil.clone()))
    );
}

/// A new file written once more as a dir, where the listing of its dir does not show it, is not
/// the same one
#[test]
fn test_new_file_and_dir_at_one_path() {
    let (_temp, mut koil) = koil_with(&["dir/"]);
    let dir = keep(&koil, "dir/");
    koil.update(&[dir.clone(), without_id("dir/x")]).unwrap();
    koil.update(&[dir.clone(), without_id("dir/x")]).unwrap();
    assert_eq!(
        vec![(1, EntryErrorKind::AlreadyExists("dir/x".into()))],
        errors(
            koil.update(&[dir, without_id("dir/x/")])
                .map(|_| koil.clone())
        )
    );
}

#[test]
fn test_new_names_in_another_case() {
    let (_temp, mut koil) = koil_with(&["a", "B"]);
    if !ignores_case(&koil) {
        return;
    }
    // the same new file, written once more in a later update
    let (a, b) = (keep(&koil, "a"), keep(&koil, "B"));
    let update =
        |koil: &mut Koil, name: &str| koil.update(&[a.clone(), b.clone(), without_id(name)]);
    update(&mut koil, "new/x").unwrap();
    assert_eq!(
        vec![(2, EntryErrorKind::AlreadyExists("new/X".into()))],
        errors(update(&mut koil.clone(), "new/X").map(|_| koil.clone()))
    );
    // a new dir is the one something new goes in, and takes the place of a file as it is written
    let entries = [
        a.clone(),
        with_id(b.id.unwrap(), "b/f"),
        without_id("b/"),
        without_id("new/"),
        without_id("New/y"),
    ];
    koil.update(&entries).unwrap();
    let mut made = changes(&koil);
    made.sort();
    assert_eq!(
        vec![
            "create b/",
            "create new/",
            "create new/x",
            "create new/y",
            "move B -> b/f"
        ],
        made
    );
    koil.update(&koil.listing()).unwrap();
    koil.apply().unwrap();
    assert_eq!(vec!["b/", "new/", "a"], names(&koil));
    // nor is one that is listed already
    let mut entries = koil.listing();
    entries.push(without_id("NEW/"));
    assert_eq!(
        vec![(3, EntryErrorKind::AlreadyExists("NEW".into()))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
}

#[test]
fn test_dir_written_in_another_case() {
    // what goes in `DIR` goes in `dir`, and with it where that is renamed to
    let (temp, mut koil) = koil_with(&["a", "dir/", "dir/x"]);
    if !ignores_case(&koil) {
        return;
    }
    let entries = [
        with_id(id(&koil, "a"), "DIR/a"),
        with_id(id(&koil, "dir"), "other/"),
        without_id("Made/one"),
        without_id("made/two"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(
        vec![
            "move a -> dir/a",
            "create Made/",
            "move dir -> other",
            "create Made/one",
            "create Made/two"
        ],
        changes(&koil)
    );
    koil.apply().unwrap();
    assert!(temp.path().join("other/a").exists());
    assert!(!koil.has_changes());
}

#[test]
fn test_case_of_what_makes_room() {
    // `b` goes away before `a` is renamed to `B`, and they can be swapped
    let (temp, mut koil) = koil_with(&["a", "b"]);
    if !ignores_case(&koil) {
        return;
    }
    let read = |name: &str| fs::read_to_string(temp.path().join(name)).unwrap();
    let (a, b) = (id(&koil, "a"), id(&koil, "b"));
    koil.update(&[with_id(a, "B"), with_id(b, "c")]).unwrap();
    assert_eq!(vec!["move b -> c", "move a -> B"], changes(&koil));
    assert_eq!(vec![0], koil.changes()[1].needs);
    koil.apply().unwrap();
    assert_eq!(("a", "b"), (read("B").as_str(), read("c").as_str()));
    koil.undo().unwrap();
    let (a, b) = (id(&koil, "a"), id(&koil, "b"));
    koil.update(&[with_id(a, "B"), with_id(b, "A")]).unwrap();
    koil.apply().unwrap();
    assert_eq!(vec!["A", "B"], names(&koil));
    assert_eq!(("a", "b"), (read("B").as_str(), read("A").as_str()));
    koil.undo().unwrap();
    assert_eq!(vec!["a", "b"], names(&koil));
}

#[test]
fn test_undo_a_changed_case() {
    let (_temp, mut koil) = koil_with(&["src/", "src/readme"]);
    // a file's case, and the dir it is in, which has moved when that is checked
    koil.open("src").unwrap();
    koil.update(&[with_id(id(&koil, "readme"), "README")])
        .unwrap();
    koil.open("..").unwrap();
    koil.update(&[with_id(id(&koil, "src"), "lib/")]).unwrap();
    koil.apply().unwrap();
    assert_eq!(None, koil.undoable().unwrap()[0].blocked);
    koil.undo().unwrap();
    koil.open("src").unwrap();
    assert_eq!(vec!["readme"], names(&koil));
    if !koil.current_dir().join("README").exists() {
        return;
    }
    // renamed, then something new at its name in another case, which has to be undone first
    koil.update(&[with_id(id(&koil, "readme"), "other")])
        .unwrap();
    koil.apply().unwrap();
    koil.update(&[keep(&koil, "other"), without_id("ReadMe")])
        .unwrap();
    koil.apply().unwrap();
    let undoable = koil.undoable().unwrap();
    assert_eq!(
        (vec![1], None),
        (undoable[0].needs.clone(), undoable[0].blocked.clone())
    );
    let history = koil.history().to_vec();
    koil.undo_only(&history, &[]).unwrap();
    assert_eq!(vec!["readme"], names(&koil));
}

#[test]
fn test_case_changed_by_another_program() {
    let (_temp, mut koil) = koil_with(&["a", "b", "c", "d/", "d/x"]);
    if !ignores_case(&koil) {
        return;
    }
    let root = koil.current_dir().to_path_buf();
    // each is still there by the name it had, so nothing says it was renamed
    let to_case = |from: &str, to: &str| fs::rename(root.join(from), root.join(to)).unwrap();
    let entries = [
        with_id(id(&koil, "a"), "d/a"),
        keep(&koil, "c"),
        keep(&koil, "d/"),
    ];
    koil.update(&entries).unwrap();
    to_case("a", "A");
    to_case("b", "B");
    to_case("c", "C");
    koil.open(&root).unwrap();
    // what is moved away and deleted is not listed as new, next to its change
    assert_eq!(vec!["d/", "C"], names(&koil));
    assert_eq!(vec!["delete B", "move A -> d/a"], changes(&koil));
    koil.apply().unwrap();
    assert_eq!(vec!["d/", "C"], names(&koil));
    assert_eq!("a", fs::read_to_string(root.join("d/a")).unwrap());
    koil.undo().unwrap();
    assert_eq!(vec!["d/", "A", "B", "C"], names(&koil));

    // the dir that a change is in
    koil.open("d").unwrap();
    koil.update(&[with_id(id(&koil, "x"), "y"), without_id("new")])
        .unwrap();
    to_case("d", "D");
    koil.open(root.join("D")).unwrap();
    assert_eq!(vec!["y", "new"], names(&koil));
    assert_eq!(vec!["move x -> y", "create new"], changes(&koil));

    // to a name that koil had for it before
    koil.discard_only(&koil.compute_actions()).unwrap();
    koil.open(&root).unwrap();
    to_case("A", "a");
    koil.open(&root).unwrap();
    koil.update(&[
        with_id(id(&koil, "a"), "z"),
        keep(&koil, "B"),
        keep(&koil, "C"),
        keep(&koil, "D/"),
    ])
    .unwrap();
    to_case("a", "A");
    koil.open(&root).unwrap();
    assert_eq!(vec!["D/", "B", "C", "z"], names(&koil));
    assert_eq!(vec!["move A -> z"], changes(&koil));
}

#[test]
fn test_undo_the_open_dirs_changed_case() {
    let (_temp, mut koil) = koil_with(&["a", "d/", "d/e/"]);
    if !ignores_case(&koil) {
        return;
    }
    let root = koil.current_dir().to_path_buf();
    koil.open("d").unwrap();
    koil.update(&[with_id(id(&koil, "e"), "E/")]).unwrap();
    koil.open("e").unwrap();
    koil.update(&[without_id("f")]).unwrap();
    // only the dir's rename, so what is in it is left, by how it is written now
    let rename = |a: &Action| matches!(a, Action::Rename(..));
    let picked: Vec<Action> = koil.compute_actions().into_iter().filter(rename).collect();
    koil.apply_only(&picked, &[]).unwrap();
    let in_d = || -> Vec<_> {
        let entries = fs::read_dir(root.join("d")).unwrap();
        entries.map(|entry| entry.unwrap().file_name()).collect()
    };
    assert_eq!(vec!["E"], in_d());
    assert_eq!(vec!["f"], names(&koil));
    koil.apply().unwrap();
    koil.undo().unwrap();
    koil.undo().unwrap();
    assert_eq!(vec!["e"], in_d());
}

#[test]
fn test_temp_names_in_two_cases() {
    // `E` goes in the dir that is copied to `e`, and each waits in a temp path next to it
    let (_temp, mut koil) = koil_with(&["a", "E", "g/", "g/x"]);
    let root = koil.current_dir().to_path_buf();
    let e = id(&koil, "E");
    let entries = [
        keep(&koil, "a"),
        keep(&koil, "g/"),
        with_id(id(&koil, "g"), "e/"),
        with_id(e, "copy"),
        with_id(e, "e/D/b"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    assert_eq!("E", fs::read_to_string(root.join("e/D/b")).unwrap());
    assert_eq!("g/x", fs::read_to_string(root.join("e/x")).unwrap());
    koil.undo().unwrap();
    assert_eq!(vec!["g/", "E", "a"], names(&koil));
}

#[test]
fn test_same_rename_after_each_update() {
    // the listing sorts what is written, but what the entry is renamed to stays the same
    let (_temp, mut koil) = koil_with(&["a/", "b"]);
    let a = id(&koil, "a");
    let entries = [with_id(a, "y/"), with_id(a, "x/"), keep(&koil, "b")];
    koil.update(&entries).unwrap();
    let first = vec!["copy a -> y", "move a -> x"];
    assert_eq!(first, changes(&koil));
    for _ in 0..2 {
        koil.update(&koil.listing()).unwrap();
        assert_eq!(first, changes(&koil));
    }
    // until that name is gone
    koil.update(&[with_id(a, "y/"), with_id(a, "z/"), keep(&koil, "b")])
        .unwrap();
    assert_eq!(vec!["copy a -> y", "move a -> z"], changes(&koil));
}

/// Two names of one file (hard links) are two entries: neither can be renamed to the other's,
/// which would leave both, nor is the other's free once one is renamed
#[test]
fn test_hard_links_are_not_one_entry() {
    let (temp, mut koil) = koil_with(&["a", "x", "dir/"]);
    fs::hard_link(temp.path().join("a"), temp.path().join("dir/b")).unwrap();
    let exists = EntryErrorKind::AlreadyExists("dir/b".into());
    let (a, x, dir) = (id(&koil, "a"), id(&koil, "x"), keep(&koil, "dir/"));
    let onto = [with_id(a, "dir/b"), keep(&koil, "x"), dir.clone()];
    assert_eq!(
        vec![(0, exists.clone())],
        errors(koil.update(&onto).map(|_| koil.clone()))
    );
    let where_it_is = [with_id(a, "c"), with_id(x, "dir/b"), dir];
    assert_eq!(
        vec![(1, exists)],
        errors(koil.update(&where_it_is).map(|_| koil.clone()))
    );
    // nor by a step of its own
    let root = koil.current_dir().to_path_buf();
    let error = Action::Rename(root.join("a"), root.join("dir/b")).run();
    assert_eq!(io::ErrorKind::AlreadyExists, error.unwrap_err().kind());
}

#[test]
fn test_into_itself() {
    let into_itself = |name: &str| EntryErrorKind::IntoItself(name.into());
    // a copy of `dir` inside it
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries.push(with_id(id(&koil, "dir"), "dir/copy/"));
    assert_eq!(
        vec![(4, into_itself("dir/copy"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );

    // a move deeper inside it
    let mut koil = test_koil();
    let entries = [
        with_id(id(&koil, "dir"), "dir/new/moved/"),
        keep(&koil, "file"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
    ];
    assert_eq!(
        vec![(0, into_itself("dir/new/moved"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );

    // written in its own listing, with its ID from the listing above
    let mut koil = test_koil();
    let dir = id(&koil, "dir");
    koil.open("dir").unwrap();
    let entries = [keep(&koil, "inside"), with_id(dir, "copy/")];
    assert_eq!(
        vec![(1, into_itself("copy"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );

    // on a filesystem that ignores case, `DIR` is `dir`
    if test_path("DIR").exists() {
        let mut koil = test_koil();
        let mut entries = test_dir_listing(&koil);
        entries.push(with_id(id(&koil, "dir"), "DIR/copy/"));
        assert_eq!(
            vec![(4, into_itself("DIR/copy"))],
            errors(koil.update(&entries).map(|_| koil.clone()))
        );
    }

    // but a copy next to it is fine
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries.push(with_id(id(&koil, "dir"), "dir2/"));
    koil.update(&entries).unwrap();
}

#[test]
fn test_into_itself_through_other_moves() {
    let into_itself = |name: &str| EntryErrorKind::IntoItself(name.into());
    let temp = tempfile::tempdir().unwrap();
    for dir in ["A", "B", "C"] {
        fs::create_dir(temp.path().join(dir)).unwrap();
    }
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    // each goes into the other, and then with it, again and again
    let entries = [
        with_id(id(&koil, "A"), "B/A/"),
        with_id(id(&koil, "B"), "A/B/"),
        keep(&koil, "C/"),
    ];
    assert_eq!(
        vec![(0, into_itself("B/A")), (1, into_itself("A/B"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    // but a copy is made before the dirs move, so it stays where it is
    let entries = [
        keep(&koil, "A/"),
        with_id(id(&koil, "A"), "B/A/"),
        with_id(id(&koil, "B"), "A/B/"),
        keep(&koil, "C/"),
    ];
    koil.check(&entries).unwrap();

    // also when one of them is written in another listing: `A` in `B`, `B` in `C`, and `C`
    // in `A`, where it is a copy while it is still in the listing above
    let a = id(&koil, "A");
    let b = id(&koil, "B");
    let entries = [with_id(a, "B/A/"), with_id(b, "C/B/"), keep(&koil, "C/")];
    koil.update(&entries).unwrap();
    let c = id(&koil, "C");
    koil.open(temp.path().join("A")).unwrap();
    koil.update(&[with_id(c, "C/")]).unwrap();
    // and a move once it is not
    koil.open(temp.path()).unwrap();
    let entries = [with_id(a, "B/A/"), with_id(b, "C/B/")];
    assert_eq!(
        vec![(0, into_itself("B/A")), (1, into_itself("C/B"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
}

/// A dir that takes the place of a deleted one, or that another goes through, is not that one
#[test]
fn test_into_a_dir_that_takes_a_place() {
    // `b` is deleted, and `a` renamed to it, with a new file in it
    let (temp, mut koil) = koil_with(&["a/", "a/1", "b/", "b/2"]);
    let a = id(&koil, "a");
    koil.update(&[with_id(a, "b/"), without_id("a/new")])
        .unwrap();
    koil.apply().unwrap();
    assert!(temp.path().join("b/new").exists());
    assert!(!temp.path().join("b/2").exists());

    // `b/in` goes out of `b`, which is deleted, with a new file in it
    let (temp, mut koil) = koil_with(&["b/", "b/in/", "b/2"]);
    koil.open("b").unwrap();
    let inside = id(&koil, "in");
    koil.update(&[keep(&koil, "2")]).unwrap();
    koil.open("..").unwrap();
    koil.update(&[with_id(inside, "out/"), without_id("b/in/new")])
        .unwrap();
    koil.apply().unwrap();
    assert!(temp.path().join("out/new").exists());

    // `c` goes into `a`, which is renamed to `c`
    let (temp, mut koil) = koil_with(&["a/", "a/1", "c/", "c/2"]);
    let entries = [
        with_id(id(&koil, "a"), "c/"),
        with_id(id(&koil, "c"), "a/c/"),
    ];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    assert!(temp.path().join("c/1").exists());
    assert!(temp.path().join("c/c/2").exists());
    koil.undo().unwrap();
    assert_eq!(vec!["a/", "c/"], names(&koil));
}

/// What a dir that is renamed or copied brings with it takes the names it has there
#[test]
fn test_taken_in_a_dir_that_goes_there() {
    let exists = |name: &str| EntryErrorKind::AlreadyExists(name.into());
    let files = ["a/", "a/x", "a/sub/", "a/sub/z", "y"];
    let check = |koil: &Koil, entries: &[Entry]| {
        let mut koil = koil.clone();
        errors(koil.update(entries).map(|_| koil))
    };
    let (temp, mut koil) = koil_with(&files);
    let (a, y) = (id(&koil, "a"), id(&koil, "y"));
    for copied in [false, true] {
        let dir = |more: &[Entry]| {
            let mut entries = vec![with_id(a, "b/")];
            entries.extend(copied.then(|| keep(&koil, "a/")));
            entries.extend(more.to_vec());
            entries
        };
        let at = 1 + usize::from(copied);
        let taken = |name| vec![(at, exists(name))];
        assert_eq!(taken("b/x"), check(&koil, &dir(&[without_id("b/x")])));
        assert_eq!(taken("b/x"), check(&koil, &dir(&[with_id(y, "b/x")])));
        assert_eq!(taken("b/sub"), check(&koil, &dir(&[without_id("b/sub")])));
        // nor can anything go in a file it brings
        let in_file = EntryErrorKind::NotADirectory("b/x".into());
        assert_eq!(
            vec![(at, in_file)],
            check(&koil, &dir(&[without_id("b/x/new")]))
        );
        // but other names are free, and a new dir there is the one it brings
        let fine = [
            without_id("b/new"),
            without_id("b/sub/"),
            without_id("b/sub/new"),
        ];
        koil.check(&dir(&fine)).unwrap();
    }

    // a name is free once what has it goes from the dir, but not in a copy of it
    koil.open("a").unwrap();
    koil.update(&[keep(&koil, "sub/")]).unwrap();
    koil.open("..").unwrap();
    koil.update(&[with_id(a, "b/"), with_id(y, "b/x")]).unwrap();
    let copied = [keep(&koil, "a/"), with_id(a, "b/"), with_id(y, "b/x")];
    assert_eq!(vec![(2, exists("b/x"))], check(&koil, &copied));
    koil.update(&[with_id(a, "b/"), with_id(y, "b/x")]).unwrap();
    koil.apply().unwrap();
    assert_eq!("y", fs::read_to_string(temp.path().join("b/x")).unwrap());

    // two that go to one path, one of them in the dir as it is now
    let (_temp, mut koil) = koil_with(&files);
    let (a, y) = (id(&koil, "a"), id(&koil, "y"));
    let entries = [with_id(a, "b/"), without_id("a/new"), with_id(y, "b/new")];
    assert_eq!(vec![(2, exists("b/new"))], check(&koil, &entries));
    // also when one is a new dir that nothing says to make but what goes in it
    let entries = [with_id(a, "b/"), without_id("a/d/new"), with_id(y, "b/d")];
    assert_eq!(vec![(2, exists("b/d"))], check(&koil, &entries));
    let mut there = koil.clone();
    there
        .update(&[with_id(a, "b/"), with_id(y, "b/d")])
        .unwrap();
    there.open("a").unwrap();
    let mut entries = there.listing();
    entries.push(without_id("d/new"));
    let clash = errors(there.update(&entries).map(|_| there.clone()));
    assert!(
        matches!(clash.as_slice(), [(2, EntryErrorKind::AlreadyExists(_))]),
        "{clash:?}"
    );
    // or written in another listing, before the dir goes there
    koil.update(&[keep(&koil, "a/"), keep(&koil, "y"), without_id("b/x")])
        .unwrap();
    let entries = [with_id(a, "b/"), keep(&koil, "y")];
    assert_eq!(vec![(0, exists("b/x"))], check(&koil, &entries));
}

/// What is moved into the new dir made where a file was is not taken along by the file
#[test]
fn test_through_the_place_of_a_file() {
    let (temp, mut koil) = koil_with(&["c/", "c/e/", "e"]);
    let e = id(&koil, "e");
    let entries = [with_id(id(&koil, "c"), "e/c/"), with_id(e, "c/e/b")];
    koil.update(&entries).unwrap();
    koil.apply().unwrap();
    assert_eq!(
        "e",
        fs::read_to_string(temp.path().join("e/c/e/b")).unwrap()
    );
    koil.undo().unwrap();
    assert_eq!(vec!["c/", "e"], names(&koil));
}

/// A dir moved into another in one listing, and the other into it, when it was a copy until its
/// entry is deleted, which has no entry to say it of: nothing is applied, rather than half
#[test]
fn test_moved_into_each_other_by_a_delete() {
    let (_temp, mut koil) = koil_with(&["a/", "a/e/", "f/"]);
    let (a, f) = (id(&koil, "a"), id(&koil, "f"));
    koil.update(&[with_id(a, "f/a/"), keep(&koil, "f/")])
        .unwrap();
    koil.open("a/e").unwrap();
    koil.update(&[with_id(f, "f/")]).unwrap();
    koil.open("../..").unwrap();
    koil.update(&[]).unwrap();
    let result = koil.apply();
    assert!(
        matches!(result, Err(KoilError::ApplyFailed { done: 0, .. })),
        "{result:?}"
    );
    assert!(koil.history().is_empty());
}

/// What was changed in a dir before it was deleted in the listing above is no error there, or
/// nothing would leave the dir's listing: only what is written since is
#[test]
fn test_deleted_dir_with_changes() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("d")).unwrap();
    for name in ["a", "b", "x"] {
        fs::write(temp.path().join("d").join(name), name).unwrap();
    }
    let mut koil = Koil::default();
    koil.open(temp.path().join("d")).unwrap();
    let (a, b) = (id(&koil, "a"), id(&koil, "b"));
    let changed = [
        with_id(a, "a"),
        with_id(a, "a2"),
        with_id(b, "b2"),
        without_id("new"),
        without_id("sub/deep"),
    ];
    koil.update(&changed).unwrap();
    koil.open("..").unwrap();
    koil.update(&[]).unwrap();
    koil.open("d").unwrap();
    let mut listing = koil.listing();
    // with `sub/`, for what goes in it
    assert_eq!(5, listing.len());
    assert!(listing.contains(&without_id("sub/")));
    koil.update(&listing).unwrap();
    assert_eq!(listing, koil.listing());
    listing.push(without_id("c"));
    assert_eq!(
        vec![(
            5,
            EntryErrorKind::IntoDeleted(with_slashes(koil.current_dir()))
        )],
        errors(koil.update(&listing).map(|_| koil.clone()))
    );
}

/// Nor is one that was discarded, once user's undo has it in the listing again
#[test]
fn test_deleted_dir_with_a_discarded_change() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("d")).unwrap();
    let mut koil = Koil::default();
    koil.open(temp.path().join("d")).unwrap();
    koil.update(&[without_id("new")]).unwrap();
    koil.open("..").unwrap();
    koil.update(&[]).unwrap();
    koil.open("d").unwrap();
    let new = Action::CreateFile(koil.current_dir().join("new"));
    koil.discard_only(&[new]).unwrap();
    assert!(koil.listing().is_empty());
    koil.update(&[without_id("new")]).unwrap();
    assert!(koil.update(&[without_id("other")]).is_err());
}

/// A file written where it was takes the place of the new dir there, and of what went in that
#[test]
fn test_file_back_where_a_new_dir_is() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("e"), "e").unwrap();
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    let id = koil.listing()[0].id.unwrap();
    for id in [id, id.moving()] {
        koil.update(&[with_id(id.plain(), "e/f")]).unwrap();
        koil.open(temp.path()).unwrap();
        assert_eq!(koil.listing(), [without_id("e/")]);
        koil.update(&[with_id(id, "e")]).unwrap();
        assert!(!koil.has_changes());
        // also what is new in it, when the file was deleted
        koil.update(&[without_id("e/")]).unwrap();
        koil.open("e").unwrap();
        koil.update(&[without_id("new")]).unwrap();
        koil.open("..").unwrap();
        koil.update(&[with_id(id, "e")]).unwrap();
        assert!(!koil.has_changes());
    }
}

#[test]
fn test_into_deleted() {
    let into_deleted = |name: &str| EntryErrorKind::IntoDeleted(name.into());
    // new, moved, or copied into a deleted dir, where it would go to the trash with it
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "file"),
        keep(&koil, "file2"),
        with_id(id(&koil, "qwerty"), "dir/qwerty"),
        with_id(id(&koil, "file"), "dir/file"),
        without_id("dir/A"),
    ];
    assert_eq!(
        vec![
            (2, into_deleted("dir")),
            (3, into_deleted("dir")),
            (4, into_deleted("dir"))
        ],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    // or into a dir moved into it
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("A")).unwrap();
    fs::create_dir(temp.path().join("B")).unwrap();
    fs::write(temp.path().join("x"), "").unwrap();
    let mut koil = Koil::default();
    koil.open(temp.path()).unwrap();
    let entries = [
        with_id(id(&koil, "A"), "B/A/"),
        with_id(id(&koil, "x"), "A/x"),
    ];
    assert_eq!(
        vec![(0, into_deleted("B")), (1, into_deleted("B"))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );

    // in the listing of the dir, after it is deleted in the one above
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "file"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
    ];
    koil.update(&entries).unwrap();
    koil.open("dir").unwrap();
    let entries = [keep(&koil, "inside"), without_id("A")];
    let dir = with_slashes(&test_path("dir"));
    assert_eq!(
        vec![(1, EntryErrorKind::IntoDeleted(dir))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
    // what is there can still be kept, or copied out of it
    koil.update(&[keep(&koil, "inside")]).unwrap();
    let inside = id(&koil, "inside");
    koil.open("..").unwrap();
    let mut entries = test_dir_listing(&koil);
    entries[0] = with_id(inside, "inside");
    koil.update(&entries).unwrap();

    // written in it first, and deleted with it after, which is what deleting it means
    let mut koil = test_koil();
    koil.open("dir").unwrap();
    koil.update(&[keep(&koil, "inside"), without_id("A")])
        .unwrap();
    koil.open("..").unwrap();
    let entries = [
        keep(&koil, "file"),
        keep(&koil, "file2"),
        keep(&koil, "qwerty"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(
        vec![
            Action::CreateFile(test_path("dir/A")),
            Action::DeleteDir(test_path("dir"))
        ],
        koil.compute_actions()
    );
}

// ── hidden entries ───────────────────────────────────────────────────────────

/// Koil with `test_dir` opened, and hidden entries shown
fn hidden_koil() -> Koil {
    let mut koil = Koil::builder()
        .settings(Settings {
            show_hidden: true,
            ..Settings::default()
        })
        .build();
    koil.open("test_dir").unwrap();
    koil
}

/// The unchanged `test_dir` listing, with hidden entries shown
fn hidden_listing(koil: &Koil) -> Vec<Entry> {
    vec![
        keep(koil, "dir/"),
        keep(koil, ".hidden"),
        keep(koil, "file"),
        keep(koil, "file2"),
        keep(koil, "qwerty"),
    ]
}

#[test]
fn test_hidden_not_shown() {
    // `test_dir/.hidden` is not in the listing, so it is not deleted either
    let koil = update_test_dir(&[]).unwrap();
    assert_eq!(test_dir_listing(&koil), koil.listing());
    assert_eq!(None, koil.id_of(&test_path(".hidden")));
    assert_eq!(Vec::<Action>::new(), koil.compute_actions());
}

#[test]
fn test_show_hidden() {
    let mut koil = hidden_koil();
    assert_eq!(hidden_listing(&koil), koil.listing());
    koil.update(&hidden_listing(&koil)).unwrap();
    assert_eq!(Diff::default(), koil.diff);
}

#[test]
fn test_set_show_hidden() {
    let mut koil = test_koil();
    assert_eq!(
        None,
        koil.set_settings(Settings {
            show_hidden: true,
            ..Settings::default()
        })
        .unwrap()
    );
    assert_eq!(hidden_listing(&koil), koil.listing());
    koil.set_settings(Settings::default()).unwrap();
    assert_eq!(test_dir_listing(&koil), koil.listing());
}

#[test]
fn test_no_parent_entry() {
    // not even with hidden entries shown
    let mut koil = hidden_koil();
    let parent = |koil: &Koil| (koil.listing().iter()).any(|e| e.name == Path::new(".."));
    assert!(!parent(&koil));
    koil.open("**/*").unwrap();
    assert!(!parent(&koil));
    // and `..` written is not a name
    let mut entries = koil.listing();
    entries.push(without_id("../"));
    assert_eq!(
        vec![(entries.len() - 1, EntryErrorKind::InvalidName("..".into()))],
        errors(koil.update(&entries).map(|_| koil.clone()))
    );
}

#[test]
fn test_hide_renamed_hidden() {
    let mut koil = hidden_koil();
    let hidden = id(&koil, ".hidden");
    let mut entries = hidden_listing(&koil);
    entries[1] = with_id(hidden, ".renamed");
    koil.update(&entries).unwrap();

    // the renamed entry is still shown, so updating keeps it a rename
    koil.set_settings(Settings::default()).unwrap();
    let mut listing = test_dir_listing(&koil);
    listing.insert(1, with_id(hidden, ".renamed"));
    assert_eq!(listing, koil.listing());
    koil.update(&listing).unwrap();
    assert_eq!(diff(&koil, [(".hidden", &[".renamed"])], []), koil.diff);
}

#[test]
fn test_hide_deleted_hidden() {
    let mut koil = hidden_koil();
    let mut entries = hidden_listing(&koil);
    entries.remove(1);
    koil.update(&entries).unwrap();

    // the deleted entry is not shown, and updating keeps it deleted
    koil.set_settings(Settings::default()).unwrap();
    assert_eq!(test_dir_listing(&koil), koil.listing());
    koil.update(&test_dir_listing(&koil)).unwrap();
    assert_eq!(diff(&koil, [(".hidden", &[])], []), koil.diff);
}

#[test]
fn test_new_hidden_is_shown() {
    // user wrote it, so it is shown even if hidden entries are not
    let koil = update_test_dir(&[".new"]).unwrap();
    let mut listing = test_dir_listing(&koil);
    listing.push(without_id(".new"));
    assert_eq!(listing, koil.listing());
}

#[test]
fn test_settings_are_saved() {
    let koil = hidden_koil();
    let loaded = Koil::load_state(&koil.save_state()).unwrap();
    assert_eq!(
        &Settings {
            show_hidden: true,
            ..Settings::default()
        },
        loaded.settings()
    );
}

// ── globs ────────────────────────────────────────────────────────────────────

/// Koil with the glob `glob` opened inside `test_dir`
fn glob_koil(glob: &str) -> Koil {
    let mut koil = test_koil();
    koil.open(glob).unwrap();
    koil
}

/// Every entry of `names` in the open dir, unchanged
fn keep_all(koil: &Koil, names: &[&str]) -> Vec<Entry> {
    names.iter().map(|name| keep(koil, name)).collect()
}

#[test]
fn test_glob_open() {
    let koil = glob_koil("**/*");
    assert_eq!(test_path(""), koil.current_dir());
    assert_eq!(Some("**/*"), koil.pattern().map(Pattern::as_str));
    assert_eq!(test_path("**/*"), koil.location());
    // files and dirs (`dir/` matches, `*` matching nothing), and names are relative to the
    // base dir
    assert_eq!(
        keep_all(&koil, &["dir/", "dir/inside", "file", "file2", "qwerty"]),
        koil.listing()
    );
}

#[test]
fn test_glob_patterns() {
    let glob_names = |glob: &str| -> Vec<PathBuf> {
        let koil = glob_koil(glob);
        koil.listing().into_iter().map(|e| e.name).collect()
    };
    // `*` does not match `/`
    assert_eq!(
        vec![PathBuf::from("file"), "file2".into(), "qwerty".into()],
        glob_names("*")
    );
    // a dir is matched with a `/` after it
    assert_eq!(vec![PathBuf::from("dir")], glob_names("*/"));
    assert_eq!(vec![PathBuf::from("dir")], glob_names("**/"));
    assert_eq!(
        vec![PathBuf::from("dir"), "dir/inside".into()],
        glob_names("d*/*")
    );
    assert_eq!(vec![PathBuf::from("dir/inside")], glob_names("d*/?*"));
    assert_eq!(
        vec![PathBuf::from("file"), "file2".into()],
        glob_names("{file,file2}")
    );
    // an empty option, as a shell expands it
    assert_eq!(
        vec![PathBuf::from("file"), "file2".into()],
        glob_names("file{,2}")
    );
    assert_eq!(vec![PathBuf::from("file2")], glob_names("file?"));
    assert_eq!(Vec::<PathBuf>::new(), glob_names("*.rs"));
    // `\` escapes, also on Windows, where only `/` splits a pattern
    assert_eq!(
        vec![PathBuf::from("file"), "file2".into()],
        glob_names(r"fil\e*")
    );
    assert_eq!(Vec::<PathBuf>::new(), glob_names(r"file\**"));
}

#[test]
fn test_location_opens_the_same() {
    for koil in [glob_koil("d*/*"), glob_koil("*/"), regex_koil(r"d.*/\w+")] {
        let mut again = koil.clone();
        again.open("dir").unwrap();
        again.open(koil.location()).unwrap();
        assert_eq!(koil.current_dir(), again.current_dir());
        assert_eq!(koil.pattern(), again.pattern());
    }
}

#[cfg(windows)]
#[test]
fn test_windows_paths() {
    let mut koil = test_koil();
    // without the `\\?\` that `canonicalize` adds
    assert!(!koil.current_dir().to_string_lossy().starts_with(r"\\?\"));
    // a plain path with `\`, like a pasted one, opens, and is shown with `/`
    koil.open(r"..\test_dir\dir").unwrap();
    assert_eq!(test_path("dir"), koil.current_dir());
    let location = koil.location().to_string_lossy().into_owned();
    assert!(!location.contains('\\'), "{location}");
    // so a pattern can be written after it
    koil.open(format!("{location}/*")).unwrap();
    assert_eq!(test_path("dir"), koil.current_dir());
    assert_eq!(Some("*"), koil.pattern().map(Pattern::as_str));
    assert_eq!(PathBuf::from(format!("{location}/*")), koil.location());
    // but in a pattern `\` is an escape, so this is `dir*` in `test_dir`
    koil.open(test_path(r"dir\*")).unwrap();
    assert_eq!(test_path(""), koil.current_dir());
    assert_eq!(Some(r"dir\*"), koil.pattern().map(Pattern::as_str));
    // and so do the paths in messages
    let error = koil.open(test_path(r"nope\x")).unwrap_err();
    assert!(!error.to_string().contains('\\'), "{error}");
    // names in the listing only have `/` too
    koil.open("**/*").unwrap();
    assert_eq!(
        vec!["dir/", "dir/inside", "file", "file2", "qwerty"],
        names(&koil)
    );
}

/// A temp dir with names that need quotes in a shell: `my dir/` (with `[1]x` and `y`),
/// `it's/` and `a'b/c'd/`, each dir with an `x` in it
fn quoting_temp_dir() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    for file in ["my dir/x", "my dir/[1]x", "my dir/y", "it's/x", "a'b/c'd/x"] {
        let path = temp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    temp
}

/// What `koil` opens at `location`: the open dir relative to the one open now, and the
/// pattern, or the error
fn opened(koil: &Koil, location: &str) -> Result<(String, Option<String>), OpenError> {
    let mut opened = koil.clone();
    opened.open(location)?;
    let dir = opened
        .current_dir()
        .strip_prefix(koil.current_dir())
        .unwrap();
    let pattern = opened.pattern().map(|p| p.as_str().to_string());
    Ok((with_slashes(dir).display().to_string(), pattern))
}

#[test]
fn test_open_quoted() {
    let temp = quoting_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    let root = koil.current_dir().to_path_buf();
    let open = |location| opened(&koil, location).unwrap();
    let dir = |dir: &str| (dir.to_string(), None);
    let glob = |dir: &str, glob: &str| (dir.to_string(), Some(glob.to_string()));

    for location in [r#""my dir""#, "'my dir'", r#"my" "dir"#, r#""my dir/""#] {
        assert_eq!(dir("my dir"), open(location), "{location}");
    }
    // a `"` in `'...'`, and a `'` in `"..."`
    assert_eq!(dir("it's"), open(r#""my dir/../it's""#));
    // also the base dir of a pattern, even if a `/` in it is quoted
    assert_eq!(glob("my dir", "*"), open(r#""my dir"/*"#));
    assert_eq!(glob("my dir", "*"), open(r#""my dir/"*"#));
    // what is quoted is never special in a pattern, so it is escaped
    assert_eq!(glob("my dir", r"\[1\]*"), open(r#""my dir"/"[1]"*"#));
    let mut quoted = koil.clone();
    quoted.open(r#""my dir"/"[1]"*"#).unwrap();
    assert_eq!(vec!["[1]x"], names(&quoted));
    // which is shown without quotes, and opens the same again
    let location = format!(r"{}/my dir/\[1\]*", with_slashes(&root).display());
    assert_eq!(PathBuf::from(&location), quoted.location());
    assert_eq!(glob("my dir", r"\[1\]*"), open(&location));
    // and a part with only quoted special characters is a path
    assert!(matches!(
        opened(&koil, r#""my dir"/"*""#),
        Err(OpenError::NotFound(path)) if path == root.join("my dir/*")
    ));

    // a name with quotes opens as it is written, as it is shown
    assert_eq!(dir("it's"), open("it's"));
    assert_eq!(glob("it's", "*"), open("it's/*"));
    assert_eq!(dir("a'b/c'd"), open("a'b/c'd"));
    assert_eq!(glob("a'b/c'd", "*"), open("a'b/c'd/*"));
    // and a quote that is not closed is a plain character
    assert!(matches!(
        opened(&koil, r#""my dir"#),
        Err(OpenError::NotFound(path)) if path == root.join(r#""my dir"#)
    ));
}

#[cfg(not(windows))]
#[test]
fn test_open_escaped() {
    let temp = quoting_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    let open = |location| opened(&koil, location).unwrap();
    let dir = |dir: &str| (dir.to_string(), None);
    let glob = |dir: &str, glob: &str| (dir.to_string(), Some(glob.to_string()));

    assert_eq!(dir("my dir"), open(r"my\ dir"));
    assert_eq!(dir("it's"), open(r"it\'s"));
    assert_eq!(glob("my dir", "*"), open(r"my\ dir/*"));
    assert_eq!(glob("my dir", r"\[1\]*"), open(r"my\ dir/\[1\]*"));
    // in `"..."`, `\` only escapes `"`, `\`, `$` and `` ` ``
    assert_eq!(glob("my dir", r"\\\[*"), open(r#"my\ dir/"\\["*"#));
    assert_eq!(glob("my dir", r"\\\[*"), open(r#"my\ dir/"\["*"#));
    let root = koil.current_dir();
    assert!(matches!(
        opened(&koil, r#""my dir/../it\'s""#),
        Err(OpenError::NotFound(path)) if path == root.join(r"it\'s")
    ));
    // a letter is never escaped, so `\x` is the glob's escape
    assert_eq!(glob("my dir", r"\[1\]\x*"), open(r"my\ dir/\[1\]\x*"));
}

#[test]
fn test_open_quoted_regex() {
    let temp = quoting_temp_dir();
    let koil = temp_koil(&temp, regex(), "");
    let open = |location| opened(&koil, location).unwrap();
    let regex = |dir: &str, regex: &str| (dir.to_string(), Some(regex.to_string()));

    assert_eq!(regex("my dir", ".*"), open(r#""my dir"/.*"#));
    assert_eq!(regex("my dir", r"\[1\]."), open(r#""my dir"/"[1]"."#));
    #[cfg(not(windows))]
    {
        assert_eq!(regex("my dir", ".*"), open(r"my\ dir/.*"));
        // `\.` is a `.` either way, and `\w` stays the regex's
        assert_eq!(regex("my dir", r"\[1\]\w"), open(r"my\ dir/\[1\]\w"));
        assert_eq!(regex("my dir", r".*\.rs"), open(r"my\ dir/.*\.rs"));
        let mut koil = koil.clone();
        koil.open(r"my\ dir/\[1\]\w").unwrap();
        assert_eq!(vec!["[1]x"], names(&koil));
    }
}

#[test]
fn test_read_location() {
    let temp = quoting_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    let root = koil.current_dir().to_path_buf();
    let location = koil.read_location(r#""my dir"/"[1]"*"#, false);
    assert_eq!(root.join("my dir"), location.dir);
    assert_eq!(Some(Pattern::Glob(r"\[1\]*".into())), location.pattern);
    // where it is written, after the `/`, with its quotes
    assert_eq!(Some(9), location.pattern_start);
    let location = koil.read_location(r#""my dir"/"[1]"*"#, true);
    assert_eq!(Some(Pattern::Regex(r"\[1\]*".into())), location.pattern);
    assert_eq!(Some(9), location.pattern_start);
    // a dir, that does not have to exist
    let location = koil.read_location(r#""my dir"/z"#, false);
    assert_eq!(root.join("my dir/z"), location.dir);
    assert_eq!((None, None), (location.pattern, location.pattern_start));
}

#[test]
fn test_read_location_home() {
    let Some(home) = std::env::home_dir() else {
        return;
    };
    let home = dunce::canonicalize(home).unwrap();
    let koil = test_koil();
    let read = |location: &str, regex| {
        let location = koil.read_location(location, regex);
        (
            location.dir,
            location.pattern.map(|p| p.as_str().to_string()),
        )
    };
    let dir = |location| read(location, false).0;
    for location in ["~", "~/", r#""~""#, "'~'", r#""~/""#, r#"~"/""#] {
        assert_eq!(home, dir(location), "{location}");
    }
    // a pattern in it, which starts after the `~` as written
    assert_eq!((home.clone(), Some("*.rs".into())), read("~/*.rs", false));
    assert_eq!((home.clone(), Some(".*".into())), read(r#""~"/.*"#, true));
    assert_eq!(Some(2), koil.read_location("~/*.rs", false).pattern_start);
    assert_eq!(
        Some(4),
        koil.read_location(r#""~"/*.rs"#, false).pattern_start
    );
    // only a `~` at the start, before a `/` or nothing, and not an escaped one (which on
    // Windows is a `\` before it)
    assert_eq!(test_path("~"), dir("./~"));
    assert_eq!(test_path("a/~"), dir("a/~"));
    assert_eq!(test_path("~x"), dir("~x"));
    assert_ne!(home, dir(r"\~"));
}

#[cfg(windows)]
#[test]
fn test_open_quoted_windows() {
    let temp = quoting_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    let root = koil.current_dir().display().to_string();
    // like Copy as path gives it, and `\` is a separator, never an escape
    let (dir, pattern) = opened(&koil, &format!(r#""{root}\my dir""#)).unwrap();
    assert_eq!(("my dir", None), (dir.as_str(), pattern));
    let (dir, pattern) = opened(&koil, &format!(r#"'{root}\my dir'/*"#)).unwrap();
    assert_eq!(("my dir", Some("*")), (dir.as_str(), pattern.as_deref()));
}

/// The root of the drive `test_dir` is on, and its name in the drives (like `C:`)
#[cfg(windows)]
fn test_drive() -> (PathBuf, String) {
    let koil = test_koil();
    let root = koil.current_dir().ancestors().last().unwrap().to_path_buf();
    let name = root.to_str().unwrap().trim_end_matches('\\').to_string();
    (root, name)
}

/// `koil` (a copy) updated with `entries`
#[cfg(windows)]
fn updated(koil: &Koil, entries: &[Entry]) -> Result<Koil, UpdateError> {
    let mut koil = koil.clone();
    koil.update(entries)?;
    Ok(koil)
}

#[cfg(windows)]
#[test]
fn test_drives() {
    let (root, name) = test_drive();
    let mut koil = test_koil();
    // above a drive's root are the drives, at `/`
    koil.open(&root).unwrap();
    koil.open("..").unwrap();
    assert!(koil.shows_drives());
    assert_eq!(Path::new("/"), koil.current_dir());
    assert_eq!(Path::new("/"), koil.location());
    // each drive's root, as a dir named as the drive
    let listing = koil.listing();
    let drive = (listing.iter().find(|e| e.name == Path::new(&name))).expect("the drive is listed");
    assert_eq!(Some(root.as_path()), koil.path_of(drive.id.unwrap()));
    assert!(!koil.is_pending(drive));
    for entry in &listing {
        let shown = entry.name.to_str().unwrap();
        assert!(
            entry.is_dir && shown.len() == 2 && shown.ends_with(':'),
            "{shown}"
        );
    }
    assert_eq!(Some(PathBuf::from(&name)), koil.relative(&root));
    let inside = root.join("x");
    assert_eq!(
        Some(PathBuf::from(format!("{name}/x"))),
        koil.relative(&inside)
    );
    assert!(koil.watched().dirs.is_empty());

    // `..` of them is them again, and a drive's name alone is its root, wherever it is written
    koil.open("..").unwrap();
    assert!(koil.shows_drives());
    koil.open(&name).unwrap();
    assert_eq!(root, koil.current_dir());
    koil.open(test_path("dir")).unwrap();
    koil.open(name.to_lowercase()).unwrap();
    assert_eq!(root, koil.current_dir());

    // `/` (or `\`) is them from anywhere, and a path in them starts with a drive's name
    for drives in ["/", r"\"] {
        koil.open(test_path("dir")).unwrap();
        koil.open(drives).unwrap();
        assert!(koil.shows_drives());
    }
    let dir = with_slashes(&test_path("dir")).display().to_string();
    koil.open(format!("/{dir}")).unwrap();
    assert_eq!(test_path("dir"), koil.current_dir());
    // through them, from a drive's root to a path on another
    koil.open(format!("{name}/../{dir}")).unwrap();
    assert_eq!(test_path("dir"), koil.current_dir());
    // as many `..` as there are names, then one more
    let normal = |c: &Component| matches!(c, Component::Normal(_));
    let levels = koil.current_dir().components().filter(normal).count();
    koil.open(vec![".."; levels].join("/")).unwrap();
    assert_eq!(root, koil.current_dir());
    koil.open(test_path("dir")).unwrap();
    koil.open(vec![".."; levels + 1].join("/")).unwrap();
    assert!(koil.shows_drives());

    // anything else in them is nowhere, rather than on the current drive
    for nope in ["/nope", "nope", "/Windows"] {
        let error = koil.open(nope).unwrap_err();
        let path = Path::new("/").join(nope.trim_start_matches('/'));
        assert!(
            matches!(&error, OpenError::NotFound(p) if *p == path),
            "{error:?}"
        );
    }
    // and no pattern searches them
    for pattern in ["*", "/*", "**/*.rs"] {
        let error = koil.open(pattern).unwrap_err();
        assert!(matches!(error, OpenError::PatternInDrives(_)), "{error:?}");
    }
    assert!(koil.shows_drives());
}

/// A drive that stands for a dir (`subst X: dir`), until it is dropped
#[cfg(windows)]
struct Subst(String);

#[cfg(windows)]
impl Subst {
    fn of(dir: &Path) -> Subst {
        let taken = |letter: &char| Path::new(&format!("{letter}:\\")).exists();
        // another test may take one meanwhile, and then it fails
        let made = ('E'..='Y').filter(|letter| !taken(letter)).find(|letter| {
            let subst = std::process::Command::new("subst")
                .arg(format!("{letter}:"))
                .arg(dir)
                .output();
            subst.unwrap().status.success()
        });
        Subst(format!("{}:", made.expect("a letter is free")))
    }
}

#[cfg(windows)]
impl Drop for Subst {
    fn drop(&mut self) {
        let _ = std::process::Command::new("subst")
            .args([self.0.as_str(), "/d"])
            .output();
    }
}

/// A drive that stands for a dir is that dir, not the root of the disk (or share) it is on, which
/// `X:` alone, made canonical, left of it: `subst`'s, and a network drive for a dir in a share
/// (one `subst` makes here, in the dir on a share that `KOIL_TEST_SHARE` names)
#[cfg(windows)]
#[test]
fn test_drive_of_a_dir() {
    let share = std::env::var_os("KOIL_TEST_SHARE").map(|dir| tempfile::tempdir_in(dir).unwrap());
    for temp in [Some(tempfile::tempdir().unwrap()), share]
        .into_iter()
        .flatten()
    {
        let dir = temp.path().join("dir");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a"), "").unwrap();
        let drive = Subst::of(&dir);
        let mut koil = Koil::default();
        koil.open(&dir).unwrap();
        let dir = koil.current_dir().to_path_buf();

        let name = &drive.0;
        for (location, expected) in [
            (format!("{name}\\"), dir.clone()),
            (format!("{name}/"), dir.clone()),
            (name.clone(), dir.clone()),
            // as Enter on it in the drives opens it
            (format!("/{name}"), dir.clone()),
            (format!("{name}/sub"), dir.join("sub")),
            (format!("/{name}/sub"), dir.join("sub")),
            (format!("{name}/sub/.."), dir.clone()),
        ] {
            koil.open(test_path("dir")).unwrap();
            koil.open(&location).unwrap();
            assert_eq!(expected, koil.current_dir(), "{location}");
        }
        koil.open(format!("{name}/*")).unwrap();
        assert_eq!(dir, koil.current_dir());
        let names: Vec<_> = koil.listing().into_iter().map(|entry| entry.name).collect();
        assert_eq!(vec![PathBuf::from("a")], names);
    }
}

/// A share's verbatim path as users write it, unless it needs the `\\?\`
#[cfg(windows)]
#[test]
fn test_plain_unc() {
    let plain = |path: &str| crate::location::plain_unc(Path::new(path));
    let some = |path: &str| Some(PathBuf::from(path));
    assert_eq!(
        plain(r"\\?\UNC\nas\media\films"),
        some(r"\\nas\media\films")
    );
    assert_eq!(
        plain(r"\\?\UNC\nas\media\my films\a.mkv"),
        some(r"\\nas\media\my films\a.mkv")
    );
    assert_eq!(plain(r"\\?\UNC\nas\media"), some(r"\\nas\media"));
    assert_eq!(plain(r"\\?\UNC\nas\media\"), some(r"\\nas\media"));
    // not a share's, or not verbatim (dunce's, a drive's, is left to it)
    assert_eq!(plain(r"\\?\C:\x"), None);
    assert_eq!(plain(r"\\nas\media\x"), None);
    assert_eq!(plain(r"C:\x"), None);
    // names Windows reads otherwise without it
    assert_eq!(plain(r"\\?\UNC\nas\media\dot."), None);
    assert_eq!(plain(r"\\?\UNC\nas\media\space \x"), None);
    assert_eq!(plain(r"\\?\UNC\nas\media\con.txt"), None);
    // as long as Windows takes it without (`\\nas\media\` and 247: 259, with the NUL 260)
    assert!(plain(&format!(r"\\?\UNC\nas\media\{}", "a".repeat(247))).is_some());
    assert_eq!(
        plain(&format!(r"\\?\UNC\nas\media\{}", "a".repeat(248))),
        None
    );
}

/// `test_dir` through its drive's admin share (`\\localhost\C$`) is the share's path as
/// written, not the `\\?\UNC\` Windows' `canonicalize` gives, also shown with `/`; where
/// the share can't be reached (not an admin), nothing is checked
#[cfg(windows)]
#[test]
fn test_open_share() {
    let mut koil = test_koil();
    let (root, name) = test_drive();
    let rest = koil
        .current_dir()
        .strip_prefix(&root)
        .unwrap()
        .to_path_buf();
    let letter = name.trim_end_matches(':');
    let share = Path::new(&format!(r"\\localhost\{letter}$")).join(&rest);
    if !share.is_dir() {
        return;
    }
    koil.open(&share).unwrap();
    assert_eq!(koil.current_dir(), share);
    let shown = format!("//localhost/{letter}$/{}", with_slashes(&rest).display());
    assert_eq!(with_slashes(koil.current_dir()), PathBuf::from(shown));
    // and its dirs, from there
    koil.open("dir").unwrap();
    assert_eq!(koil.current_dir(), share.join("dir"));
}

#[cfg(windows)]
#[test]
fn test_drives_update() {
    let (root, name) = test_drive();
    let mut koil = test_koil();
    let file = test_id(&koil, "file");
    koil.open("/").unwrap();
    let listing = koil.listing();
    let at = (listing.iter().position(|e| e.name == Path::new(&name))).unwrap();
    let drive = listing[at].id.unwrap();
    // nothing changes, also with a drive left out
    koil.update(&listing).unwrap();
    let mut fewer = listing.clone();
    fewer.remove(at);
    koil.update(&fewer).unwrap();
    assert!(!koil.has_changes());
    assert_eq!(listing, koil.listing());
    assert_eq!(Ok(Vec::new()), koil.check(&listing));

    // but a drive can not be renamed, nor anything else be here
    let mut renamed = listing.clone();
    renamed[at].name = "Q:".into();
    let error = EntryErrorKind::Drive(root.clone());
    assert_eq!(vec![(at, error)], errors(updated(&koil, &renamed)));
    let end = listing.len();
    let with = |extra: Entry| [listing.clone(), vec![extra]].concat();
    let new = with(without_id("new/"));
    let error = EntryErrorKind::NotADrive("new".into());
    assert_eq!(vec![(end, error)], errors(updated(&koil, &new)));
    let moved = with(with_id(file, "file"));
    let error = EntryErrorKind::NotADrive("file".into());
    assert_eq!(vec![(end, error)], errors(updated(&koil, &moved)));
    let written = with(without_id(&format!("{name}/")));
    let error = EntryErrorKind::AlreadyExists(name.clone().into());
    assert_eq!(vec![(end, error)], errors(updated(&koil, &written)));
    let twice = with(listing[at].clone());
    let path = PathBuf::from(&name);
    let error = EntryErrorKind::Duplicate { path, first: at };
    assert_eq!(vec![(end, error)], errors(updated(&koil, &twice)));

    // nor be moved or copied into a dir
    koil.open(test_path("")).unwrap();
    let mut entries = test_dir_listing(&koil);
    entries.push(with_id(drive, "drive/"));
    let error = EntryErrorKind::Drive(root);
    assert_eq!(vec![(4, error)], errors(updated(&koil, &entries)));
}

#[cfg(windows)]
#[test]
fn test_drives_sync() {
    let mut koil = Koil::default();
    koil.open("/").unwrap();
    let listing = koil.listing();
    assert_eq!(Synced::default(), koil.sync(&listing).unwrap());
    assert_eq!(listing, koil.listing());
}

#[cfg(windows)]
#[test]
fn test_complete_drives() {
    let (_, name) = test_drive();
    let slashed = format!("{name}/");
    let letter = name[..1].to_lowercase();
    let koil = test_koil();
    let complete = |koil: &Koil, location: &str| {
        let completion = koil.complete(location, &Settings::default());
        (completion.start, completion.names)
    };
    // a letter alone (or with its `:`) is the start of a drive's name too
    let (start, names) = complete(&koil, &letter);
    assert_eq!(0, start);
    assert!(names.contains(&slashed), "{names:?}");
    let colon = format!("{letter}:");
    assert_eq!((0, vec![slashed.clone()]), complete(&koil, &colon));
    assert!(
        !complete(&koil, &format!("dir/{letter}"))
            .1
            .contains(&slashed)
    );
    // in the drives, the names are only theirs
    let (start, names) = complete(&koil, "/");
    assert_eq!(1, start);
    assert!(names.contains(&slashed), "{names:?}");
    assert!(
        names.iter().all(|n| n.len() == 3 && n.ends_with(":/")),
        "{names:?}"
    );
    let one = format!("/{letter}");
    assert_eq!((1, vec![slashed.clone()]), complete(&koil, &one));
    let mut drives = koil.clone();
    drives.open("/").unwrap();
    assert_eq!((0, names), complete(&drives, ""));
    assert_eq!((0, vec![slashed]), complete(&drives, &letter));
}

/// A `?` and a class are a character, not a byte, and what looks like a byte's escape is not one
#[test]
fn test_glob_characters() {
    let matches = |glob: &str, text: &str| {
        let matcher = Pattern::Glob(glob.into()).matcher(&[]).unwrap();
        matcher.is_match_text(text).unwrap()
    };
    for (glob, text, expected) in [
        ("caf?.txt", "café.txt", true),
        ("caf??.txt", "café.txt", false),
        ("caf[!a].txt", "café.txt", true),
        ("caf[eé].txt", "café.txt", true),
        ("caf[à-ü].txt", "CAFÉ.txt", true),
        ("caf[!à-ü].txt", "café.txt", false),
        ("日?", "日本", true),
        ("{?,ab}/*", "語/x", true),
        ("a?b", "a\nb", true),
        ("a?b", "a/b", false),
        ("a[!c]b", "a/b", false),
        ("\\\\x41", "\\x41", true),
        ("\\\\x41", "\\a", false),
        ("x41", "a", false),
        ("*.??", "a.é#", true),
    ] {
        assert_eq!(matches(glob, text), expected, "{glob} {text}");
    }
    // nothing in `é/` can match, so it is not entered, and what can is
    let skips = |glob: &str, dir: &str| {
        let view = View {
            base: "/base".into(),
            matcher: Some(Pattern::Glob(glob.into()).matcher(&[]).unwrap()),
        };
        Prune::new(&view)
            .unwrap()
            .skips_inside(&Path::new("/base").join(dir))
    };
    assert!(skips("[!é]/*/x", "é"));
    assert!(!skips("?/*/x", "é"));
    assert!(skips("?/*/x", "éa"));
    // a hidden name's part is matched so too
    let dots = |glob: &str| {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".é"), "").unwrap();
        names(&temp_koil(&temp, Settings::default(), glob))
    };
    assert_eq!(dots(".?"), [".é"]);
}

#[test]
fn test_glob_absolute() {
    let mut koil = Koil::default();
    koil.open(test_path("*2")).unwrap();
    assert_eq!(test_path(""), koil.current_dir());
    assert_eq!(keep_all(&koil, &["file2"]), koil.listing());
}

#[test]
fn test_glob_unchanged() {
    let mut koil = glob_koil("**/*");
    koil.update(&koil.listing()).unwrap();
    assert_eq!(Diff::default(), koil.diff);
}

#[test]
fn test_glob_edit() {
    let mut koil = glob_koil("**/*");
    let entries = [
        keep(&koil, "dir/"),
        with_id(id(&koil, "dir/inside"), "dir/inside2"),
        with_id(id(&koil, "file"), "dir/file"),
        keep(&koil, "file2"),
        without_id("new/x"),
    ];
    koil.update(&entries).unwrap();
    assert_eq!(
        diff(
            &koil,
            [
                ("dir/inside", &["dir/inside2"]),
                ("file", &["dir/file"]),
                ("qwerty", &[])
            ],
            ["new/x"]
        ),
        koil.diff
    );
    // every entry is still shown where it was written, and so is `new/`, which `new/x` creates
    let listing = [
        keep(&koil, "dir/"),
        with_id(id(&koil, "file"), "dir/file"),
        with_id(id(&koil, "dir/inside"), "dir/inside2"),
        keep(&koil, "file2"),
        without_id("new/"),
        without_id("new/x"),
    ];
    assert_eq!(listing.to_vec(), koil.listing());
}

#[test]
fn test_glob_rename_out_of_view() {
    let mut koil = glob_koil("file*");
    let file2 = id(&koil, "file2");
    koil.update(&[keep(&koil, "file"), with_id(file2, "other")])
        .unwrap();
    // `other` does not match, so it is not shown, but it is still renamed
    assert_eq!(keep_all(&koil, &["file"]), koil.listing());
    koil.update(&koil.listing()).unwrap();
    assert_eq!(diff(&koil, [("file2", &["other"])], []), koil.diff);
}

#[test]
fn test_glob_edit_seen_in_dir() {
    let mut koil = glob_koil("**/*");
    let inside = id(&koil, "dir/inside");
    let mut entries = koil.listing();
    let i = entries.iter().position(|e| e.id == Some(inside)).unwrap();
    entries[i] = with_id(inside, "dir/renamed");
    koil.update(&entries).unwrap();

    koil.open(test_path("dir")).unwrap();
    assert_eq!(None, koil.pattern().map(Pattern::as_str));
    assert_eq!(vec![with_id(inside, "renamed")], koil.listing());
}

#[test]
fn test_glob_hidden() {
    let mut koil = hidden_koil();
    koil.open("**/*").unwrap();
    let listing = keep_all(
        &koil,
        &["dir/", ".hidden", "dir/inside", "file", "file2", "qwerty"],
    );
    assert_eq!(listing, koil.listing());
}

#[test]
fn test_glob_in_new_dir() {
    let mut koil = update_test_dir(&["newdir/A", "newdir/B/"]).unwrap();
    koil.open("newdir/*").unwrap();
    assert_eq!(test_path("newdir"), koil.current_dir());
    assert_eq!(vec![without_id("A")], koil.listing());
}

/// What is on disk in the open dir, whatever user did to its entries, as it was last read
#[test]
fn test_listed() {
    let temp = tempfile::tempdir().unwrap();
    let mut koil = Koil::default();
    for name in ["a", "b"] {
        fs::write(temp.path().join(name), "").unwrap();
    }
    koil.open(temp.path()).unwrap();
    let (a, b) = (id(&koil, "a"), id(&koil, "b"));
    let listed = |koil: &Koil| koil.listed().collect::<HashSet<Id>>();
    assert_eq!(HashSet::from([a, b]), listed(&koil));
    koil.update(&[with_id(b, "b2"), without_id("new")]).unwrap();
    assert_eq!(HashSet::from([a, b]), listed(&koil));
    assert!(koil.listed().all(|id| koil.is_listed(id)));

    fs::remove_file(temp.path().join("b")).unwrap();
    fs::write(temp.path().join("c"), "").unwrap();
    assert_eq!(HashSet::from([a, b]), listed(&koil));
    koil.refresh().unwrap();
    assert_eq!(HashSet::from([a, id(&koil, "c")]), listed(&koil));
}

/// The base dir is not in the listing of a pattern, also when it is new, or changed in the one it is
/// in
#[test]
fn test_pattern_without_its_base() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("dir")).unwrap();
    fs::write(temp.path().join("dir/a"), "").unwrap();
    for (regex, pattern) in [(false, "**/*"), (false, "**"), (true, ".*"), (true, ".*/?")] {
        let mut koil = Koil::builder()
            .settings(Settings {
                regex,
                ..Settings::default()
            })
            .build();
        koil.open(temp.path()).unwrap();
        // `dir` is deleted, and `new` is made
        koil.update(&[without_id("new/")]).unwrap();
        let changes = koil.changes();
        assert_eq!(2, changes.len());
        for base in ["new", "dir"] {
            koil.open(inside(&temp.path().join(base), pattern)).unwrap();
            let entries = koil.listing();
            let names: Vec<&Path> = entries.iter().map(|e| e.name.as_path()).collect();
            assert!(
                !names.contains(&Path::new("")),
                "{base} {pattern}: {names:?}"
            );
            koil.update(&entries).unwrap();
            assert_eq!(changes, koil.changes(), "{base} {pattern}");
        }
    }
}

#[test]
fn test_glob_missing_base() {
    let mut koil = test_koil();
    assert!(matches!(
        koil.open("made/up/*"),
        Err(OpenError::NotFound(path)) if path == test_path("made")
    ));
    assert_eq!(None, koil.pattern().map(Pattern::as_str));
    assert_eq!(test_dir_listing(&koil), koil.listing());
}

#[test]
fn test_glob_invalid() {
    let mut koil = test_koil();
    for glob in ["[", "{a"] {
        assert!(
            matches!(koil.open(glob), Err(OpenError::InvalidGlob { glob: g, .. }) if g == glob),
            "{glob} should be invalid"
        );
    }
    // globset reads `[[:digit:]]` as a class of `[:digt` and a `]`, so it is an error
    for (glob, class) in [("[[:digit:]]*", "digit"), ("[![:alpha:]_]x", "alpha")] {
        assert!(
            matches!(
                koil.open(glob),
                Err(OpenError::InvalidGlob { source: GlobError::PosixClass(c), .. }) if c == class
            ),
            "{glob} should be invalid"
        );
    }
    // what is wrong with it, as globset says it
    let error = koil.open("{a").unwrap_err();
    let source = std::error::Error::source(&error).unwrap().to_string();
    assert_eq!(globset::Glob::new("{a").unwrap_err().to_string(), source);
    let error = koil.open("[[:digit:]]").unwrap_err();
    let source = std::error::Error::source(&error).unwrap().to_string();
    assert!(source.contains("`[0-9]`"), "{source}");
    // but not quoted, or a name that is not a class's
    assert!(koil.clone().open(r#""[[:digit:]]"*"#).is_ok());
    assert!(koil.clone().open("[[:made:]]").is_ok());
    // nothing changed
    assert_eq!(test_dir_listing(&koil), koil.listing());
}

/// A temp dir with hidden entries: `.env`, `.envrc`, `a.rs`, `.config/` (with `x` and
/// `.y`), `src/` (with `.env`, `main.rs` and `.hide/z.rs`) and `.git/` (with `x.rs` and
/// `.env`)
fn hidden_temp_dir() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let files = [
        ".env",
        ".envrc",
        "a.rs",
        ".config/x",
        ".config/.y",
        "src/.env",
        "src/main.rs",
        "src/.hide/z.rs",
        ".git/x.rs",
        ".git/.env",
    ];
    for file in files {
        let path = temp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    temp
}

#[test]
fn test_glob_dotfiles() {
    let temp = hidden_temp_dir();
    let listed = |settings: Settings, glob: &str| names(&temp_koil(&temp, settings, glob));
    let hidden_off = |glob| listed(Settings::default(), glob);
    // as in a shell, a wildcard never matches a hidden name
    assert_eq!(vec!["a.rs"], hidden_off("*"));
    assert_eq!(vec!["a.rs", "src/main.rs"], hidden_off("**/*.rs"));
    assert_eq!(Vec::<String>::new(), hidden_off("*/.y"));
    // but a part that starts with a `.` does
    assert_eq!(vec![".env", ".envrc"], hidden_off(".*"));
    assert_eq!(vec![".config/", ".git/"], hidden_off(".*/"));
    assert_eq!(vec![".env", ".envrc"], hidden_off(".env{,rc}"));
    assert_eq!(vec![".env", ".envrc"], hidden_off("{.env,.envrc}"));
    assert_eq!(vec![".hide/z.rs"], hidden_off("src/.*/*.rs"));
    // only where it is: `**` does not go through hidden dirs (nor into `.git`)
    assert_eq!(vec![".env", "src/.env"], hidden_off("**/.env"));
    assert_eq!(vec!["src/.env"], hidden_off("*/.env"));
    assert_eq!(
        vec![".config/", ".git/", ".config/x", ".git/x.rs"],
        hidden_off(".*/*")
    );
    // and with hidden entries shown, a wildcard matches them too
    let show_hidden = Settings {
        show_hidden: true,
        ..Settings::default()
    };
    assert_eq!(
        vec![".env", ".envrc", "a.rs"],
        listed(show_hidden.clone(), "*")
    );
    assert_eq!(
        vec![".env", ".git/.env", "src/.env"],
        listed(show_hidden, "**/.env")
    );
}

#[test]
fn test_glob_like_dir_name() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("a[1]")).unwrap();
    fs::write(temp.path().join("a[1]/x"), "").unwrap();
    let mut koil = Koil::default();

    // an existing dir is never a glob
    koil.open(temp.path().join("a[1]")).unwrap();
    assert_eq!(None, koil.pattern().map(Pattern::as_str));
    koil.open(temp.path().join("a[1]/*")).unwrap();
    assert_eq!(Some("*"), koil.pattern().map(Pattern::as_str));
    assert_eq!(keep_all(&koil, &["x"]), koil.listing());
}

#[test]
fn test_glob_kept_on_refresh() {
    let mut koil = glob_koil("*");
    koil.refresh().unwrap();
    assert_eq!(Some("*"), koil.pattern().map(Pattern::as_str));
    let loaded = Koil::load_state(&koil.save_state()).unwrap();
    assert_eq!(Some("*"), loaded.pattern().map(Pattern::as_str));
}

#[test]
fn test_glob_dirs() {
    // a trailing `/` is kept, so only dirs match
    let koil = glob_koil("*/");
    assert_eq!(Some("*/"), koil.pattern().map(Pattern::as_str));
    assert_eq!(test_path("*/"), koil.location());
    assert_eq!(keep_all(&koil, &["dir/"]), koil.listing());

    // a dir is still opened as a dir
    let mut koil = test_koil();
    koil.open("dir/").unwrap();
    assert_eq!(None, koil.pattern());
    assert_eq!(test_path("dir"), koil.current_dir());
}

#[test]
fn test_glob_dirs_edit() {
    let mut koil = glob_koil("*/");
    let entries = [keep(&koil, "dir/"), without_id("new/"), without_id("x")];
    koil.update(&entries).unwrap();
    assert_eq!(diff(&koil, [], ["new/", "x"]), koil.diff);
    // the new file is not shown, since it is not a dir
    assert_eq!(entries[..2].to_vec(), koil.listing());
}

// ── regex ────────────────────────────────────────────────────────────────────

fn regex() -> Settings {
    Settings {
        regex: true,
        ..Settings::default()
    }
}

/// Koil with the regex `pattern` opened inside `test_dir`
fn regex_koil(pattern: &str) -> Koil {
    let mut koil = Koil::builder().settings(regex()).build();
    koil.open("test_dir").unwrap();
    koil.open(pattern).unwrap();
    koil
}

#[test]
fn test_regex_open() {
    let koil = regex_koil(".*");
    assert_eq!(test_path(""), koil.current_dir());
    assert_eq!(Some(&Pattern::Regex(".*".into())), koil.pattern());
    assert_eq!(test_path(".*"), koil.location());
    // `.*` matches `/` too, and dirs are matched with a `/` after them
    assert_eq!(
        keep_all(&koil, &["dir/", "dir/inside", "file", "file2", "qwerty"]),
        koil.listing()
    );
}

#[test]
fn test_regex_patterns() {
    let regex_names = |regex: &str| -> Vec<PathBuf> {
        let koil = regex_koil(regex);
        koil.listing().into_iter().map(|e| e.name).collect()
    };
    assert_eq!(
        vec![PathBuf::from("file"), "file2".into(), "qwerty".into()],
        regex_names("[^/]*")
    );
    assert_eq!(
        vec![PathBuf::from("file"), "file2".into()],
        regex_names(r"file\d?")
    );
    assert_eq!(
        vec![PathBuf::from("file"), "qwerty".into()],
        regex_names("(file|qwerty)")
    );
    assert_eq!(
        vec![PathBuf::from("dir"), "dir/inside".into()],
        regex_names("d.*")
    );
    assert_eq!(vec![PathBuf::from("dir")], regex_names(".*/"));
    assert_eq!(vec![PathBuf::from("dir/inside")], regex_names("d.*[^/]"));
    // the whole path must match
    assert_eq!(Vec::<PathBuf>::new(), regex_names("il."));
    // after the base dir's `/`, `\` is an escape, also on Windows
    assert_eq!(vec![PathBuf::from("inside")], regex_names(r"dir/\w+"));
}

#[test]
fn test_expand_commas() {
    let cases = [
        (r",*\.rs", r"[^/]*\.rs"),
        // escaped
        (r"a\,b", r"a\,b"),
        (r"a\\,b", r"a\\[^/]b"),
        // repetitions and classes keep their `,`
        ("a{1,2},", "a{1,2}[^/]"),
        ("[,a],", "[,a][^/]"),
        ("[]],", "[]][^/]"),
        ("[^],],", "[^],][^/]"),
        ("[[:alpha:],],", "[[:alpha:],][^/]"),
    ];
    for (regex, expanded) in cases {
        assert_eq!(expanded, expand_commas(regex), "{regex}");
    }
}

#[test]
fn test_regex_commas() {
    let regex_names = |regex: &str| -> Vec<PathBuf> {
        let koil = regex_koil(regex);
        koil.listing().into_iter().map(|e| e.name).collect()
    };
    // `,` never matches `/`
    assert_eq!(
        vec![PathBuf::from("file"), "file2".into(), "qwerty".into()],
        regex_names(",*")
    );
    assert_eq!(
        vec![PathBuf::from("dir"), "dir/inside".into()],
        regex_names("d,*/,*")
    );
    assert_eq!(vec![PathBuf::from("dir/inside")], regex_names("d,*/,+"));
    assert_eq!(Vec::<PathBuf>::new(), regex_names("d,*"));

    // `\,` is a `,`
    let temp = tempfile::tempdir().unwrap();
    for file in ["a,b", "axb"] {
        fs::write(temp.path().join(file), "").unwrap();
    }
    let mut koil = Koil::builder().settings(regex()).build();
    let names =
        |koil: &Koil| -> Vec<PathBuf> { koil.listing().into_iter().map(|e| e.name).collect() };
    koil.open(inside(temp.path(), r"a\,.")).unwrap();
    assert_eq!(vec![PathBuf::from("a,b")], names(&koil));
    koil.open(inside(temp.path(), "a,.")).unwrap();
    assert_eq!(vec![PathBuf::from("a,b"), "axb".into()], names(&koil));
}

#[test]
fn test_regex_trailing_slash() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("a/b")).unwrap();
    fs::write(temp.path().join("c"), "").unwrap();
    let mut koil = Koil::builder().settings(regex()).build();
    koil.open(temp.path()).unwrap();

    // a trailing `/` is kept, so only dirs match
    koil.open(",*/").unwrap();
    assert_eq!(Some(&Pattern::Regex(",*/".into())), koil.pattern());
    assert_eq!(koil.current_dir().join(",*/"), koil.location());
    assert_eq!(keep_all(&koil, &["a/"]), koil.listing());
    koil.open(inside(temp.path(), ".*/")).unwrap();
    assert_eq!(keep_all(&koil, &["a/", "a/b/"]), koil.listing());
    koil.open(inside(temp.path(), "a/,*/")).unwrap();
    assert_eq!(keep_all(&koil, &["b/"]), koil.listing());
    // without it, everything that matches
    koil.open(inside(temp.path(), ".*")).unwrap();
    assert_eq!(keep_all(&koil, &["a/", "a/b/", "c"]), koil.listing());
    // and a path that does not end with `/` is not a dir
    koil.open(inside(temp.path(), ".*,")).unwrap();
    assert_eq!(keep_all(&koil, &["c"]), koil.listing());
}

#[test]
fn test_regex_edit() {
    let mut koil = regex_koil("file.*");
    let file2 = id(&koil, "file2");
    koil.update(&[keep(&koil, "file"), with_id(file2, "dir/file2")])
        .unwrap();
    assert_eq!(diff(&koil, [("file2", &["dir/file2"])], []), koil.diff);
}

#[test]
fn test_regex_invalid() {
    let mut koil = Koil::builder().settings(regex()).build();
    koil.open("test_dir").unwrap();
    assert!(matches!(
        koil.open("(file"),
        Err(OpenError::InvalidRegex { regex, .. }) if regex == "(file"
    ));
    // what is wrong with it, as fancy-regex says it
    let error = koil.open("(file").unwrap_err();
    let source = std::error::Error::source(&error).unwrap().to_string();
    let expected = fancy_regex::Regex::new("(file").unwrap_err().to_string();
    assert_eq!(expected, source);
    // nothing changed
    assert_eq!(None, koil.pattern());
    assert_eq!(test_dir_listing(&koil), koil.listing());
}

#[test]
fn test_regex_dirs() {
    let mut koil = Koil::builder().settings(regex()).build();
    koil.open("test_dir").unwrap();
    // a path without special characters is a dir
    koil.open("dir").unwrap();
    assert_eq!(None, koil.pattern());
    assert!(matches!(
        koil.open("made/up"),
        Err(OpenError::NotFound(path)) if path == test_path("dir/made")
    ));

    // an existing dir is never a regex, even with a `.` in its name
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("v1.0")).unwrap();
    fs::write(temp.path().join("v1.0/x"), "").unwrap();
    koil.open(temp.path().join("v1.0")).unwrap();
    assert_eq!(None, koil.pattern());
    koil.open(temp.path().join("v1.0/.*")).unwrap();
    assert_eq!(keep_all(&koil, &["x"]), koil.listing());
}

/// The names that the regex `pattern` lists in `dir`
fn regex_names(dir: &Path, pattern: &str) -> Vec<String> {
    let mut koil = Koil::builder().settings(regex()).build();
    koil.open(inside(dir, pattern)).unwrap();
    (koil.listing().iter())
        .map(|e| with_slashes(&e.name).to_string_lossy().into_owned())
        .collect()
}

#[test]
fn test_regex_looks_around() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_dir");
    // a look behind, also for the `/` after a dir
    assert_eq!(vec!["file", "qwerty"], regex_names(&dir, ",*(?<!2)"));
    assert_eq!(vec!["dir"], regex_names(&dir, ".*(?<=/)"));
    assert_eq!(
        vec!["dir/inside", "file"],
        regex_names(&dir, ".*(?<!/|2|y)")
    );
    // a look ahead
    assert_eq!(vec!["qwerty"], regex_names(&dir, "(?!file),*"));
    assert_eq!(vec!["file2"], regex_names(&dir, r"(?=.*\d).*"));
    // `,` is any character except `/` in them too
    assert_eq!(vec!["dir/inside"], regex_names(&dir, ".*(?<=/,{6})"));
    // a possessive `*` keeps the `2` it took, an atomic group too
    assert_eq!(vec!["file2"], regex_names(&dir, ",*2"));
    assert_eq!(Vec::<String>::new(), regex_names(&dir, ",*+2"));
    assert_eq!(Vec::<String>::new(), regex_names(&dir, "(?>,*)2"));
    assert_eq!(vec!["file2"], regex_names(&dir, "[a-z]++2"));
    // flags
    assert_eq!(vec!["file", "file2"], regex_names(&dir, "(?i)FILE,?"));
}

#[test]
fn test_regex_backreference() {
    let temp = tempfile::tempdir().unwrap();
    for name in ["abab", "abcd", "x-x.txt", "x-y.txt"] {
        fs::write(temp.path().join(name), "").unwrap();
    }
    fs::create_dir(temp.path().join("same")).unwrap();
    fs::write(temp.path().join("same/same.rs"), "").unwrap();
    fs::write(temp.path().join("same/other.rs"), "").unwrap();
    assert_eq!(vec!["abab"], regex_names(temp.path(), r"(,+)\1"));
    assert_eq!(
        vec!["x-x.txt"],
        regex_names(temp.path(), r"(?<a>,)-\k<a>\.txt")
    );
    // a file named as its dir
    assert_eq!(
        vec!["same/same.rs"],
        regex_names(temp.path(), r"(,+)/\1\.rs")
    );
}

/// What shows the regex `pattern` in the dir `/base`
fn regex_view(pattern: &str) -> View {
    View {
        base: "/base".into(),
        matcher: Some(Pattern::Regex(pattern.into()).matcher(&[]).unwrap()),
    }
}

#[test]
fn test_regex_looking_around_skips_dirs() {
    // a regex that looks around skips the dirs it would skip without that
    let view = regex_view(r"(src|lib)/,*(?<!\.min)\.js");
    let prune = Prune::new(&view).unwrap();
    assert!(!prune.skips_inside(Path::new("/base/src")));
    assert!(!prune.skips_inside(Path::new("/base/lib")));
    assert!(prune.skips_inside(Path::new("/base/other")));
    assert!(prune.skips_inside(Path::new("/base/src/deep")));
    assert!(view.contains(Path::new("/base/src/a.js"), false));
    assert!(!view.contains(Path::new("/base/src/a.min.js"), false));
    assert!(!view.contains(Path::new("/base/other/a.js"), false));

    // a `\1` is taken as anything its group can match
    let view = regex_view(r"(,+)/\1\.rs");
    let prune = Prune::new(&view).unwrap();
    assert!(!prune.skips_inside(Path::new("/base/a")));
    assert!(prune.skips_inside(Path::new("/base/a/b")));
    assert!(view.contains(Path::new("/base/a/a.rs"), false));
    assert!(!view.contains(Path::new("/base/a/b.rs"), false));
    // but one inside its own group as any text
    let prune = Prune::new(&regex_view(r"(a/\1?)+b")).unwrap();
    assert!(!prune.skips_inside(Path::new("/base/a/x/y")));

    // a regex with something that is not known skips none
    assert!(Prune::new(&regex_view(r".*\Z")).is_none());
}

#[test]
fn test_regex_rules_out_dirs() {
    let skips = |regex: &str, dir: &str| {
        let prune = Prune::new(&regex_view(regex)).unwrap();
        prune.skips_inside(&Path::new("/base").join(dir))
    };
    // what a regex says at its start that a path does not start with
    for dir in ["target", "target/debug", "TARGET"] {
        assert!(skips("(?!target/).*", dir), "{dir}");
    }
    for dir in ["src", "src/target", "target2", "my_target"] {
        assert!(!skips("(?!target/).*", dir), "{dir}");
    }
    // without the `/`, it is how a name starts
    assert!(skips(
        r"(?i)(?!backups|emsdk).*readme(\.md)?",
        "Backups-old"
    ));
    assert!(!skips(r"(?i)(?!backups|emsdk).*readme(\.md)?", "src/emsdk"));
    // anywhere, one name or how it ends
    for dir in ["not_here", "a/not_here", "a/b/not_here/c"] {
        assert!(skips("(?!.*not_here/).*", dir), "{dir}");
        assert!(skips("(?!(.*/)?not_here/).*", dir), "{dir}");
    }
    assert!(skips("(?!.*not_here/).*", "a/really_not_here"));
    assert!(!skips("(?!(.*/)?not_here/).*", "a/really_not_here"));
    assert!(!skips("(?!,*not_here/).*", "a/not_here"));
    // all of them, also after others, and in a group
    for dir in ["a", "b", "c/d"] {
        assert!(skips(r"(?!a/)(?=,)(?!b/|.*\.x$)((?!c/d/).*)", dir), "{dir}");
    }
    assert!(!skips(r"(?!a/)(?=,)(?!b/|.*\.x$)((?!c/d/).*)", "c"));
    // but not where it depends on what comes after it, or is not at the start
    for regex in [
        "(?!target/$).*",
        r"(?!target\b).*",
        "(?!target(?=/x)).*",
        "(?!(?>target/)).*",
        ".*(?!target/).*",
        "(?!target/).*|.*",
        "((?!target/).)*",
        "((?!target/))?.*",
    ] {
        assert!(!skips(regex, "target"), "{regex}");
    }

    // it skips them though nothing else tells which ones to skip
    assert!(Prune::new(&regex_view(r".*\Z")).is_none());
    assert!(skips(r"(?!target/).*\Z", "target"));
    assert!(!skips(r"(?!target/).*\Z", "src"));
}

#[test]
fn test_regex_does_not_search_ruled_out() {
    let temp = limits_temp_dir();
    let mut koil = limited_koil(&temp);
    // `a/deep/` is never entered, or its 30 files would go over the limit
    for pattern in ["(?!a/).*x", "(?!(.*/)?deep/).*x", "(?!.*deep/).*x"] {
        koil.open(inside(temp.path(), pattern)).unwrap();
        assert_eq!(names(&koil), ["b/x"], "{pattern}");
    }
    assert!(koil.open(inside(temp.path(), "(?!a/$).*x")).is_err());
}

#[test]
fn test_regex_skips_no_match() {
    let patterns = [
        r"(src|lib)/,*(?<!\.min)\.js",
        r".*(?<!\.min)\.js",
        "(?!lib/).*",
        "(?!(.*/)?deep/).*",
        "(?!src/$).*",
        "(?!src/,*$).*",
        r"(?!src/a\b).*",
        "(?!src(?=/deep)).*",
        "(?!(?>,*/)a).*",
        "(?!(,)(,*)/\\2).*",
        "(?!lib/|s/)(?!,*$).*",
        "(?!src/).*|src/deep/.*",
        "((?!src/).)*|src/a,*",
        "((?!src/))?src/.*",
        r"(?-i)(?!SRC/).*src\.js",
        "(?!(?!src/)).*",
        "(?!(?=lib)).*",
        r"(,+)/\1\.js",
        r"(,+)/(?:,+/)*\1\.js",
        r"(?=(,+))src/(,+)/\1\.js",
        r"(?<!(x))(s)(r)(c)/(?:,+/)?\2\3\4\.js",
        r"(?i)(SRC)/(?-i)(?:,+/)?\1\.js",
        r"((?:(?!\.),)+)/(d,+/)?\1\.js",
        r"(l(i)b)/\1\.js|(s)rc/\3rc\.js",
        r"(?>src|s)/,*+",
        r"(?<d>,+)/(?(<d>)a|b)\.js",
        r"src/\K,*\.js",
        r"(?i)SRC/(?=A),*",
        r".*(?<=/)",
        r"(?:(?!\.min),)*\.js",
        r"src/(?:s|(?!x))*+a\.js",
        r".*\Z",
    ];
    let paths = [
        ("src", true),
        ("src/a.js", false),
        ("src/a.min.js", false),
        ("src/src.js", false),
        ("src/deep", true),
        ("src/deep/a.js", false),
        ("src/deep/src.js", false),
        ("lib", true),
        ("lib/lib.js", false),
        ("SRC/src.js", false),
        ("SRC/deep/SRC.js", false),
        ("a.js", false),
        ("s/x", false),
    ];
    for pattern in patterns {
        let view = regex_view(pattern);
        let prune = Prune::new(&view);
        let mut matched = false;
        for (path, is_dir) in paths {
            let path = Path::new("/base").join(path);
            if !view.contains(&path, is_dir) {
                continue;
            }
            matched = true;
            for dir in path.ancestors().skip(1).take_while(|d| *d != view.base) {
                let skips = prune.as_ref().is_some_and(|p| p.skips_inside(dir));
                assert!(!skips, "`{pattern}` skips {dir:?}, with {path:?} in it");
            }
        }
        assert!(matched, "`{pattern}` matches no path");
    }
}

#[test]
fn test_regex_too_slow() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("a".repeat(40)), "").unwrap();
    fs::write(temp.path().join("b"), "").unwrap();
    let mut koil = Koil::builder().settings(regex()).build();
    koil.open(temp.path()).unwrap();
    // every way to split the `a`s is tried, as none ends after something else
    assert!(matches!(
        koil.open("(a|aa)+(?<!a)"),
        Err(OpenError::OverLimit(OverLimit::Backtracking { pattern, .. }))
            if pattern == "(a|aa)+(?<!a)"
    ));
    // nothing changed
    assert_eq!(None, koil.pattern());
    // without the look behind, it is matched in linear time
    koil.open("(a|aa)+").unwrap();
    assert_eq!(1, koil.listing().len());
}

#[test]
fn test_regex_setting_keeps_open_pattern() {
    let mut koil = glob_koil("**/*");
    koil.set_settings(regex()).unwrap();
    // the open glob stays a glob
    assert_eq!(Some(&Pattern::Glob("**/*".into())), koil.pattern());
    assert_eq!(
        keep_all(&koil, &["dir/", "dir/inside", "file", "file2", "qwerty"]),
        koil.listing()
    );
    // but opening it again reads it as a regex
    assert!(matches!(
        koil.open(koil.location()),
        Err(OpenError::InvalidRegex { .. })
    ));
}

// ── limits ───────────────────────────────────────────────────────────────────

/// A temp dir with 30 files in `a/deep/`, `b/x`, `c`, and 10 hidden files
fn limits_temp_dir() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("a/deep")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    for i in 0..30 {
        fs::write(root.join(format!("a/deep/f{i}")), "").unwrap();
    }
    for i in 0..10 {
        fs::write(root.join(format!(".h{i}")), "").unwrap();
    }
    for file in ["b/x", "c"] {
        fs::write(root.join(file), "").unwrap();
    }
    temp
}

/// Koil with regexes, at most 5 matches and 20 searched paths, and `temp` open
fn limited_koil(temp: &tempfile::TempDir) -> Koil {
    let limits = Limits {
        matches: 5,
        searched: 20,
    };
    let mut koil = Koil::builder().settings(regex()).limits(limits).build();
    koil.open(temp.path()).unwrap();
    koil
}

#[test]
fn test_pattern_skips_dirs() {
    let temp = limits_temp_dir();
    let mut koil = limited_koil(&temp);
    // `a/deep/` is never entered, or its 30 files would go over the limit
    koil.open(",*/").unwrap();
    assert_eq!(names(&koil), ["a/", "b/"]);
    koil.open(inside(temp.path(), ",*/x")).unwrap();
    assert_eq!(names(&koil), ["b/x"]);
    koil.open(inside(temp.path(), "(a|b)/,+/?")).unwrap();
    assert_eq!(names(&koil), ["a/deep/", "b/x"]);

    // the same with globs
    let mut koil = Koil::builder().limits(koil.limits).build();
    koil.open(inside(temp.path(), "*/x")).unwrap();
    assert_eq!(names(&koil), ["b/x"]);
    koil.open(inside(temp.path(), "{a,b}/*/")).unwrap();
    assert_eq!(names(&koil), ["a/deep/"]);
}

#[test]
fn test_pattern_limits() {
    let temp = limits_temp_dir();
    let mut koil = limited_koil(&temp);
    koil.open(",*/").unwrap();
    let before = koil.save_state();

    // everything matches
    assert!(matches!(
        koil.open(inside(temp.path(), ".*")),
        Err(OpenError::OverLimit(OverLimit::Matches { pattern, limit: 5 })) if pattern == ".*"
    ));
    // only one path matches, but every one has to be searched
    assert!(matches!(
        koil.open(inside(temp.path(), ".*x")),
        Err(OpenError::OverLimit(OverLimit::Searched { limit: 20, .. }))
    ));
    // nothing changed
    assert_eq!(before, koil.save_state());

    // a plain dir has no limits
    koil.open(temp.path().join("a/deep")).unwrap();
    assert_eq!(koil.listing().len(), 30);
}

#[test]
fn test_pattern_limit_counts_what_is_left_out() {
    let temp = limits_temp_dir();
    let over_limit = |glob: &str, searched: usize| {
        let limits = Limits {
            matches: 5,
            searched,
        };
        let mut koil = Koil::builder().limits(limits).build();
        koil.library = Some(dunce::canonicalize(temp.path()).unwrap().join("a"));
        let opened = koil.open(inside(temp.path(), glob));
        matches!(
            opened,
            Err(OpenError::OverLimit(OverLimit::Searched { .. }))
        )
    };
    // `a` is named, so its 30 files are read, though none can be shown
    assert!(over_limit("a*/**/x", 20));
    assert!(!over_limit("a*/**/x", 40));
    // else it is not entered
    assert!(!over_limit("**/x", 20));
    // the 10 hidden files are read for a part that starts with a `.`
    assert!(over_limit("{.x,b/*}", 10));
    assert!(!over_limit("b/*", 10));
}

#[test]
fn test_pattern_over_limit_on_reopen() {
    let temp = limits_temp_dir();
    let mut koil = limited_koil(&temp);
    koil.open(",*").unwrap();
    assert_eq!(names(&koil), ["c"]);
    // with the hidden files, it matches 11, so its dir is opened instead
    let settings = Settings {
        show_hidden: true,
        ..regex()
    };
    let canonical = koil.current_dir().to_path_buf();
    assert_eq!(
        Some(Warning::OverLimit {
            error: OverLimit::Matches {
                pattern: ",*".into(),
                limit: 5
            },
            opened: canonical.clone(),
        }),
        koil.set_settings(settings).unwrap()
    );
    assert_eq!(None, koil.pattern());
    assert_eq!(canonical, koil.current_dir());
}

// ── smart case ───────────────────────────────────────────────────────────────

#[test]
fn test_glob_smart_case() {
    let temp = tempfile::tempdir().unwrap();
    for file in ["README.md", "readme.txt", "Docs/API.md", ".ENV", "ЗВІТ.txt"] {
        let path = temp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    let listed = |glob: &str| names(&temp_koil(&temp, Settings::default(), glob));
    // case is ignored without an uppercase letter
    assert_eq!(["README.md", "readme.txt"], listed("*readme*")[..]);
    assert_eq!(["README.md", "readme.txt"], listed("[p-s]eadme*")[..]);
    assert_eq!(["Docs/API.md"], listed("{docs,src}/*.md")[..]);
    assert_eq!(["Docs/"], listed("doc*/")[..]);
    // also not in ASCII, and in what hidden entries it shows
    assert_eq!(["ЗВІТ.txt"], listed("*звіт*")[..]);
    assert_eq!([".ENV"], listed("**/.env")[..]);
    // with one, it is not, wherever it is
    assert_eq!(["README.md"], listed("*README*")[..]);
    assert_eq!(["README.md"], listed("R*")[..]);
    assert_eq!(["README.md"], listed("[A-R]*.md")[..]);
    assert_eq!(Vec::<String>::new(), listed("*Readme*"));
    assert_eq!(Vec::<String>::new(), listed("**/.Env"));
}

#[test]
fn test_regex_smart_case() {
    let temp = tempfile::tempdir().unwrap();
    for file in ["README.md", "readme.txt", "ЗВІТ.txt", "K-k"] {
        fs::write(temp.path().join(file), "").unwrap();
    }
    let listed = |regex: &str| regex_names(temp.path(), regex);
    let both = ["README.md", "readme.txt"];
    assert_eq!(both, listed("readme,*")[..]);
    assert_eq!(["ЗВІТ.txt"], listed("звіт,*")[..]);
    assert_eq!(["README.md"], listed("README,*")[..]);
    assert_eq!(["README.md"], listed("[R],*")[..]);
    // it can say it itself
    assert_eq!(["readme.txt"], listed("(?-i)readme,*")[..]);
    assert_eq!(both, listed("(?i)README,*")[..]);
    // an escape's letters, and a group's name, are not uppercase ones
    for regex in [
        r"readme\S+",
        r"read\x6De\W\w+",
        r"readme\P{Nd}+",
        r"readme\PN+",
        r"(?<Name>readme)\W\D+",
        r"(?P<Name>readme)\W\D+",
    ] {
        assert_eq!(both, listed(regex)[..], "{regex}");
    }
    // and what looks back ignores case too
    assert_eq!(["K-k"], listed(r"(k)-\1")[..]);
    assert_eq!(["K-k"], listed(r"(?<Name>k)-\k<Name>")[..]);
    assert!(listed(r"(?-i)(K)-\1").is_empty());
}

#[test]
fn test_glob_smart_case_skips_dirs() {
    let view = |glob: &str| View {
        base: "/base".into(),
        matcher: Some(Pattern::Glob(glob.into()).matcher(&[]).unwrap()),
    };
    let skips = |glob: &str, dir: &str| {
        Prune::new(&view(glob))
            .unwrap()
            .skips_inside(Path::new(dir))
    };
    assert!(!skips("{src,lib}/*.rs", "/base/SRC"));
    assert!(skips("{src,lib}/*.rs", "/base/Other"));
    assert!(skips("{Src,lib}/*.rs", "/base/SRC"));

    let skips = |regex: &str, dir: &str| {
        Prune::new(&regex_view(regex))
            .unwrap()
            .skips_inside(Path::new(dir))
    };
    assert!(!skips(r"(src|lib)/,*\.rs", "/base/SRC"));
    assert!(skips(r"(src|lib)/,*\.rs", "/base/Other"));
    assert!(skips(r"(Src|lib)/,*\.rs", "/base/SRC"));
}

// ── the user's `Library` ─────────────────────────────────────────────────────

/// Koil whose user has `temp` as the home dir on macOS, with `location` opened inside it:
/// `a.txt`, `docs/b.txt`, and in `Library/`, `c.txt`, `.d.txt` and `Caches/e.txt`
fn home_koil(settings: Settings, location: &str) -> (tempfile::TempDir, Koil) {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    fs::create_dir_all(root.join("Library/Caches")).unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    for file in [
        "a.txt",
        "docs/b.txt",
        "Library/c.txt",
        "Library/.d.txt",
        "Library/Caches/e.txt",
    ] {
        fs::write(root.join(file), "").unwrap();
    }
    let mut koil = Koil::builder().settings(settings).build();
    koil.library = Some(root.join("Library"));
    koil.open(inside(&root, location)).unwrap();
    (temp, koil)
}

/// What [`home_koil`] lists, and whether it says that `Library` is not searched
fn home_listing(settings: Settings, location: &str) -> (Vec<String>, bool) {
    let (_temp, koil) = home_koil(settings, location);
    let not_searched = koil.not_searched();
    assert!(not_searched.is_none() || not_searched == koil.library);
    (names(&koil), not_searched.is_some())
}

#[test]
fn test_library_not_searched() {
    let listed = |glob: &str| home_listing(Settings::default(), glob);
    let all = |names: &[&str], not_searched: bool| {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        (names, not_searched)
    };
    // a `**` does not go through it
    assert_eq!(all(&["a.txt", "docs/b.txt"], true), listed("**/*.txt"));
    assert_eq!(all(&[], true), listed("**/e.txt"));
    assert_eq!(all(&[], true), listed("**/caches/*"));
    // but finds it
    assert_eq!(all(&["Library/"], true), listed("**/lib*/"));
    // it can be named, and then what is named in it is searched
    let inside_it = ["Library/Caches/e.txt", "Library/c.txt"];
    assert_eq!(all(&inside_it, false), listed("lib*/**/*.txt"));
    assert_eq!(all(&inside_it, false), listed("**/lib*/**/*.txt"));
    assert_eq!(all(&["Library/c.txt"], false), listed("**/Library/*.txt"));
    assert_eq!(all(&["Library/.d.txt"], false), listed("**/lib*/.*"));
    // a wildcard is one name
    assert_eq!(
        all(&["Library/c.txt", "docs/b.txt"], false),
        listed("*/*.txt")
    );
    // opened in it, or as a plain dir, it is like any other
    assert_eq!(
        all(&["Caches/e.txt", "c.txt"], false),
        listed("Library/**/*.txt")
    );
    assert_eq!(all(&["e.txt"], false), listed("Library/Caches/**/*.txt"));
    assert_eq!(all(&["Library/", "docs/", "a.txt"], false), listed(""));
    // and where nothing in it can match, nothing is left out
    assert_eq!(all(&["docs/b.txt"], false), listed("{docs,src}/**/*.txt"));
}

/// A preview says that `Library` is not searched only when it found nothing
#[test]
fn test_library_preview() {
    let (_temp, koil) = home_koil(Settings::default(), "");
    let root = koil.current_dir().to_path_buf();
    let preview = |location: &str| {
        // not `root.join`, whose `\` on Windows would escape the pattern's `*`
        let location = inside(&root, location);
        (koil.preview(location, Settings::default(), 10, Arc::default()))
            .unwrap()
            .not_searched
    };
    let find = |words: &str| {
        (koil.preview_find(&root, words, Settings::default(), 10, Arc::default()))
            .unwrap()
            .not_searched
    };
    assert_eq!(preview("**/e.txt"), koil.library);
    assert_eq!(find("e.txt"), koil.library);
    assert_eq!(preview("**/*.txt"), None);
    assert_eq!(find("txt"), None);
    // nothing found, but nothing in it can match either
    assert_eq!(preview("{docs,src}/**/e.txt"), None);
}

#[test]
fn test_library_regex() {
    let listed = |pattern: &str| home_listing(regex(), pattern);
    let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!((names(&["a.txt", "docs/b.txt"]), true), listed(r".*\.txt"));
    assert_eq!((names(&["Library/"]), true), listed("L.*"));
    // opened in it
    let inside_it = names(&["Caches/e.txt", "c.txt"]);
    assert_eq!((inside_it, false), listed(r"Library/.*\.txt"));
    assert_eq!((names(&["docs/b.txt"]), false), listed("(docs)/.+"));
    assert_eq!((names(&["a.txt"]), false), listed(r",*\.txt"));
}

#[test]
fn test_library_with_hidden() {
    let show_hidden = || Settings {
        show_hidden: true,
        ..Settings::default()
    };
    let all = [
        "Library/.d.txt",
        "Library/Caches/e.txt",
        "Library/c.txt",
        "a.txt",
        "docs/b.txt",
    ];
    let (listed, not_searched) = home_listing(show_hidden(), "**/*.txt");
    assert_eq!(all, listed[..]);
    assert!(!not_searched);

    // and turned on later
    let (_temp, mut koil) = home_koil(Settings::default(), "**/*.txt");
    koil.set_settings(show_hidden()).unwrap();
    assert_eq!(all, names(&koil)[..]);
}

#[test]
fn test_library_is_the_users() {
    let library = Koil::default().library;
    assert_eq!(cfg!(target_os = "macos"), library.is_some());
    if let Some(library) = library {
        assert!(library.ends_with("Library") && library.is_dir());
    }
}

#[test]
fn test_watched_skips_what_is_not_searched() {
    let (_temp, koil) = home_koil(Settings::default(), "**/*.txt");
    let root = koil.current_dir().to_path_buf();
    let affects = |koil: &Koil, path: &str| koil.watched().affects(&root.join(path));
    assert!(affects(&koil, "new.txt"));
    assert!(affects(&koil, "docs/new"));
    for path in ["Library/new.txt", "Library/Caches/new", ".cache/new.txt"] {
        assert!(!affects(&koil, path), "{path}");
    }
    // but not what is searched, or shown
    let (_temp, koil) = home_koil(Settings::default(), "{**/.cache,lib*}/*.txt");
    let root = koil.current_dir().to_path_buf();
    let affects = |path: &str| koil.watched().affects(&root.join(path));
    assert!(affects("Library/new.txt"));
    assert!(affects("docs/.cache/new.txt"));
    assert!(!affects("docs/.other/new.txt"));
}

#[test]
fn test_watched_changed_where_not_searched() {
    let (_temp, mut koil) = home_koil(Settings::default(), "Library");
    let root = koil.library.clone().unwrap();
    let entries = [
        keep(&koil, "Caches/"),
        with_id(id(&koil, "c.txt"), "renamed.txt"),
    ];
    koil.update(&entries).unwrap();
    koil.open(inside(root.parent().unwrap(), "**/*.txt"))
        .unwrap();
    // what user changed there is still followed, and shown
    assert!(koil.watched().affects(&root.join("c.txt")));
    assert_eq!(
        ["Library/renamed.txt", "a.txt", "docs/b.txt"],
        names(&koil)[..]
    );
}

// ── gitignore ────────────────────────────────────────────────────────────────

/// A temp dir, with a `.gitignore` that ignores `target/` and `*.log`, and:
/// `a.log`, `file`, `src/main.rs`, `src/debug.log`, `target/out`
/// It is a git repo, only if `git` is true
fn gitignore_temp_dir(git: bool) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    if git {
        fs::create_dir(root.join(".git")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }
    fs::create_dir(root.join("src")).unwrap();
    fs::create_dir(root.join("target")).unwrap();
    fs::write(
        root.join(".gitignore"),
        "\
        target/\n\
        *.log\n",
    )
    .unwrap();
    for file in [
        "a.log",
        "file",
        "src/main.rs",
        "src/debug.log",
        "target/out",
    ] {
        fs::write(root.join(file), "").unwrap();
    }
    temp
}

/// Koil with `location` opened inside `temp`
fn temp_koil(temp: &tempfile::TempDir, settings: Settings, location: &str) -> Koil {
    let mut koil = Koil::builder().settings(settings).build();
    koil.open(inside(temp.path(), location)).unwrap();
    koil
}

/// The names in the listing, a trailing `/` marks a dir
fn names(koil: &Koil) -> Vec<String> {
    let name = |e: Entry| {
        let slash = if e.is_dir { "/" } else { "" };
        format!("{}{slash}", e.name.display())
    };
    koil.listing().into_iter().map(name).collect()
}

fn gitignore() -> Settings {
    Settings {
        respect_gitignore: true,
        ..Settings::default()
    }
}

#[test]
fn test_gitignore_off_by_default() {
    let temp = gitignore_temp_dir(true);
    let koil = temp_koil(&temp, Settings::default(), "");
    assert_eq!(vec!["src/", "target/", "a.log", "file"], names(&koil));
    let koil = temp_koil(&temp, Settings::default(), "**/*");
    assert_eq!(
        vec![
            "src/",
            "target/",
            "a.log",
            "file",
            "src/debug.log",
            "src/main.rs",
            "target/out"
        ],
        names(&koil)
    );
}

#[test]
fn test_gitignore() {
    let temp = gitignore_temp_dir(true);
    let koil = temp_koil(&temp, gitignore(), "");
    assert_eq!(vec!["src/", "file"], names(&koil));
    let koil = temp_koil(&temp, gitignore(), "**/*");
    assert_eq!(vec!["src/", "file", "src/main.rs"], names(&koil));
    // the `.gitignore` of the repo root is used in its subdirs too
    let koil = temp_koil(&temp, gitignore(), "src");
    assert_eq!(vec!["main.rs"], names(&koil));
}

#[test]
fn test_gitignore_hides_git_dir() {
    let temp = gitignore_temp_dir(true);
    let settings = Settings {
        show_hidden: true,
        respect_gitignore: true,
        ..Settings::default()
    };
    let koil = temp_koil(&temp, settings, "");
    assert_eq!(vec!["src/", ".gitignore", "file"], names(&koil));
}

/// A `.git` that is no repo (left there by other programs, as in a home dir) ignores nothing,
/// but the repos in it do
#[test]
fn test_gitignore_leftover_git_dir() {
    let temp = gitignore_temp_dir(false);
    let root = temp.path();
    for dir in [".git/other", "repo/.git", "repo/deep"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(root.join("repo/.git/HEAD"), "").unwrap();
    fs::write(root.join("repo/.gitignore"), "*.tmp").unwrap();
    for file in ["repo/deep/x.tmp", "repo/deep/x.log", "src/x.tmp"] {
        fs::write(root.join(file), "").unwrap();
    }
    let listed = |settings: Settings, location: &str| {
        let mut names = names(&temp_koil(&temp, settings, location));
        names.sort();
        names
    };
    let all = ["a.log", "file", "repo/", "src/", "target/"];
    assert_eq!(listed(gitignore(), ""), all);
    // `.git` itself is never shown
    let hidden = Settings {
        show_hidden: true,
        ..gitignore()
    };
    assert_eq!(listed(hidden, ".*"), [".gitignore"]);
    let logs = ["a.log", "repo/deep/x.log", "src/debug.log"];
    assert_eq!(listed(gitignore(), "**/*.log"), logs);
    assert_eq!(listed(gitignore(), "*/*.tmp"), ["src/x.tmp"]);
    assert_eq!(listed(gitignore(), "**/*.tmp"), ["src/x.tmp"]);
    assert_eq!(listed(gitignore(), "*/*/*.log"), ["repo/deep/x.log"]);
    // nor in what is in it
    assert_eq!(
        listed(gitignore(), "src"),
        ["debug.log", "main.rs", "x.tmp"]
    );
    assert_eq!(listed(gitignore(), "src/**/*.log"), ["debug.log"]);
    assert_eq!(listed(gitignore(), "repo/deep"), ["x.log"]);
    let location = format!("{}/", inside(root, "").display());
    let completed = Koil::default().complete(&location, &gitignore()).names;
    assert_eq!(completed, ["repo/", "src/", "target/"]);
}

#[test]
fn test_gitignore_outside_repo() {
    // like git, `.gitignore` does nothing outside a repo
    let temp = gitignore_temp_dir(false);
    let koil = temp_koil(&temp, gitignore(), "");
    assert_eq!(vec!["src/", "target/", "a.log", "file"], names(&koil));
}

#[test]
fn test_open_ignored_or_hidden_dir() {
    // the open dir itself is shown, even if it is ignored or hidden
    let temp = gitignore_temp_dir(true);
    let koil = temp_koil(&temp, gitignore(), "target");
    assert_eq!(vec!["out"], names(&koil));
    fs::create_dir(temp.path().join(".dotdir")).unwrap();
    fs::write(temp.path().join(".dotdir/x"), "").unwrap();
    let koil = temp_koil(&temp, Settings::default(), ".dotdir");
    assert_eq!(vec!["x"], names(&koil));
}

#[test]
fn test_gitignore_keeps_changes() {
    let temp = gitignore_temp_dir(true);
    let mut koil = temp_koil(&temp, Settings::default(), "");
    let log = id(&koil, "a.log");
    let mut entries = koil.listing();
    entries[2] = with_id(log, "b.log");
    koil.update(&entries).unwrap();

    // `b.log` is ignored, but it was renamed, so it is still shown and stays renamed
    koil.set_settings(gitignore()).unwrap();
    assert_eq!(vec!["src/", "b.log", "file"], names(&koil));
    koil.update(&koil.listing()).unwrap();
    let root = koil.current_dir().to_path_buf();
    assert_eq!(
        vec![Action::Rename(root.join("a.log"), root.join("b.log"))],
        koil.compute_actions()
    );
}

#[test]
fn test_refresh() {
    let mut koil = update_test_dir(&["new"]).unwrap();
    koil.refresh().unwrap();
    assert_eq!(Diff::default(), koil.diff);
    assert_eq!(test_dir_listing(&koil), koil.listing());
}

#[test]
fn test_undo_last_apply_first() {
    let mut koil = test_koil();
    koil.push_undo(SystemTime::now(), vec![Undo::Trash("a".into())]);
    koil.push_undo(SystemTime::now(), vec![]);
    koil.push_undo(
        SystemTime::now(),
        vec![Undo::Rename("b".into(), "c".into())],
    );
    assert_eq!(
        Some(&[Undo::Rename("b".into(), "c".into())][..]),
        koil.undo_steps().unwrap()
    );
}

#[test]
fn test_undo_trashes_dir_with_its_contents() {
    let mut koil = test_koil();
    // in the order the apply did what they revert
    let steps = vec![
        Undo::Trash("new2".into()),
        Undo::Trash("new".into()),
        Undo::Rename("new2/b".into(), "b".into()),
        Undo::Trash("new/x".into()),
        Undo::Trash("new/dir/y".into()),
    ];
    koil.push_undo(SystemTime::now(), steps);
    assert_eq!(
        Some(
            &[
                Undo::Rename("new2/b".into(), "b".into()),
                Undo::Trash("new".into()),
                Undo::Trash("new2".into()),
            ][..]
        ),
        koil.undo_steps().unwrap()
    );
}

#[test]
fn test_undo_is_saved() {
    let mut koil = test_koil();
    koil.push_undo(SystemTime::now(), vec![Undo::Trash("a".into())]);
    let loaded = Koil::load_state(&koil.save_state()).unwrap();
    assert_eq!(
        Some(&[Undo::Trash("a".into())][..]),
        loaded.undo_steps().unwrap()
    );
}

#[test]
fn test_undo_with_pending_changes_fails() {
    let mut koil = update_test_dir(&["new"]).unwrap();
    koil.push_undo(SystemTime::now(), vec![Undo::Trash("a".into())]);
    assert!(matches!(koil.undo_steps(), Err(KoilError::PendingChanges)));
    assert!(matches!(koil.undo(), Err(KoilError::PendingChanges)));
}

#[test]
fn test_nothing_to_undo() {
    let mut koil = test_koil();
    assert_eq!(None, koil.undo_steps().unwrap());
    assert!(matches!(koil.undo(), Err(KoilError::NothingToUndo)));
}

#[test]
fn test_invalid_update_changes_nothing() {
    let mut koil = test_koil();
    let before = koil.save_state();
    // `file` is deleted, before the invalid ID is found
    let entries = [keep(&koil, "dir/"), with_id(Id(999), "new")];
    assert!(koil.update(&entries).is_err());
    assert_eq!(before, koil.save_state());
}

// ── update and open ──────────────────────────────────────────────────────────

fn show_hidden() -> Settings {
    Settings {
        show_hidden: true,
        ..Settings::default()
    }
}

#[test]
fn test_update_and_open() {
    let mut koil = test_koil();
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "renamed");
    // the entries are read, then `dir` is opened with the new settings
    let dir = Some(Path::new("dir"));
    let updated = koil.update_and_open(&entries, show_hidden(), dir).unwrap();
    assert!(updated.moved);
    assert_eq!((vec![], None), (updated.warnings, updated.warning));
    assert_eq!(test_path("dir"), koil.current_dir());
    assert_eq!(&show_hidden(), koil.settings());
    assert_eq!(vec!["inside"], names(&koil));
    let root = test_path("");
    assert_eq!(
        vec![Action::Rename(root.join("file"), root.join("renamed"))],
        koil.compute_actions()
    );
}

#[test]
fn test_update_and_open_with_old_settings() {
    // the listing does not show `.hidden` yet, so it is not read as deleted
    let mut koil = test_koil();
    let entries = test_dir_listing(&koil);
    let updated = koil.update_and_open(&entries, show_hidden(), None).unwrap();
    assert!(updated.moved);
    assert_eq!(Vec::<Action>::new(), koil.compute_actions());
    assert!(names(&koil).contains(&".hidden".to_string()));
    // and with the same settings, and nothing to open, it shows the same
    let entries = koil.listing();
    let updated = koil.update_and_open(&entries, show_hidden(), None).unwrap();
    assert!(!updated.moved);
}

#[test]
fn test_update_and_open_changes_nothing_if_it_fails() {
    let mut koil = test_koil();
    let before = koil.save_state();
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "renamed");
    // a location that can not be opened, after entries that can be read, and new settings
    let nope = Some(Path::new("nope"));
    let result = koil.update_and_open(&entries, show_hidden(), nope);
    assert!(matches!(
        result,
        Err(UpdateOpenError::Open(OpenError::NotFound(_)))
    ));
    assert_eq!(before, koil.save_state());
    // entries that can not be read
    entries.push(without_id("file2"));
    let result = koil.update_and_open(&entries, show_hidden(), None);
    assert!(matches!(result, Err(UpdateOpenError::Update(_))));
    assert_eq!(before, koil.save_state());
}

/// A dir is opened whole, or not at all once it is stopped, whenever that is
#[test]
fn test_open_until() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    let (big, small) = (root.join("big"), root.join("small"));
    fs::create_dir_all(small.join("in")).unwrap();
    fs::create_dir(&big).unwrap();
    for i in 0..3000 {
        fs::write(big.join(i.to_string()), "").unwrap();
    }
    let interrupted = |result: Result<(), OpenError>| match result {
        Err(OpenError::Io(error)) => error.kind() == io::ErrorKind::Interrupted,
        _ => false,
    };

    // stopped before it starts, everything stays as it was, the settings too
    let mut koil = Koil::default();
    koil.open(&small).unwrap();
    let stop = Arc::new(AtomicBool::new(true));
    for location in [big.clone(), inside(&big, "**")] {
        let result = koil.open_until(location, show_hidden(), Arc::clone(&stop));
        assert!(interrupted(result));
        assert_eq!(
            (small.as_path(), 1),
            (koil.current_dir(), koil.listing().len())
        );
        assert_eq!(&Settings::default(), koil.settings());
    }

    // not stopped, it is `open_with`, and once it is open, `stop` stops nothing
    let stop = Arc::new(AtomicBool::new(false));
    (koil.open_until(&big, show_hidden(), Arc::clone(&stop))).unwrap();
    stop.store(true, Ordering::Relaxed);
    assert_eq!(&show_hidden(), koil.settings());
    koil.refresh().unwrap();
    assert_eq!(3000, koil.listing().len());

    // stopped anywhere in between, it never opens with some of the entries missing
    for micros in (0..40_000).step_by(2000) {
        let stop = Arc::new(AtomicBool::new(false));
        let stopper = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_micros(micros));
                stop.store(true, Ordering::Relaxed);
            })
        };
        let mut koil = Koil::default();
        match koil.open_until(&big, Settings::default(), stop) {
            Ok(()) => assert_eq!(3000, koil.listing().len()),
            result => assert!(interrupted(result)),
        }
        stopper.join().unwrap();
    }
}

#[test]
fn test_until() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("a"), "").unwrap();
    let stop = Arc::new(AtomicBool::new(true));
    for location in [root.clone(), inside(&root, "**")] {
        let mut koil = Koil::default();
        koil.open(&location).unwrap();
        let mut entries = koil.listing();
        fs::write(root.join("new"), "").unwrap();

        // stopped, nothing changes: what is on disk is still to be found, and the listing that
        // was given is not read
        let before = koil.save_state();
        let synced = koil.until(Arc::clone(&stop), |koil| koil.sync(&entries));
        assert_eq!(
            io::ErrorKind::Interrupted,
            synced.unwrap_err().kind(),
            "{location:?}"
        );
        entries.push(Entry {
            id: None,
            name: "made".into(),
            is_dir: false,
        });
        let updated = koil.until(Arc::clone(&stop), |koil| {
            koil.update_and_open(&entries, show_hidden(), Some(Path::new("dir")))
        });
        assert!(matches!(
            updated,
            Err(UpdateOpenError::Open(OpenError::Io(error)))
                if error.kind() == io::ErrorKind::Interrupted
        ));
        assert_eq!(before, koil.save_state());

        // and nothing stops what is run after, or by a flag that is not set
        entries.pop();
        assert_eq!(1, koil.clone().sync(&entries).unwrap().edits.len());
        let going = Arc::new(AtomicBool::new(false));
        let synced = koil.until(Arc::clone(&going), |koil| koil.sync(&entries));
        assert_eq!(1, synced.unwrap().edits.len());
        going.store(true, Ordering::Relaxed);
        koil.refresh().unwrap();
        fs::remove_file(root.join("new")).unwrap();
    }
}

#[test]
fn test_open_with() {
    let mut koil = test_koil();
    koil.open_with("dir", show_hidden()).unwrap();
    assert_eq!(test_path("dir"), koil.current_dir());
    assert_eq!(&show_hidden(), koil.settings());
    // and if it can not be opened, the settings stay too
    let before = koil.save_state();
    let result = koil.open_with("nope", Settings::default());
    assert!(matches!(result, Err(OpenError::NotFound(_))));
    assert_eq!(before, koil.save_state());
}

#[test]
fn test_has_changes() {
    let mut koil = test_koil();
    assert!(!koil.has_changes());
    let mut entries = test_dir_listing(&koil);
    entries[1] = with_id(id(&koil, "file"), "renamed");
    koil.update(&entries).unwrap();
    assert!(koil.has_changes());
    // renamed back, it changes nothing
    koil.update(&test_dir_listing(&koil)).unwrap();
    assert!(!koil.has_changes());
    assert_eq!(Vec::<Action>::new(), koil.compute_actions());
    // only a new dir
    let mut entries = test_dir_listing(&koil);
    entries.push(without_id("new/"));
    koil.update(&entries).unwrap();
    assert!(koil.has_changes());
}

#[test]
fn test_relative() {
    let koil = test_koil();
    let inside = koil.relative(&test_path("dir/inside"));
    assert_eq!(Some(PathBuf::from("dir/inside")), inside);
    assert_eq!(None, koil.relative(koil.current_dir()));
    assert_eq!(None, koil.relative(Path::new(env!("CARGO_MANIFEST_DIR"))));
}

#[test]
fn test_is_pending() {
    let koil = test_koil();
    let file = id(&koil, "file");
    let pending = |entry: Entry| koil.is_pending(&entry);
    assert!(!pending(keep(&koil, "file")));
    assert!(!pending(keep(&koil, "dir/")));
    // renamed, moved, or new
    assert!(pending(with_id(file, "renamed")));
    assert!(pending(with_id(file, "dir/file")));
    assert!(pending(without_id("new")));
    // an ID koil does not know
    assert!(pending(with_id(Id(1000), "file")));
}

// ── completion ───────────────────────────────────────────────────────────────

/// A temp dir with the dirs `.config/`, `Documents/`, `Downloads/`, `a[1]/b/`, `dev/`,
/// `my dir/sub/`, `src/` and `src-old/`, and the file `script`
fn completion_temp_dir() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let dirs = [
        ".config",
        "Documents",
        "Downloads",
        "a[1]/b",
        "dev",
        "my dir/sub",
        "src",
        "src-old",
    ];
    for dir in dirs {
        fs::create_dir_all(temp.path().join(dir)).unwrap();
    }
    fs::write(temp.path().join("script"), "").unwrap();
    temp
}

/// What `location` completes to in `koil` with `settings`: where the part being written
/// starts, and the names it can be
/// What `location` completes to, without the drives a letter alone also completes to on
/// Windows (see `test_complete_drives`)
fn completed(koil: &Koil, settings: &Settings, location: &str) -> (usize, Vec<String>) {
    without_drives(koil.complete(location, settings))
}

/// What `location` completes to with the files too (see `completed`)
fn completed_with_files(koil: &Koil, location: &str) -> (usize, Vec<String>) {
    without_drives(koil.complete_with_files(location, &Settings::default()))
}

fn without_drives(completion: Completion) -> (usize, Vec<String>) {
    let drive = |name: &String| name.len() == 3 && name.ends_with(":/");
    let names = completion.names.into_iter().filter(|n| !drive(n)).collect();
    (completion.start, names)
}

fn completion(start: usize, names: &[&str]) -> (usize, Vec<String>) {
    (start, names.iter().map(|n| n.to_string()).collect())
}

#[test]
fn test_complete() {
    let temp = completion_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    let complete = |location| completed(&koil, &Settings::default(), location);
    let none = completion(0, &[]);

    // dirs, but not hidden ones
    let all = [
        "Documents/",
        "Downloads/",
        "a[1]/",
        "dev/",
        "my dir/",
        "src/",
        "src-old/",
    ];
    assert_eq!(completion(0, &all), complete(""));
    assert_eq!(completion(0, &["src/", "src-old/"]), complete("s"));
    assert_eq!(completion(0, &["src/", "src-old/"]), complete("src"));
    assert_eq!(completion(0, &["src-old/"]), complete("src-"));
    assert_eq!(none, complete("script"));
    // case is ignored unless the part has an uppercase letter
    let d = ["Documents/", "Downloads/", "dev/"];
    assert_eq!(completion(0, &d), complete("d"));
    assert_eq!(completion(0, &["Documents/", "Downloads/"]), complete("do"));
    assert_eq!(completion(0, &["Documents/", "Downloads/"]), complete("D"));
    assert_eq!(completion(0, &["Downloads/"]), complete("Dow"));
    assert_eq!(none, complete("Dx"));
    assert_eq!(none, complete("DO"));
    let c = koil.complete("do", &Settings::default());
    assert_eq!(
        (koil.current_dir(), "do"),
        (c.dir.as_path(), c.part.as_str())
    );
    // hidden ones for a part that starts with a `.`, and `..`
    assert_eq!(completion(0, &["../", ".config/"]), complete("."));
    assert_eq!(completion(0, &["../"]), complete(".."));

    // if no name starts with the part, the ones that have its characters in order (`d` above
    // gave only those that start with it, not `my dir` or `src-old`)
    assert_eq!(completion(0, &["Downloads/"]), complete("own"));
    assert_eq!(completion(0, &["my dir/"]), complete("mdr"));
    assert_eq!(completion(0, &["src-old/"]), complete("srco"));
    assert_eq!(completion(0, &["Documents/", "Downloads/"]), complete("ds"));
    assert_eq!(completion(7, &["sub/"]), complete("my dir/ub"));
    // with smart case too
    assert_eq!(completion(0, &["Documents/"]), complete("De"));
    assert_eq!(completion(0, &["Documents/", "Downloads/"]), complete("Ds"));
    assert_eq!(none, complete("dE"));
    // not in order, or hidden
    assert_eq!(none, complete("crs"));
    assert_eq!(none, complete("conf"));

    // in the dir before the last `/`, read like a location
    assert_eq!(completion(7, &["sub/"]), complete("my dir/"));
    assert_eq!(completion(7, &["sub/"]), complete("my dir/s"));
    assert_eq!(completion(5, &["b/"]), complete("a[1]/"));
    assert_eq!(completion(9, &["sub/"]), complete(r#""my dir"/s"#));
    assert_eq!(
        completion(10, &["src/", "src-old/"]),
        complete("my dir/../s")
    );
    let root = with_slashes(koil.current_dir()).display().to_string();
    let absolute = completed(&koil, &Settings::default(), &format!("{root}/s"));
    assert_eq!(completion(root.len() + 1, &["src/", "src-old/"]), absolute);
    // and the part is read too
    assert_eq!(completion(0, &["my dir/"]), complete(r#""my d""#));
    assert_eq!(completion(0, &["my dir/"]), complete("'my'' d'"));

    // nothing in what is not a dir, or a pattern, or for a part that starts in quotes
    assert_eq!(none, complete("nope/"));
    assert_eq!(none, complete("script/"));
    assert_eq!(none, complete("*/"));
    assert_eq!(none, complete(r#""my dir/s"#));
    assert_eq!(none, complete(r#""my dir/s""#));
    // a pattern in the part is a name no dir starts with
    assert_eq!(completion(4, &[]), complete("src/*"));
}

#[test]
fn test_complete_files() {
    let temp = completion_temp_dir();
    fs::write(temp.path().join("src/main.rs"), "").unwrap();
    fs::write(temp.path().join(".env"), "").unwrap();
    let koil = temp_koil(&temp, Settings::default(), "");
    let complete = |location| completed_with_files(&koil, location);

    // the files too, without a `/`, in order with the dirs
    assert_eq!(
        completion(0, &["script", "src/", "src-old/"]),
        complete("s")
    );
    assert_eq!(completion(0, &["script"]), complete("scr"));
    assert_eq!(completion(4, &["main.rs"]), complete("src/"));
    assert_eq!(completion(4, &["main.rs"]), complete("src/ma"));
    // as the dirs are: in order if none starts with the part, hidden ones after a `.`
    assert_eq!(completion(4, &["main.rs"]), complete("src/mrs"));
    assert_eq!(completion(0, &["../", ".config/", ".env"]), complete("."));
    // but complete has only the dirs
    assert_eq!(
        completion(0, &[]),
        completed(&koil, &Settings::default(), "scr")
    );

    // not a file that is new in the diff, which is not there to open
    let koil = update_test_dir(&["new/inner/", "newer/file", "newest"]).unwrap();
    assert_eq!(
        completion(0, &["new/", "newer/"]),
        completed_with_files(&koil, "ne")
    );
}

#[cfg(not(windows))]
#[test]
fn test_complete_escaped() {
    let temp = completion_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    let complete = |location| completed(&koil, &Settings::default(), location);
    assert_eq!(completion(0, &["my dir/"]), complete(r"my\ d"));
    assert_eq!(completion(8, &["sub/"]), complete(r"my\ dir/s"));
    assert_eq!(completion(6, &["b/"]), complete(r"a\[1]/"));
    // after an escaped `/`
    assert_eq!(completion(0, &[]), complete(r"my dir\/s"));
}

#[test]
fn test_complete_settings() {
    let temp = completion_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    let hidden = completed(&koil, &show_hidden(), "");
    let all = [
        ".config/",
        "Documents/",
        "Downloads/",
        "a[1]/",
        "dev/",
        "my dir/",
        "src/",
        "src-old/",
    ];
    assert_eq!(completion(0, &all), hidden);

    let temp = gitignore_temp_dir(true);
    let koil = temp_koil(&temp, Settings::default(), "");
    let complete = |settings: Settings| completed(&koil, &settings, "").1;
    assert_eq!(vec!["src/", "target/"], complete(Settings::default()));
    assert_eq!(vec!["src/"], complete(gitignore()));
    let both = Settings {
        show_hidden: true,
        ..gitignore()
    };
    assert_eq!(vec![".git/", "src/", "target/"], complete(show_hidden()));
    assert_eq!(vec!["src/"], complete(both));

    // a regex in the dir is a pattern
    let temp = completion_temp_dir();
    let koil = temp_koil(&temp, Settings::default(), "");
    assert_eq!(completion(0, &[]), completed(&koil, &regex(), "a.*/"));
    assert_eq!(completion(0, &[]), completed(&koil, &regex(), "my dir/.*/"));
    assert_eq!(completion(5, &["b/"]), completed(&koil, &regex(), "a[1]/"));
}

#[test]
fn test_complete_new_dirs() {
    let koil = update_test_dir(&["new/inner/", "newer/file", "newest"]).unwrap();
    let complete = |location| completed(&koil, &Settings::default(), location);
    // `newer` is made for the file in it, and `newest` is a file
    assert_eq!(completion(0, &["new/", "newer/"]), complete("ne"));
    assert_eq!(completion(4, &["inner/"]), complete("new/"));
    assert_eq!(completion(0, &["dir/"]), complete("d"));
}

#[test]
fn test_complete_home() {
    let Some(home) = std::env::home_dir() else {
        return;
    };
    let home = dunce::canonicalize(home).unwrap();
    let koil = test_koil();
    let complete = |location| completed(&koil, &Settings::default(), location);
    assert_eq!(completion(0, &["~/"]), complete("~"));
    assert_eq!(completion(0, &["~/"]), complete(r#""~""#));
    let c = koil.complete("~/", &Settings::default());
    assert_eq!((home.as_path(), 2), (c.dir.as_path(), c.start));
    // not `~x`, which is a name in the open dir
    assert_eq!(completion(0, &[]), complete("~x"));
}

#[test]
fn test_changes() {
    let mut koil = test_koil();
    let entries = [
        keep(&koil, "dir/"),
        with_id(test_id(&koil, "file"), "file2"),
        with_id(test_id(&koil, "file2"), "file"),
        without_id("new/nested/file"),
    ];
    koil.update(&entries).unwrap();
    let changes: Vec<(Action, Vec<usize>)> = koil
        .changes()
        .into_iter()
        .map(|c| (c.action, c.needs))
        .collect();
    // the swap is its two renames, without a temp path, and the new dirs go before what is in them
    assert_eq!(
        changes,
        [
            (
                Action::Rename(test_path("file"), test_path("file2")),
                vec![1]
            ),
            (
                Action::Rename(test_path("file2"), test_path("file")),
                vec![0]
            ),
            (Action::DeleteFile(test_path("qwerty")), vec![]),
            (Action::CreateDir(test_path("new")), vec![]),
            (Action::CreateDir(test_path("new/nested")), vec![3]),
            (Action::CreateFile(test_path("new/nested/file")), vec![3, 4]),
        ]
    );
}

// ── paths that are not Unicode ───────────────────────────────────────────────

/// `start` and a part that is not Unicode, as a name can be on Linux (a byte that is not
/// UTF-8), or on Windows (a lone surrogate)
fn not_unicode(start: &str) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec([start.as_bytes(), b"\xff"].concat())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = start.encode_utf16().collect();
        wide.push(0xd800);
        OsString::from_wide(&wide)
    }
}

/// `test_koil()`, with an ID listed in it whose name is not Unicode, and that ID (no such
/// file can be made on macOS, whose filesystem keeps only UTF-8 names)
fn koil_with_name_not_unicode(name: &Path) -> (Koil, Id) {
    let mut koil = test_koil();
    koil.ids.push(koil.current_dir().join(name));
    koil.current_listing.insert(koil.ids.len() - 1);
    let id = to_id(koil.ids.len() - 1);
    (koil, id)
}

#[test]
fn test_state_with_paths_not_unicode() {
    let mut koil = test_koil();
    let path = koil.current_dir().join(not_unicode("a"));
    koil.ids.push(path.clone());
    koil.diff.without_id.insert(path.clone(), false);
    koil.diff
        .with_id
        .insert(0, (path.clone(), vec![path.clone()]));
    koil.undo.push(Applied {
        time: SystemTime::UNIX_EPOCH,
        dir: path.clone(),
        steps: vec![Undo::Trash(path.clone()), Undo::Rename(path.clone(), path)],
    });
    let loaded = Koil::load_state(&koil.save_state()).unwrap();
    assert_eq!(koil.ids, loaded.ids);
    assert_eq!(koil.diff, loaded.diff);
    assert_eq!(koil.undo, loaded.undo);
}

#[test]
fn test_unicode_paths_are_strings() {
    // as serde keeps them, so what was saved before reads the same
    let applied = Applied {
        time: SystemTime::UNIX_EPOCH,
        dir: "/a".into(),
        steps: vec![Undo::Rename("/a/b".into(), "/a/c".into())],
    };
    let json = serde_json::to_value(&applied).unwrap();
    assert_eq!("/a", json["dir"]);
    assert_eq!(
        serde_json::json!(["/a/b", "/a/c"]),
        json["steps"][0]["Rename"]
    );
}

#[test]
fn test_conflict_with_path_not_unicode() {
    // a frontend hands it back to `resolve`
    let path = test_path("").join(not_unicode("a"));
    let conflict = Conflict {
        kind: ConflictKind::Gone,
        id: Id(0),
        from: path.clone(),
        to: Some(path.clone()),
        is_dir: false,
        listed: vec![with_id(Id(0), "a")],
        elsewhere: vec![path],
    };
    let json = serde_json::to_string(&conflict).unwrap();
    assert_eq!(conflict, serde_json::from_str(&json).unwrap());
}

#[test]
fn test_read_shown() {
    let name = not_unicode("a");
    let shown = name.to_string_lossy().into_owned();
    let (koil, a) = koil_with_name_not_unicode(Path::new(&name));
    let read = |entry: Entry| koil.read_shown(entry).name;
    // as it was shown, alone or in another dir
    assert_eq!(PathBuf::from(&name), read(with_id(a, &shown)));
    assert_eq!(
        Path::new("dir").join(&name),
        read(with_id(a, &format!("dir/{shown}")))
    );
    assert!(!koil.is_pending(&koil.read_shown(with_id(a, &shown))));
    // renamed, or new
    assert_eq!(PathBuf::from("b"), read(with_id(a, "b")));
    assert_eq!(PathBuf::from(&shown), read(without_id(&shown)));
    // an ID whose path is Unicode, as written
    let file = id(&koil, "file");
    assert_eq!(PathBuf::from(&shown), read(with_id(file, &shown)));
}

#[test]
fn test_read_shown_dir_part() {
    // a pattern's names are paths, whose dirs can be what is not Unicode
    let dir = not_unicode("d");
    let shown = dir.to_string_lossy().into_owned();
    let (koil, f) = koil_with_name_not_unicode(&Path::new(&dir).join("f"));
    let read = |name: &str| koil.read_shown(with_id(f, name)).name;
    assert_eq!(Path::new(&dir).join("f"), read(&format!("{shown}/f")));
    assert_eq!(Path::new(&dir).join("g"), read(&format!("{shown}/g")));
    assert_eq!(PathBuf::from("x/f"), read("x/f"));
}

#[test]
fn test_unchanged_name_not_unicode() {
    // shown with `�`, and read back as it was shown, it changes nothing
    let name = not_unicode("a");
    let (mut koil, a) = koil_with_name_not_unicode(Path::new(&name));
    let shown = with_id(a, &name.to_string_lossy());
    let mut entries = test_dir_listing(&koil);
    entries.push(koil.read_shown(shown.clone()));
    koil.update(&entries).unwrap();
    assert_eq!(Vec::<Action>::new(), koil.compute_actions());
    // as it was shown, it would be renamed
    entries.pop();
    entries.push(shown);
    koil.update(&entries).unwrap();
    assert_eq!(
        vec![Action::Rename(
            test_path("").join(&name),
            test_path(&name.to_string_lossy())
        )],
        koil.compute_actions()
    );
}

/// Names that Windows reads as another, which WSL, Git or a zip can make: `x.` and `x ` as `x`,
/// and `...` as the dir it is in. koil listed what is in `x` for `x.`, or said it is not there
#[cfg(windows)]
#[test]
fn test_names_windows_misreads() {
    use crate::recycle::as_written;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let real = |path: &str| as_written(&root.join(path));
    for dir in ["x", "x.", "x ", "y."] {
        fs::create_dir(real(dir)).unwrap();
        fs::write(real(dir).join("a"), dir).unwrap();
        fs::write(real(dir).join(format!("of-{}", dir.len())), dir).unwrap();
    }
    fs::write(real("..."), "dots").unwrap();
    let settings = Settings {
        show_hidden: true,
        ..Settings::default()
    };
    let mut koil = Koil::default();
    koil.open_with(&root, settings).unwrap();
    let names = |koil: &Koil| -> Vec<String> {
        (koil.listing().iter())
            .map(|e| format!("{}{}", e.name.display(), if e.is_dir { "/" } else { "" }))
            .collect()
    };
    assert_eq!(["x/", "x /", "x./", "y./", "..."].as_slice(), names(&koil));

    // each opens as itself, and `..` leaves it
    for (dir, inside) in [
        ("x", "of-1"),
        ("x.", "of-2"),
        ("x ", "of-2"),
        ("y.", "of-2"),
    ] {
        koil.open(root.join(dir)).unwrap();
        assert_eq!(["a", inside].as_slice(), names(&koil), "{dir}");
        let text = fs::read_to_string(koil.current_dir().join("a")).unwrap();
        assert_eq!(dir, text);
        koil.open("..").unwrap();
        assert_eq!(root, koil.current_dir());
    }
    // what is in them is not listed as what is in the other
    koil.open("**/*").unwrap();
    let found = names(&koil);
    assert!(
        found.contains(&"x/of-1".into()) && found.contains(&"x./".into()),
        "{found:?}"
    );
    assert!(!found.contains(&"x./of-1".into()), "{found:?}");
    koil.open(&root).unwrap();

    // a file and a dir made in `x.`, a copy, `...` renamed, and `x.` renamed, then all undone
    let apply = |koil: &mut Koil, changed: Vec<Entry>, left_out: &[&str]| {
        let mut entries = koil.listing();
        entries.retain(|e| !left_out.iter().any(|n| e.name == Path::new(n)));
        entries.extend(changed);
        koil.update(&entries).unwrap();
        koil.apply().unwrap();
    };
    let copy = with_id(id(&koil, "y."), "z");
    let dots = with_id(id(&koil, "..."), "dots");
    let made = ["x./new", "x./sub/"].map(without_id);
    let changed = made.into_iter().chain([copy, dots]).collect();
    apply(&mut koil, changed, &["..."]);
    assert!(real("x.").join("new").is_file() && real("x.").join("sub").is_dir());
    assert!(!real("x").join("new").exists());
    assert_eq!("y.", fs::read_to_string(root.join("z/a")).unwrap());
    assert_eq!("dots", fs::read_to_string(root.join("dots")).unwrap());
    let renamed = with_id(id(&koil, "x."), "q");
    apply(&mut koil, vec![renamed], &["x."]);
    assert_eq!("x.", fs::read_to_string(root.join("q/a")).unwrap());
    // `x` is there, but not at `x.`
    koil.undo().unwrap();
    assert_eq!("x.", fs::read_to_string(real("x.").join("a")).unwrap());
    assert_eq!("x", fs::read_to_string(root.join("x/a")).unwrap());

    // followed as it changes on disk
    koil.open(root.join("x.")).unwrap();
    let entries = koil.listing();
    let a = keep(&koil, "a");
    fs::rename(real("x.").join("a"), real("x.").join("b")).unwrap();
    let synced = koil.sync(&entries).unwrap();
    let to = with_id(a.id.unwrap(), "b");
    assert_eq!(vec![Edit::Change { from: a, to }], synced.edits);
}

/// The `\\?\` that a dir with such a name has before it is never shown, and what is shown opens it
#[cfg(windows)]
#[test]
fn test_verbatim_not_shown() {
    let shown = |path: &str| with_slashes(Path::new(path));
    assert_eq!(Path::new("C:/a/x."), shown(r"\\?\C:\a\x."));
    assert_eq!(Path::new("C:/"), shown(r"\\?\C:\"));
    assert_eq!(
        Path::new("//nas/media/aux"),
        shown(r"\\?\UNC\nas\media\aux")
    );
    // it has no other name
    let volume = r"\\?\Volume{0-1}\a";
    assert_eq!(Path::new(volume), shown(volume));

    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    for name in ["aux", "x."] {
        let dir = crate::recycle::as_written(&root.join(name));
        fs::create_dir(&dir).unwrap();
        let mut koil = Koil::default();
        koil.open(&dir).unwrap();
        assert_eq!(dir, koil.current_dir());
        let location = koil.location();
        assert_eq!(with_slashes(&root).join(name), with_slashes(&location));
        assert!(!location.to_string_lossy().contains('\\'), "{location:?}");
        koil.open(&root).unwrap();
        koil.open(&location).unwrap();
        assert_eq!(dir, koil.current_dir());
    }
}
