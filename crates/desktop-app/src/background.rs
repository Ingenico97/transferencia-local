//! The window hidden next to the clock: tray icon, hiding, showing and really closing.
//!
//! The window is hidden and shown with Win32 directly. Windows sends no paint messages to a hidden
//! window, so egui could never process its own "show" command; and eframe, waiting for the frame it
//! asked for, would keep a whole processor core busy. [`keep_frames_coming`] sends them instead.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static QUIT: AtomicBool = AtomicBool::new(false);
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// The next close request must end the program instead of hiding the window.
pub fn is_quitting() -> bool {
    QUIT.load(Ordering::SeqCst)
}

#[cfg(windows)]
mod win {
    use super::*;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, IsWindowVisible, PostMessageW, SetForegroundWindow, ShowWindow, SW_HIDE,
        SW_RESTORE, SW_SHOW, WM_CLOSE, WM_PAINT,
    };

    fn window() -> Option<HWND> {
        match WINDOW.load(Ordering::SeqCst) {
            0 => None,
            raw => Some(HWND(raw as *mut _)),
        }
    }

    pub fn remember_window(source: &impl HasWindowHandle) {
        if let Ok(handle) = source.window_handle() {
            if let RawWindowHandle::Win32(h) = handle.as_raw() {
                WINDOW.store(h.hwnd.get(), Ordering::SeqCst);
            }
        }
    }

    // SAFETY (all calls below): the handle is the program's only window, alive until the process
    // ends; these functions accept any handle and only fail if it is no longer valid.

    pub fn show_window() {
        if let Some(w) = window() {
            unsafe {
                HIDDEN.store(false, Ordering::SeqCst);
                let how = if IsIconic(w).as_bool() { SW_RESTORE } else { SW_SHOW };
                let _ = ShowWindow(w, how);
                let _ = SetForegroundWindow(w);
            }
        }
    }

    pub fn hide_window() {
        if let Some(w) = window() {
            unsafe {
                let _ = ShowWindow(w, SW_HIDE);
                HIDDEN.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Hidden next to the clock. Opening the program again shows the window from that other
    /// process, so the window itself has the last word.
    pub fn is_hidden() -> bool {
        HIDDEN.load(Ordering::SeqCst)
            && window().is_some_and(|w| unsafe { !IsWindowVisible(w).as_bool() })
    }

    /// While hidden, gives egui the frames it asks for, for as long as the program lives.
    pub fn keep_frames_coming(ctx: egui::Context) {
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if is_hidden() && ctx.has_requested_repaint() {
                if let Some(w) = window() {
                    unsafe {
                        let _ = PostMessageW(w, WM_PAINT, WPARAM(0), LPARAM(0));
                    }
                }
            }
        });
    }

    /// The person is looking at the window right now.
    pub fn is_in_front() -> bool {
        window().is_some_and(|w| unsafe { GetForegroundWindow() == w && !IsIconic(w).as_bool() })
    }

    pub fn quit() {
        QUIT.store(true, Ordering::SeqCst);
        // Visible again so that the close request gets the frame that handles it.
        show_window();
        if let Some(w) = window() {
            unsafe {
                let _ = PostMessageW(w, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub struct Tray {
        _icon: TrayIcon,
    }

    /// Must run on the thread of the window, whose message loop also serves the icon.
    pub fn create_tray(tooltip: &str, png: &[u8]) -> Result<Tray, String> {
        let image = image::load_from_memory(png)
            .map_err(|e| e.to_string())?
            .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
            .into_rgba8();
        let icon = Icon::from_rgba(image.into_raw(), 32, 32).map_err(|e| e.to_string())?;
        let open = MenuItem::new("Abrir Transferencia Local", true, None);
        let exit = MenuItem::new("Salir", true, None);
        let menu = Menu::with_items(&[&open, &PredefinedMenuItem::separator(), &exit])
            .map_err(|e| e.to_string())?;
        let exit_id = exit.id().clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == exit_id {
                quit();
            } else {
                show_window();
            }
        }));
        TrayIconEvent::set_event_handler(Some(|event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window();
            }
        }));
        let icon = TrayIconBuilder::new()
            .with_tooltip(tooltip)
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Tray { _icon: icon })
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(not(windows))]
mod other {
    pub struct Tray;
    pub fn remember_window<T>(_: &T) {}
    pub fn show_window() {}
    pub fn hide_window() {}
    pub fn is_in_front() -> bool {
        true
    }
    pub fn is_hidden() -> bool {
        false
    }
    pub fn keep_frames_coming(_: egui::Context) {}
    pub fn create_tray(_: &str, _: &[u8]) -> Result<Tray, String> {
        Err("no disponible en este sistema".into())
    }
}
#[cfg(not(windows))]
pub use other::*;
