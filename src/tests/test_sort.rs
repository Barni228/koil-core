use super::*;
use std::fs;
use std::time::Duration;
use tempfile::TempDir;

/// A temp dir with the files `b.txt` (3 bytes), `A.rs` (10 bytes), `c` (1 byte) and `a10.txt`
/// (5 bytes), and the dirs `big` (3 entries, one hidden) and `small` (empty), and its path as
/// koil reads it (canonical, like `/private/var` on macOS)
/// Each file is a minute older than the one before it
fn setup() -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let now = SystemTime::now();
    for (i, (name, size)) in [("b.txt", 3), ("A.rs", 10), ("c", 1), ("a10.txt", 5)]
        .into_iter()
        .enumerate()
    {
        let path = root.join(name);
        fs::write(&path, "x".repeat(size)).unwrap();
        let time = now - Duration::from_secs(60 * (i as u64 + 1));
        let times = fs::FileTimes::new().set_modified(time).set_accessed(time);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(times)
            .unwrap();
    }
    fs::create_dir(root.join("big")).unwrap();
    for name in ["1", "2", ".3"] {
        fs::write(root.join("big").join(name), "").unwrap();
    }
    fs::create_dir(root.join("small")).unwrap();
    (tmp, root)
}

/// Koil with `dir` open, sorted by `by` (the other way round if `reverse`)
fn open_sorted(dir: &Path, by: SortBy, reverse: bool) -> Koil {
    open_with(
        dir,
        Sort {
            by,
            reverse,
            ..Sort::default()
        },
    )
}

/// Koil with `dir` open, sorted by `by` with the dirs and files together
fn open_mixed(dir: &Path, by: SortBy, reverse: bool) -> Koil {
    let sort = Sort {
        by,
        reverse,
        dirs_first: false,
    };
    open_with(dir, sort)
}

/// Koil with `dir` open, sorted as `sort` says
fn open_with(dir: &Path, sort: Sort) -> Koil {
    let mut koil = Koil::builder()
        .settings(Settings {
            sort,
            ..Settings::default()
        })
        .build();
    koil.open(dir).unwrap();
    koil
}

/// The names of the listing, with `/` after a dir's
fn names(koil: &Koil) -> Vec<String> {
    names_of(koil.listing())
}

/// The names of `entries`, with `/` after a dir's
fn names_of(entries: Vec<Entry>) -> Vec<String> {
    let name = |e: Entry| {
        let slash = if e.is_dir { "/" } else { "" };
        format!("{}{slash}", e.name.display())
    };
    entries.into_iter().map(name).collect()
}

#[test]
fn test_sort_by_name() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Name, false);
    assert_eq!(
        vec!["big/", "small/", "A.rs", "a10.txt", "b.txt", "c"],
        names(&koil)
    );
}

#[test]
fn test_sort_by_name_reversed() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Name, true);
    // dirs still come first
    assert_eq!(
        vec!["small/", "big/", "c", "b.txt", "a10.txt", "A.rs"],
        names(&koil)
    );
}

#[test]
fn test_sort_dirs_with_files() {
    let (_tmp, root) = setup();
    let koil = open_mixed(&root, SortBy::Name, false);
    assert_eq!(
        vec!["A.rs", "a10.txt", "b.txt", "big/", "c", "small/"],
        names(&koil)
    );
    let koil = open_mixed(&root, SortBy::Name, true);
    assert_eq!(
        vec!["small/", "c", "big/", "b.txt", "a10.txt", "A.rs"],
        names(&koil)
    );
}

#[test]
fn test_sort_dirs_with_files_by_size() {
    let (_tmp, root) = setup();
    // a dir's size is not known, so after the files, by how many entries it has, and new
    // entries still last, by name
    let mut koil = open_mixed(&root, SortBy::Size, false);
    let mut entries = koil.listing();
    entries.extend([without_id("z"), without_id("new/"), without_id("m")]);
    koil.update(&entries).unwrap();
    assert_eq!(
        vec![
            "A.rs", "a10.txt", "b.txt", "c", "big/", "small/", "m", "new/", "z"
        ],
        names(&koil)
    );
    let koil = open_mixed(&root, SortBy::Size, true);
    assert_eq!(
        vec!["small/", "big/", "c", "b.txt", "a10.txt", "A.rs"],
        names(&koil)
    );
}

#[test]
fn test_sort_natural() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Natural, false);
    assert_eq!(
        vec!["big/", "small/", "A.rs", "a10.txt", "b.txt", "c"],
        names(&koil)
    );
}

#[test]
fn test_natural_order() {
    let mut names = vec!["a10", "a2", "B", "a1", "a02b", "a2a", "", "10", "9", "a"];
    names.sort_by(|a, b| natural_order(a, b).then_with(|| a.cmp(b)));
    assert_eq!(
        vec!["", "9", "10", "a", "a1", "a2", "a2a", "a02b", "a10", "B"],
        names
    );
}

