//! What Windows' recycle bin takes, and taking it out of there again
//! Its shell says what it takes only once it is given something, and a frontend asks before that
//! (see [`crate::trash::has_trash`]), so the rules here were measured on Windows 11, with `trash`
//! 5.4.2, which leaves what it can not trash where it is (the shell's `DeleteItem`, which `trash`
//! used before, deletes it for good)

use crate::trash::closest_there;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};
use std::{cell::RefCell, fs, io, ptr};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, PSECURITY_DESCRIPTOR,
    SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetShortPathNameW, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};

const MIB: u64 = 1024 * 1024;

/// The longest path the bin takes, without the `\\?\` it may start with, in UTF-16, with short
/// names (`LONGNA~1`) where the drive keeps them (the system's own does, others mostly do not);
/// what is in a dir may have longer ones
const LONGEST: usize = 259;

/// Whether the drive of `path` has a bin, and it is on: only a fixed drive has one, not a
/// network share (a mapped drive, or `\\server\share`), a removable drive, a CD or a RAM disk
/// The drive is the volume `path` is on (a volume mounted in a dir of another counts); a share
/// is told by its path alone, so one that does not answer is not waited on
pub(crate) fn has_bin(path: &Path) -> bool {
    Place::of(path).bin.is_some()
}

/// Whether what is at `path` can go to the bin: its drive has one (see [`has_bin`]), which it is
/// not too large for, and the shell can be given its path. Each file in a dir is asked its size
pub(crate) fn takes(path: &Path) -> bool {
    let place = Place::of(path);
    place.bin.is_some_and(|most| {
        shell_reads(path) && length(path, &place.dir) <= LONGEST && at_most(path, most)
    })
}

/// What the paths in one dir have in common, which is asked again only after a moment, as
/// thousands of them are asked about in a row, and it takes 0.4 ms
struct Place {
    /// The dir as it was given, and when that was
    given: (PathBuf, Instant),
    /// The dir as Windows has it in full, with each link read
    dir: PathBuf,
    /// The most the bin of its drive takes, in bytes, `None` if there is none, or it is off
    bin: Option<u64>,
}

impl Place {
    fn of(path: &Path) -> Rc<Place> {
        const KEPT: Duration = Duration::from_secs(1);
        thread_local! {
            static LAST: RefCell<Option<Rc<Place>>> = const { RefCell::new(None) };
        }
        let dir = path.parent().unwrap_or(path);
        let last = LAST.with_borrow(|last| last.clone());
        let last = last.filter(|last| last.given.0 == dir && last.given.1.elapsed() < KEPT);
        last.unwrap_or_else(|| {
            let bin = Volume::of(dir)
                .filter(Volume::has_bin)
                .map(|volume| volume.capacity());
            let place = Rc::new(Place {
                given: (dir.to_path_buf(), Instant::now()),
                dir: fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()),
                bin,
            });
            LAST.set(Some(place.clone()));
            place
        })
    }
}

/// A fixed drive, or a volume mounted in a dir
struct Volume {
    /// Where it is mounted, as Windows' functions take it, with a 0 at its end
    root: Vec<u16>,
    /// The key of its bin's settings, for the user, if it could be told
    settings: Option<Vec<u16>>,
}

impl Volume {
    fn of(path: &Path) -> Option<Volume> {
        const DRIVE_FIXED: u32 = 3;
        match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
                // `\\server\share`, `\\?\UNC\server\share`, or a device
                _ => return None,
            },
            // relative: on the current dir's drive
            _ => return Volume::of(&std::env::current_dir().ok()?.join(path)),
        }
        let path = wide(closest_there(path).as_os_str());
        let mut root = vec![0u16; 1024];
        // SAFETY: `path` ends with a 0, and `root` is as long as said
        if unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), 1024) } == 0
            // SAFETY: `GetVolumePathNameW` ended `root` with a 0
            || unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED
        {
            return None;
        }
        // `\\?\Volume{…}\`
        let mut name = [0u16; 64];
        // SAFETY: `root` ends with a 0, and `name` is as long as said
        let named = unsafe {
            GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
        };
        let name = String::from_utf16_lossy(&name);
        let id = (named != 0).then(|| Some(name.find('{')?..=name.find('}')?));
        let settings = id.flatten().map(|id| {
            let bins = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
            wide(OsStr::new(&format!(r"{bins}\{}", &name[id])))
        });
        Some(Volume { root, settings })
    }

    fn has_bin(&self) -> bool {
        // "Don't move files to the Recycle Bin", in the bin's properties
        self.setting("NukeOnDelete") != Some(1)
    }

    /// The most a file, or all that is in a dir, may have in bytes to go to the bin
    fn capacity(&self) -> u64 {
        let size = match self.setting("MaxCapacity") {
            Some(size) => size.into(),
            // it is written once something is trashed there
            None => match self.size() {
                Some(size) => default_capacity(size),
                None => return u64::MAX,
            },
        };
        size * MIB
    }

    fn size(&self) -> Option<u64> {
        let mut size = 0;
        let none = ptr::null_mut;
        // SAFETY: `root` ends with a 0, and only `size` is asked for
        let done = unsafe { GetDiskFreeSpaceExW(self.root.as_ptr(), none(), &mut size, none()) };
        (done != 0).then_some(size)
    }

    /// What the bin's setting `name` is, `None` if nothing is set
    fn setting(&self, name: &str) -> Option<u32> {
        let key = self.settings.as_ref()?;
        let (mut value, mut len) = (0u32, size_of::<u32>() as u32);
        // SAFETY: the names end with a 0, and `value` is as long as `len` says, for a `DWORD`,
        // the only type asked for
        let failed = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                wide(OsStr::new(name)).as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                (&raw mut value).cast(),
                &mut len,
            )
        };
        (failed == 0).then_some(value)
    }
}

