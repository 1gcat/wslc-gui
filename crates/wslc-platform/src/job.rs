use std::sync::Arc;

use wslc_driver::ProcessJobHook;

use crate::error::PlatformError;
#[cfg(windows)]
use crate::win32::OwnedHandle;

/// Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so all
/// attached background child processes terminate automatically when the app exits.
pub struct ChildProcessJob {
    #[cfg(windows)]
    handle: OwnedHandle,
}

impl ChildProcessJob {
    /// Creates a new kill-on-close Win32 Job Object.
    pub fn new() -> Result<Arc<Self>, PlatformError> {
        #[cfg(windows)]
        {
            use std::mem::{size_of, zeroed};
            use windows_sys::Win32::System::JobObjects::{
                CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            };

            // SAFETY: Null security attributes and null name create an anonymous Job Object.
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            let handle = unsafe { OwnedHandle::from_raw(raw) }
                .ok_or_else(|| PlatformError::last_win32("CreateJobObjectW"))?;

            // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a plain C struct valid when zeroed.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let info_size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            // SAFETY: `handle` is a live Job Object and `info` points to `info_size` initialized bytes.
            let ok = unsafe {
                SetInformationJobObject(
                    handle.as_raw(),
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    info_size,
                )
            };
            if ok == 0 {
                return Err(PlatformError::last_win32("SetInformationJobObject"));
            }

            Ok(Arc::new(Self { handle }))
        }

        #[cfg(not(windows))]
        {
            Err(PlatformError::Unsupported("Win32 Job Object"))
        }
    }
}

impl ProcessJobHook for ChildProcessJob {
    fn attach(&self, pid: u32) -> Result<(), std::io::Error> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::FALSE;
            use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
            };

            // SAFETY: `OpenProcess` requests only the permissions required by `AssignProcessToJobObject`.
            let raw_proc =
                unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, FALSE, pid) };
            let process = unsafe { OwnedHandle::from_raw(raw_proc) }
                .ok_or_else(std::io::Error::last_os_error)?;

            // SAFETY: Both `self.handle` and `process` are live kernel handles; `process` is closed on drop.
            let ok = unsafe { AssignProcessToJobObject(self.handle.as_raw(), process.as_raw()) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        #[cfg(not(windows))]
        {
            let _ = pid;
            Ok(())
        }
    }
}
