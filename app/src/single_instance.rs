//! Windows uses a per-data-directory mutex; screenshot validation is opt-out.
#[cfg(windows)]
pub struct SingleInstance(*mut core::ffi::c_void);
#[cfg(windows)]
impl SingleInstance {
    pub fn acquire(data: &std::path::Path) -> Option<Self> {
        use std::hash::{Hash, Hasher};
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateMutexW(
                attrs: *const core::ffi::c_void,
                owner: i32,
                name: *const u16,
            ) -> *mut core::ffi::c_void;
            fn GetLastError() -> u32;
            fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        data.to_string_lossy().to_lowercase().hash(&mut hasher);
        let name = format!("Local\\LocModelStudio-{:x}", hasher.finish());
        let name: Vec<u16> = std::ffi::OsStr::new(&name)
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if handle.is_null() {
                return Some(Self(handle));
            }
            if GetLastError() == 183 {
                CloseHandle(handle);
                show_existing();
                None
            } else {
                Some(Self(handle))
            }
        }
    }
}
#[cfg(windows)]
impl Drop for SingleInstance {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        }
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
#[cfg(windows)]
fn show_existing() {
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> *mut core::ffi::c_void;
        fn ShowWindow(window: *mut core::ffi::c_void, command: i32) -> i32;
        fn SetForegroundWindow(window: *mut core::ffi::c_void) -> i32;
    }
    for title in [
        concat!("LocModel Studio · ", env!("CARGO_PKG_VERSION")),
        "LocModel Studio · 3.7.0",
        "LocModel Studio",
    ] {
        let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), wide.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, 5);
                ShowWindow(hwnd, 9);
                SetForegroundWindow(hwnd);
                break;
            }
        }
    }
}
#[cfg(not(windows))]
pub struct SingleInstance;
#[cfg(not(windows))]
impl SingleInstance {
    pub fn acquire(_data: &std::path::Path) -> Option<Self> {
        Some(Self)
    }
}
