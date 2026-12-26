//! Windows native popup menu theme synchronization (`uxtheme.dll`).
//!
//! On Windows 10 (build 18362+) and Windows 11, native Win32 popup menus
//! (`HMENU` / `TrackPopupMenu`) ignore `DwmSetWindowAttribute` and instead read
//! the process-level `uxtheme.dll` preferred app mode (`SetPreferredAppMode`,
//! ordinal 135) plus `AllowDarkModeForWindow` (ordinal 133), refreshed via
//! `RefreshImmersiveColorPolicyState` (ordinal 104) and `FlushMenuThemes`
//! (ordinal 136).

#[cfg(windows)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU8, Ordering};

use wslc_core::ThemeMode;

/// Process-level Win32 `uxtheme.dll` `PreferredAppMode` (Windows 10 1903+ / Windows 11).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreferredAppMode {
    Default = 0,
    AllowDark = 1,
    ForceDark = 2,
    ForceLight = 3,
}

impl PreferredAppMode {
    /// Converts a raw Win32 `PreferredAppMode` integer into its enum variant.
    #[must_use]
    pub const fn from_raw(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Default),
            1 => Some(Self::AllowDark),
            2 => Some(Self::ForceDark),
            3 => Some(Self::ForceLight),
            _ => None,
        }
    }
}

/// Encodes [`ThemeMode`] into a compact `u8` for lock-free atomic storage.
#[must_use]
pub(crate) const fn encode_theme_mode(theme: ThemeMode) -> u8 {
    match theme {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    }
}

/// Decodes a `u8` produced by [`encode_theme_mode`] back into [`ThemeMode`].
#[must_use]
pub(crate) const fn decode_theme_mode(raw: u8) -> ThemeMode {
    match raw {
        1 => ThemeMode::Light,
        2 => ThemeMode::Dark,
        _ => ThemeMode::System,
    }
}

/// Maps application [`ThemeMode`] to the Win32 `uxtheme.dll` [`PreferredAppMode`].
#[must_use]
pub const fn preferred_app_mode_for_theme(theme: ThemeMode) -> PreferredAppMode {
    match theme {
        ThemeMode::System => PreferredAppMode::AllowDark,
        ThemeMode::Light => PreferredAppMode::ForceLight,
        ThemeMode::Dark => PreferredAppMode::ForceDark,
    }
}

/// Resolves whether native popup menus should render dark for the given theme,
/// OS dark preference, and Windows High Contrast state.
#[must_use]
pub const fn resolve_menu_dark_mode(
    theme: ThemeMode,
    system_dark: bool,
    high_contrast: bool,
) -> bool {
    if high_contrast {
        return false;
    }
    match theme {
        ThemeMode::System => system_dark,
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    }
}

/// Returns `true` if a `WM_SETTINGCHANGE` parameter name represents an OS color/theme change.
#[must_use]
pub fn is_immersive_color_set_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("ImmersiveColorSet")
}

/// Lock-free theme state shared between [`crate::TrayController`], [`crate::TrayHandle`],
/// and the Windows tray message-window subclass.
pub(crate) struct TrayThemeState {
    theme: AtomicU8,
    /// Packed `(theme_code << 2) | (system_dark << 1) | high_contrast`, or `u8::MAX` if unset.
    last_applied: AtomicU8,
    /// Guards against synchronous Win32 re-entrancy (`SetWindowTheme` -> `WM_THEMECHANGED`).
    #[cfg(windows)]
    syncing: AtomicBool,
}

#[cfg(windows)]
struct SyncGuard<'a>(&'a AtomicBool);

#[cfg(windows)]
impl Drop for SyncGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl TrayThemeState {
    pub(crate) const fn new(theme: ThemeMode) -> Self {
        Self {
            theme: AtomicU8::new(encode_theme_mode(theme)),
            last_applied: AtomicU8::new(u8::MAX),
            #[cfg(windows)]
            syncing: AtomicBool::new(false),
        }
    }

    pub(crate) fn theme(&self) -> ThemeMode {
        decode_theme_mode(self.theme.load(Ordering::Acquire))
    }

    /// Updates the stored [`ThemeMode`] and returns `true` if it changed.
    pub(crate) fn set_theme(&self, theme: ThemeMode) -> bool {
        let encoded = encode_theme_mode(theme);
        let prev = self.theme.swap(encoded, Ordering::AcqRel);
        if prev != encoded {
            self.last_applied.store(u8::MAX, Ordering::Release);
            true
        } else {
            false
        }
    }