#[test]
fn test_sort_by_extension() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Extension, false);
    // no extension first, and then by name
    assert_eq!(
        vec!["big/", "small/", "c", "A.rs", "a10.txt", "b.txt"],
        names(&koil)
    );
}

#[test]
fn test_sort_by_size() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Size, false);
    // a dir by its entries, without hidden ones
    assert_eq!(
        vec!["big/", "small/", "A.rs", "a10.txt", "b.txt", "c"],
        names(&koil)
    );
    let big = koil.metadata(id(&koil, "big")).unwrap();
    assert_eq!((true, Some(2)), (big.is_dir, big.entries));
    let a = koil.metadata(id(&koil, "A.rs")).unwrap();
    assert_eq!((false, 10, None), (a.is_dir, a.size, a.entries));
}

#[test]
fn test_sort_by_size_reversed() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Size, true);
    assert_eq!(
        vec!["small/", "big/", "c", "b.txt", "a10.txt", "A.rs"],
        names(&koil)
    );
}

#[test]
fn test_sort_by_size_counts_hidden_entries_when_shown() {
    let (_tmp, root) = setup();
    let mut koil = open_sorted(&root, SortBy::Size, false);
    let settings = Settings {
        show_hidden: true,
        ..koil.settings().clone()
    };
    koil.set_settings(settings).unwrap();
    let big = koil.metadata(id(&koil, "big")).unwrap();
    assert_eq!(Some(3), big.entries);
}

#[test]
fn test_entries_only_counted_when_sorting_by_size() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Modified, false);
    assert_eq!(None, koil.metadata(id(&koil, "big")).unwrap().entries);
}

#[test]
fn test_sort_by_disk_size() {
    let (_tmp, root) = setup();
    fs::write(root.join("written"), vec![1; 100_000]).unwrap();
    let koil = open_sorted(&root, SortBy::Disk, false);
    // a dir by its entries, as by size
    assert_eq!(vec!["big/", "small/", "written"], names(&koil)[..3]);
    let big = koil.metadata(id(&koil, "big")).unwrap();
    assert_eq!(Some(2), big.entries);
    let written = koil.metadata(id(&koil, "written")).unwrap();
    assert!(written.disk_size.unwrap() >= 100_000, "{written:?}");
    let koil = open_sorted(&root, SortBy::Disk, true);
    assert_eq!(vec!["small/", "big/"], names(&koil)[..2]);
    assert_eq!(Some("written"), names(&koil).last().map(String::as_str));
}

/// A sparse file is bigger than what it takes on disk
#[cfg(unix)]
#[test]
fn test_sort_by_disk_size_not_size() {
    let (_tmp, root) = setup();
    fs::write(root.join("written"), vec![1; 100_000]).unwrap();
    let sparse = fs::File::create(root.join("sparse")).unwrap();
    sparse.set_len(10_000_000).unwrap();
    let files = |by| -> Vec<String> {
        let koil = open_sorted(&root, by, false);
        names(&koil).into_iter().skip(2).collect()
    };
    assert_eq!(files(SortBy::Size)[..2], ["sparse", "written"]);
    let by_disk = files(SortBy::Disk);
    assert_eq!(
        (by_disk.first(), by_disk.last()),
        (Some(&"written".into()), Some(&"sparse".into()))
    );
}

#[test]
fn test_disk_size_only_read_when_sorting_by_it() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Size, false);
    assert_eq!(None, koil.metadata(id(&koil, "A.rs")).unwrap().disk_size);
}

#[test]
fn test_disk_size() {
    let (_tmp, root) = setup();
    let path = root.join("written");
    fs::write(&path, vec![1; 100_000]).unwrap();
    let size = disk_size(&path, &path.symlink_metadata().unwrap()).unwrap();
    // in whole blocks
    assert!((100_000..200_000).contains(&size), "{size}");
}

/// A file that can not be opened, not even to ask what it takes, like `C:\\pagefile.sys`: here one
/// that is deleted once what has it open lets go of it
#[cfg(windows)]
#[test]
fn test_disk_size_not_opened() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
    let (_tmp, root) = setup();
    let path = root.join("written");
    fs::write(&path, vec![1; 100_000]).unwrap();
    let meta = path.symlink_metadata().unwrap();
    let opened = disk_size(&path, &meta).unwrap();
    let file = fs::OpenOptions::new()
        .access_mode(DELETE)
        .open(&path)
        .unwrap();
    let delete = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the handle is open while `file` is, and `delete` is as big as the size given
    let set = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const delete).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    assert!(set != 0 && fs::File::open(&path).is_err());
    assert_eq!(disk_size(&path, &meta), Some(opened));
}

