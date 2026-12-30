use super::*;
use std::time::Duration;
use tempfile::TempDir;

/// A temp dir with empty `files` and the dirs they are in (a trailing `/` marks a dir), and
/// its path as koil reads it
fn dir_with(files: &[&str]) -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    for file in files {
        let path = root.join(file);
        if file.ends_with('/') {
            fs::create_dir_all(path).unwrap();
            continue;
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    (tmp, root)
}

/// The names in `entries`, in order, with `/` after a dir's
fn names_of(entries: Vec<Entry>) -> Vec<String> {
    let name = |e: Entry| format!("{}{}", e.name.display(), if e.is_dir { "/" } else { "" });
    entries.into_iter().map(name).collect()
}

/// What `words` find in `dir`, in order
fn found(dir: &Path, words: &str) -> Vec<String> {
    let mut koil = Koil::default();
    koil.find(dir, words).unwrap();
    names_of(koil.listing())
}

/// The regex of `words`
fn regex_of(words: &str) -> String {
    regex_of_skipping(words, &[])
}

/// The regex of `words`, without the names in `skip`
fn regex_of_skipping(words: &str, skip: &[&str]) -> String {
    let skip: Vec<String> = skip.iter().map(|name| name.to_string()).collect();
    Pattern::Find(words.into()).to_regex(&skip).unwrap()
}

#[test]
fn test_find_best_first() {
    let (_tmp, root) = dir_with(&[
        "a/awordwithbobinside",
        "a/bob/",
        "bobcat",
        "c/d/e/bob",
        "kabobs/",
        "my-bob-notes",
        "z/bob.txt",
        "z/MyBobList",
        "other",
    ]);
    assert_eq!(
        found(&root, "bob"),
        [
            // the name, in fewer dirs first
            "a/bob/",
            "c/d/e/bob",
            "z/bob.txt",
            // a whole word, also one that starts with an uppercase letter
            "my-bob-notes",
            "z/MyBobList",
            "bobcat",
            // anywhere, where a dir is not before a file, but one in fewer dirs is
            "kabobs/",
            "a/awordwithbobinside",
        ]
    );
}

#[test]
fn test_find_words() {
    let files = [
        "koil/src/listing.rs",
        "koil/src/listing/",
        "koil/list/other.rs",
        "core/src/listing.rs",
        "koil_list",
        "list_koil",
        "my file",
        "myfile",
        "-x",
        "a*b",
        "ab",
    ];
    // Windows has no `*` in names
    let files = &files[..if cfg!(windows) { 9 } else { 11 }];
    let (_tmp, root) = dir_with(files);
    let finds = |words: &str, expected: &[&str]| {
        let mut names = found(&root, words);
        names.sort();
        assert_eq!(names, expected, "{words}");
    };
    // the last word is in the name, the others before it
    let lists = [
        "koil/list/",
        "koil/src/listing.rs",
        "koil/src/listing/",
        "koil_list",
    ];
    finds("koil list", &lists);
    finds("  koil   list ", &lists);
    // only dirs, and only in the name of a dir
    finds("koil list/", &["koil/list/", "koil/src/listing/"]);
    finds("koil/ list", &lists[..3]);
    // whole names
    finds(
        "*.rs",
        &[
            "core/src/listing.rs",
            "koil/list/other.rs",
            "koil/src/listing.rs",
        ],
    );
    finds("koil *.rs", &["koil/list/other.rs", "koil/src/listing.rs"]);
    finds("l*g.rs koil", &[]);
    finds("l*g.* core listing", &["core/src/listing.rs"]);
    // the start of a name
    finds(
        "/list",
        &[
            "core/src/listing.rs",
            "koil/list/",
            "koil/src/listing.rs",
            "koil/src/listing/",
            "list_koil",
        ],
    );
    finds(
        "src/list",
        &[
            "core/src/listing.rs",
            "koil/src/listing.rs",
            "koil/src/listing/",
        ],
    );
    finds(
        "koil /list",
        &["koil/list/", "koil/src/listing.rs", "koil/src/listing/"],
    );
    // quotes
    finds("my file", &["my file", "myfile"]);
    finds("\"my file\"", &["my file"]);
    finds("\"my f", &["my file"]);
    finds("\"-x\"", &["-x"]);
    if !cfg!(windows) {
        finds("\"a*b\"", &["a*b"]);
        finds("a*b", &["a*b", "ab"]);
    }
    // nothing is written yet
    finds("", &[]);
    finds("-", &[]);
    finds("\"\" -\"\"", &[]);
}

#[test]
fn test_find_without() {
    let (_tmp, root) = dir_with(&[
        "target/bob",
        "a/target/b/bob",
        "a/targets/bob",
        "bob/target",
        "bob/bob.min.js",
        "bob/bob.js",
        "qt/bob",
    ]);
    // a whole name, and what is in it
    assert_eq!(
        found(&root, "bob -target"),
        [
            "bob/",
            "qt/bob",
            "a/targets/bob",
            "bob/bob.js",
            "bob/bob.min.js"
        ]
    );
    assert_eq!(
        found(&root, "-target bob -qt -*.min.js"),
        ["bob/", "a/targets/bob", "bob/bob.js"]
    );
    assert_eq!(found(&root, "bob/ -a"), ["bob/"]);
    // a name being written leaves out nothing yet
    assert_eq!(found(&root, "bob -targ"), found(&root, "bob"));
    // only a dir
    assert_eq!(found(&root, "/target -a/"), ["target/", "bob/target"]);
    assert_eq!(
        found(&root, "/target -target/"),
        ["bob/target", "a/targets/"]
    );
    // without any to find, it is everything else
    let mut names = found(&root, "-target -a -qt -bob.*");
    names.sort();
    assert_eq!(names, ["bob/"]);
}

/// A `*` after a `/` is what is in the dir, not the dir itself
#[test]
fn test_find_in_a_dir() {
    let (_tmp, root) = dir_with(&["src/lib/x", "src/y", "y"]);
    assert_eq!(found(&root, "src/*"), ["src/lib/", "src/y"]);
    assert_eq!(found(&root, "y -src/*"), ["y"]);
    assert_eq!(found(&root, "src -src/*"), ["src/"]);
}

#[test]
fn test_find_smart_case() {
    let (_tmp, root) = dir_with(&["a/README.md", "b/readme.md", "c/ÉTÉ"]);
    assert_eq!(found(&root, "readme"), ["a/README.md", "b/readme.md"]);
    assert_eq!(found(&root, "README"), ["a/README.md"]);
    assert_eq!(found(&root, "été"), ["c/ÉTÉ"]);
    // a word without an uppercase letter still ignores it
    assert_eq!(found(&root, "A README"), [""; 0]);
    assert_eq!(found(&root, "a README"), ["a/README.md"]);
    assert_eq!(found(&root, "README.MD"), [""; 0]);
    assert_eq!(found(&root, "ÉTÉ c"), [""; 0]);
    assert_eq!(found(&root, "c ÉTÉ"), ["c/ÉTÉ"]);
}

/// A name with its accents apart from their letters, as macOS' apps write one, is found as it is
/// typed, and the other way round, by words, a glob and a regex
#[test]
fn test_find_accents() {
    let apart =
        |text: &str| -> String { text.replace('é', "e\u{301}").replace('が', "か\u{3099}") };
    let names = ["caf\u{e9}/x", "\u{e9}t\u{e9}.txt", "\u{304c}.txt", "cafe"];
    let files: Vec<String> = [
        apart(names[0]),
        apart(names[1]),
        names[2].into(),
        names[3].into(),
    ]
    .into();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (_tmp, root) = dir_with(&files);
    let index = |koil: &Koil| {
        koil.find_index(&root, Settings::default(), Arc::default())
            .unwrap()
    };
    for (words, file) in [
        ("été", files[1]),
        ("ÉTÉ", ""),
        ("café/", "cafe\u{301}/"),
        ("caf*é", "cafe\u{301}/"),
        ("café x", files[0]),
        ("*é*.txt", files[1]),
        ("が", files[2]),
    ] {
        let expected: Vec<&str> = [file].into_iter().filter(|f| !f.is_empty()).collect();
        for words in [words.to_string(), apart(words)] {
            assert_eq!(found(&root, &words), expected, "{words}");
            let koil = Koil::default();
            let preview = koil
                .preview_find_in(
                    &index(&koil),
                    &root,
                    &words,
                    Settings::default(),
                    9,
                    Arc::default(),
                )
                .unwrap();
            assert_eq!(names_of(preview.entries), expected, "{words}");
        }
    }
    let without = |skip: &str| {
        let mut koil = Koil::default();
        let settings = Settings {
            find_skip: vec![skip.into()],
            ..Settings::default()
        };
        koil.find_with(&root, "/x", settings).unwrap();
        koil.listing().len()
    };
    assert_eq!([without("café"), without("cafe")], [0, 1]);
    for (regex, pattern) in [
        (false, "*té*"),
        (false, "[é]*.txt"),
        (true, "[é]t.*"),
        (true, "ét.\\.txt"),
    ] {
        let settings = Settings {
            regex,
            ..Settings::default()
        };
        for pattern in [pattern.to_string(), apart(pattern)] {
            let mut koil = Koil::default();
            // only a `/` ends a part of a pattern, also on Windows
            let location = format!("{}/{pattern}", with_slashes(&root).display());
            koil.open_with(location, settings.clone()).unwrap();
            assert_eq!(names_of(koil.listing()), [files[1]], "{pattern}");
        }
    }
    let completion = Koil::default().complete(
        &format!("{}/caf\u{e9}", with_slashes(&root).display()),
        &Settings::default(),
    );
    assert_eq!(completion.names, ["cafe\u{301}/"]);
}

#[test]
fn test_find_skip() {
    let (_tmp, root) = dir_with(&[
        "Backups/bob",
        "a/node_modules/x/bob",
        "a/bob",
        "my_backups/bob",
        "bob.tmp",
    ]);
    let names = |words: &str, skip: &[&str]| {
        let mut koil = Koil::default();
        let settings = Settings {
            find_skip: skip.iter().map(|name| name.to_string()).collect(),
            ..Settings::default()
        };
        koil.find_with(&root, words, settings).unwrap();
        names_of(koil.listing())
    };
    let skip = ["backups", "node_modules/", "*.tmp", ""];
    assert_eq!(names("bob", &skip), ["a/bob", "my_backups/bob"]);
    // also where case counts for what is found
    assert_eq!(names("Bob", &skip), [""; 0]);
    assert_eq!(
        regex_of_skipping("Bob", &skip[..1]),
        "(?!(.*/)?(?i:backups)(/|$)).*Bob,*/?"
    );
    // one that is looked for is not left out, nor is one twice
    assert_eq!(
        names("backups/ bob", &skip),
        ["Backups/bob", "my_backups/bob"]
    );
    assert_eq!(
        regex_of_skipping("bob -backups", &skip[..1]),
        regex_of("bob -backups")
    );
    // nothing is found yet, and a dir is listed whole
    assert_eq!(names("", &skip), [""; 0]);
    let mut koil = Koil::default();
    koil.find(&root, "bob").unwrap();
    assert_eq!(koil.listing().len(), 5);
    let updated = koil
        .update_and_open(
            &koil.listing(),
            Settings {
                find_skip: vec!["backups".into()],
                ..Settings::default()
            },
            None,
        )
        .unwrap();
    assert!(updated.moved);
    assert_eq!(koil.listing().len(), 4);
    koil.open(&root).unwrap();
    assert_eq!(names_of(koil.listing())[0], "Backups/");
}

#[test]
fn test_find_regex() {
    for (words, regex) in [
        ("bob", ".*bob,*/?"),
        ("bob/", ".*bob,*/"),
        ("koil list", ".*koil.*list,*/?"),
        ("koil/ list", ".*koil,*/.*list,*/?"),
        ("*.rs", r"(.*/)?,*\.rs/?"),
        ("koil *.rs", r"(?=.*koil)(.*/)?,*\.rs/?"),
        ("*.rs koil", r"(?=(.*/)?,*\.rs/?$).*koil,*/?"),
        ("/bob", "(.*/)?bob,*/?"),
        ("a /bob", ".*a.*/bob,*/?"),
        ("a/ /bob", ".*a,*/(.*/)?bob,*/?"),
        ("bob -qt", "(?!(.*/)?qt(/|$)).*bob,*/?"),
        (
            "bob -qt -target -x/",
            "(?!(.*/)?(qt|target)(/|$))(?!(.*/)?x/).*bob,*/?",
        ),
        ("-qt", "(?!(.*/)?qt(/|$)).*"),
        (
            "a,b 'c",
            match cfg!(windows) {
                true => r".*a\,b.*\x27c,*/?",
                false => r".*a\,b.*\'c,*/?",
            },
        ),
        ("", "(?!)"),
        // each word ignores case by itself
        (
            "README a -qt -Qt",
            "(?!(.*/)?((?i:qt)|Qt)(/|$)).*README.*(?i:a),*/?",
        ),
    ] {
        assert_eq!(regex_of(words), regex, "{words}");
    }
    assert_eq!(Pattern::Regex("a".into()).to_regex(&[]), None);
    assert_eq!(Pattern::Glob("a".into()).to_regex(&[]), None);
}

/// The regex of words with a pair of quotes in them, written in a location, where a pair quotes
/// what is in it, finds the same
#[test]
fn test_find_regex_quotes() {
    let (_tmp, root) = dir_with(&["it's", "say 'a' b", "say a b", "x'a'y.txt", "xay.txt"]);
    for (words, expected) in [
        ("'a'", vec!["say 'a' b", "x'a'y.txt"]),
        ("'a' 'b", vec![]),
        ("it's", vec!["it's"]),
        ("say -\"say 'a' b\"", vec!["say a b"]),
    ] {
        let mut koil = Koil::default();
        koil.find(&root, words).unwrap();
        let mut names = names_of(koil.listing());
        names.sort();
        assert_eq!(names, expected, "{words}");
        let regex = Settings {
            regex: true,
            ..Settings::default()
        };
        let location = format!("{}/{}", with_slashes(&root).display(), regex_of(words));
        koil.open_with(&location, regex).unwrap();
        assert_eq!(names_of(koil.listing()), expected, "{location}");
    }
}

/// The regex of words, written in a location, matches the same
#[test]
fn test_find_marks() {
    fn marked<'a>(words: &str, path: &'a str) -> Vec<&'a str> {
        let marks = Pattern::Find(words.into()).marks(path);
        marks.into_iter().map(|mark| &path[mark]).collect()
    }
    // every match of each word, ignoring case unless the word has an uppercase letter
    assert_eq!(
        marked("koil list", "koil/src/Listing-koil.rs"),
        ["koil", "List", "koil"]
    );
    assert_eq!(marked("Koil", "koil/Koil.rs"), ["Koil"]);
    // overlapping ones together, in order
    assert_eq!(marked("ab bc", "xabcx"), ["abc"]);
    assert_eq!(marked("éb", "aÉBé"), ["ÉB"]);
    // an accent apart from its letter is with it, and what else there is where it was
    assert_eq!(marked("fé x", "cafe\u{301} x\u{301}y"), ["fe\u{301}", "x"]);
    assert_eq!(marked("e", "e\u{301}e"), ["e"]);
    // a whole name's text only in the last name, and a word's start at a name's
    assert_eq!(marked("koil *.rs", "a.rs/koil.rs"), ["koil", ".rs"]);
    assert_eq!(marked("*.rs", "a.rs/"), [".rs"]);
    assert_eq!(marked("/bob", "bob/kabob/bobcat"), ["bob", "bob"]);
    // nothing left out, nor of another kind
    assert_eq!(marked("-bob", "bob"), [""; 0]);
    assert!(Pattern::Glob("*bob*".into()).marks("bob").is_empty());
}