    #[cfg(windows)]
    fn pack_signature(theme: ThemeMode, system_dark: bool, high_contrast: bool) -> u8 {
        (encode_theme_mode(theme) << 2) | (u8::from(system_dark) << 1) | u8::from(high_contrast)
    }

    /// Applies the tray menu theme if `force` is `true` or the effective
    /// `(theme, system_dark, high_contrast)` tuple changed since the last call.
    pub(crate) fn sync_for_hwnd(&self, hwnd: Option<isize>, force: bool) -> bool {
        #[cfg(windows)]
        {
            // `SetWindowTheme` synchronously sends `WM_THEMECHANGED` to `hwnd`, which re-enters
            // `tray_theme_subclass_proc`. Skip nested sync calls to prevent infinite recursion.
            if self
                .syncing
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return false;
            }
            let _guard = SyncGuard(&self.syncing);

            let theme = self.theme();
            let system_dark = imp::is_system_apps_dark();
            let high_contrast = imp::is_high_contrast();
            let sig = Self::pack_signature(theme, system_dark, high_contrast);
            if !force && self.last_applied.load(Ordering::Acquire) == sig {
                return false;
            }
            let _ = imp::apply_with_env(hwnd, theme, system_dark, high_contrast);
            self.last_applied.store(sig, Ordering::Release);
            true
        }
        #[cfg(not(windows))]
        {
            let _ = (hwnd, force);
            false
        }
    }
}

/// Applies the requested [`ThemeMode`] to Win32 native popup menus and returns the
/// previously active [`PreferredAppMode`] on supported Windows builds.
pub fn apply_tray_menu_theme(hwnd: Option<isize>, theme: ThemeMode) -> Option<PreferredAppMode> {
    #[cfg(windows)]
    {
        let system_dark = imp::is_system_apps_dark();
        let high_contrast = imp::is_high_contrast();
        imp::apply_with_env(hwnd, theme, system_dark, high_contrast)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, theme);
        None
    }
}

