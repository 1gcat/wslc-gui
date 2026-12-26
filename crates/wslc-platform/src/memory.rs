/// Returns the host's total physical memory in bytes via `GlobalMemoryStatusEx`.
#[must_use]
pub fn host_total_memory_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        use std::mem::{size_of, zeroed};
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        // SAFETY: `MEMORYSTATUSEX` is a plain Win32 struct valid when zero-initialized
        // with `dwLength` set to its byte size before calling `GlobalMemoryStatusEx`.
        let mut status: MEMORYSTATUSEX = unsafe { zeroed() };
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;

        // SAFETY: `status` is properly initialized and writable for its full struct size.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok != 0 && status.ullTotalPhys > 0 {
            Some(status.ullTotalPhys)
        } else {
            None
        }
    }

    #[cfg(not(windows))]
    {
        None
    }
}