#[test]
fn test_find_regex_in_location() {
    let files = ["a/it's.txt", "a/its.txt", "b/a(1).rs", "b/a1.rs", "c/x,y"];
    let (_tmp, root) = dir_with(&files);
    let mut koil = Koil::builder()
        .settings(Settings {
            regex: true,
            ..Settings::default()
        })
        .build();
    for (words, expected) in [
        ("it's", "a/it's.txt"),
        ("b a(1) -c", "b/a(1).rs"),
        ("x,y", "c/x,y"),
    ] {
        // where `\` is a separator, it does not escape the quote
        if cfg!(windows) && words.contains('\'') {
            continue;
        }
        assert_eq!(found(&root, words), [expected]);
        let regex = regex_of(words);
        koil.open(format!("{}/{regex}", with_slashes(&root).display()))
            .unwrap();
        assert!(matches!(koil.pattern(), Some(Pattern::Regex(_))));
        assert_eq!(names_of(koil.listing()), [expected], "{regex}");
    }
}

#[test]
fn test_find_dir() {
    let (_tmp, root) = dir_with(&["a/bob", "b/"]);
    let words = "bob -target -\"x y\"";
    // the regex setting is of no matter to words
    for regex in [false, true] {
        let mut koil = Koil::builder()
            .settings(Settings {
                regex,
                ..Settings::default()
            })
            .build();
        koil.find(&root, words).unwrap();
        assert_eq!(koil.current_dir(), root);
        assert_eq!(koil.pattern(), Some(&Pattern::Find(words.into())));
        // it is found in its dir again
        assert_eq!(koil.location(), with_slashes(&root));
        assert_eq!(names_of(koil.listing()), ["a/bob"]);
        // from the open dir, read as any dir
        koil.find("b/../'a'", "bob").unwrap();
        assert_eq!(koil.location(), with_slashes(&root.join("a")));
        assert_eq!(names_of(koil.listing()), ["bob"]);
        koil.find("..", "a/..").unwrap();
        assert_eq!(koil.pattern(), Some(&Pattern::Find("a/..".into())));
    }
    let mut koil = Koil::default();
    // the dir must be there, and be a dir
    assert!(matches!(
        koil.find(root.join("gone"), "bob"),
        Err(OpenError::NotFound(dir)) if dir == root.join("gone")
    ));
    assert!(matches!(
        koil.find(root.join("a/bob"), "bob"),
        Err(OpenError::NotADirectory(_))
    ));
    assert!(matches!(
        koil.find(root.join("*"), "bob"),
        Err(OpenError::NotFound(dir)) if dir == root.join("*")
    ));
    // a location is never words to find
    koil.open(&root).unwrap();
    assert!(matches!(koil.open("find:bob"), Err(OpenError::NotFound(_))));
    let pattern = koil.read_location("**/find:*", false).pattern;
    assert_eq!(pattern, Some(Pattern::Glob("**/find:*".into())));
}

