//! Window pixel capture (`Windows.Graphics.Capture` primary + `PrintWindow`/`BitBlt` GDI fallback)
//! and CPU `WinRT OCR` line extraction (`zh-Hans-CN` preferred, user-profile fallback).

use std::cell::RefCell;
use std::sync::mpsc;
use std::time::Duration;
use windows::core::{factory, IInspectable, Interface, HSTRING};
use windows::Foundation::TypedEventHandler;
use windows::Globalization::Language;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::Rect;

const WGC_FRAME_TIMEOUT_MS: u64 = 450;

pub(crate) struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    #[allow(dead_code)]
    pub used_wgc: bool,
}

pub(crate) struct OcrLineBox {
    pub text: String,
    pub rect_in_roi: Rect,
}

struct GdiCaptureGuard {
    screen_dc: HDC,
    mem_dc: HDC,
    old_obj: HGDIOBJ,
    bmp: HBITMAP,
}

impl Drop for GdiCaptureGuard {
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
                ReleaseDC(HWND::default(), self.screen_dc);
            }
        }
    }
}

pub(crate) fn capture_window_bgra(hwnd_raw: u64) -> Result<CapturedFrame, WpError> {
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return Err(WpError::new(
                ErrorCode::WindowNotFound,
                format!("hwnd 0x{hwnd_raw:X} is not a valid window"),
            ));
        }
    }
    if let Ok(frame) = try_capture_wgc(hwnd) {
        return Ok(frame);
    }
    capture_window_gdi(hwnd)
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let try_driver =
        |driver: D3D_DRIVER_TYPE| -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
            let mut dev = None;
            let mut ctx = None;
            unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
                .map_err(|e| format!("D3D11CreateDevice({driver:?}) failed: {e:?}"))?;
            }
            match (dev, ctx) {
                (Some(d), Some(c)) => Ok((d, c)),
                _ => Err("D3D11CreateDevice returned null device/context".into()),
            }
        };
    try_driver(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| try_driver(D3D_DRIVER_TYPE_WARP))
}

struct CachedWgcDevice {
    d3d_dev: ID3D11Device,
    d3d_ctx: ID3D11DeviceContext,
    winrt_dev: IDirect3DDevice,
    staging: Option<(u32, u32, u32, ID3D11Texture2D)>,
}

thread_local! {
    static CACHED_WGC_DEVICE: RefCell<Option<CachedWgcDevice>> = const { RefCell::new(None) };
    static CACHED_OCR_ENGINE: RefCell<Option<OcrEngine>> = const { RefCell::new(None) };
}

/// Release thread-local D3D11/WinRT capture and OCR caches strictly before `CoUninitialize()`.
pub(crate) fn clear_thread_caches() {
    let _ = CACHED_WGC_DEVICE.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
    let _ = CACHED_OCR_ENGINE.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
}

fn create_wgc_device() -> Result<CachedWgcDevice, String> {
    let (d3d_dev, d3d_ctx) = create_d3d11_device()?;
    let dxgi_dev: IDXGIDevice = d3d_dev
        .cast()
        .map_err(|e| format!("cast IDXGIDevice failed: {e:?}"))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev) }
        .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e:?}"))?;
    let winrt_dev: IDirect3DDevice = inspectable
        .cast()
        .map_err(|e| format!("cast IDirect3DDevice failed: {e:?}"))?;
    Ok(CachedWgcDevice {
        d3d_dev,
        d3d_ctx,
        winrt_dev,
        staging: None,
    })
}

fn try_capture_wgc(hwnd: HWND) -> Result<CapturedFrame, String> {
    // Try once with the thread-local cached D3D11/WinRT device; on device failure
    // (e.g. DXGI_ERROR_DEVICE_REMOVED / GPU reset), drop cache, recreate once, and retry.
    match try_capture_wgc_with_cache(hwnd, false) {
        Ok(frame) => Ok(frame),
        Err(_first_err) => {
            CACHED_WGC_DEVICE.with(|cell| {
                *cell.borrow_mut() = None;
            });
            try_capture_wgc_with_cache(hwnd, true)
        }
    }
}