#[test]
fn test_sort_by_items() {
    let (_tmp, root) = setup();
    // the dirs by their entries, and the files, which have none, by name, also when they are
    // sorted together
    let files = ["A.rs", "a10.txt", "b.txt", "c"];
    let mut expected = [vec!["big/", "small/"], files.to_vec()].concat();
    let koil = open_sorted(&root, SortBy::Items, false);
    assert_eq!(expected, names(&koil));
    let big = koil.metadata(id(&koil, "big")).unwrap();
    assert_eq!(Some(2), big.entries);
    let koil = open_mixed(&root, SortBy::Items, false);
    assert_eq!(expected, names(&koil));
    // those a frontend counted go before the others, whatever they have themselves
    let counted = |dir: &Path| dir.ends_with("small").then_some(0);
    expected.swap(0, 1);
    for koil in [&koil, &open_sorted(&root, SortBy::Items, false)] {
        assert_eq!(expected, names_of(koil.listing_with(counted)));
    }
    // the other way round, the dirs stay first unless they are sorted together
    expected.reverse();
    let koil = open_mixed(&root, SortBy::Items, true);
    assert_eq!(expected, names_of(koil.listing_with(counted)));
    let koil = open_sorted(&root, SortBy::Items, true);
    assert_eq!(vec!["small/", "big/", "c"], names(&koil)[..3]);
}

/// Only a dir is asked for how many items it has
#[test]
fn test_files_have_no_items() {
    let (_tmp, root) = setup();
    let koil = open_mixed(&root, SortBy::Items, false);
    let listing = koil.listing_with(|dir| {
        assert!(dir.is_dir(), "{dir:?}");
        Some(1)
    });
    assert_eq!(["big/", "small/", "A.rs"], names_of(listing)[..3]);
}

#[test]
fn test_sort_by_modified() {
    let (_tmp, root) = setup();
    let files = |reverse| -> Vec<String> {
        let koil = open_sorted(&root, SortBy::Modified, reverse);
        names(&koil).into_iter().skip(2).collect()
    };
    assert_eq!(vec!["b.txt", "A.rs", "c", "a10.txt"], files(false));
    assert_eq!(vec!["a10.txt", "c", "A.rs", "b.txt"], files(true));
}

#[test]
fn test_sort_by_accessed() {
    let (_tmp, root) = setup();
    let koil = open_sorted(&root, SortBy::Accessed, false);
    let files: Vec<String> = names(&koil).into_iter().skip(2).collect();
    assert_eq!(vec!["b.txt", "A.rs", "c", "a10.txt"], files);
}

#[test]
fn test_sort_changed_by_settings() {
    let (_tmp, root) = setup();
    let mut koil = open_sorted(&root, SortBy::Name, false);
    let settings = Settings {
        sort: Sort {
            by: SortBy::Size,
            ..Sort::default()
        },
        ..Settings::default()
    };
    let listing = koil.listing();
    let updated = koil.update_and_open(&listing, settings, None).unwrap();
    // the same entries, in another order
    assert!(!updated.moved);
    assert_eq!(
        vec!["big/", "small/", "A.rs", "a10.txt", "b.txt", "c"],
        names(&koil)
    );
    assert_eq!(Some(2), koil.metadata(id(&koil, "big")).unwrap().entries);
}

#[test]
fn test_sort_keeps_new_entries_last() {
    let (_tmp, root) = setup();
    let mut koil = open_sorted(&root, SortBy::Size, false);
    let mut entries = koil.listing();
    entries.extend([without_id("z"), without_id("new/"), without_id("m")]);
    // renamed: sorted by its new name among ones of the same size
    entries[2] = with_id(id(&koil, "A.rs"), "renamed.rs");
    koil.update(&entries).unwrap();
    assert_eq!(
        vec![
            "big/",
            "small/",
            "renamed.rs",
            "a10.txt",
            "b.txt",
            "c",
            "m",
            "new/",
            "z"
        ],
        names(&koil)
    );
    // still last, by name the other way round
    let settings = Settings {
        sort: Sort {
            by: SortBy::Size,
            reverse: true,
            ..Sort::default()
        },
        ..Settings::default()
    };
    koil.set_settings(settings).unwrap();
    let new: Vec<String> = names(&koil).into_iter().skip(6).collect();
    assert_eq!(vec!["z", "new/", "m"], new);
}