#[test]
fn test_find_hidden() {
    let (_tmp, root) = dir_with(&[
        ".gitignore",
        "a/.gitignore",
        ".git/gitignore",
        ".config/nvim/init.lua",
        ".config/other",
        "nvim",
    ]);
    // as in a glob, only what starts with a `.` is a hidden name
    assert_eq!(found(&root, "gitignore"), [""; 0]);
    assert_eq!(found(&root, ".gitignore"), [".gitignore", "a/.gitignore"]);
    assert_eq!(found(&root, "nvim"), ["nvim"]);
    assert_eq!(found(&root, ".config nvim"), [".config/nvim/"]);
    assert_eq!(found(&root, ".config *.lua"), [".config/nvim/init.lua"]);
    assert_eq!(
        found(&root, ".git*"),
        [".git/", ".gitignore", "a/.gitignore"]
    );
}

/// A name with a line break is found as any, also what is in one, by words and by a regex
#[cfg(unix)]
#[test]
fn test_find_line_breaks() {
    let (_tmp, root) = dir_with(&["one\ntwo.txt", "d\ne/bob.txt", "skip\nped/two"]);
    assert_eq!(found(&root, "two -skip*"), ["one\ntwo.txt"]);
    assert_eq!(found(&root, "e/ bob"), ["d\ne/bob.txt"]);
    assert_eq!(found(&root, "one*.txt"), ["one\ntwo.txt"]);
    let mut koil = Koil::builder()
        .settings(Settings {
            regex: true,
            ..Settings::default()
        })
        .build();
    koil.open(root.join(".*txt")).unwrap();
    assert_eq!(names_of(koil.listing()), ["d\ne/bob.txt", "one\ntwo.txt"]);
}

