//! Who may do what with a file on Windows (its access control list), which it has from the dir it
//! is in, but for what it was given itself

use crate::recycle::{as_written, wide};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorControl,
    INHERITED_ACE, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};

/// Give what is at `path`, and in it, the permissions its dir gives it now, with its own: a move
/// within a drive keeps those of the dir it was in, and the shell gave what it trashed the bin's,
/// which are for its user alone. As far as it can
pub(crate) fn inherit(path: &Path) {
    if let Some(list) = List::of(path)
        && !list.protected
    {
        list.give(path);
    }
}

/// Give `dst`, a copy of `src`, the permissions `src` was given itself, if it was, with those of
/// the dir `dst` is in, or without, if it takes none of its dir's (a private one). As far as the
/// disk it is on keeps them
pub(crate) fn copy_own(src: &Path, dst: &Path) {
    if let Some(list) = List::of(src)
        && (list.protected || list.has_own())
    {
        list.give(dst);
    }
}

/// The permissions of something
struct List {
    /// What Windows gave, which `list` points into, freed with it
    descriptor: PSECURITY_DESCRIPTOR,
    /// Not null: without one anyone may do anything, which nothing has but on a disk that keeps
    /// no permissions
    list: *mut ACL,
    /// Whether it takes none of its dir's
    protected: bool,
}

impl List {
    fn of(path: &Path) -> Option<List> {
        let path = wide(as_written(path).as_os_str());
        let mut list = List {
            descriptor: ptr::null_mut(),
            list: ptr::null_mut(),
            protected: false,
        };
        let none = ptr::null_mut;
        // SAFETY: `path` ends with a 0, and only the permissions are asked for
        let failed = unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                none(),
                none(),
                &mut list.list,
                ptr::null_mut(),
                &mut list.descriptor,
            )
        };
        if failed != 0 || list.list.is_null() {
            return None;
        }
        let (mut control, mut revision) = (0, 0);
        // SAFETY: `descriptor` is valid until `list` is dropped
        let told = unsafe {
            GetSecurityDescriptorControl(list.descriptor, &mut control, &mut revision) != 0
        };
        list.protected = control & SE_DACL_PROTECTED != 0;
        told.then_some(list)
    }

    /// Whether any of them is not its dir's
    fn has_own(&self) -> bool {
        // SAFETY: `list` is valid until it is dropped
        let count = u32::from(unsafe { (*self.list).AceCount });
        (0..count).any(|i| {
            let mut entry = ptr::null_mut();
            // SAFETY: as above, and every entry starts with an `ACE_HEADER`
            unsafe {
                GetAce(self.list, i, &mut entry) != 0
                    && u32::from((*entry.cast::<ACE_HEADER>()).AceFlags) & INHERITED_ACE == 0
            }
        })
    }

    /// Give these to what is at `path`, and in it: those that are its dir's, which are marked so,
    /// are left out, and made anew of the dir it is in, unless it takes none
    fn give(&self, path: &Path) {
        let path = wide(as_written(path).as_os_str());
        let dirs = match self.protected {
            true => PROTECTED_DACL_SECURITY_INFORMATION,
            false => UNPROTECTED_DACL_SECURITY_INFORMATION,
        };
        // SAFETY: `path` ends with a 0, and `list` is valid until it is dropped
        unsafe {
            SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | dirs,
                ptr::null_mut(),
                ptr::null_mut(),
                self.list,
                ptr::null(),
            );
        }
    }
}

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: Windows made it, for this to free, or it is null
        unsafe { LocalFree(self.descriptor) };
    }
}
