//! Junctions (`mklink /J`): links to a dir that anyone can make on Windows, where a symbolic link
//! takes an admin or developer mode; pnpm's `node_modules` is full of them. `std` can read one,
//! as a link, but not make one

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::{io, ptr};
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT};
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;

/// Make a junction at `dst` to where the one at `src` goes, also if nothing is there
/// Gives whether `src` is one, else nothing is made
pub(crate) fn copy(src: &Path, dst: &Path) -> io::Result<bool> {
    let mut data = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let len = control(&open(src, 0)?, FSCTL_GET_REPARSE_POINT, &[], &mut data)?;
    data.truncate(len);
    // it starts with what kind of link it is
    if !data.starts_with(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes()) {
        return Ok(false);
    }
    fs::create_dir(dst)?;
    let made = open(dst, GENERIC_WRITE)
        .and_then(|dir| control(&dir, FSCTL_SET_REPARSE_POINT, &data, &mut []));
    match made {
        Ok(_) => Ok(true),
        Err(err) => {
            let _ = fs::remove_dir(dst);
            Err(err)
        }
    }
}

/// Open what is at `path`, a link itself
fn open(path: &Path, access: u32) -> io::Result<File> {
    fs::OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Have the system do `what` with `file`: it is given `with`, and gives what it writes in `out`,
/// and how long that is
fn control(file: &File, what: u32, with: &[u8], out: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    // SAFETY: the handle is open while `file` is, and both are as long as said
    let done = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            what,
            with.as_ptr().cast(),
            with.len() as u32,
            out.as_mut_ptr().cast(),
            out.len() as u32,
            &mut len,
            ptr::null_mut(),
        )
    };
    match done {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(len as usize),
    }
}
