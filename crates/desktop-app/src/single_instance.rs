//! Only one window per Windows session: a second one would fight over the same database.

/// Held for the whole life of the process; Windows releases it even after a crash.
pub struct InstanceGuard {
    #[cfg(windows)]
    handle: *mut std::ffi::c_void,
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    pub const ERROR_ALREADY_EXISTS: u32 = 183;
    pub const SW_RESTORE: i32 = 9;
    pub const SW_SHOW: i32 = 5;
    pub const MB_ICONINFORMATION: u32 = 0x40;
    pub const MB_SETFOREGROUND: u32 = 0x1_0000;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateMutexW(attributes: *const c_void, owner: i32, name: *const u16)
            -> *mut c_void;
        pub fn GetLastError() -> u32;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn FindWindowW(class: *const u16, title: *const u16) -> *mut c_void;
        pub fn IsIconic(window: *mut c_void) -> i32;
        pub fn IsWindowVisible(window: *mut c_void) -> i32;
        pub fn ShowWindow(window: *mut c_void, command: i32) -> i32;
        pub fn SetForegroundWindow(window: *mut c_void) -> i32;
        pub fn MessageBoxW(
            owner: *mut c_void,
            text: *const u16,
            caption: *const u16,
            flags: u32,
        ) -> i32;
    }

    pub fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(windows)]
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: `handle` came from a successful CreateMutexW and is closed exactly once.
        if !self.handle.is_null() {
            unsafe {
                win::CloseHandle(self.handle);
            }
        }
    }
}

/// Returns `None` if another instance already holds `name`.
#[cfg(windows)]
pub fn acquire(name: &str) -> Option<InstanceGuard> {
    let wide_name = win::wide(&format!("Local\\{name}"));
    // SAFETY: `wide_name` is NUL-terminated and outlives the call; GetLastError is read right
    // after CreateMutexW on the same thread.
    let (handle, error) = unsafe {
        let handle = win::CreateMutexW(std::ptr::null(), 0, wide_name.as_ptr());
        (handle, win::GetLastError())
    };
    if handle.is_null() {
        // Without the mutex the database lock still prevents a second instance.
        return Some(InstanceGuard { handle });
    }
    let guard = InstanceGuard { handle };
    (error != win::ERROR_ALREADY_EXISTS).then_some(guard)
}

#[cfg(not(windows))]
pub fn acquire(_name: &str) -> Option<InstanceGuard> {
    Some(InstanceGuard {})
}

/// Tell the user the app is already running and bring its window to the front.
#[cfg(windows)]
pub fn show_already_open(window_title: &str) {
    let title = win::wide(window_title);
    let text = win::wide(
        "La aplicación ya está abierta.\n\nAl cerrar este aviso verás la ventana que ya estaba en uso.",
    );
    // SAFETY: every pointer is a NUL-terminated buffer that outlives its call; the window handle
    // is only used if FindWindowW returned one.
    unsafe {
        // Hidden next to the clock: opening the program again is asking to see it.
        let window = win::FindWindowW(std::ptr::null(), title.as_ptr());
        if !window.is_null() && win::IsWindowVisible(window) == 0 {
            win::ShowWindow(window, win::SW_SHOW);
            win::SetForegroundWindow(window);
            return;
        }
        win::MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            win::MB_ICONINFORMATION | win::MB_SETFOREGROUND,
        );
        let window = win::FindWindowW(std::ptr::null(), title.as_ptr());
        if !window.is_null() {
            if win::IsIconic(window) != 0 {
                win::ShowWindow(window, win::SW_RESTORE);
            }
            win::SetForegroundWindow(window);
        }
    }
}

#[cfg(not(windows))]
pub fn show_already_open(_window_title: &str) {
    eprintln!("La aplicación ya está abierta.");
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn second_instance_is_rejected_until_the_first_one_closes() {
        let name = format!("TransferenciaLocal-test-{}", std::process::id());
        let first = acquire(&name).expect("first instance");
        assert!(acquire(&name).is_none());
        drop(first);
        assert!(acquire(&name).is_some());
    }
}