/// A hidden name in a hidden dir is found by a word for each, in order
#[test]
fn test_find_hidden_in_hidden() {
    let (_tmp, root) = dir_with(&[
        ".config/app/.env",
        ".config/.env",
        ".config/.cache/.env",
        ".config/app/env",
        "x/.env",
    ]);
    assert_eq!(found(&root, ".env"), ["x/.env"]);
    let mut both = found(&root, ".config .env");
    both.sort();
    assert_eq!(both, [".config/.env", ".config/app/.env"]);
    assert_eq!(found(&root, ".env .config"), [""; 0]);
    assert_eq!(found(&root, ".config/ .c .env"), [".config/.cache/.env"]);
    assert_eq!(found(&root, ".config/ /env"), [".config/app/env"]);
}

#[test]
fn test_find_skips_without() {
    let view = |words: &str| View {
        base: "/base".into(),
        matcher: Some(Pattern::Find(words.into()).matcher(&[]).unwrap()),
    };
    let skips = |words: &str, dir: &str| {
        let prune = Prune::new(&view(words)).unwrap();
        prune.skips_inside(&Path::new("/base").join(dir))
    };
    for dir in ["target", "a/target", "qt", "Target/x"] {
        assert!(skips("bob -target -qt/", dir), "{dir}");
    }
    for dir in ["targets", "a", "bob", "my_qt"] {
        assert!(!skips("bob -target -qt/", dir), "{dir}");
    }
    // nothing to find
    assert!(skips("", "a"));
}

