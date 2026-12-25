use crate::disk::{is_dir, is_dir_itself, on_disk, once};
use std::fs;
use std::path::PathBuf;

/// What is asked about many paths of a dir at once is as each asked alone, also of one written in
/// another case (which its dir, read once, does not have as it is written)
#[test]
fn test_once_says_what_the_disk_does() {
    let temp = tempfile::tempdir().unwrap();
    let path = |name: String| temp.path().join(name);
    let mut paths: Vec<PathBuf> = Vec::new();
    for i in 0..150 {
        fs::write(path(format!("file{i}")), "").unwrap();
        fs::create_dir(path(format!("dir{i}"))).unwrap();
        for name in ["file", "FILE", "dir", "Dir", "none"] {
            paths.push(path(format!("{name}{i}")));
        }
        paths.push(path(format!("dir{i}/none")));
    }
    #[cfg(unix)]
    for (name, to) in [("link", "dir1"), ("file link", "file1"), ("broken", "none")] {
        std::os::unix::fs::symlink(to, path(name.to_string())).unwrap();
        paths.push(path(name.to_string()));
    }
    let ask = |path: &PathBuf| (on_disk(path), is_dir(path), is_dir_itself(path));
    let alone: Vec<_> = paths.iter().map(ask).collect();
    assert_eq!(alone, once(|| paths.iter().map(ask).collect::<Vec<_>>()));
    // the last ones first, which are looked up once the dir was read
    let mut back: Vec<_> = once(|| paths.iter().rev().map(ask).collect());
    back.reverse();
    assert_eq!(alone, back);
}

/// It knows nothing of it after, also if what ran in it panicked
#[test]
fn test_once_forgets() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("file");
    once(|| {
        assert!(!once(|| on_disk(&path)));
        fs::write(&path, "").unwrap();
        assert!(!on_disk(&path));
    });
    assert!(on_disk(&path));
    let ran = std::panic::catch_unwind(|| {
        once(|| {
            assert!(on_disk(&path));
            panic!("it is known");
        })
    });
    assert!(ran.is_err());
    fs::remove_file(&path).unwrap();
    assert!(!on_disk(&path));
}