/// The most the bin of a volume of `size` bytes may hold until the user sets it, in MiB, as
/// Windows has it: a tenth of the first 40 GiB, and a twentieth of the rest
pub(crate) fn default_capacity(size: u64) -> u64 {
    let size = size / MIB;
    let first = size.min(40 * 1024);
    first / 10 + (size - first) / 20
}

/// Whether the shell reads `path` as it is: it takes a dot or a space off the end of a name,
/// which is another file then, and some names for devices, also with an extension (`nul.txt`)
/// A `\\?\` path can have them, which other programs write
fn shell_reads(path: &Path) -> bool {
    path.components().all(|part| {
        let Component::Normal(name) = part else {
            return true;
        };
        let name = name.to_string_lossy();
        let stem = name.split('.').next().unwrap_or_default().trim_end();
        let stem = stem.to_uppercase();
        let is_device = match stem.strip_prefix("COM").or(stem.strip_prefix("LPT")) {
            Some(number) => {
                ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&number)
            }
            None => ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()),
        };
        !is_device && !name.ends_with(['.', ' '])
    })
}

/// How long `path` is as the shell gets it: in full, in `dir`, or by its short names if that is
/// shorter
fn length(path: &Path, dir: &Path) -> usize {
    let full = as_written(&dir.join(path.file_name().unwrap_or_default()));
    let start = match full.as_os_str().as_encoded_bytes().starts_with(br"\\?\") {
        true => r"\\?\".len(),
        false => 0,
    };
    let full = wide(full.as_os_str());
    let len = full.len() - 1 - start;
    if len <= LONGEST {
        return len;
    }
    // SAFETY: `full` ends with a 0, and nothing is written, only the length needed told (with
    // the 0 at its end), or 0 if nothing is there
    let short = unsafe { GetShortPathNameW(full.as_ptr(), ptr::null_mut(), 0) } as usize;
    match short {
        0 => len,
        short => len.min(short - 1 - start),
    }
}

/// Whether what is at `path` has at most `most` bytes, with all that is in it if it is a dir; a
/// link has none, and what can not be read is not counted
fn at_most(path: &Path, most: u64) -> bool {
    fn count(dir: &Path, left: &mut u64) -> Option<()> {
        for item in fs::read_dir(dir).into_iter().flatten().flatten() {
            // of the item itself, which reading the dir gave
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if meta.is_dir() {
                count(&item.path(), left)?;
            } else {
                *left = left.checked_sub(meta.len())?;
            }
        }
        Some(())
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => count(path, &mut { most }).is_some(),
        Ok(meta) => meta.len() <= most,
        Err(_) => true,
    }
}