#[test]
fn test_find_sort() {
    let (_tmp, root) = dir_with(&["a/xbob", "a/bob", "z/", "bob.txt"]);
    let now = SystemTime::now();
    for (i, name) in ["a/xbob", "a/bob", "bob.txt"].into_iter().enumerate() {
        let file = fs::File::options().write(true).open(root.join(name));
        let time = now - Duration::from_secs(60 * i as u64);
        file.unwrap().set_modified(time).unwrap();
    }
    let by = |by| Sort {
        by,
        ..Sort::default()
    };
    let mut settings = Settings {
        sort: by(SortBy::Natural),
        ..Settings::default()
    };
    let mut koil = Koil::default();
    koil.find_with(&root, "bob", settings.clone()).unwrap();
    assert_eq!(koil.sort().by, SortBy::Match);
    assert_eq!(names_of(koil.listing()), ["a/bob", "bob.txt", "a/xbob"]);
    // where an entry goes is told the same
    let entries = koil.listing();
    assert!(koil.compare(&entries[0], &entries[1]).is_lt());

    // sorted another way, only what words find is
    settings.find_sort = by(SortBy::Modified);
    koil.set_settings(settings.clone()).unwrap();
    assert_eq!(names_of(koil.listing()), ["a/xbob", "a/bob", "bob.txt"]);
    koil.open(&root).unwrap();
    assert_eq!(koil.sort().by, SortBy::Natural);

    // the worst first
    settings.find_sort = Sort {
        reverse: true,
        ..by(SortBy::Match)
    };
    koil.find_with(&root, "bob", settings.clone()).unwrap();
    assert_eq!(names_of(koil.listing()), ["a/xbob", "bob.txt", "a/bob"]);

    // anything else by name
    settings.sort = by(SortBy::Match);
    koil.open_with(&root, settings).unwrap();
    assert_eq!(names_of(koil.listing()), ["a/", "z/", "bob.txt"]);
}

