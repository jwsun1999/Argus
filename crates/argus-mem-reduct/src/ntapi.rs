//! Low-level NTAPI structures, constants, and thin wrappers for memory reduction.
//!
//! Verified against Mem Reduct v3.5.2 (`x86_64` PE32+):
//! - `SystemMemoryListInformation` (80): commands 2, 3, 4, 5 (4-byte `u32`).
//! - `SystemFileCacheInformationEx` (81): 64-byte struct on x64 (`MinimumWorkingSet`
//!   and `MaximumWorkingSet` set to `usize::MAX`), falling back to legacy class 21
//!   only when class 81 returns `STATUS_INVALID_INFO_CLASS`.
//! - `SystemCombinePhysicalMemoryInformation` (130): 24-byte zeroed struct on x64.
//! - `SystemRegistryReconciliationInformation` (155): null pointer, length 0.

pub const STATUS_SUCCESS: i32 = 0;
pub const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001_u32 as i32;
pub const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
pub const STATUS_ACCESS_DENIED: i32 = 0xC000_0022_u32 as i32;
pub const STATUS_PRIVILEGE_NOT_HELD: i32 = 0xC000_0061_u32 as i32;

pub const SYSTEM_FILE_CACHE_INFORMATION: i32 = 21;
pub const SYSTEM_MEMORY_LIST_INFORMATION: i32 = 80;
pub const SYSTEM_FILE_CACHE_INFORMATION_EX: i32 = 81;
pub const SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION: i32 = 130;
pub const SYSTEM_REGISTRY_RECONCILIATION_INFORMATION: i32 = 155;

pub const MEMORY_EMPTY_WORKING_SETS: u32 = 2;
pub const MEMORY_FLUSH_MODIFIED_LIST: u32 = 3;
pub const MEMORY_PURGE_STANDBY_LIST: u32 = 4;
pub const MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST: u32 = 5;

/// `SYSTEM_FILECACHE_INFORMATION` layout (`64` bytes on 64-bit, `36` bytes on 32-bit).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemFileCacheInformation {
    pub current_size: usize,
    pub peak_size: usize,
    pub page_fault_count: u32,
    pub minimum_working_set: usize,
    pub maximum_working_set: usize,
    pub current_size_including_transition_in_pages: usize,
    pub peak_size_including_transition_in_pages: usize,
    pub transition_repurpose_count: u32,
    pub flags: u32,
}

impl SystemFileCacheInformation {
    /// Request structure used to flush the system file cache working set.
    #[must_use]
    pub const fn flush_request() -> Self {
        Self {
            current_size: 0,
            peak_size: 0,
            page_fault_count: 0,
            minimum_working_set: usize::MAX,
            maximum_working_set: usize::MAX,
            current_size_including_transition_in_pages: 0,
            peak_size_including_transition_in_pages: 0,
            transition_repurpose_count: 0,
            flags: 0,
        }
    }
}

/// `MEMORY_COMBINE_INFORMATION_EX` layout (`24` bytes on 64-bit, `12` bytes on 32-bit).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryCombineInformationEx {
    pub handle: isize,
    pub pages_combined: usize,
    pub flags: u32,
}

#[cfg(windows)]
mod imp {
    use core::ffi::c_void;
    use core::mem::size_of;
    use core::ptr;

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_HANDLE, GetLastError, HANDLE, WIN32_ERROR,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
        FlushFileBuffers, OPEN_EXISTING,
    };
    use windows::core::PCWSTR;

    use super::{
        MemoryCombineInformationEx, STATUS_INVALID_INFO_CLASS,
        SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION, SYSTEM_FILE_CACHE_INFORMATION,
        SYSTEM_FILE_CACHE_INFORMATION_EX, SYSTEM_MEMORY_LIST_INFORMATION,
        SYSTEM_REGISTRY_RECONCILIATION_INFORMATION, SystemFileCacheInformation,
    };

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSetSystemInformation(
            system_information_class: i32,
            system_information: *const c_void,
            system_information_length: u32,
        ) -> i32;
    }

    /// RAII guard closing a Win32 `HANDLE` on drop.
    pub(crate) struct OwnedHandle(pub(crate) HANDLE);

    impl OwnedHandle {
        pub(crate) fn new(handle: HANDLE) -> Option<Self> {
            if handle.is_invalid() || handle.0.is_null() {
                None
            } else {
                Some(Self(handle))
            }
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                // SAFETY: `OwnedHandle` exclusively owns `self.0` and closes it once.
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub(crate) fn set_memory_list_command(command: u32) -> i32 {
        // SAFETY: `command` points to a valid initialized `u32` matching length 4.
        unsafe {
            NtSetSystemInformation(
                SYSTEM_MEMORY_LIST_INFORMATION,
                (&raw const command).cast(),
                size_of::<u32>() as u32,
            )
        }
    }

    pub(crate) fn flush_system_file_cache() -> i32 {
        let info = SystemFileCacheInformation::flush_request();
        let len = size_of::<SystemFileCacheInformation>() as u32;
        // Match Mem Reduct v3.5.2 by calling class 81 (`SystemFileCacheInformationEx`) first.
        // SAFETY: `info` is an initialized `#[repr(C)]` buffer matching `len`.
        let status = unsafe {
            NtSetSystemInformation(
                SYSTEM_FILE_CACHE_INFORMATION_EX,
                (&raw const info).cast(),
                len,
            )
        };
        if status == STATUS_INVALID_INFO_CLASS {
            // Fall back to legacy class 21 on older kernels that reject class 81.
            // SAFETY: same buffer and size contract as above.
            unsafe {
                NtSetSystemInformation(SYSTEM_FILE_CACHE_INFORMATION, (&raw const info).cast(), len)
            }
        } else {
            status
        }
    }

    pub(crate) fn reconcile_registry_cache() -> i32 {
        // SAFETY: `SystemRegistryReconciliationInformation` expects null pointer and length 0.
        unsafe { NtSetSystemInformation(SYSTEM_REGISTRY_RECONCILIATION_INFORMATION, ptr::null(), 0) }
    }

    pub(crate) fn combine_physical_memory() -> i32 {
        let mut info = MemoryCombineInformationEx::default();
        // SAFETY: `info` is a valid, zero-initialized mutable buffer matching `size_of`.
        unsafe {
            NtSetSystemInformation(
                SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION,
                (&raw mut info).cast(),
                size_of::<MemoryCombineInformationEx>() as u32,
            )
        }
    }

    fn error_code(err: &windows::core::Error) -> u32 {
        if let Some(code) = WIN32_ERROR::from_error(err) {
            code.0
        } else {
            // SAFETY: reading the calling thread's last Win32 error has no preconditions.
            let last = unsafe { GetLastError().0 };
            if last != 0 {
                last
            } else {
                err.code().0 as u32
            }
        }
    }

    pub(crate) fn flush_volume(volume_device_path: &str) -> Result<(), u32> {
        let mut wide: Vec<u16> = volume_device_path.encode_utf16().collect();
        wide.push(0);

        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string for the duration of the call.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_WRITE_DATA.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| error_code(&e))?;

        let Some(handle) = OwnedHandle::new(handle) else {
            return Err(ERROR_INVALID_HANDLE.0);
        };

        // SAFETY: `handle.0` is an open, exclusively owned volume handle.
        unsafe { FlushFileBuffers(handle.0) }.map_err(|e| error_code(&e))
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    OwnedHandle, combine_physical_memory, flush_system_file_cache, flush_volume,
    reconcile_registry_cache, set_memory_list_command,
};