fn try_capture_wgc_with_cache(hwnd: HWND, _is_retry: bool) -> Result<CapturedFrame, String> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| format!("IGraphicsCaptureItemInterop factory failed: {e:?}"))?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
        .map_err(|e| format!("CreateForWindow failed: {e:?}"))?;
    let size = item
        .Size()
        .map_err(|e| format!("item.Size failed: {e:?}"))?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err("WGC item has zero size".into());
    }

    CACHED_WGC_DEVICE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(create_wgc_device()?);
        }
        let cached = slot.as_mut().expect("cached WGC device");

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &cached.winrt_dev,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            size,
        )
        .map_err(|e| format!("CreateFreeThreaded failed: {e:?}"))?;
        let session: GraphicsCaptureSession = pool
            .CreateCaptureSession(&item)
            .map_err(|e| format!("CreateCaptureSession failed: {e:?}"))?;

        let (tx, rx) = mpsc::sync_channel::<Direct3D11CaptureFrame>(1);
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |sender, _| {
                if let Some(p) = sender.as_ref() {
                    if let Ok(frame) = p.TryGetNextFrame() {
                        let _ = tx.try_send(frame);
                    }
                }
                Ok(())
            });
        let token = pool
            .FrameArrived(&handler)
            .map_err(|e| format!("FrameArrived subscribe failed: {e:?}"))?;
        session
            .StartCapture()
            .map_err(|e| format!("StartCapture failed: {e:?}"))?;

        let frame_res = rx.recv_timeout(Duration::from_millis(WGC_FRAME_TIMEOUT_MS));
        let _ = pool.RemoveFrameArrived(token);
        let _ = session.Close();
        let _ = pool.Close();
        let frame = frame_res.map_err(|e| format!("WGC frame timeout: {e:?}"))?;

        let surface = frame
            .Surface()
            .map_err(|e| format!("frame.Surface failed: {e:?}"))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| format!("cast IDirect3DDxgiInterfaceAccess failed: {e:?}"))?;
        let tex: ID3D11Texture2D = unsafe { access.GetInterface() }
            .map_err(|e| format!("GetInterface<ID3D11Texture2D> failed: {e:?}"))?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        if desc.Width == 0 || desc.Height == 0 {
            return Err("WGC texture has zero dimensions".into());
        }

        let fmt_u32 = desc.Format.0 as u32;
        let reuse_ok = cached
            .staging
            .as_ref()
            .is_some_and(|(w, h, f, _)| *w == desc.Width && *h == desc.Height && *f == fmt_u32);
        if !reuse_ok {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging_new: Option<ID3D11Texture2D> = None;
            unsafe {
                cached
                    .d3d_dev
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging_new))
                    .map_err(|e| format!("CreateTexture2D staging failed: {e:?}"))?;
            }
            let st = staging_new.ok_or_else(|| "staging texture was null".to_string())?;
            cached.staging = Some((desc.Width, desc.Height, fmt_u32, st));
        }
        let staging = &cached.staging.as_ref().expect("staging texture").3;

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let row_bytes = (desc.Width as usize) * 4;
        let mut bgra = vec![0u8; row_bytes.saturating_mul(desc.Height as usize)];

        unsafe {
            cached.d3d_ctx.CopyResource(staging, &tex);
            cached
                .d3d_ctx
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("D3D11 Map failed: {e:?}"))?;
            let pitch = mapped.RowPitch as usize;
            let src_base = mapped.pData as *const u8;
            if src_base.is_null() || pitch < row_bytes {
                cached.d3d_ctx.Unmap(staging, 0);
                return Err("D3D11 mapped staging surface invalid".into());
            }
            for y in 0..desc.Height as usize {
                let src_row = std::slice::from_raw_parts(src_base.add(y * pitch), row_bytes);
                let dst_off = y * row_bytes;
                bgra[dst_off..dst_off + row_bytes].copy_from_slice(src_row);
            }
            cached.d3d_ctx.Unmap(staging, 0);
        }

        if bgra.is_empty() || !bgra.chunks_exact(4).any(|px| px[3] != 0) {
            return Err("WGC readback produced empty or all-zero alpha buffer".into());
        }
        Ok(CapturedFrame {
            width: desc.Width,
            height: desc.Height,
            bgra,
            used_wgc: true,
        })
    })
}

