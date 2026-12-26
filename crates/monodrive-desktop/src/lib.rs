#![cfg(unix)]
#[cfg(target_os = "macos")]
mod app_icon;
mod bridge;
mod browse;
#[cfg(target_os = "linux")]
mod chooser;
mod clipboard_picture;
mod details;
mod drag;
mod feedback;
mod file_icons;
#[cfg(target_os = "macos")]
mod finder;
mod notify;
mod onboarding;
mod platform;
mod quick_look;
mod service;
mod settings;
#[cfg(target_os = "macos")]
mod sharing;
mod storage;
mod syntax;
mod transport;

#[unsafe(no_mangle)]
pub extern "C" fn monodrive_version() {
    println!("Monodrive {}", monodrive_core::VERSION);
}

/// Sets the Linux UI font family from a UTF-8 byte slice.
///
/// # Safety
/// If `len > 0`, `bytes` must be valid for reads of `len` bytes for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn monodrive_set_font(bytes: *const u8, len: usize) {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        unsafe extern "C" {
            fn monodrive_ui_font(family: *const std::ffi::c_char);
        }
        let family = if bytes.is_null() || len == 0 {
            ""
        } else {
            let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
            match std::str::from_utf8(slice) {
                Ok(s) => s,
                Err(_) => return,
            }
        };
        if let Ok(name) = std::ffi::CString::new(family.replace('\0', "")) {
            unsafe { monodrive_ui_font(name.as_ptr()) };
        }
    }
    #[cfg(any(not(target_os = "linux"), test))]
    let _ = (bytes, len);
}
