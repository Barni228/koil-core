//! The order of the listing (see [`Sort`]), and what is on disk that it can be sorted by

use crate::disk::real;
use crate::drives::is_network_drive;
use crate::find::{Find, Rank};
use crate::{Entry, Id, Koil, Pattern, Settings, is_hidden};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The order of [`Koil::listing`] (see [`Koil::compare`]): the dirs with IDs, the files with
/// IDs, then the new entries, each sorted by [`Sort::by`], and then by name.
///
/// Without [`Sort::dirs_first`], the dirs and files with IDs are sorted together.
/// New entries are not on disk, so a [`SortBy`] that [`reads_metadata`](SortBy::reads_metadata)
/// sorts them only by name.
/// `reverse` turns the order within each of those groups around, but not the groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sort {
    pub by: SortBy,
    /// The other way round: from Z to A, smallest first, oldest first
    pub reverse: bool,
    /// Dirs before files (the default), else sorted together, like `1/`, `2.txt`, `3/`.
    /// By [`SortBy::Size`] or [`SortBy::Disk`], the dirs whose sizes are not known (only how
    /// many entries they have, see [`Koil::listing_with`]) go after the files, and by
    /// [`SortBy::Items`] all of them go before the files, which have none.
    pub dirs_first: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort {
            by: SortBy::default(),
            reverse: false,
            dirs_first: true,
        }
    }
}

/// What [`Sort`] sorts by, each in the order people usually want first
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SortBy {
    /// By name, from A to Z, as their bytes compare (so `B` before `a`, and `a10` before `a2`)
    #[default]
    Name,
    /// By name, from A to Z, as people sort names: ignoring case, with numbers by their value
    /// (`a2` before `a10`)
    Natural,
    /// By extension (after the last `.`, ignoring case), names without one first
    Extension,
    /// Biggest first: a file by its size, and a dir by its own if a frontend gives it (see
    /// [`Koil::listing_with`]), or else, after those, by how many entries it has
    Size,
    /// Biggest first by the space it takes on disk (see [`disk_size`]), a dir as by
    /// [`SortBy::Size`].
    /// On Windows it is much slower to read, as every file is opened.
    Disk,
    /// The dirs with the most in them first: every entry in one, and in the dirs in it, if a
    /// frontend counts them (see [`Koil::listing_with`]), or else, after those, how many it has
    /// itself. A file has none, so the files go after the dirs, by name
    Items,
    /// Last modified first
    Modified,
    /// Last created first, on filesystems that keep it
    Created,
    /// Last accessed first, as the filesystem keeps it (many only now and then)
    Accessed,
    /// What the words of a [`Pattern::Find`] find best first, dirs and files together: the name
    /// that is its last word, then one that is it without its extension, then one with it as a
    /// whole word, at the start of one, and anywhere, each by its other words, then the one in
    /// fewer dirs, and the shorter name. One with only whole names to find (`*.rs`), and
    /// anything else that is open, is sorted by name
    Match,
}

impl SortBy {
    /// Whether it sorts by something [`Koil::metadata`] has to read from disk
    pub fn reads_metadata(self) -> bool {
        !matches!(
            self,
            SortBy::Name | SortBy::Natural | SortBy::Extension | SortBy::Match
        )
    }

    /// Whether it sorts the dirs by what is in them, which a frontend counts (see
    /// [`Koil::listing_with`])
    pub(crate) fn counts_dirs(self) -> bool {
        matches!(self, SortBy::Size | SortBy::Disk | SortBy::Items)
    }

    /// How `a` (with `a_meta`) and `b` (with `b_meta`) compare by this alone, in its own
    /// direction (newest first), what is not known last, and by what dirs have in them, how
    /// those with the same, or not counted, do (see [`OnDisk::size`])
    fn compare(
        self,
        a: &Entry,
        a_meta: Option<&Metadata>,
        b: &Entry,
        b_meta: Option<&Metadata>,
    ) -> std::cmp::Ordering {
        let key = |meta: Option<&Metadata>| {
            let meta = meta?;
            match self {
                SortBy::Size | SortBy::Disk | SortBy::Items => meta.entries.map(u128::from),
                SortBy::Modified => since_epoch(meta.modified),
                SortBy::Created => since_epoch(meta.created),
                SortBy::Accessed => since_epoch(meta.accessed),
                _ => None,
            }
        };
        let extension = |e: &Entry| {
            let extension = e.name.extension().unwrap_or_default();
            extension.to_string_lossy().to_lowercase()
        };
        match self {
            SortBy::Name | SortBy::Match => a.name.cmp(&b.name),
            SortBy::Natural => natural_order(&a.name.to_string_lossy(), &b.name.to_string_lossy()),
            SortBy::Extension => extension(a).cmp(&extension(b)),
            // the one with more entries, or the newer first, and `None` last
            _ => key(b_meta).cmp(&key(a_meta)),
        }
    }
}