fn capture_window_gdi(hwnd: HWND) -> Result<CapturedFrame, WpError> {
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).map_err(|e| {
            WpError::new(
                ErrorCode::WindowNotFound,
                format!(
                    "GetWindowRect failed for hwnd 0x{:X}: {e:?}",
                    hwnd.0 as usize
                ),
            )
        })?;
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        if width < 2 || height < 2 {
            return Err(WpError::new(
                ErrorCode::ZeroBounds,
                format!("window has degenerate bounds {width}x{height}"),
            ));
        }

        let screen_dc = GetDC(HWND::default());
        if screen_dc.0.is_null() {
            return Err(WpError::new(
                ErrorCode::InternalError,
                "GetDC(screen) returned null",
            ));
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.0.is_null() {
            ReleaseDC(HWND::default(), screen_dc);
            return Err(WpError::new(
                ErrorCode::InternalError,
                "CreateCompatibleDC failed",
            ));
        }

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).map_err(
            |e| {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(HWND::default(), screen_dc);
                WpError::new(
                    ErrorCode::InternalError,
                    format!("CreateDIBSection failed: {e:?}"),
                )
            },
        )?;
        let old_obj = SelectObject(mem_dc, HGDIOBJ(bmp.0));
        let _guard = GdiCaptureGuard {
            screen_dc,
            mem_dc,
            old_obj,
            bmp,
        };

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
            .map_err(|e| WpError::new(ErrorCode::InternalError, format!("BitBlt failed: {e:?}")))?;
        }
        if bits_ptr.is_null() {
            return Err(WpError::new(
                ErrorCode::InternalError,
                "DIB bits pointer was null",
            ));
        }
        let byte_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        let mut bgra = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len).to_vec();
        if !bgra.chunks_exact(4).any(|px| px[3] != 0) {
            for px in bgra.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        Ok(CapturedFrame {
            width,
            height,
            bgra,
            used_wgc: false,
        })
    }
}

fn create_ocr_engine() -> Result<OcrEngine, WpError> {
    CACHED_OCR_ENGINE.with(|cell| {
        if let Some(eng) = cell.borrow().as_ref() {
            return Ok(eng.clone());
        }
        let eng = if let Ok(lang) = Language::CreateLanguage(&HSTRING::from("zh-Hans-CN")) {
            OcrEngine::TryCreateFromLanguage(&lang).or_else(|_| {
                OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
                    WpError::new(
                        ErrorCode::InternalError,
                        format!("WinRT OcrEngine initialization failed: {e:?}"),
                    )
                })
            })
        } else {
            OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("WinRT OcrEngine initialization failed: {e:?}"),
                )
            })
        }?;
        *cell.borrow_mut() = Some(eng.clone());
        Ok(eng)
    })
}

pub(crate) fn run_winrt_ocr(
    bgra: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<OcrLineBox>, WpError> {
    let needed = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || bgra.len() < needed {
        return Err(WpError::new(
            ErrorCode::ZeroBounds,
            format!("invalid OCR buffer {width}x{height} len={}", bgra.len()),
        ));
    }

    let writer = DataWriter::new().map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("DataWriter::new failed: {e:?}"),
        )
    })?;
    writer.WriteBytes(&bgra[..needed]).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("DataWriter::WriteBytes failed: {e:?}"),
        )
    })?;
    let buffer = writer.DetachBuffer().map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("DataWriter::DetachBuffer failed: {e:?}"),
        )
    })?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SoftwareBitmap::CreateCopyWithAlphaFromBuffer failed: {e:?}"),
        )
    })?;

    let engine = create_ocr_engine()?;
    let ocr_res = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("RecognizeAsync failed: {e:?}"),
            )
        })?
        .get()
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("RecognizeAsync::get failed: {e:?}"),
            )
        })?;
    let lines = ocr_res.Lines().map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("OcrResult::Lines failed: {e:?}"),
        )
    })?;

    let max_w = width as i32;
    let max_h = height as i32;
    let count = lines.Size().unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);

    for i in 0..count {
        let Ok(line) = lines.GetAt(i) else { continue };
        let Ok(raw_text) = line.Text() else { continue };
        let text = raw_text.to_string().trim().to_string();
        if text.is_empty() {
            continue;
        }
        let Ok(words) = line.Words() else { continue };
        let wcount = words.Size().unwrap_or(0);
        let mut word_boxes: Vec<(String, Rect)> = Vec::with_capacity(wcount as usize);
        for j in 0..wcount {
            if let Ok(word) = words.GetAt(j) {
                let wtxt = word
                    .Text()
                    .map(|s| s.to_string().trim().to_string())
                    .unwrap_or_default();
                if let Ok(r) = word.BoundingRect() {
                    word_boxes.push((
                        wtxt,
                        Rect {
                            left: r.X.floor() as i32,
                            top: r.Y.floor() as i32,
                            right: (r.X + r.Width).ceil() as i32,
                            bottom: (r.Y + r.Height).ceil() as i32,
                        },
                    ));
                }
            }
        }
        out.extend(split_ocr_words(&word_boxes, &text, max_w, max_h));
    }
    Ok(out)
}