/// `path` so that Windows reads it as it is written, however long it is, and with a dot or a
/// space at the end of a name, or a device's name: starting with `\\?\`
pub(crate) fn as_written(path: &Path) -> PathBuf {
    let mut parts = path.components();
    let start = match (parts.next(), parts.next()) {
        (Some(Component::Prefix(prefix)), Some(Component::RootDir)) => match prefix.kind() {
            Prefix::Disk(letter) => format!(r"\\?\{}:\", letter as char).into(),
            Prefix::UNC(server, share) => {
                let mut start = OsString::from(r"\\?\UNC\");
                start.push(server);
                start.push(r"\");
                start.push(share);
                start.push(r"\");
                start
            }
            // it does already, or is a device
            _ => return path.to_path_buf(),
        },
        _ => return path.to_path_buf(),
    };
    // nothing goes up from a `\\?\` path
    if parts.clone().any(|part| part == Component::ParentDir) {
        return path.to_path_buf();
    }
    let mut written = PathBuf::from(start);
    written.extend(parts);
    written
}

/// What the bin keeps with an item, in a file next to it (`$I…` for `$R…`), as the shell's list
/// of all the bins has it, which takes half a second with 800 items in them
pub(crate) struct Record {
    /// Where the item is, as the shell's list names it
    pub id: PathBuf,
    /// Where it was
    pub original: PathBuf,
    /// When it was trashed, in seconds since 1970
    pub time: i64,
}

impl Record {
    /// That of the item at `id`, `None` if it is not there, or its record can not be read
    pub(crate) fn of(id: &Path) -> Option<Record> {
        // Windows 10's: its version, 2, the item's size and when it was trashed, 8 bytes each,
        // then its path's length in 4, and the path, with a 0 at its end; before that it had
        // version 1, and no length
        id.symlink_metadata().ok()?;
        let data = fs::read(record_path(id)?).ok()?;
        let number = |at: usize| Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?));
        let path = match number(0)? {
            1 => data.get(24..)?,
            2 => data.get(28..)?,
            _ => return None,
        };
        let path: Vec<u16> = (path.as_chunks::<2>().0.iter())
            .map(|&unit| u16::from_le_bytes(unit))
            .take_while(|&unit| unit != 0)
            .collect();
        // in 100 ns since 1601
        const EPOCH: u64 = 116_444_736_000_000_000;
        Some(Record {
            id: id.to_path_buf(),
            original: OsString::from_wide(&path).into(),
            time: (number(16)?.checked_sub(EPOCH)? / 10_000_000) as i64,
        })
    }
}

/// Where the record of the item at `id` in the bin is
fn record_path(id: &Path) -> Option<PathBuf> {
    let name = id.file_name()?.to_str()?;
    Some(id.with_file_name(format!("$I{}", name.strip_prefix("$R")?)))
}

/// The record of what was just trashed from `path`, since `start`: of the item that `is_it` says
/// is the file that was there, or if it says so of none, the newest from there (on a disk where a
/// file that moves can not be told). `parent` is the dir `path` is in, canonical
pub(crate) fn just_trashed(
    path: &Path,
    parent: &Path,
    start: SystemTime,
    is_it: impl Fn(&Path) -> bool,
) -> Option<Record> {
    let root = Volume::of(parent)?.root;
    let root = PathBuf::from(OsString::from_wide(root.split(|&unit| unit == 0).next()?));
    // as it is on disk (`$Recycle.Bin` on the system's drive), as the shell has it
    let bin = dunce::canonicalize(root.join("$RECYCLE.BIN")).ok()?;
    let items = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten();
    // each user's is in a dir of its own, which the others can not read, but on a disk without
    // permissions (exFAT)
    let of_users = (items(&bin))
        .filter(|item| item.file_name().to_string_lossy().starts_with("S-"))
        .map(|item| item.path());
    // when it may be written, on a disk that keeps that to 2 s
    let start = start - Duration::from_secs(3);
    let mut new: Vec<(SystemTime, PathBuf)> = (of_users.chain([bin.clone()]))
        .flat_map(|dir| items(&dir).collect::<Vec<_>>())
        .filter_map(|item| {
            let rest = item.file_name().to_str()?.strip_prefix("$I")?.to_string();
            let made = item.metadata().ok()?.created().ok()?;
            (made >= start).then(|| (made, item.path().with_file_name(format!("$R{rest}"))))
        })
        .collect();
    new.sort();
    let ids = || new.iter().rev().map(|(_, id)| id);
    if let Some(record) = ids().find(|id| is_it(id)).and_then(|id| Record::of(id)) {
        return Some(record);
    }
    ids().filter_map(|id| Record::of(id)).find(|record| {
        let dir = record.original.parent().map(fs::canonicalize);
        record.original.file_name() == path.file_name()
            && dir.is_some_and(|dir| dir.is_ok_and(|dir| dir == parent))
    })
}

/// Move the item at `id` in the bin back to `original`, which must be free
/// Not by the shell, which can not put anything where the path is too long for it, though the bin
/// may have taken it from there (see [`LONGEST`])
pub(crate) fn put_back(id: &Path, original: &Path) -> io::Result<()> {
    crate::apply::rename_to_free(id, original)?;
    // as far as it can: it is back
    inherit(original);
    if let Some(record) = record_path(id) {
        let _ = fs::remove_file(record);
    }
    Ok(())
}

/// Give what is at `path`, and in it, the permissions its dir gives it now, but for those of its
/// own: a move within a drive keeps those of the dir it was in, and the shell gave what it
/// trashed the bin's, which are for its user alone
fn inherit(path: &Path) {
    let name = wide(as_written(path).as_os_str());
    let mut own: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let none = ptr::null_mut;
    // SAFETY: `name` ends with a 0, and only the permissions are asked for, which `own` points to
    // in `descriptor`, freed below
    let failed = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            none(),
            none(),
            &mut own,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if failed != 0 {
        return;
    }
    let (mut control, mut revision) = (0, 0);
    // SAFETY: `descriptor` is valid, and `own` with it; those of the dir it was in, which are
    // marked so, are left out and made anew
    unsafe {
        let told = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0;
        if told && control & SE_DACL_PROTECTED == 0 && !own.is_null() {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                own,
                ptr::null(),
            );
        }
        LocalFree(descriptor);
    }
}

/// `text` as Windows' functions take it, with a 0 at its end
pub(crate) fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}
