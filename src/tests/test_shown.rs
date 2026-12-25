use super::*;
use std::fs;
use tempfile::TempDir;

/// A temp dir with a file for each of `names` (a dir for one that ends with `/`), open
fn koil_with(names: &[&str]) -> (TempDir, Koil) {
    let tmp = tempfile::tempdir().unwrap();
    for name in names {
        let path = tmp.path().join(name);
        match name.ends_with('/') {
            true => fs::create_dir(path).unwrap(),
            false => fs::write(path, name).unwrap(),
        }
    }
    let mut koil = Koil::default();
    koil.open(tmp.path()).unwrap();
    (tmp, koil)
}

/// The listing as a frontend shows it, and reads it back
fn shown_and_read(koil: &Koil) -> Vec<Entry> {
    (koil.listing().into_iter())
        .map(|entry| {
            // as who reads a line does
            let name = shown_name(&entry.name).trim().into();
            koil.read_shown(Entry { name, ..entry })
        })
        .collect()
}

#[test]
fn test_shown_name() {
    let shown = |name: &str| shown_name(Path::new(name));
    for plain in [
        "a",
        "a b",
        "é",
        "a\tb",
        "a/b.c",
        "/",
        "/a/",
        "",
        "日本",
        "a\u{202f}b",
    ] {
        assert_eq!(plain, shown(plain));
    }
    assert_eq!("Icon�", shown("Icon\r"));
    assert_eq!("a�b", shown("a\nb"));
    assert_eq!("a�b�", shown("a\u{2028}b\u{2029}"));
    assert_eq!("a␣b", shown("a\u{a0}b"));
    assert_eq!("␣a b␣␣", shown(" a b  "));
    assert_eq!("␣", shown("\u{3000}"));
    // each part of a path
    assert_eq!("/a␣/␣b/c d", shown("/a / b/c d"));
}

#[test]
fn test_read_shown_edited() {
    let (_tmp, mut koil) = koil_with(&[]);
    // the name that `written` is, for an ID whose name is `real`
    let mut read = |real: &str, written: &str| {
        koil.ids.push(koil.current_dir().join(real));
        let entry = with_id(to_id(koil.ids.len() - 1), written);
        // with `/`, also on Windows
        let name = with_slashes(&koil.read_shown(entry).name);
        name.to_str().unwrap().to_string()
    };
    // as it was, alone or in another dir
    assert_eq!("a\u{a0}b", read("a\u{a0}b", "a␣b"));
    assert_eq!("x/Icon\r", read("Icon\r", "x/Icon�"));
    assert_eq!(" a ", read(" a ", "␣a␣"));
    // changed around it
    assert_eq!("xa\u{a0}by", read("a\u{a0}b", "xa␣by"));
    assert_eq!("b\u{a0}\u{a0}a\r", read("a\u{a0}\u{a0}b\r", "b␣␣a�"));
    // one of them deleted
    assert_eq!("a b\u{a0}c", read("a\u{a0}b\u{a0}c", "a b␣c"));
    assert_eq!("a\u{a0}b c", read("a\u{a0}b\u{a0}c", "a␣b c"));
    assert_eq!("a", read(" a", "a"));
    // more of them than there were
    assert_eq!("a\u{a0}b␣", read("a\u{a0}b", "a␣b␣"));
    // what has them itself, or another's
    assert_eq!("a␣b", read("a␣b", "a␣b"));
    assert_eq!("a␣\u{a0}b", read("a␣\u{a0}b", "a␣␣b"));
    assert_eq!("a␣b", read("ab", "a␣b"));
}

#[test]
fn test_unchanged_as_shown() {
    let names = ["a\u{a0}b", "z", "d\u{a0}/"];
    let (_tmp, mut koil) = koil_with(&names);
    let entries = shown_and_read(&koil);
    assert_eq!(koil.listing(), entries);
    koil.update(&entries).unwrap();
    assert!(!koil.has_changes());
}

/// Names Windows can not have
#[cfg(not(windows))]
#[test]
fn test_unchanged_names_that_lines_lose() {
    // `Icon\r` is what macOS keeps a folder's own icon in
    let names = ["Icon\r", "a\nb", " a", "a ", "a", "  ", "x", "d /"];
    let (tmp, mut koil) = koil_with(&names);
    let entries = shown_and_read(&koil);
    assert_eq!(koil.listing(), entries);
    koil.update(&entries).unwrap();
    assert!(!koil.has_changes());
    // moved to another dir with the name it has, but not to a new one like it
    koil.open("d ").unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let icon = koil.id_of(&root.join("Icon\r")).unwrap();
    let moved = koil.read_shown(with_id(icon, "Icon�"));
    koil.update(std::slice::from_ref(&moved)).unwrap();
    assert_eq!(
        vec![Action::Copy(root.join("Icon\r"), root.join("d /Icon\r"))],
        koil.compute_actions()
    );
    let renamed = koil.read_shown(with_id(icon, "Icons�"));
    let error = koil.update(&[renamed]).unwrap_err();
    let kinds: Vec<_> = error.errors.into_iter().map(|e| e.kind).collect();
    assert!(matches!(
        kinds[..],
        [EntryErrorKind::ControlCharacter { .. }]
    ));
}

#[test]
fn test_open_as_shown() {
    let (tmp, mut koil) = koil_with(&["a\u{a0}b/", "a\u{a0}b/c\u{a0}/", "x␣/", "f\u{a0}"]);
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let dir = root.join("a\u{a0}b");
    // alone, in another dir, and before a pattern
    koil.open("a␣b").unwrap();
    assert_eq!(dir, koil.current_dir());
    koil.open(shown_name(&dir.join("c\u{a0}"))).unwrap();
    assert_eq!(dir.join("c\u{a0}"), koil.current_dir());
    koil.open(format!("{}/*", shown_name(&dir))).unwrap();
    assert_eq!(dir, koil.current_dir());
    assert_eq!(Some(&Pattern::Glob("*".into())), koil.pattern());
    koil.open(&root).unwrap();
    // one named so, and one that is not there
    koil.open("x␣").unwrap();
    assert_eq!(root.join("x␣"), koil.current_dir());
    assert!(koil.open("../y␣").is_err());
    koil.open(&root).unwrap();
    // completed as it is shown
    let settings = Settings::default();
    assert_eq!(vec!["a␣b/"], koil.complete("a", &settings).names);
    assert_eq!(vec!["c␣/"], koil.complete("a␣b/", &settings).names);
    // a file
    assert_eq!(Some(root.join("f\u{a0}")), koil.path_shown(Path::new("f␣")));
    assert_eq!(None, koil.path_shown(Path::new("f")));
}

/// Of two that are shown the same, the one that is open
#[test]
fn test_open_same_as_shown() {
    let (_tmp, mut koil) = koil_with(&["a\u{a0}/", "a\u{2003}/"]);
    for name in ["a\u{a0}", "a\u{2003}"] {
        let dir = koil.current_dir().join(name);
        koil.open(&dir).unwrap();
        koil.open(shown_name(&dir)).unwrap();
        assert_eq!(dir, koil.current_dir());
        koil.open("..").unwrap();
    }
}
