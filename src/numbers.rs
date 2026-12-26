//! The number that Windows keeps with each file, its own as an inode is on Unix, which a directory
//! walk's metadata does not have (only on Windows). Reading a dir gives those of all that is in it
//! at once, some 1 us each, where opening each file for it takes 30

use crate::apply::open_itself;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::{ptr, slice};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO,
    FILE_LIST_DIRECTORY, FileIdBothDirectoryInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
};

/// The number of what is at `path` (of the link itself, for a link), `None` where a file keeps
/// none (see [`keeps_numbers`])
pub(crate) fn number_at(path: &Path) -> Option<u64> {
    let file = open_itself(path).ok()?;
    if !keeps_numbers(&file) {
        return None;
    }
    // SAFETY: all zeros is a valid `BY_HANDLE_FILE_INFORMATION`, which only has numbers
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open while `file` is
    match unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } {
        0 => None,
        _ => Some(u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)),
    }
}

/// The number of each file and dir in `dir`, by its name; none if it can not be read, or where a
/// file keeps none (see [`keeps_numbers`])
pub(crate) fn numbers_in(dir: &Path) -> HashMap<OsString, u64> {
    let mut numbers = HashMap::new();
    let file = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(crate::disk::real(dir));
    let Some(file) = file.ok().filter(keeps_numbers) else {
        return numbers;
    };
    // of `u64`s, as what Windows writes there starts at a multiple of 8
    let mut buffer = vec![0u64; 8 * 1024];
    let size = size_of_val(buffer.as_slice()) as u32;
    // each time it gives what comes next, as much as there is room for
    // SAFETY: the handle is open while `file` is, and `buffer` has `size` bytes
    while unsafe {
        let buffer = buffer.as_mut_ptr().cast();
        GetFileInformationByHandleEx(file.as_raw_handle(), FileIdBothDirectoryInfo, buffer, size)
    } != 0
    {
        let mut at = 0;
        loop {
            // SAFETY: an entry is at `at`, as Windows wrote it there, with all of its name
            let (name, number, next) = unsafe {
                let entry = buffer.as_ptr().byte_add(at).cast::<FILE_ID_BOTH_DIR_INFO>();
                let len = (*entry).FileNameLength as usize / 2;
                let name = slice::from_raw_parts((&raw const (*entry).FileName).cast(), len);
                let next = (*entry).NextEntryOffset as usize;
                (OsString::from_wide(name), (*entry).FileId as u64, next)
            };
            numbers.insert(name, number);
            if next == 0 {
                break;
            }
            at += next;
        }
    }
    numbers
}

/// Whether what `file` is on keeps a number with each file, which stays its own when it is renamed
/// or moved: NTFS and ReFS do, but on FAT and exFAT it is where the file's name is on the disk
fn keeps_numbers(file: &File) -> bool {
    /// `FILE_SUPPORTS_OPEN_BY_FILE_ID`
    const BY_NUMBER: u32 = 0x0100_0000;
    let mut flags = 0;
    // SAFETY: the handle is open while `file` is, and what is null is not asked for
    let read = unsafe {
        let (handle, null) = (file.as_raw_handle(), ptr::null_mut());
        GetVolumeInformationByHandleW(
            handle,
            ptr::null_mut(),
            0,
            null,
            null,
            &mut flags,
            ptr::null_mut(),
            0,
        )
    };
    read != 0 && flags & BY_NUMBER != 0
}
