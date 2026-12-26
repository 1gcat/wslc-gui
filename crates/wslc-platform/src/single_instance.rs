use std::sync::Arc;
#[cfg(windows)]
use std::thread::{self, JoinHandle};

use crate::error::PlatformError;
#[cfg(windows)]
use crate::win32::{OwnedHandle, encode_wide_str};

/// Maximum length of the sanitized identifier appended to Win32 named object names.
#[cfg(windows)]
const MAX_APP_ID_LEN: usize = 180;

/// Outcome of acquiring a single-instance guard.
pub enum SingleInstanceOutcome {
    /// This process is the primary instance and owns the mutex + wake listener.
    Primary(SingleInstanceGuard),
    /// Another instance is already running and has been signaled to focus its window.
    SecondarySignaled,
}

/// Owns the Windows named mutex and wake-event listener thread for single-instance mode.
///
/// Dropping this guard signals the listener thread to stop, joins it cleanly, and
/// releases all Win32 kernel handles.
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    _mutex: OwnedHandle,
    #[cfg(windows)]
    stop_event: Arc<OwnedHandle>,
    #[cfg(windows)]
    listener: Option<JoinHandle<()>>,
}

impl SingleInstanceGuard {
    /// Acquires a per-session named mutex (`Local\wslc-gui-mutex-<id>`) and pairs it
    /// with a named auto-reset wake event (`Local\wslc-gui-event-<id>`).
    ///
    /// If another instance already holds the mutex, the event is signaled and
    /// [`SingleInstanceOutcome::SecondarySignaled`] is returned.
    pub fn acquire(
        app_id: &str,
        on_second_launch: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<SingleInstanceOutcome, PlatformError> {
        let sanitized = sanitize_app_id(app_id)?;

        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{
                ERROR_ALREADY_EXISTS, FALSE, GetLastError, TRUE, WAIT_FAILED, WAIT_OBJECT_0,
            };
            use windows_sys::Win32::System::Threading::{
                CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForMultipleObjects,
            };

            let mutex_name = encode_wide_str(&format!(r"Local\wslc-gui-mutex-{sanitized}"))?;
            let event_name = encode_wide_str(&format!(r"Local\wslc-gui-event-{sanitized}"))?;

            // Create the named auto-reset wake event BEFORE acquiring the mutex so every
            // competing instance holds a handle to the same kernel event object and a
            // secondary's `SetEvent` can never be lost while the primary initializes.
            // SAFETY: `event_name` is a valid null-terminated UTF-16 string; auto-reset, non-signaled.
            let raw_wake =
                unsafe { CreateEventW(std::ptr::null(), FALSE, FALSE, event_name.as_ptr()) };
            let wake_event = unsafe { OwnedHandle::from_raw(raw_wake) }
                .ok_or_else(|| PlatformError::last_win32("CreateEventW"))?;

            // SAFETY: `mutex_name` is a valid null-terminated UTF-16 string and `bInitialOwner = FALSE`.
            let raw_mutex = unsafe { CreateMutexW(std::ptr::null(), FALSE, mutex_name.as_ptr()) };
            // Capture `GetLastError` immediately before any other Win32 call can overwrite it.
            let last_error = unsafe { GetLastError() };
            let mutex =
                unsafe { OwnedHandle::from_raw(raw_mutex) }.ok_or(PlatformError::Win32 {
                    operation: "CreateMutexW",
                    code: last_error,
                })?;

            if last_error == ERROR_ALREADY_EXISTS {
                // SAFETY: `wake_event` is a live event handle shared with the primary instance.
                if unsafe { SetEvent(wake_event.as_raw()) } == 0 {
                    return Err(PlatformError::last_win32("SetEvent"));
                }
                return Ok(SingleInstanceOutcome::SecondarySignaled);
            }

            // SAFETY: Manual-reset anonymous stop event, initially non-signaled.
            let raw_stop = unsafe { CreateEventW(std::ptr::null(), TRUE, FALSE, std::ptr::null()) };
            let stop_event = Arc::new(
                unsafe { OwnedHandle::from_raw(raw_stop) }
                    .ok_or_else(|| PlatformError::last_win32("CreateEventW(stop)"))?,
            );
            let stop_for_thread = Arc::clone(&stop_event);

            let listener = thread::Builder::new()
                .name("wslc-single-instance".to_owned())
                .spawn(move || {
                    let handles = [stop_for_thread.as_raw(), wake_event.as_raw()];
                    loop {
                        // SAFETY: `handles` holds two live event handles for the full wait duration.
                        let wait_res =
                            unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, INFINITE) };
                        if wait_res == WAIT_OBJECT_0 {
                            break;
                        }
                        if wait_res == WAIT_OBJECT_0 + 1 {
                            if let Err(payload) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    on_second_launch();
                                }))
                            {
                                tracing::warn!(
                                    ?payload,
                                    "single-instance second-launch callback panicked"
                                );
                            }
                            continue;
                        }
                        if wait_res == WAIT_FAILED {
                            // SAFETY: Reading thread-local error state immediately after `WAIT_FAILED`.
                            let code = unsafe { GetLastError() };
                            tracing::warn!(code, "single-instance wait failed; stopping listener");
                        }
                        break;
                    }
                })?;

            Ok(SingleInstanceOutcome::Primary(Self {
                _mutex: mutex,
                stop_event,
                listener: Some(listener),
            }))
        }

        #[cfg(not(windows))]
        {
            let _ = (sanitized, on_second_launch);
            Err(PlatformError::Unsupported("Win32 single-instance guard"))
        }
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Threading::SetEvent;

        // SAFETY: `self.stop_event` is valid while `SingleInstanceGuard` is alive.
        unsafe {
            let _ = SetEvent(self.stop_event.as_raw());
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

fn sanitize_app_id(app_id: &str) -> Result<String, PlatformError> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "single-instance app_id must not be empty".to_owned(),
        ));
    }

    let sanitized: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();

    #[cfg(windows)]
    if sanitized.len() > MAX_APP_ID_LEN {
        return Err(PlatformError::InvalidArgument(format!(
            "single-instance app_id exceeds {MAX_APP_ID_LEN} characters"
        )));
    }

    Ok(sanitized)
}
