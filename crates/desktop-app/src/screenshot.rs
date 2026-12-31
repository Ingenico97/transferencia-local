//! Capture of this PC's screen for the remote assistants. It asks nothing, so it checks by itself
//! that there is a person's session to show: never while Windows is locked or asking for an
//! administrator's permission.

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbaImage};

pub const PREVIEW_SIDE: u32 = 1_280;
pub const PREVIEW_BYTES: usize = 350 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Main,
    All,
}

/// A small copy in JPEG, for the assistant.
pub fn preview(image: &RgbaImage) -> Result<Vec<u8>, String> {
    let full = DynamicImage::ImageRgba8(image.clone());
    let mut side = PREVIEW_SIDE;
    loop {
        let small = if full.width().max(full.height()) > side {
            full.thumbnail(side, side).to_rgb8()
        } else {
            full.to_rgb8()
        };
        for quality in [80, 60, 40] {
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, quality)
                .encode_image(&small)
                .map_err(|e| e.to_string())?;
            if out.len() <= PREVIEW_BYTES {
                return Ok(out);
            }
        }
        side = side * 3 / 4;
        if side < 64 {
            return Err("the preview does not fit".into());
        }
    }
}

#[cfg(windows)]
pub fn capture(screen: Screen) -> Result<RgbaImage, String> {
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };

    if !win::is_session_open() {
        return Err("Windows está bloqueado o pidiendo permiso de administrador, así que no se \
                    puede sacar el pantallazo."
            .into());
    }
    // SAFETY: only changes how this thread measures the screen, and is put back below.
    let before = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let taken = win::grab(screen);
    // SAFETY: the value that Windows returned for this same thread.
    unsafe { SetThreadDpiAwarenessContext(before) };
    let image = taken.map_err(|e| {
        tracing::warn!("could not capture the screen: {e}");
        "Windows no dejó sacar el pantallazo. La pantalla puede estar desconectada.".to_owned()
    })?;
    // It could have been locked in between.
    if !win::is_session_open() {
        return Err("Windows se bloqueó justo ahora, así que no hay pantallazo.".into());
    }
    if image.pixels().all(|p| p.0 == [0, 0, 0, 255]) {
        return Err("La pantalla salió completamente negra. Puede estar apagada.".into());
    }
    Ok(image)
}

#[cfg(not(windows))]
pub fn capture(_screen: Screen) -> Result<RgbaImage, String> {
    Err("Solo se puede en Windows.".into())
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::mem::size_of;

    use image::RgbaImage;
    use windows::core::{Error, Result, PWSTR};
    use windows::Win32::Foundation::{E_FAIL, HANDLE, HWND};
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        SRCCOPY,
    };
    use windows::Win32::System::RemoteDesktop::{
        WTSActive, WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK,
    };
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
        DESKTOP_READOBJECTS, UOI_NAME,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    use super::Screen;

    const MAX_PIXELS: i64 = core_storage::MAX_CLIPBOARD_IMAGE_PIXELS as i64;

    /// If Windows does not say so clearly, it is not.
    pub fn is_session_open() -> bool {
        is_unlocked() && is_normal_desktop()
    }

    fn is_unlocked() -> bool {
        let mut data = PWSTR::null();
        let mut size = 0u32;
        // SAFETY: Windows allocates the answer, which is read only if it has the whole structure
        // and freed once.
        unsafe {
            if WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                WTS_CURRENT_SESSION,
                WTSSessionInfoEx,
                &mut data,
                &mut size,
            )
            .is_err()
            {
                return false;
            }
            let open = size as usize >= size_of::<WTSINFOEXW>() && {
                let info = data.0.cast::<WTSINFOEXW>().read_unaligned();
                let level = info.Data.WTSInfoExLevel1;
                info.Level == 1
                    && level.SessionState == WTSActive
                    && level.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
            };
            WTSFreeMemory(data.0.cast());
            open
        }
    }

    /// The lock screen, the administrator's prompt and some screen savers have their own.
    fn is_normal_desktop() -> bool {
        let mut name = [0u16; 64];
        // SAFETY: the buffer outlives the call, which is given its real size; the handle is
        // closed once.
        unsafe {
            let Ok(desktop) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
            else {
                return false;
            };
            let read = GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_NAME,
                Some(name.as_mut_ptr().cast::<c_void>()),
                size_of_val(&name) as u32,
                None,
            );
            let _ = CloseDesktop(desktop);
            let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            read.is_ok() && String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default")
        }
    }

    pub fn grab(screen: Screen) -> Result<RgbaImage> {
        // SAFETY: plain reads of the screen's measures.
        let (x, y, w, h) = unsafe {
            match screen {
                Screen::Main => (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)),
                Screen::All => (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                ),
            }
        };
        if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > MAX_PIXELS {
            return Err(Error::from(E_FAIL));
        }
        let mut pixels = vec![0u8; w as usize * h as usize * 4];
        // SAFETY: each object is released once, after the last use and in the reverse order; the
        // buffer has the exact size of a 32-bit image of `w` by `h`.
        let copied = unsafe {
            let source = GetDC(HWND::default());
            let memory = CreateCompatibleDC(source);
            let bitmap = CreateCompatibleBitmap(source, w, h);
            let previous = SelectObject(memory, bitmap);
            let copied = BitBlt(memory, 0, 0, w, h, source, x, y, SRCCOPY);
            SelectObject(memory, previous);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    // Negative: from top to bottom.
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let lines = GetDIBits(
                memory,
                bitmap,
                0,
                h as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(memory);
            ReleaseDC(HWND::default(), source);
            copied.and(if lines == h { Ok(()) } else { Err(Error::from(E_FAIL)) })
        };
        copied?;
        for p in pixels.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        RgbaImage::from_raw(w as u32, h as u32, pixels).ok_or_else(|| Error::from(E_FAIL))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngCore;

    #[test]
    fn previews_are_small_even_for_noise() {
        let mut noise = RgbaImage::new(1_920, 1_080);
        rand::thread_rng().fill_bytes(&mut noise);
        let flat = RgbaImage::from_pixel(300, 200, image::Rgba([9, 9, 200, 255]));
        for (image, most) in [(noise, PREVIEW_SIDE), (flat, 300)] {
            let bytes = preview(&image).unwrap();
            assert!(bytes.len() <= PREVIEW_BYTES);
            let back = image::load_from_memory(&bytes).unwrap();
            assert!(back.width() <= most && back.width() > back.height());
        }
    }

    /// Needs a desktop that is not locked: `cargo test -- --ignored captures_the_real_screen`.
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn captures_the_real_screen() {
        let main = capture(Screen::Main).unwrap();
        let all = capture(Screen::All).unwrap();
        assert!(all.width() >= main.width() && all.height() >= main.height());
        println!("main {}x{}, all {}x{}", main.width(), main.height(), all.width(), all.height());
    }
}