#[test]
fn test_find_preview() {
    let files: Vec<String> = (0..30).map(|i| format!("d{}/bob{i:02}", i % 3)).collect();
    let mut files: Vec<&str> = files.iter().map(String::as_str).collect();
    files.extend(["d0/deep/bob", "other"]);
    let (_tmp, root) = dir_with(&files);
    let mut koil = Koil::builder()
        .limits(Limits {
            matches: 5,
            ..Limits::default()
        })
        .build();
    koil.open(&root).unwrap();
    let before = koil.save_state();
    let preview = |words: &str, settings: Settings, most| {
        let stop = Arc::default();
        koil.preview_find(&root, words, settings, most, stop)
            .unwrap()
    };
    // more than can be opened, the best first
    let found = preview("bob", Settings::default(), 3);
    assert_eq!(found.count, 31);
    assert!(found.entries.iter().all(|entry| entry.id.is_none()));
    assert_eq!(
        names_of(found.entries),
        ["d0/deep/bob", "d0/bob00", "d0/bob03"]
    );
    assert!(koil.clone().find(&root, "bob").is_err());
    // all of them, if they are fewer
    let found = preview("bob 01", Settings::default(), 3);
    assert_eq!(found.count, 1);
    assert_eq!(names_of(found.entries), ["d1/bob01"]);
    assert_eq!(preview("", Settings::default(), 3), Preview::default());
    // sorted another way
    let last = Settings {
        find_sort: Sort {
            by: SortBy::Name,
            reverse: true,
            ..Sort::default()
        },
        ..Settings::default()
    };
    let found = preview("bob", last, 2);
    assert_eq!(found.count, 31);
    assert_eq!(names_of(found.entries), ["d2/bob29", "d2/bob26"]);
    // it is stopped, and koil is as it was
    let stop = Arc::new(AtomicBool::new(true));
    assert!(matches!(
        koil.preview_find(&root, "bob", Settings::default(), 3, stop),
        Err(OpenError::Io(error)) if error.kind() == io::ErrorKind::Interrupted
    ));
    assert_eq!(koil.save_state(), before);
}

