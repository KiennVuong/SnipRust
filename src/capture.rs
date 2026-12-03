use image::RgbaImage;
use std::time::Duration;
use windows_sys::Win32::Foundation::{GetLastError, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow,
};

#[derive(Clone)]
pub struct ScreenCapture {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub image: RgbaImage,
}

/// Enable Per-Monitor DPI Awareness V2 so GDI captures crisp physical pixels.
pub fn init_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Synchronously hide our HWND, wait briefly for DWM to remove it from screen,
/// capture the desktop, and IMMEDIATELY restore visibility so winit/eframe never stalls hidden.
pub fn capture_after_hiding(hwnd: Option<isize>) -> Result<ScreenCapture, String> {
    if let Some(h) = hwnd {
        unsafe {
            ShowWindow(h as HWND, SW_HIDE);
        }
        std::thread::sleep(Duration::from_millis(190));
    }

    let result = capture_virtual_screen();

    if let Some(h) = hwnd {
        unsafe {
            ShowWindow(h as HWND, SW_SHOW);
            SetForegroundWindow(h as HWND);
        }
    }

    result
}

/// Capture the entire Windows virtual desktop (all monitors) using GDI BitBlt.
/// ponytail: mixed-DPI multi-monitor overlay mapping assumes primary monitor scale;
/// upgrade path is querying per-monitor DPI via MonitorFromPoint + GetDpiForMonitor.
pub fn capture_virtual_screen() -> Result<ScreenCapture, String> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);

        if vw <= 0 || vh <= 0 {
            return Err("Không lấy được kích thước màn hình.".into());
        }

        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return Err("GetDC(NULL) thất bại.".into());
        }

        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return Err("CreateCompatibleDC thất bại.".into());
        }

        let bitmap = CreateCompatibleBitmap(screen_dc, vw, vh);
        if bitmap.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return Err("CreateCompatibleBitmap thất bại.".into());
        }

        let old_obj = SelectObject(mem_dc, bitmap);
        let ok = BitBlt(mem_dc, 0, 0, vw, vh, screen_dc, vx, vy, SRCCOPY);
        let bitblt_err = if ok == 0 { GetLastError() } else { 0 };
        // Win32 requirement: bitmap MUST be deselected from mem_dc before GetDIBits!
        SelectObject(mem_dc, old_obj);

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vw,
                biHeight: -vh, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed(); 1],
        };

        let pixel_count = (vw as usize) * (vh as usize);
        let mut buf = vec![0u8; pixel_count * 4];

        let scanlines = if ok != 0 {
            GetDIBits(
                mem_dc,
                bitmap,
                0,
                vh as u32,
                buf.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };

        DeleteObject(bitmap);
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);

        if ok == 0 {
            return Err(format!(
                "Chụp màn hình (BitBlt) thất bại (err={bitblt_err}, rect={vx},{vy},{vw}x{vh})."
            ));
        }
        if scanlines == 0 {
            return Err("Đọc pixel màn hình (GetDIBits) thất bại.".into());
        }

        // Convert BGRA (alpha=0) -> RGBA (alpha=255)
        bgra_to_opaque_rgba(&mut buf);

        let image = RgbaImage::from_raw(vw as u32, vh as u32, buf)
            .ok_or_else(|| "Không tạo được buffer ảnh RGBA.".to_string())?;

        Ok(ScreenCapture {
            x: vx,
            y: vy,
            width: vw as u32,
            height: vh as u32,
            image,
        })
    }
}

pub fn bgra_to_opaque_rgba(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_bgra_to_opaque_rgba() {
        let mut raw = vec![10, 20, 30, 0, 255, 128, 64, 0];
        bgra_to_opaque_rgba(&mut raw);
        assert_eq!(raw, vec![30, 20, 10, 255, 64, 128, 255, 255]);
    }
}