/// Split an OCR line into separate horizontal segments when adjacent words are
/// separated by a wide gap (for example two side-by-side buttons on one row).
pub(crate) fn split_ocr_words(
    words: &[(String, Rect)],
    fallback_text: &str,
    max_w: i32,
    max_h: i32,
) -> Vec<OcrLineBox> {
    let valid: Vec<&(String, Rect)> = words
        .iter()
        .filter(|(_, r)| r.right > r.left && r.bottom > r.top)
        .collect();
    if valid.is_empty() {
        return Vec::new();
    }
    let max_word_h = valid
        .iter()
        .map(|(_, r)| r.bottom - r.top)
        .max()
        .unwrap_or(0);
    let gap_threshold = ((max_word_h as f32) * 1.35).round().max(24.0) as i32;

    let mut segments: Vec<OcrLineBox> = Vec::new();
    let mut seg_words: Vec<String> = Vec::new();
    let mut cur = valid[0].1;
    if !valid[0].0.is_empty() {
        seg_words.push(valid[0].0.clone());
    }

    let push_seg = |segs: &mut Vec<OcrLineBox>, words_buf: &mut Vec<String>, r: Rect| {
        let left = r.left.clamp(0, max_w);
        let top = r.top.clamp(0, max_h);
        let right = r.right.clamp(0, max_w);
        let bottom = r.bottom.clamp(0, max_h);
        if right <= left || bottom <= top {
            words_buf.clear();
            return;
        }
        let joined = words_buf.join(" ");
        words_buf.clear();
        let text = if joined.is_empty() {
            fallback_text.to_string()
        } else {
            joined
        };
        segs.push(OcrLineBox {
            text,
            rect_in_roi: Rect {
                left,
                top,
                right,
                bottom,
            },
        });
    };

    for (wtxt, wr) in valid.into_iter().skip(1) {
        if wr.left - cur.right > gap_threshold {
            push_seg(&mut segments, &mut seg_words, cur);
            cur = *wr;
        } else {
            cur = Rect {
                left: cur.left.min(wr.left),
                top: cur.top.min(wr.top),
                right: cur.right.max(wr.right),
                bottom: cur.bottom.max(wr.bottom),
            };
        }
        if !wtxt.is_empty() {
            seg_words.push(wtxt.clone());
        }
    }
    push_seg(&mut segments, &mut seg_words, cur);
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_ocr_words_splits_wide_horizontal_gaps_and_keeps_phrases() {
        let words = vec![
            (
                "确".into(),
                Rect {
                    left: 246,
                    top: 371,
                    right: 278,
                    bottom: 410,
                },
            ),
            (
                "认".into(),
                Rect {
                    left: 282,
                    top: 371,
                    right: 314,
                    bottom: 410,
                },
            ),
            (
                "提".into(),
                Rect {
                    left: 318,
                    top: 371,
                    right: 350,
                    bottom: 410,
                },
            ),
            (
                "交".into(),
                Rect {
                    left: 354,
                    top: 371,
                    right: 386,
                    bottom: 410,
                },
            ),
            (
                "导".into(),
                Rect {
                    left: 540,
                    top: 371,
                    right: 572,
                    bottom: 410,
                },
            ),
            (
                "出".into(),
                Rect {
                    left: 576,
                    top: 371,
                    right: 608,
                    bottom: 410,
                },
            ),
        ];
        let segs = split_ocr_words(&words, "确 认 提 交 导 出", 1000, 800);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].text, "确 认 提 交");
        assert_eq!(segs[0].rect_in_roi.right, 386);
        assert_eq!(segs[1].text, "导 出");
        assert_eq!(segs[1].rect_in_roi.left, 540);
    }
}