/// `time` as a number that sorts like it, what is before 1970 as 0
fn since_epoch(time: Option<SystemTime>) -> Option<u128> {
    let since = time?.duration_since(SystemTime::UNIX_EPOCH);
    Some(since.map_or(0, |d| d.as_nanos()))
}

/// `a` against `b` as people sort names: ignoring case, and with numbers by their value, so
/// `a2` comes before `a10` (and `a02` is the same as `a2`)
pub(crate) fn natural_order(a: &str, b: &str) -> std::cmp::Ordering {
    // the digits of the number `chars` start with, without its leading zeros
    fn number(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
        let mut digits = String::new();
        while let Some(d) = chars.next_if(char::is_ascii_digit) {
            digits.push(d);
        }
        digits.trim_start_matches('0').to_string()
    }
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let order = match (a.peek(), b.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (n, m) = (number(&mut a), number(&mut b));
                // a longer number is bigger
                n.len().cmp(&m.len()).then_with(|| n.cmp(&m))
            }
            (Some(&x), Some(&y)) => {
                a.next();
                b.next();
                x.to_lowercase().cmp(y.to_lowercase())
            }
        };
        if order.is_ne() {
            return order;
        }
    }
}

/// What is on disk at an entry's path (of a link itself, for a link), which the listing can be
/// sorted by (see [`Koil::metadata`])
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Metadata {
    /// Like [`Path::is_dir`], so a link to a dir is one, as the listing shows it
    pub is_dir: bool,
    /// The size in bytes
    pub size: u64,
    /// How many entries a dir has (without hidden ones, unless [`Settings::show_hidden`] is on),
    /// only counted when sorting by [`SortBy::Size`], [`SortBy::Disk`] or [`SortBy::Items`], and
    /// not where a cloud (iCloud Drive, or one on Windows) would download them for it
    pub entries: Option<u64>,
    /// The space it takes on disk (see [`disk_size`]), only read when sorting by
    /// [`SortBy::Disk`]
    pub disk_size: Option<u64>,
    /// `None` where the filesystem does not keep it
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

impl Metadata {
    /// What `meta` (of `path`, the link itself for a link) says, how many entries a dir has
    /// (as `settings` show them) if the listing is sorted `by` what is in the dirs (see
    /// [`SortBy::counts_dirs`]), and the space it takes on disk if it is sorted by that
    pub(crate) fn new(
        path: &Path,
        meta: &fs::Metadata,
        by: SortBy,
        settings: &Settings,
    ) -> Metadata {
        let path = &*real(path);
        // what a link points to
        let target = (meta.file_type().is_symlink())
            .then(|| fs::metadata(path).ok())
            .flatten();
        let followed = target.as_ref().unwrap_or(meta);
        let is_dir = followed.is_dir();
        let shown = |name: &OsStr| settings.show_hidden || !is_hidden(name);
        let entries = (is_dir && by.counts_dirs() && !entries_elsewhere(followed))
            .then(|| fs::read_dir(path).ok())
            .flatten()
            .map(|entries| entries.flatten().filter(|e| shown(&e.file_name())).count() as u64);
        Metadata {
            is_dir,
            size: meta.len(),
            entries,
            disk_size: (by == SortBy::Disk)
                .then(|| disk_size(path, meta))
                .flatten(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            accessed: meta.accessed().ok(),
        }
    }

    /// What is at `path` on disk now
    fn read(path: &Path, by: SortBy, settings: &Settings) -> Option<Metadata> {
        let meta = real(path).symlink_metadata().ok()?;
        Some(Metadata::new(path, &meta, by, settings))
    }
}

/// Whether the entries of `dir` are in a cloud still, see [`entries_elsewhere`]
pub(crate) fn is_in_cloud(dir: &Path) -> bool {
    #[cfg(test)]
    if IN_CLOUD.lock().unwrap().iter().any(|d| d == dir) {
        return true;
    }
    fs::metadata(real(dir)).is_ok_and(|meta| entries_elsewhere(&meta))
}

/// The dirs the tests pretend are in a cloud (see [`pretend_in_cloud`])
#[cfg(test)]
static IN_CLOUD: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Have [`is_in_cloud`] say that `dir` is, which only the system can make one, for the tests
#[cfg(test)]
pub(crate) fn pretend_in_cloud(dir: &Path) {
    IN_CLOUD.lock().unwrap().push(dir.to_path_buf());
}

/// Whether the entries of the dir that `meta` is of are in a cloud still, so that reading it
/// downloads them
fn entries_elsewhere(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        is_elsewhere(meta.file_attributes())
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        is_elsewhere(meta.st_flags())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = meta;
        false
    }
}

/// [`entries_elsewhere`], by the dir's attributes, or its flags on macOS
#[cfg(any(windows, target_os = "macos"))]
fn is_elsewhere(flags: u32) -> bool {
    const ELSEWHERE: u32 = match cfg!(windows) {
        // `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` and `FILE_ATTRIBUTE_RECALL_ON_OPEN`
        true => 0x0040_0000 | 0x0004_0000,
        // `SF_DATALESS`
        false => 0x4000_0000,
    };
    flags & ELSEWHERE != 0
}

/// The space that what is at `path` (whose metadata, of the link itself for a link, is `meta`)
/// takes on disk: the blocks it has, so less than its size for a sparse or compressed file, and
/// a whole block for a small one (or nothing, where the filesystem keeps it with its name).
///
/// `None` if it can not be read.
/// On Windows the file is opened for it (`meta` from a directory walk does not have it), which
/// is much slower than reading its size, or if it can not be, as Windows' own `pagefile.sys`, the
/// dir it is in is read.
#[cfg(unix)]
pub fn disk_size(_path: &Path, meta: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    // in blocks of 512 bytes, whatever the filesystem's own are
    Some(meta.blocks() * 512)
}

#[cfg(windows)]
pub fn disk_size(path: &Path, _meta: &fs::Metadata) -> Option<u64> {
    match crate::apply::standard_info(path) {
        Ok(info) => u64::try_from(info.AllocationSize).ok(),
        Err(_) => crate::numbers::allocated_at(path),
    }
}

#[cfg(not(any(unix, windows)))]
pub fn disk_size(_path: &Path, _meta: &fs::Metadata) -> Option<u64> {
    None
}

/// What is on disk that the listing sorts an entry by (see [`Koil::on_disk_of`]), which is
/// read once per entry, not once per comparison
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OnDisk {
    /// `None` if the entry is new, or the listing is sorted by its name
    meta: Option<Metadata>,
    /// Only by [`SortBy::Size`] or [`SortBy::Disk`]: a file's own, or a dir's if a frontend
    /// gives it, and by [`SortBy::Items`], how many a dir has in it, if a frontend gives that
    size: Option<u64>,
    /// How well it is found, the same for all unless they are sorted by that (see
    /// [`Koil::ranks`])
    rank: Rank,
}

impl Koil {
    /// The order of [`Koil::listing`] as it is open: [`Settings::find_sort`] for what words
    /// find, else [`Settings::sort`]
    pub fn sort(&self) -> Sort {
        match &self.pattern {
            Some(Pattern::Find(_)) => self.settings.find_sort,
            _ => self.settings.sort,
        }
    }

    /// The words that the listing is sorted by how well they find it, if it is (see
    /// [`SortBy::Match`])
    pub(crate) fn ranks(&self) -> Option<Find> {
        let find = self.pattern.as_ref()?.find()?;
        (self.sort().by == SortBy::Match).then_some(find)
    }
    /// Where [`Koil::listing`] lists `a` against `b` (see [`Sort`]), so a frontend can put an
    /// entry where the listing would have it, like one that [`Koil::sync`] adds
    pub fn compare(&self, a: &Entry, b: &Entry) -> std::cmp::Ordering {
        self.compare_with(a, b, |_| None)
    }

    /// [`Koil::compare`], but in the order of [`Koil::listing_with`] with `dir_size`
    pub fn compare_with(
        &self,
        a: &Entry,
        b: &Entry,
        dir_size: impl Fn(&Path) -> Option<u64>,
    ) -> std::cmp::Ordering {
        let [a_disk, b_disk] = [a, b].map(|entry| self.on_disk_of(entry, &dir_size));
        self.order(a, &a_disk, b, &b_disk)
    }

    /// What is on disk at the path of `id` (of a link itself, for a link): as koil read it
    /// when it last read the open dir (see [`Koil::sync`]), if the listing has it, else as it
    /// is now, `None` if the ID is not known or nothing can be read there, or in the drives, if
    /// a network drive did not say it soon.
    ///
    /// A frontend can show what the listing is sorted by with it, like a file's size.
    pub fn metadata(&self, id: Id) -> Option<Metadata> {
        let index = self.index_of(id)?;
        match self.seen.get(&index) {
            Some(seen) if self.current_listing.contains(&index) => Some(seen.meta),
            // it did not say in time (see `Koil::read_drives`), and could keep who asks waiting
            _ if self.shows_drives() && is_network_drive(&self.ids[index]) => None,
            _ => Metadata::read(&self.ids[index], self.sort().by, &self.settings),
        }
    }

    /// What [`Koil::listing_with`] sorts `entry` by on disk, where `dir_size` gives a dir's
    /// size, if it is known
    pub(crate) fn on_disk_of(
        &self,
        entry: &Entry,
        dir_size: impl Fn(&Path) -> Option<u64>,
    ) -> OnDisk {
        let by = self.sort().by;
        let Some(id) = entry.id.filter(|_| by.reads_metadata()) else {
            let rank = self.ranks().map(|find| find.rank(&entry.name));
            return OnDisk {
                rank: rank.unwrap_or_default(),
                ..OnDisk::default()
            };
        };
        let meta = self.metadata(id);
        let is_dir = meta.map_or(entry.is_dir, |meta| meta.is_dir);
        let size = match by {
            _ if is_dir && by.counts_dirs() => self.path_of(id).and_then(dir_size),
            SortBy::Size => meta.map(|meta| meta.size),
            SortBy::Disk => meta.and_then(|meta| meta.disk_size),
            _ => None,
        };
        OnDisk {
            meta,
            size,
            rank: Rank::default(),
        }
    }

    /// What [`Koil::listing`] would sort a path that a walk found by, as an entry with an ID,
    /// before it is listed (see [`Koil::preview`]): named `name`, a dir if `is_dir` (as
    /// [`Metadata::is_dir`] says), with `meta` (read only if the listing is sorted by what is
    /// on disk), and ranked by `ranks`, which [`Koil::ranks`] gives (asked once for all of them)
    pub(crate) fn found_entry(
        &self,
        name: PathBuf,
        is_dir: bool,
        meta: Option<Metadata>,
        ranks: Option<&Find>,
    ) -> (Entry, OnDisk) {
        // as `on_disk_of` has it, where a frontend gives no dir's size
        let size = match self.sort().by {
            _ if is_dir => None,
            SortBy::Size => meta.map(|meta| meta.size),
            SortBy::Disk => meta.and_then(|meta| meta.disk_size),
            _ => None,
        };
        let disk = OnDisk {
            meta,
            size,
            rank: ranks.map(|find| find.rank(&name)).unwrap_or_default(),
        };
        let id = Some(Id(0));
        (Entry { id, name, is_dir }, disk)
    }

    /// See [`Koil::compare_with`], where `a_disk` and `b_disk` are what [`Koil::on_disk_of`]
    /// gives for `a` and `b`
    pub(crate) fn order(
        &self,
        a: &Entry,
        a_disk: &OnDisk,
        b: &Entry,
        b_disk: &OnDisk,
    ) -> std::cmp::Ordering {
        let Sort {
            by,
            reverse,
            dirs_first,
        } = self.sort();
        // what words find best is first, whatever it is
        let finds = matches!(self.pattern, Some(Pattern::Find(_)));
        let dirs_first = dirs_first && !(finds && by == SortBy::Match);
        let group = |e: &Entry| match e.id {
            Some(_) if e.is_dir && dirs_first => 0,
            Some(_) => 1,
            None => 2,
        };
        // how many entries a dir has does not compare to a file's size, so sorted with the
        // files, the dirs whose sizes are not known go after them, but by what is in them, the
        // files do, as they have nothing (new entries are sorted by name)
        let last = |e: &Entry| match by {
            SortBy::Size | SortBy::Disk => e.is_dir && e.id.is_some(),
            SortBy::Items => !e.is_dir && e.id.is_some(),
            _ => false,
        };
        group(a).cmp(&group(b)).then_with(|| {
            // the biggest first, and what is not known (or not sorted by) last
            let order = (b_disk.size.cmp(&a_disk.size))
                .then_with(|| last(a).cmp(&last(b)))
                .then_with(|| a_disk.rank.cmp(&b_disk.rank))
                .then_with(|| by.compare(a, a_disk.meta.as_ref(), b, b_disk.meta.as_ref()))
                .then_with(|| a.name.cmp(&b.name));
            match reverse {
                true => order.reverse(),
                false => order,
            }
        })
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;

    /// No dir here can be made one that is in a cloud, which only the system can, so their flags
    /// are told apart alone: OneDrive's dirs, which have their entries here, and others
    #[test]
    fn clouds_dirs() {
        let (elsewhere, here) = match cfg!(windows) {
            true => (0x0040_0010, [0x10, 0x411, 0x430, 0x431]),
            false => (0x4000_0020, [0, 0x20, 0x8020, 0x8000]),
        };
        assert!(is_elsewhere(elsewhere));
        assert!(!here.into_iter().any(is_elsewhere));
        let dir = fs::metadata(env!("CARGO_MANIFEST_DIR")).unwrap();
        assert!(!entries_elsewhere(&dir));
    }
}
