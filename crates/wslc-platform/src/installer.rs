use std::path::Path;

use crate::error::PlatformError;

/// Validates that `path` points to an existing `.exe` file before handing it off to UAC.
pub fn validate_installer_path(path: &Path) -> Result<(), PlatformError> {
    let is_exe = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return Err(PlatformError::InvalidArgument(format!(
            "installer path must be an .exe file: {}",
            path.display()
        )));
    }
    if !path.is_file() {
        return Err(PlatformError::InvalidArgument(format!(
            "installer file does not exist: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Scoped RAII guard ensuring COM is initialized on the calling thread before
/// invoking `ShellExecuteW` (which may run on a Tokio worker thread).
#[cfg(windows)]
struct ComGuard {
    should_uninit: bool,
}

#[cfg(windows)]
impl ComGuard {
    fn init_sta() -> Result<Self, PlatformError> {
        use windows_sys::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
        use windows_sys::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
        };

        let flags = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // SAFETY: `pvReserved` must be null per Win32 documentation; `CoInitializeEx`
        // initializes thread-local COM state and is safe to call from any thread.
        let hr = unsafe { CoInitializeEx(std::ptr::null(), flags) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM under a different concurrency model (e.g. MTA).
            // Per Microsoft docs, `CoUninitialize` must NOT be called in this case.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(PlatformError::Win32 {
                operation: "CoInitializeEx",
                code: hr as u32,
            })
        }
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired 1:1 with a successful `CoInitializeEx` returning `S_OK` or `S_FALSE`
            // on the same thread.
            unsafe {
                windows_sys::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

/// Launches an Inno Setup installer executable via Win32 `ShellExecuteW` (`"open"` verb)
/// so Windows presents the standard UAC elevation prompt when required.
pub fn launch_installer(path: &Path) -> Result<(), PlatformError> {
    validate_installer_path(path)?;

    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        use crate::win32::{encode_wide, encode_wide_str};

        let _com_guard = ComGuard::init_sta()?;

        // Use `std::path::absolute` instead of `canonicalize` to avoid `\\?\` verbatim prefixes,
        // which some ShellExecute handlers reject.
        let absolute_path = std::path::absolute(path)?;
        let verb = encode_wide_str("open")?;
        let file = encode_wide(absolute_path.as_os_str())?;
        let working_dir = absolute_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| encode_wide(p.as_os_str()))
            .transpose()?;
        let working_dir_ptr = working_dir.as_ref().map_or(std::ptr::null(), Vec::as_ptr);

        // SAFETY: All non-null string pointers are null-terminated UTF-16 buffers that remain
        // alive for the full `ShellExecuteW` call. Per Win32 contract, return values > 32 indicate success.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                working_dir_ptr,
                SW_SHOWNORMAL,
            )
        };
        let code = result as isize;
        if code <= 32 {
            return Err(PlatformError::Win32 {
                operation: "ShellExecuteW",
                code: code as u32,
            });
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = path;
        Err(PlatformError::Unsupported("Win32 ShellExecuteW installer"))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::ComGuard;

    #[test]
    fn com_guard_initializes_sta_and_tolerates_nested_and_mta_threads() {
        // Fresh worker thread (uninitialized -> S_OK, nested -> S_FALSE).
        std::thread::spawn(|| {
            let outer = ComGuard::init_sta().expect("initial STA init");
            assert!(outer.should_uninit);
            let inner = ComGuard::init_sta().expect("nested STA init");
            assert!(inner.should_uninit);
            drop(inner);
            drop(outer);
        })
        .join()
        .expect("STA worker thread panicked");

        // Thread pre-initialized as MTA -> RPC_E_CHANGED_MODE succeeds with should_uninit = false.
        std::thread::spawn(|| {
            use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
            use windows_sys::Win32::System::Com::{
                COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
            };

            let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
            assert!(hr == S_OK || hr == S_FALSE);

            let guard = ComGuard::init_sta().expect("RPC_E_CHANGED_MODE should be handled");
            assert!(!guard.should_uninit);
            drop(guard);

            unsafe {
                CoUninitialize();
            }
        })
        .join()
        .expect("MTA worker thread panicked");
    }
}
