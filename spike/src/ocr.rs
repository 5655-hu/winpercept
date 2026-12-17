//! GDI window capture (`PrintWindow` with `PW_RENDERFULLCONTENT`) + WinRT `OcrEngine`.

use std::time::Instant;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

pub struct OcrOutput {
    pub language_tag: String,
    pub width: u32,
    pub height: u32,
    pub capture_ms: f64,
    pub ocr_ms: f64,
    pub line_count: usize,
    pub full_text: String,
}

struct CaptureCleanup {
    hwnd: HWND,
    screen_dc: HDC,
    mem_dc: HDC,
    old_obj: HGDIOBJ,
    bmp: HBITMAP,
}

impl Drop for CaptureCleanup {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.0.is_null() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.bmp.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.0.is_null() {
                ReleaseDC(self.hwnd, self.screen_dc);
            }
        }
    }
}

fn capture_window_bgra(hwnd: HWND) -> Result<(u32, u32, Vec<u8>), String> {
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).map_err(|e| format!("GetWindowRect failed: {e:?}"))?;
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        if width == 0 || height == 0 {
            return Err("Window has zero area".into());
        }

        let screen_dc = GetDC(HWND::default());
        if screen_dc.0.is_null() {
            return Err("GetDC(screen) returned null".into());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.0.is_null() {
            ReleaseDC(HWND::default(), screen_dc);
            return Err("CreateCompatibleDC failed".into());
        }

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .map_err(|e| format!("CreateDIBSection failed: {e:?}"))?;
        let old_obj = SelectObject(mem_dc, HGDIOBJ(bmp.0));

        let _cleanup = CaptureCleanup {
            hwnd: HWND::default(),
            screen_dc,
            mem_dc,
            old_obj,
            bmp,
        };

        // PW_RENDERFULLCONTENT = 2 captures DirectComposition / hardware-accelerated surfaces.
        let ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(2)).as_bool();
        if !ok {
            BitBlt(
                mem_dc,
                0,
                0,
                width as i32,
                height as i32,
                screen_dc,
                rect.left,
                rect.top,
                SRCCOPY,
            )
            .map_err(|e| format!("BitBlt fallback failed: {e:?}"))?;
        }

        if bits_ptr.is_null() {
            return Err("DIB bits pointer was null".into());
        }
        let byte_len = (width as usize) * (height as usize) * 4;
        let slice = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
        Ok((width, height, slice.to_vec()))
    }
}

fn create_ocr_engine() -> Result<(OcrEngine, String), String> {
    if let Ok(lang) = Language::CreateLanguage(&HSTRING::from("zh-Hans-CN")) {
        if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
            return Ok((engine, "zh-Hans-CN".to_string()));
        }
    }
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| format!("TryCreateFromUserProfileLanguages failed: {e:?}"))?;
    let tag = engine
        .RecognizerLanguage()
        .and_then(|l| l.LanguageTag())
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "user-profile".to_string());
    Ok((engine, tag))
}

pub fn run_window_ocr(hwnd: HWND) -> Result<OcrOutput, String> {
    let t0 = Instant::now();
    let (width, height, bgra) = capture_window_bgra(hwnd)?;
    let capture_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let writer = DataWriter::new().map_err(|e| format!("DataWriter::new failed: {e:?}"))?;
    writer
        .WriteBytes(&bgra)
        .map_err(|e| format!("DataWriter::WriteBytes failed: {e:?}"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| format!("DataWriter::DetachBuffer failed: {e:?}"))?;

    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(|e| format!("SoftwareBitmap::CreateCopyWithAlphaFromBuffer failed: {e:?}"))?;

    let (engine, language_tag) = create_ocr_engine()?;
    let ocr_res = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("RecognizeAsync failed: {e:?}"))?
        .get()
        .map_err(|e| format!("RecognizeAsync::get failed: {e:?}"))?;

    let lines = ocr_res
        .Lines()
        .map_err(|e| format!("OcrResult::Lines failed: {e:?}"))?;
    let line_count = lines.Size().unwrap_or(0) as usize;
    let mut text_lines = Vec::with_capacity(line_count);
    for i in 0..line_count {
        if let Ok(line) = lines.GetAt(i as u32) {
            if let Ok(t) = line.Text() {
                text_lines.push(t.to_string());
            }
        }
    }
    let ocr_ms = t1.elapsed().as_secs_f64() * 1000.0;

    Ok(OcrOutput {
        language_tag,
        width,
        height,
        capture_ms,
        ocr_ms,
        line_count,
        full_text: text_lines.join(" | "),
    })
}
