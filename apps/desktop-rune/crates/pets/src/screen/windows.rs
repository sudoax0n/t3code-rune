//! PrintWindow targets the foreground window alone, even when another app covers it.
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    PW_RENDERFULLCONTENT,
};

use super::{AtomicBool, Frame, Ordering, Window};

pub(super) fn capture(display: [i32; 4], watching: bool, cancelled: &AtomicBool) -> Option<Frame> {
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: handles borrowed from USER32 are only used on this worker. The selected bitmap
    // is restored before reading its pixels, and every allocated GDI object is released below.
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut pid = 0;
        let mut bounds = RECT::default();
        let window = if watching {
            if hwnd.is_null()
                || GetWindowThreadProcessId(hwnd, &mut pid) == 0
                || pid == std::process::id()
                || GetWindowRect(hwnd, &mut bounds) == 0
            {
                return None;
            }
            let center = [bounds.left.midpoint(bounds.right), bounds.top.midpoint(bounds.bottom)];
            if !super::on_display(center, display) {
                return None;
            }
            let mut title = [0u16; 301];
            let length = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            let title = String::from_utf16_lossy(&title[..length as usize]);
            Some(Window {
                key: format!("{pid}:{hwnd:p}:{title}"),
                title,
                text: None,
                right: bounds.right,
                center,
            })
        } else {
            None
        };
        let [left, top, width, height] = if watching {
            [0, 0, bounds.right.checked_sub(bounds.left)?, bounds.bottom.checked_sub(bounds.top)?]
        } else {
            display
        };
        if width <= 0 || height <= 0 || width.checked_mul(height)? > 40_000_000 {
            return None;
        }
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let pixels = (|| {
            if dc.is_null() || bitmap.is_null() {
                return None;
            }
            let old = SelectObject(dc, bitmap);
            if old.is_null() {
                return None;
            }
            let ok = if cancelled.load(Ordering::Acquire) {
                false
            } else if window.is_some() {
                PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT) != 0 && GetForegroundWindow() == hwnd
            } else {
                BitBlt(dc, 0, 0, width, height, screen, left, top, SRCCOPY) != 0
            };
            SelectObject(dc, old);
            if !ok {
                return None;
            }
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            if GetDIBits(
                dc,
                bitmap,
                0,
                height as u32,
                pixels.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            ) != height
            {
                return None;
            }
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
                pixel[3] = 255;
            }
            Some(pixels)
        })();
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        ReleaseDC(null_mut(), screen);
        Frame::new(width as u32, height as u32, pixels?, window)
    }
}