#[test]
fn test_compare_is_listing_order() {
    let (_tmp, root) = setup();
    for by in [
        SortBy::Name,
        SortBy::Natural,
        SortBy::Extension,
        SortBy::Size,
        SortBy::Disk,
        SortBy::Items,
        SortBy::Modified,
        SortBy::Created,
        SortBy::Accessed,
    ] {
        for (reverse, dirs_first) in [(false, true), (true, true), (false, false), (true, false)] {
            let sort = Sort {
                by,
                reverse,
                dirs_first,
            };
            let mut koil = open_with(&root, sort);
            let mut entries = koil.listing();
            entries.extend([without_id("new"), without_id("a/")]);
            koil.update(&entries).unwrap();
            let listing = koil.listing();
            let mut sorted = listing.clone();
            sorted.reverse();
            sorted.sort_by(|a, b| koil.compare(a, b));
            assert_eq!(listing, sorted, "{sort:?}");
        }
    }
}

/// A frontend that counts what is inside the dirs gives their sizes, and those it did not
/// count are sorted as without them
#[test]
fn test_listing_with_dir_sizes() {
    let (_tmp, root) = setup();
    for name in ["full", "other"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(root.join("full/1"), "").unwrap();
    let dir_size = |dir: &Path| match dir.file_name()?.to_str()? {
        "small" => Some(7),
        "full" => Some(3),
        _ => None,
    };
    let check = |koil: &Koil, expected: Vec<&str>| {
        let listing = koil.listing_with(dir_size);
        assert_eq!(expected, names_of(listing.clone()));
        let mut sorted = listing.clone();
        sorted.reverse();
        sorted.sort_by(|a, b| koil.compare_with(a, b, dir_size));
        assert_eq!(listing, sorted);
    };
    let koil = open_sorted(&root, SortBy::Size, false);
    let files = ["A.rs", "a10.txt", "b.txt", "c"];
    // `big` has more entries than `other`
    let dirs = ["small/", "full/", "big/", "other/"];
    check(&koil, [dirs, files].concat());
    // among the files, where `full` is as big as `b.txt`, and goes after it
    let mut mixed = vec![
        "A.rs", "small/", "a10.txt", "b.txt", "full/", "c", "big/", "other/",
    ];
    check(&open_mixed(&root, SortBy::Size, false), mixed.clone());
    mixed.reverse();
    check(&open_mixed(&root, SortBy::Size, true), mixed);
    // new entries have no size, and sorted by anything else, nothing asks for one
    let mut koil = open_mixed(&root, SortBy::Size, false);
    let mut entries = koil.listing();
    entries.extend([without_id("small/new"), without_id("z/"), without_id("m")]);
    koil.update(&entries).unwrap();
    let listing = names_of(koil.listing_with(dir_size));
    assert_eq!(["m", "z/"], listing[8..]);
    let koil = open_sorted(&root, SortBy::Name, false);
    let asked = |_: &Path| -> Option<u64> { panic!("asked for a size") };
    assert_eq!(koil.listing(), koil.listing_with(asked));
}

#[test]
fn test_metadata_of_id_from_another_dir() {
    let (_tmp, root) = setup();
    let mut koil = open_sorted(&root, SortBy::Size, false);
    let a = id(&koil, "A.rs");
    koil.open(root.join("big")).unwrap();
    // not in the listing, so read from disk
    assert_eq!(10, koil.metadata(a).unwrap().size);
    fs::write(root.join("A.rs"), "longer than before").unwrap();
    assert_eq!(18, koil.metadata(a).unwrap().size);
}

#[test]
fn test_settings_without_sort_load() {
    let settings: Settings = serde_json::from_str(r#"{"show_hidden": true}"#).unwrap();
    assert_eq!(Sort::default(), settings.sort);
    let sort: Sort = serde_json::from_str(r#"{"by": "size"}"#).unwrap();
    assert_eq!(
        (SortBy::Size, false, true),
        (sort.by, sort.reverse, sort.dirs_first)
    );
}

/// A dir with enough entries to read what is at them on threads (see `seen_at`): each is what
/// it is, whichever thread read it, and new IDs are given in the order of the names
#[test]
fn test_many_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let size = |i: usize| i % 97;
    for i in 0..3000 {
        let path = root.join(format!("f{i:04}"));
        match i % 10 {
            0 => fs::create_dir(path).unwrap(),
            _ => fs::write(path, "x".repeat(size(i))).unwrap(),
        }
    }
    let koil = open_sorted(&root, SortBy::Size, false);
    let listing = koil.listing();
    assert_eq!(3000, listing.len());
    for entry in &listing {
        let i: usize = entry.name.to_str().unwrap()[1..].parse().unwrap();
        assert_eq!(i.is_multiple_of(10), entry.is_dir, "{entry:?}");
        let meta = koil.metadata(entry.id.unwrap()).unwrap();
        assert_eq!(entry.is_dir, meta.is_dir);
        if !entry.is_dir {
            assert_eq!(size(i) as u64, meta.size, "{entry:?}");
        }
    }
    let mut by_id = listing.clone();
    by_id.sort_by_key(|e| e.id);
    let names: Vec<PathBuf> = by_id.into_iter().map(|e| e.name).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(sorted, names);
}