/// What a preview shows first, of more than it lists, is what opening the words lists first,
/// however they are sorted, and so is a preview from a walk made before
#[test]
fn test_find_preview_sorted() {
    let (_tmp, root) = dir_with(&[
        "a/xbob",
        "a/bob",
        "a/Bob.txt",
        "a/bobs/x",
        "z/",
        "bob.txt",
        "src/lib.rs",
        "src/bob/main.rs",
        "deep/er/bob",
        "deep/er/b.txt",
        ".hidden/bob",
        ".bob",
        "node_modules/bob",
        "target/bob",
        "my bob",
    ]);
    let now = SystemTime::now();
    let files = ["a/xbob", "a/bob", "bob.txt", "deep/er/bob", "my bob"];
    for (i, name) in files.into_iter().enumerate() {
        let file = fs::File::options().write(true).open(root.join(name));
        let time = now - Duration::from_secs(60 * i as u64);
        file.unwrap().set_modified(time).unwrap();
    }
    fs::write(root.join("a/bob"), "bigger").unwrap();
    // a link to a dir is listed as a dir
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("a/bobs"), root.join("bob link")).unwrap();
    let sorted = |by, reverse, dirs_first| Settings {
        find_sort: Sort {
            by,
            reverse,
            dirs_first,
        },
        find_skip: vec!["node_modules".into(), "targ*/".into()],
        ..Settings::default()
    };
    let all = [
        sorted(SortBy::Match, false, true),
        sorted(SortBy::Match, true, true),
        sorted(SortBy::Name, false, true),
        sorted(SortBy::Name, true, false),
        sorted(SortBy::Extension, true, true),
        sorted(SortBy::Size, false, true),
        sorted(SortBy::Items, false, false),
        sorted(SortBy::Modified, true, false),
        Settings {
            show_hidden: true,
            ..Settings::default()
        },
    ];
    let words = [
        "b",
        "a bob",
        "-a bob",
        "*.txt",
        "Bob",
        "er/ b",
        "\"my b",
        ".bob",
        "target",
        "node_modules b",
        "bob link",
    ];
    let koil = Koil::default();
    for settings in all {
        let stop = Arc::<AtomicBool>::default;
        let index = koil.find_index(&root, settings.clone(), stop()).unwrap();
        for words in words {
            let mut opened = Koil::default();
            opened.find_with(&root, words, settings.clone()).unwrap();
            let listed = names_of(opened.listing());
            // most words find more, which are cut
            let (at, most) = (format!("{words:?}, {settings:?}"), 2);
            let preview = koil.preview_find(&root, words, settings.clone(), most, stop());
            let preview = preview.unwrap();
            let indexed =
                koil.preview_find_in(&index, &root, words, settings.clone(), most, stop());
            assert_eq!(indexed.unwrap(), preview, "{at}");
            assert_eq!(preview.count, listed.len(), "{at}");
            let first = &listed[..most.min(listed.len())];
            assert_eq!(names_of(preview.entries), first, "{at}");
        }
    }
}

/// A walk made once has what words find, until it is made again
#[test]
fn test_find_dirs() {
    let (_tmp, root) = dir_with(&[
        "a/1",
        "a/2",
        "a/b/3",
        "a-b/4",
        "empty/",
        ".hidden/5",
        "repo/.git/",
        "repo/out/6",
        "skipped/7",
    ]);
    fs::write(root.join("repo/.gitignore"), "out").unwrap();
    // more than words could be found in
    let limits = Limits {
        searched: 1,
        ..Limits::default()
    };
    let koil = Koil::builder().limits(limits).build();
    let stop = Arc::<AtomicBool>::default;
    let dirs = |settings: Settings| -> Vec<(String, u64)> {
        let settings = Settings {
            find_skip: vec!["skipped".into()],
            ..settings
        };
        let dirs = koil.find_dirs(&root, settings, stop()).unwrap();
        (dirs.into_iter())
            .map(|dir| (with_slashes(&dir.path).display().to_string(), dir.entries))
            .collect()
    };
    let named = |dirs: &[(&str, u64)]| -> Vec<(String, u64)> {
        dirs.iter().map(|&(dir, n)| (dir.to_string(), n)).collect()
    };
    // what is in a dir comes right after it (`a-b` after all of `a`)
    assert_eq!(
        dirs(Settings::default()),
        named(&[
            ("", 4),
            ("a", 3),
            ("a/b", 1),
            ("a-b", 1),
            ("empty", 0),
            ("repo", 1),
            ("repo/out", 1),
        ])
    );
    let shown = Settings {
        show_hidden: true,
        respect_gitignore: true,
        ..Settings::default()
    };
    let shown = dirs(shown);
    assert!(shown.contains(&(".hidden".into(), 1)), "{shown:?}");
    // only its `.gitignore` is left in it
    assert_eq!(shown.last(), Some(&("repo".into(), 1)));

    let stopped = Arc::new(AtomicBool::new(true));
    assert!(koil.find_dirs(&root, Settings::default(), stopped).is_err());
    // a dir that is not there is an error, as for words, and a new one has nothing in it yet
    let gone = koil.find_dirs(root.join("new"), Settings::default(), stop());
    assert!(matches!(gone, Err(OpenError::NotFound(_))), "{gone:?}");
    let mut made = Koil::default();
    made.open(&root).unwrap();
    let mut entries = made.listing();
    entries.push(without_id("new/"));
    made.update(&entries).unwrap();
    let new = made.find_dirs(root.join("new"), Settings::default(), stop());
    assert_eq!(new.unwrap(), []);
}