#[cfg(windows)]
pub(crate) use imp::TrayThemeSubclass;

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};

    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FALSE, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleHandleA, GetProcAddress, LoadLibraryA,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows_sys::Win32::UI::Controls::SetWindowTheme;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETHIGHCONTRAST, SystemParametersInfoW, WM_NCDESTROY, WM_RBUTTONUP, WM_SETTINGCHANGE,
        WM_THEMECHANGED,
    };
    use wslc_core::ThemeMode;

    use super::{
        PreferredAppMode, TrayThemeState, is_immersive_color_set_name,
        preferred_app_mode_for_theme, resolve_menu_dark_mode,
    };

    const WIN10_1809_BUILD: u32 = 17763;
    const WIN10_1903_BUILD: u32 = 18362;

    const ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE: usize = 104;
    const ORD_ALLOW_DARK_MODE_FOR_WINDOW: usize = 133;
    const ORD_SET_PREFERRED_APP_MODE: usize = 135;
    const ORD_FLUSH_MENU_THEMES: usize = 136;

    /// `tray-icon`'s internal Windows tray callback message ID.
    const WM_USER_TRAYICON: u32 = 6002;
    /// Distinct subclass ID that never collides with `muda`'s IDs (200, 202).
    const TRAY_THEME_SUBCLASS_ID: usize = 0x5753_4C43;

    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    type RefreshImmersiveColorPolicyStateFn = unsafe extern "system" fn();
    type AllowDarkModeForWindowFn = unsafe extern "system" fn(HWND, i32) -> i32;
    type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemesFn = unsafe extern "system" fn();

    struct UxThemeFns {
        build_number: u32,
        refresh_immersive_color_policy: Option<RefreshImmersiveColorPolicyStateFn>,
        allow_dark_mode_for_window: Option<AllowDarkModeForWindowFn>,
        set_preferred_app_mode: Option<SetPreferredAppModeFn>,
        flush_menu_themes: Option<FlushMenuThemesFn>,
    }

    fn windows_build_number() -> u32 {
        static BUILD: OnceLock<u32> = OnceLock::new();
        *BUILD.get_or_init(|| {
            // SAFETY: Resolving `RtlGetVersion` from loaded `ntdll.dll` and querying OS build.
            unsafe {
                let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
                if ntdll.is_null() {
                    return 0;
                }
                let Some(proc) = GetProcAddress(ntdll, c"RtlGetVersion".as_ptr().cast()) else {
                    return 0;
                };
                let rtl_get_version: RtlGetVersionFn = std::mem::transmute(proc);
                let mut info: OSVERSIONINFOW = std::mem::zeroed();
                info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
                let status = rtl_get_version(&mut info);
                if status >= 0 && info.dwMajorVersion >= 10 {
                    info.dwBuildNumber
                } else {
                    0
                }
            }
        })
    }

    fn uxtheme_fns() -> &'static UxThemeFns {
        static FNS: OnceLock<UxThemeFns> = OnceLock::new();
        FNS.get_or_init(|| {
            let build_number = windows_build_number();
            if build_number < WIN10_1809_BUILD {
                return UxThemeFns {
                    build_number,
                    refresh_immersive_color_policy: None,
                    allow_dark_mode_for_window: None,
                    set_preferred_app_mode: None,
                    flush_menu_themes: None,
                };
            }

            // SAFETY: Loading system `uxtheme.dll` and resolving documented Win10 1809+/1903+
            // dark-mode ordinals gated on `build_number >= 17763`.
            unsafe {
                let module = LoadLibraryA(c"uxtheme.dll".as_ptr().cast());
                if module.is_null() {
                    return UxThemeFns {
                        build_number,
                        refresh_immersive_color_policy: None,
                        allow_dark_mode_for_window: None,
                        set_preferred_app_mode: None,
                        flush_menu_themes: None,
                    };
                }

                let refresh_immersive_color_policy = GetProcAddress(
                    module,
                    ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE as *const u8,
                )
                .map(|p| std::mem::transmute::<_, RefreshImmersiveColorPolicyStateFn>(p));
                let allow_dark_mode_for_window =
                    GetProcAddress(module, ORD_ALLOW_DARK_MODE_FOR_WINDOW as *const u8)
                        .map(|p| std::mem::transmute::<_, AllowDarkModeForWindowFn>(p));
                let set_preferred_app_mode =
                    GetProcAddress(module, ORD_SET_PREFERRED_APP_MODE as *const u8)
                        .map(|p| std::mem::transmute::<_, SetPreferredAppModeFn>(p));
                let flush_menu_themes = GetProcAddress(module, ORD_FLUSH_MENU_THEMES as *const u8)
                    .map(|p| std::mem::transmute::<_, FlushMenuThemesFn>(p));

                UxThemeFns {
                    build_number,
                    refresh_immersive_color_policy,
                    allow_dark_mode_for_window,
                    set_preferred_app_mode,
                    flush_menu_themes,
                }
            }
        })
    }

    pub(super) fn is_system_apps_dark() -> bool {
        static SUBKEY: OnceLock<Vec<u16>> = OnceLock::new();
        static VALUE: OnceLock<Vec<u16>> = OnceLock::new();

        let subkey = SUBKEY.get_or_init(|| {
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
                .encode_utf16()
                .chain([0])
                .collect()
        });
        let value_name =
            VALUE.get_or_init(|| "AppsUseLightTheme".encode_utf16().chain([0]).collect());

        let mut dword: u32 = 1;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: `subkey` and `value_name` are NUL-terminated UTF-16; `dword` matches `size`.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value_name.as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                (&raw mut dword).cast::<c_void>(),
                &mut size,
            )
        };
        status == ERROR_SUCCESS && dword == 0
    }

    pub(super) fn is_high_contrast() -> bool {
        let mut hc = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            dwFlags: 0,
            lpszDefaultScheme: ptr::null_mut(),
        };
        // SAFETY: `hc.cbSize` is initialized to the exact struct size.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                hc.cbSize,
                (&raw mut hc).cast::<c_void>(),
                0,
            )
        };
        ok != 0 && (hc.dwFlags & HCF_HIGHCONTRASTON) != 0
    }

    pub(super) fn apply_with_env(
        hwnd: Option<isize>,
        theme: ThemeMode,
        system_dark: bool,
        high_contrast: bool,
    ) -> Option<PreferredAppMode> {
        let fns = uxtheme_fns();
        if fns.build_number < WIN10_1809_BUILD {
            return None;
        }

        let use_dark = resolve_menu_dark_mode(theme, system_dark, high_contrast);
        let app_mode = if high_contrast {
            PreferredAppMode::Default
        } else {
            preferred_app_mode_for_theme(theme)
        };

        // SAFETY: All function pointers were validated for the current Windows build above.
        unsafe {
            if let Some(refresh) = fns.refresh_immersive_color_policy {
                refresh();
            }

            let prev = if fns.build_number >= WIN10_1903_BUILD {
                let set_mode = fns.set_preferred_app_mode?;
                let raw_prev = set_mode(app_mode as i32);
                PreferredAppMode::from_raw(raw_prev).unwrap_or(PreferredAppMode::Default)
            } else {
                let allow_app = fns.set_preferred_app_mode?;
                let raw_prev = allow_app(i32::from(use_dark));
                if raw_prev != 0 {
                    PreferredAppMode::AllowDark
                } else {
                    PreferredAppMode::Default
                }
            };

            if let Some(raw_hwnd) = hwnd
                && raw_hwnd != 0
            {
                let hwnd = raw_hwnd as HWND;
                if let Some(allow_window) = fns.allow_dark_mode_for_window {
                    let _ = allow_window(hwnd, i32::from(use_dark));
                }
                static DARK_EXPLORER: OnceLock<Vec<u16>> = OnceLock::new();
                let theme_ptr = if use_dark {
                    DARK_EXPLORER
                        .get_or_init(|| "DarkMode_Explorer".encode_utf16().chain([0]).collect())
                        .as_ptr()
                } else {
                    ptr::null()
                };
                let _ = SetWindowTheme(hwnd, theme_ptr, ptr::null());
            }

            if let Some(flush) = fns.flush_menu_themes {
                flush();
            }

            Some(prev)
        }
    }

    struct HookData {
        theme_state: Arc<TrayThemeState>,
        detached: AtomicBool,
    }

    /// RAII Win32 subclass installed on `tray_icon`'s hidden message window to keep
    /// native popup menu theming synced with OS theme broadcasts and right-clicks.
    pub(crate) struct TrayThemeSubclass {
        hwnd: HWND,
        data: Box<HookData>,
    }

    impl TrayThemeSubclass {
        /// Installs the theme-sync subclass on `hwnd` if `hwnd` is non-null.
        pub(crate) fn attach(hwnd: HWND, theme_state: Arc<TrayThemeState>) -> Option<Self> {
            if hwnd.is_null() {
                return None;
            }
            let data = Box::new(HookData {
                theme_state,
                detached: AtomicBool::new(false),
            });
            let data_ptr: *const HookData = &*data;
            // SAFETY: `hwnd` is owned by `TrayIcon` and outlives `TrayThemeSubclass` (which is
            // dropped before `TrayIcon` in `TrayController`). `data` is heap-allocated (`Box`),
            // so its address stays stable across moves of `TrayThemeSubclass`.
            let ok = unsafe {
                SetWindowSubclass(
                    hwnd,
                    Some(tray_theme_subclass_proc),
                    TRAY_THEME_SUBCLASS_ID,
                    data_ptr as usize,
                )
            };
            if ok != FALSE {
                Some(Self { hwnd, data })
            } else {
                None
            }
        }
    }

    impl Drop for TrayThemeSubclass {
        fn drop(&mut self) {
            if !self.data.detached.swap(true, Ordering::AcqRel) {
                // SAFETY: `self.hwnd` is still alive because `_theme_hook` drops before `icon`.
                unsafe {
                    let _ = RemoveWindowSubclass(
                        self.hwnd,
                        Some(tray_theme_subclass_proc),
                        TRAY_THEME_SUBCLASS_ID,
                    );
                }
            }
        }
    }

    unsafe extern "system" fn tray_theme_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _uidsubclass: usize,
        dwrefdata: usize,
    ) -> LRESULT {
        if dwrefdata != 0 {
            // SAFETY: `dwrefdata` points to `HookData` owned by `TrayThemeSubclass`, valid until
            // `RemoveWindowSubclass` runs in `Drop` or on `WM_NCDESTROY`.
            let data = unsafe { &*(dwrefdata as *const HookData) };
            match msg {
                WM_NCDESTROY => {
                    if !data.detached.swap(true, Ordering::AcqRel) {
                        unsafe {
                            let _ = RemoveWindowSubclass(
                                hwnd,
                                Some(tray_theme_subclass_proc),
                                TRAY_THEME_SUBCLASS_ID,
                            );
                        }
                    }
                }
                WM_SETTINGCHANGE => {
                    if lparam == 0 || unsafe { lparam_is_immersive_color_set(lparam) } {
                        data.theme_state.sync_for_hwnd(Some(hwnd as isize), true);
                    }
                }
                WM_THEMECHANGED => {
                    data.theme_state.sync_for_hwnd(Some(hwnd as isize), true);
                }
                WM_USER_TRAYICON if (lparam as u32) == WM_RBUTTONUP => {
                    data.theme_state.sync_for_hwnd(Some(hwnd as isize), false);
                }
                _ => {}
            }
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    unsafe fn lparam_is_immersive_color_set(lparam: LPARAM) -> bool {
        let ptr = lparam as *const u16;
        if ptr.is_null() {
            return false;
        }
        let mut units = [0u16; 32];
        let mut len = 0usize;
        while len < units.len() {
            let unit = unsafe { *ptr.add(len) };
            if unit == 0 {
                break;
            }
            units[len] = unit;
            len += 1;
        }
        let text = String::from_utf16_lossy(&units[..len]);
        is_immersive_color_set_name(&text)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, WS_OVERLAPPED,
        };

        struct TestHwnd(HWND);

        impl TestHwnd {
            fn new() -> Self {
                let class_name: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
                // SAFETY: Creating a hidden top-level STATIC window owned by the current test thread.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        ptr::null(),
                        WS_OVERLAPPED,
                        0,
                        0,
                        0,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null(),
                    )
                };
                assert!(!hwnd.is_null(), "CreateWindowExW failed");
                Self(hwnd)
            }
        }

        impl Drop for TestHwnd {
            fn drop(&mut self) {
                // SAFETY: `self.0` was created on this thread and has not been destroyed yet.
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }

        #[test]
        fn subclassed_window_switches_to_light_dark_and_handles_theme_messages_without_recursion() {
            let hwnd = TestHwnd::new();
            let state = Arc::new(TrayThemeState::new(ThemeMode::Dark));

            // Mirror `TrayController::new`: initial sync before attaching subclass.
            assert!(state.sync_for_hwnd(Some(hwnd.0 as isize), true));
            let _subclass = TrayThemeSubclass::attach(hwnd.0, Arc::clone(&state))
                .expect("SetWindowSubclass should succeed on test HWND");

            // Switching to Light triggers `SetWindowTheme(hwnd, NULL, NULL)` which synchronously
            // sends `WM_THEMECHANGED` to `hwnd` — must not recurse and overflow the stack.
            assert!(state.set_theme(ThemeMode::Light));
            assert!(state.sync_for_hwnd(Some(hwnd.0 as isize), true));
            // Subsequent non-forced sync with unchanged state should be a no-op.
            assert!(!state.sync_for_hwnd(Some(hwnd.0 as isize), false));

            // Switching back to Dark and to System must also succeed cleanly, proving the
            // re-entrancy guard was released after each call.
            assert!(state.set_theme(ThemeMode::Dark));
            assert!(state.sync_for_hwnd(Some(hwnd.0 as isize), true));

            assert!(state.set_theme(ThemeMode::System));
            assert!(state.sync_for_hwnd(Some(hwnd.0 as isize), true));

            // Direct OS broadcasts of `WM_THEMECHANGED` and `WM_SETTINGCHANGE` must also not recurse.
            // SAFETY: `hwnd.0` is a valid window on the current thread.
            unsafe {
                SendMessageW(hwnd.0, WM_THEMECHANGED, 0, 0);
                SendMessageW(hwnd.0, WM_SETTINGCHANGE, 0, 0);
                let immersive: Vec<u16> = "ImmersiveColorSet".encode_utf16().chain([0]).collect();
                SendMessageW(hwnd.0, WM_SETTINGCHANGE, 0, immersive.as_ptr() as LPARAM);
            }

            // Re-entrancy guard must remain clear after OS broadcasts.
            assert!(state.sync_for_hwnd(Some(hwnd.0 as isize), true));
        }
    }
}
