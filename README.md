# koil-core

Edit a directory as a list of entries, like [`oil.nvim`](https://github.com/stevearc/oil.nvim).

`koil-core` is the library behind koil. It has no UI. A frontend gets the entries of a
directory and lets the user edit them. Then it hands them back. koil compares the edit with
the filesystem and returns the actions that would make it real (create, delete, rename,
copy). The frontend shows these actions to the user and applies them once the user
confirms. Deleted paths go to the system trash, and every apply can be undone.

The library takes and returns plain Rust data. It has no text format, so any frontend can
use it: a CLI, a TUI, a GUI, or an editor plugin.

## Install

```sh
cargo add koil-core
```

It needs Rust 1.88 or newer.

## Example

```rust,no_run
use koil_core::{Entry, Koil};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut koil = Koil::builder().build();
    koil.open("/home/me/notes")?;

    // Show the entries to the user, and let them edit
    let mut entries = koil.listing();
    // Rename the first entry
    entries[0].name = "renamed.md".into();
    // Create a file inside a dir that does not exist yet
    entries.push(Entry {
        id: None,
        name: "drafts/idea.md".into(),
        is_dir: false,
    });

    // Nothing changes if any entry is invalid
    // Each problem points at an entry, so a frontend can highlight that line
    let warnings = koil.update(&entries)?;
    for warning in warnings {
        println!("warning: {warning}");
    }

    // Preview what will happen
    for action in koil.compute_actions() {
        println!("{action}"); // like `move a.md -> renamed.md`
    }

    // Run it, then change your mind
    koil.apply()?;
    koil.undo()?;
    Ok(())
}
```

## How editing works

Each existing entry has an `Id`. It is a stable handle that always points to the same file.
If the file is renamed or moved on disk, `sync` sees it, and the ID follows it.
The edit is read by what happened to each ID:

- A new name means rename.
- An ID that shows up twice means copy.
- A missing ID means delete.
- An entry with no ID means create. A name can be nested, like `dir/file`, and missing
  parent dirs are created too.
- An ID written in the listing of a different directory means move.

Edits add up across directories. You can open one dir, remove an entry, open another dir,
paste the entry there, and koil sees it as a move.

The actions come in a safe order. Swaps and rename cycles (`a -> b`, `b -> a`) go through a
temporary name.

## Features

- **Two phases.** `update`, `check`, `compute_actions` and `undo_steps` only preview.
  `apply` and `undo` change the filesystem.
- **Errors per entry.** `update` returns every problem at once, with the index of the entry
  it is about: unknown IDs, duplicates, invalid names, a name that is too long or has
  control characters, and a create or rename onto something that already exists.
- **Name warnings.** Names that work but may cause trouble later give a warning, not an
  error. These include characters Windows does not allow, characters a shell needs quoted,
  reserved names like `CON`, emoji, invisible or look-alike characters, spaces at the edges,
  a trailing `.`, a leading `-`, and names that are not valid UTF-8.
- **Patterns.** Open a glob like `src/**/*.rs`, or a regex, to edit every matching file and
  dir at once. A regex can look around and back, like `.*(?<!\.min)\.js` or `(,+)/\1\.rs`.
  Names are shown relative to the base dir. Dirs that nothing inside can match
  are never searched, also those that a regex rules out at its start
  (`(?!(.*/)?target/).*\.rs`), and a pattern that matches or has to search too much
  (`Limits`) stops early, instead of reading every path.
- **Finding by words.** `find("~/src", "koil list -target")` lists what has `list` in its name,
  after `koil` in its name or path, but nothing named `target`, nor in it, with the best
  matches first (`SortBy::Match`): `bob`, then `bob.txt`, `my-bob` and `bobcat`. `bob/` is
  only dirs, `*.rs` a whole name, and `"` quotes. `preview_find` gives the first matches and how
  many there are without opening them, for a frontend to show as the words are typed, and
  `Pattern::to_regex` the regex that matches the same. `Settings::find_skip` has names to
  always leave out.
- **Smart case.** A pattern ignores case unless it has an uppercase letter, so `**/*readme*`
  finds `README.md`. In a regex, the letters of an escape (`\S`) do not count, and `(?-i)`
  or `(?i)` says it itself.
- **`~/Library` on macOS is left out** of a pattern opened above it, like `~/**/*.txt`, as
  hidden dirs are, until hidden entries are shown. Naming it (`~/Lib*/*`), or opening a
  pattern in it, searches it.
- **Globs match dirs with their `/`.** A dir is matched as it is listed, with a `/` after
  it, so unlike in a shell, `*` matches only files, `*/` only dirs, and `{*,*/}` both. As
  in a shell, a wildcard never matches a hidden name, but a part that starts with a `.`
  does (`.*`, `**/.env`), even while hidden entries are hidden, and `**` does not go
  through hidden dirs. An option in braces can be empty (`.env{,rc}`). POSIX classes like
  `[[:digit:]]` are not supported, and are an error rather than something else.
- **Paths as a shell reads them.** A path can be quoted (`"my dir"`, `'my dir'`) or escaped
  (`my\ dir`, except on Windows, where `\` is a separator), like one copied from a terminal.
  What is quoted is never special in a pattern, so `"[draft]"*.md` is every file starting
  with `[draft]`.
- **Hidden and ignored files.** Hidden entries and entries ignored by git can be hidden or
  shown (`Settings`). A hidden entry is still shown while it has pending changes, so a
  change is never lost, and a glob shows the ones it names with a `.` (see above).
- **Sorting.** The listing can be sorted by name, by name as people sort it (`a2` before
  `a10`), by extension, size, size on disk (`disk_size`), how many items are in the dirs, or
  when entries were modified, created or accessed, either way round (`Settings::sort`). Dirs
  stay first. `metadata` gives what it is sorted by, for a frontend to show, and `compare`
  where an entry goes.
- **Undo.** Deleted paths are moved to the system trash, not removed. `undo` brings them
  back and moves created paths to the trash. Every apply is kept in `history` (which a
  frontend can keep across sessions with `set_history`), and `undo_only` undoes any of
  them, with the newer ones that changed the same paths; `undoable` says which those are,
  and which can not be undone now, as what they change on disk changed since. `unapply`
  undoes the last apply as if it never ran, with what was pending before it (`pending`)
  pending again, while other changes are pending.
- **Progress.** `with_progress` has an apply, a `create_now` or an undo say how far it is
  (which change it is at, and how many bytes it copied, of how many), and stop once another
  thread calls `Progress::stop`. Each change is then made whole or not at all: what it was
  copying is removed again, what was done can be undone, and the rest stays pending
  (`KoilError::ApplyStopped`, `UndoStopped`). Only a dir deleted for good stops halfway.
- **No trash.** A network share has no trash on macOS and Windows, nor does a removable
  drive on Windows, or one whose recycle bin is turned off, and a bin does not take what is
  too large for it, or has too long a path (`trash::has_trash`). None of it is deleted for
  good unless the frontend passes its path as `for_good` (to `apply_only` and the undos),
  once the user said so: `deletes_for_good` on an action or an undo step says what would be.
  Otherwise the apply or undo changes nothing (`KoilError::NoTrash`, `Blocked::NoTrash`).
  What was deleted for good stays in the history as a step that can not be undone
  (`Undo::Lost`); the rest of its apply still can be.
- **Deleting for good.** `delete_now` deletes paths for good at once, also where there is a
  trash, and keeps the other changes pending; the next `sync` shows what is gone. It refuses
  what a pending change still has to copy or move somewhere else, the home dir, and a disk
  (`delete_steps` says so first, or what would be deleted, for a frontend to ask).
- **Changes on disk.** `sync` reads the open dir again while the user is still editing,
  and returns how their listing should change to show what is on disk now: new entries,
  gone ones, and renamed or moved ones (found by their inode, or number on Windows),
  with the user's edits kept. Where a change on disk goes against an edit (a file the user
  deleted was renamed, say), it returns a `Conflict` for the frontend to ask about, and
  `resolve` takes the other way. `watched` says what a file watcher should watch.
- **Sessions.** `save_state` and `load_state` save the whole session as JSON, so another
  process can continue it.

## Platforms

koil works on Linux, macOS and Windows. It uses the
[`trash`](https://crates.io/crates/trash) crate for the trash on Linux and Windows. On
macOS it calls `NSFileManager` itself, because it has to know where the trashed item went
to restore it.

On Windows, the drives are a listing of their own (`shows_drives`), at `/`, which `..` of a
drive's root (`C:/..`) opens: each drive's root, which can be opened from there, but not
renamed, moved or copied. A drive's name alone (`C:`) is its root, and `complete` gives the
drives too (`t` gives `T:/`).

## License

[MIT](https://github.com/Barni228/koil-core/blob/main/LICENSE)