#[test]
fn test_find_index() {
    let (_tmp, root) = dir_with(&["a/bob", "b/bob.txt", ".hidden/bob", "skipped/bob"]);
    let settings = Settings {
        find_skip: vec!["skipped".into()],
        ..Settings::default()
    };
    let koil = Koil::default();
    let stop = Arc::<AtomicBool>::default;
    let index = koil.find_index(&root, settings.clone(), stop()).unwrap();
    assert_eq!(index.dir(), root);
    // hidden entries and skipped names are left out, which words that name them find walking
    assert_eq!(index.len(), 4);
    let found = |index: &FindIndex, words: &str, settings: Settings| {
        let preview = koil.preview_find_in(index, &root, words, settings, 10, stop());
        names_of(preview.unwrap().entries)
    };
    assert_eq!(
        found(&index, "bob", settings.clone()),
        ["a/bob", "b/bob.txt"]
    );
    assert_eq!(
        found(&index, "skipped bob", settings.clone()),
        ["skipped/bob"]
    );
    assert_eq!(
        found(&index, ".hidden bob", settings.clone()),
        [".hidden/bob"]
    );
    let hidden = Settings {
        show_hidden: true,
        ..settings.clone()
    };
    assert_eq!(found(&index, "hidden bob", hidden), [".hidden/bob"]);
    // what changed since is not found, and what is gone is not listed
    fs::remove_file(root.join("a/bob")).unwrap();
    fs::write(root.join("bob"), "").unwrap();
    let preview = koil.preview_find_in(&index, &root, "bob", settings.clone(), 10, stop());
    let preview = preview.unwrap();
    assert_eq!(names_of(preview.entries), ["b/bob.txt"]);
    assert_eq!(preview.count, 1);
    // another dir is walked
    let other = koil.preview_find_in(&index, root.join("a"), "bob", settings.clone(), 10, stop());
    assert_eq!(other.unwrap().count, 0);
    // a new dir, not made yet, has nothing in it
    let mut made = Koil::default();
    made.open(&root).unwrap();
    let mut entries = made.listing();
    entries.push(without_id("new/"));
    made.update(&entries).unwrap();
    let new = made.find_index(root.join("new"), settings.clone(), stop());
    assert!(new.unwrap().is_empty());
    // it is stopped
    let stopped = || Arc::new(AtomicBool::new(true));
    let interrupted =
        |error| matches!(error, OpenError::Io(e) if e.kind() == io::ErrorKind::Interrupted);
    assert!(interrupted(
        koil.find_index(&root, settings.clone(), stopped())
            .unwrap_err()
    ));
    let preview = koil.preview_find_in(&index, &root, "bob", settings, 10, stopped());
    assert!(interrupted(preview.unwrap_err()));
    // words are found in a dir
    let in_file = koil.find_index(root.join("bob"), Settings::default(), stop());
    assert!(matches!(in_file, Err(OpenError::NotADirectory(_))));
}

/// What words find is edited as any listing, and followed on disk
#[test]
fn test_find_edit_and_sync() {
    let (_tmp, root) = dir_with(&["a/bob", "b/bob.txt", "c"]);
    let mut koil = Koil::default();
    koil.find(&root, "bob").unwrap();
    let mut entries = koil.listing();
    entries[0].name = "a/alice".into();
    koil.update(&entries).unwrap();
    assert_eq!(
        koil.compute_actions(),
        [Action::Rename(root.join("a/bob"), root.join("a/alice"))]
    );
    // its new name is not found, but the change is kept
    assert_eq!(names_of(koil.listing()), ["b/bob.txt"]);
    koil.refresh().unwrap();
    assert!(koil.watched().affects(&root.join("b/new_bob")));
    fs::write(root.join("b/new_bob"), "").unwrap();
    let synced = koil.sync(&koil.listing()).unwrap();
    assert_eq!(
        synced.edits,
        [Edit::Add(with_id(id(&koil, "b/new_bob"), "b/new_bob"))]
    );
}

/// A session saved before words could be found
#[test]
fn test_find_sort_in_old_state() {
    let koil = Koil::default();
    let mut state: serde_json::Value = serde_json::from_str(&koil.save_state()).unwrap();
    let settings = state["settings"].as_object_mut().unwrap();
    assert!(settings.remove("find_sort").is_some());
    let koil = Koil::load_state(&state.to_string()).unwrap();
    assert_eq!(koil.settings(), &Settings::default());
}
