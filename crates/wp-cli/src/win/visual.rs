//! Visual fallback capture (`V1Ocr`/`V2Som`/`V4Raw`) and `ExecuteVisualAction`
//! with bidirectional DPI scaling, L1+L3 password/secret black-boxing, 5-pt occlusion,
//! `dHash` staleness guard, and `EffectWitness` readback.

use crate::win::{capture, events::WatchCache, gates, som, ActionExecResult};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetWindowRect, IsWindow, WindowFromPoint, GA_ROOT,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::{
    ActionKind, EffectWitness, ExpectCondition, Rect, VisualActionRequest, VisualCaptureData,
    VisualCaptureRequest, WitnessConfidence,
};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};
use wp_core::takeover::ModifierTracker;
use wp_core::visual::{
    compute_dhash_from_bgra, compute_roi_tile_dhashes_bgra, hamming_distance, nms_dedup,
    rects_intersect, redact_visual_marks, resize_dims_max_edge, scale_rect_to_buffer,
    unscale_rect_from_buffer, win_rect_shifted, CandidateBox, VisualMark, VisualStage,
};

fn query_win_rect_dpi(hwnd_raw: u64) -> Result<(Rect, u32), WpError> {
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return Err(WpError::new(
                ErrorCode::WindowNotFound,
                format!("window 0x{hwnd_raw:X} does not exist"),
            ));
        }
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).map_err(|e| {
            WpError::new(
                ErrorCode::WindowNotFound,
                format!("GetWindowRect failed for 0x{hwnd_raw:X}: {e:?}"),
            )
        })?;
        let dpi = GetDpiForWindow(hwnd);
        Ok((
            Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            },
            if dpi == 0 { 96 } else { dpi },
        ))
    }
}

fn intersect_rect(a: Rect, b: Rect) -> Rect {
    let (left, top) = (a.left.max(b.left), a.top.max(b.top));
    Rect {
        left,
        top,
        right: a.right.min(b.right).max(left),
        bottom: a.bottom.min(b.bottom).max(top),
    }
}

fn overlaps_any(rect: Rect, blocked: &[Rect]) -> bool {
    blocked.iter().any(|p| rects_intersect(rect, *p))
}

fn build_ocr_marks(
    ocr_lines: &[capture::OcrLineBox],
    pw_rects: &[Rect],
    roi_bgra: &[u8],
    roi_w: u32,
    roi_h: u32,
    roi_phys: Rect,
    sx: f64,
    sy: f64,
) -> Vec<VisualMark> {
    let mut marks: Vec<VisualMark> = ocr_lines
        .iter()
        .filter(|l| !overlaps_any(l.rect_in_roi, pw_rects))
        .enumerate()
        .map(|(i, l)| VisualMark {
            id: format!("v{}", i + 1),
            text: l.text.clone(),
            rect: unscale_rect_from_buffer(l.rect_in_roi, roi_phys, sx, sy),
            dhash: compute_dhash_from_bgra(roi_bgra, roi_w, roi_h, Some(l.rect_in_roi)),
            source: Some("ocr".to_string()),
            confidence: Some(0.90),
        })
        .collect();
    redact_visual_marks(&mut marks);
    marks
}

fn restamp_pw_boxes(bgra: &mut [u8], w: u32, h: u32, pw_rects: &[Rect], img_scale: f64) {
    let origin = Rect::default();
    for pw in pw_rects {
        som::fill_black_box(
            bgra,
            w,
            h,
            scale_rect_to_buffer(*pw, origin, img_scale, img_scale, w, h),
        );
    }
}

pub(crate) fn capture_visual(req: &VisualCaptureRequest) -> Result<VisualCaptureData, WpError> {
    let start = Instant::now();
    let (uipi_ok, _, _, detail) = gates::check_window_gates(req.hwnd)?;
    if !uipi_ok {
        return Err(WpError::new(ErrorCode::UipiAccessDenied, detail));
    }

    let (win_rect, dpi) = query_win_rect_dpi(req.hwnd)?;
    let roi_phys = req
        .roi
        .map(|r| intersect_rect(r, win_rect))
        .unwrap_or(win_rect);
    if roi_phys.width() < 2 || roi_phys.height() < 2 {
        return Err(WpError::new(
            ErrorCode::ZeroBounds,
            "visual ROI has degenerate bounds",
        ));
    }

    let cap = capture::capture_window_bgra(req.hwnd)?;
    let sx = cap.width as f64 / win_rect.width().max(1) as f64;
    let sy = cap.height as f64 / win_rect.height().max(1) as f64;
    let roi_buf = scale_rect_to_buffer(roi_phys, win_rect, sx, sy, cap.width, cap.height);
    let (roi_w, roi_h, mut roi_bgra) = som::crop_bgra(&cap.bgra, cap.width, cap.height, roi_buf);
    if roi_w < 2 || roi_h < 2 {
        return Err(WpError::new(
            ErrorCode::ZeroBounds,
            format!("cropped ROI {roi_w}x{roi_h} is degenerate"),
        ));
    }

    let mut password_rects_phys = req.password_rects.clone();
    let mut local_pw_rects: Vec<Rect> = Vec::new();
    for p_rect in &req.password_rects {
        let pw_local = scale_rect_to_buffer(*p_rect, roi_phys, sx, sy, roi_w, roi_h);
        if pw_local.width() > 0 && pw_local.height() > 0 {
            som::fill_black_box(&mut roi_bgra, roi_w, roi_h, pw_local);
            local_pw_rects.push(pw_local);
        }
    }

    let stage = if req.stage.is_image_stage() && !req.caller_supports_vision {
        VisualStage::V1Ocr
    } else {
        req.stage
    };
    let ocr_lines = match capture::run_winrt_ocr(&roi_bgra, roi_w, roi_h) {
        Ok(lines) => lines,
        Err(e) if stage == VisualStage::V1Ocr => return Err(e),
        Err(_) => Vec::new(),
    };

    for line in &ocr_lines {
        let cleaned = strip_invisible_chars(&line.text);
        if scrub_secrets(&cleaned) != cleaned {
            som::fill_black_box(&mut roi_bgra, roi_w, roi_h, line.rect_in_roi);
            local_pw_rects.push(line.rect_in_roi);
            password_rects_phys.push(unscale_rect_from_buffer(line.rect_in_roi, roi_phys, sx, sy));
        }
    }

    let roi_dhash = compute_dhash_from_bgra(&roi_bgra, roi_w, roi_h, None);
    let roi_tile_dhashes = if stage.is_image_stage() {
        compute_roi_tile_dhashes_bgra(&roi_bgra, roi_w, roi_h)
    } else {
        Vec::new()
    };
    let (marks, image_b64, image_mime) = match stage {
        VisualStage::V1Ocr => (
            build_ocr_marks(
                &ocr_lines,
                &local_pw_rects,
                &roi_bgra,
                roi_w,
                roi_h,
                roi_phys,
                sx,
                sy,
            ),
            None,
            None,
        ),
        VisualStage::V2Som => {
            let mut cands: Vec<CandidateBox> = ocr_lines
                .iter()
                .filter(|l| !overlaps_any(l.rect_in_roi, &local_pw_rects))
                .map(|l| CandidateBox {
                    rect: l.rect_in_roi,
                    text: l.text.clone(),
                    source: "ocr".into(),
                    score: 0.90,
                })
                .collect();
            cands.extend(
                som::propose_cv_candidates(&roi_bgra, roi_w, roi_h)
                    .into_iter()
                    .filter(|cv| !overlaps_any(cv.rect, &local_pw_rects)),
            );
            if req.onnx_sidecar_enabled && !req.onnx_sidecar_pipe.trim().is_empty() {
                if let Ok(onnx_cands) = super::onnx::query_onnx_sidecar(
                    &req.onnx_sidecar_pipe,
                    &roi_bgra,
                    roi_w,
                    roi_h,
                    req.som_max_marks,
                    req.onnx_timeout_ms,
                ) {
                    cands.extend(
                        onnx_cands
                            .into_iter()
                            .filter(|oc| !overlaps_any(oc.rect, &local_pw_rects)),
                    );
                }
            }
            let kept = nms_dedup(cands, 0.60, req.som_max_marks);
            let mut marks: Vec<VisualMark> = kept
                .iter()
                .enumerate()
                .map(|(i, c)| VisualMark {
                    id: format!("v{}", i + 1),
                    text: c.text.clone(),
                    rect: unscale_rect_from_buffer(c.rect, roi_phys, sx, sy),
                    dhash: compute_dhash_from_bgra(&roi_bgra, roi_w, roi_h, Some(c.rect)),
                    source: Some(c.source.clone()),
                    confidence: Some(c.score),
                })
                .collect();
            redact_visual_marks(&mut marks);

            let (nw, nh, img_scale) = resize_dims_max_edge(roi_w, roi_h, req.som_max_edge);
            let mut out_bgra = som::resize_bgra_nearest(&roi_bgra, roi_w, roi_h, nw, nh);
            let overlay: Vec<(String, Rect)> = marks
                .iter()
                .zip(kept.iter())
                .map(|(m, c)| (m.id.clone(), c.rect))
                .collect();
            som::draw_som_overlay(&mut out_bgra, nw, nh, &overlay, img_scale);
            restamp_pw_boxes(&mut out_bgra, nw, nh, &local_pw_rects, img_scale);
            let b64 = som::encode_bgra_to_png_base64(&out_bgra, nw, nh)?;
            (marks, Some(b64), Some("image/png".to_string()))
        }
        VisualStage::V4Raw => {
            let marks = build_ocr_marks(
                &ocr_lines,
                &local_pw_rects,
                &roi_bgra,
                roi_w,
                roi_h,
                roi_phys,
                sx,
                sy,
            );
            let (nw, nh, img_scale) = resize_dims_max_edge(roi_w, roi_h, req.raw_max_edge);
            let mut out_bgra = som::resize_bgra_nearest(&roi_bgra, roi_w, roi_h, nw, nh);
            restamp_pw_boxes(&mut out_bgra, nw, nh, &local_pw_rects, img_scale);
            let b64 = som::encode_bgra_to_png_base64(&out_bgra, nw, nh)?;
            (marks, Some(b64), Some("image/png".to_string()))
        }
    };

    Ok(VisualCaptureData {
        hwnd: req.hwnd,
        stage,
        dpi,
        roi_phys,
        win_rect: Some(win_rect),
        roi_dhash,
        marks,
        password_rects_phys,
        roi_tile_dhashes,
        image_b64,
        image_mime,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

fn check_window_occlusion_5pt(hwnd_raw: u64, rect: Rect) -> Result<(), WpError> {
    let target_hwnd = HWND(hwnd_raw as usize as *mut _);
    let (w, h) = (rect.width().max(1), rect.height().max(1));
    let pts = [
        POINT {
            x: rect.left + w / 2,
            y: rect.top + h / 2,
        },
        POINT {
            x: rect.left + w / 4,
            y: rect.top + h / 4,
        },
        POINT {
            x: rect.left + (3 * w) / 4,
            y: rect.top + h / 4,
        },
        POINT {
            x: rect.left + w / 4,
            y: rect.top + (3 * h) / 4,
        },
        POINT {
            x: rect.left + (3 * w) / 4,
            y: rect.top + (3 * h) / 4,
        },
    ];
    unsafe {
        let target_root = GetAncestor(target_hwnd, GA_ROOT);
        let hits = pts
            .iter()
            .filter(|&&pt| {
                let hit_hwnd = WindowFromPoint(pt);
                let hit_root = GetAncestor(hit_hwnd, GA_ROOT);
                hit_hwnd == target_hwnd || (!target_root.0.is_null() && hit_root == target_root)
            })
            .count();
        if hits < 5 {
            return Err(WpError::new(
                ErrorCode::TargetOccluded,
                format!("visual 5-pt occlusion guard failed ({hits}/5 points match target window)"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn execute_visual_action(
    req: &VisualActionRequest,
    watch_cache: &mut WatchCache,
    takeover_flag: &AtomicBool,
    modifier_tracker: &ModifierTracker,
) -> Result<ActionExecResult, WpError> {
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted: user takeover active",
        ));
    }
    if matches!(
        req.expect,
        Some(
            ExpectCondition::ValueEquals { .. }
                | ExpectCondition::ValueChanged
                | ExpectCondition::ToggleState { .. }
                | ExpectCondition::NameContains { .. }
                | ExpectCondition::FocusGained
                | ExpectCondition::ControlEnabled { .. }
        )
    ) {
        return Err(WpError::new(
            ErrorCode::ActionUnsupported,
            "UIA-only expect condition unsupported on visual_act",
        ));
    }
    if req.rect.width() < 2 || req.rect.height() < 2 {
        return Err(WpError::new(
            ErrorCode::ZeroBounds,
            "visual mark has zero/degenerate bounds",
        ));
    }
    let (uipi_ok, _, _, gate_detail) = gates::check_window_gates(req.hwnd)?;
    if !uipi_ok {
        return Err(WpError::new(ErrorCode::UipiAccessDenied, gate_detail));
    }

    let (live_win_rect, _) = query_win_rect_dpi(req.hwnd)?;
    if req
        .expected_win_rect
        .is_some_and(|exp| win_rect_shifted(exp, live_win_rect, 2))
    {
        return Err(WpError::new(
            ErrorCode::CaptureStale,
            "window moved or resized since inspect_visual",
        ));
    }

    let pre_cap = capture::capture_window_bgra(req.hwnd)?;
    let sx = pre_cap.width as f64 / live_win_rect.width().max(1) as f64;
    let sy = pre_cap.height as f64 / live_win_rect.height().max(1) as f64;
    let dhash_target = req.dhash_rect.unwrap_or(req.rect);
    let buf_rect = scale_rect_to_buffer(
        dhash_target,
        live_win_rect,
        sx,
        sy,
        pre_cap.width,
        pre_cap.height,
    );
    let live_dhash =
        compute_dhash_from_bgra(&pre_cap.bgra, pre_cap.width, pre_cap.height, Some(buf_rect));
    let dist = hamming_distance(req.expected_dhash, live_dhash);
    if dist > req.max_dhash_distance {
        return Err(WpError::new(
            ErrorCode::CaptureStale,
            format!(
                "visual target mutated (dHash distance {dist} > {})",
                req.max_dhash_distance
            ),
        ));
    }
    check_window_occlusion_5pt(req.hwnd, req.rect)?;

    let _ = watch_cache.watch_window(req.hwnd);
    let events_cursor = watch_cache.latest_seq();
    let (cx, cy) = req.rect.center();
    let channel = match &req.action {
        ActionKind::Click | ActionKind::Toggle | ActionKind::Focus => {
            super::send_physical_click(cx, cy, false, takeover_flag)?;
            "visual_send_input_click".to_string()
        }
        ActionKind::DoubleClick => {
            super::send_physical_click(cx, cy, true, takeover_flag)?;
            "visual_send_input_double_click".to_string()
        }
        ActionKind::RightClick => {
            super::send_physical_mouse_button_click(
                cx,
                cy,
                wp_core::protocol::MouseButton::Right,
                false,
                takeover_flag,
            )?;
            "visual_send_input_right_click".to_string()
        }
        ActionKind::MiddleClick => {
            super::send_physical_mouse_button_click(
                cx,
                cy,
                wp_core::protocol::MouseButton::Middle,
                false,
                takeover_flag,
            )?;
            "visual_send_input_middle_click".to_string()
        }
        ActionKind::Scroll { dx, dy } => {
            super::send_physical_scroll(cx, cy, *dx, *dy, takeover_flag)?;
            "visual_send_input_scroll".to_string()
        }
        ActionKind::SetValue { text } => {
            super::send_physical_click(cx, cy, false, takeover_flag)?;
            super::send_ctrl_a_and_unicode(text, takeover_flag, modifier_tracker)?;
            "visual_send_input_unicode".to_string()
        }
        ActionKind::TypeText { text, clear_first } => {
            super::send_physical_click(cx, cy, false, takeover_flag)?;
            super::input::ensure_window_foreground(req.hwnd, true)?;
            super::input::send_unicode_text(text, *clear_first, takeover_flag, modifier_tracker)?;
            "visual_send_input_type_text".to_string()
        }
        ActionKind::Hotkey { hotkey } => {
            let parsed = wp_core::hotkey::parse_hotkey(hotkey)?;
            if parsed.is_kill_switch() {
                return Err(WpError::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "hotkey '{}' is reserved as the WinPercept kill-switch",
                        parsed.canonical
                    ),
                ));
            }
            super::send_physical_click(cx, cy, false, takeover_flag)?;
            super::input::ensure_window_foreground(req.hwnd, true)?;
            super::input::send_hotkey(&parsed, takeover_flag, modifier_tracker)?;
            "visual_send_input_hotkey".to_string()
        }
        ActionKind::Drag {
            points,
            button,
            step_ms,
            hold_ms,
            focus_first,
        } => {
            let _ = super::input::send_drag_path(
                req.hwnd,
                points,
                *button,
                *step_ms,
                *hold_ms,
                *focus_first,
                takeover_flag,
            )?;
            "visual_send_input_drag".to_string()
        }
    };

    let clamped_settle = req.settle_ms.unwrap_or(250).clamp(40, 2000);
    let settle = watch_cache.wait_for_settle(
        req.hwnd,
        events_cursor,
        40,
        clamped_settle,
        40,
        takeover_flag,
    );
    if settle.aborted_by_takeover {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "post-action settle aborted by takeover",
        ));
    }

    let dhash_changed = match capture::capture_window_bgra(req.hwnd) {
        Ok(post_cap) => {
            let post_win = query_win_rect_dpi(req.hwnd)
                .map(|(r, _)| r)
                .unwrap_or(live_win_rect);
            let psx = post_cap.width as f64 / post_win.width().max(1) as f64;
            let psy = post_cap.height as f64 / post_win.height().max(1) as f64;
            let pbuf = scale_rect_to_buffer(
                req.rect,
                post_win,
                psx,
                psy,
                post_cap.width,
                post_cap.height,
            );
            compute_dhash_from_bgra(&post_cap.bgra, post_cap.width, post_cap.height, Some(pbuf))
                != live_dhash
        }
        Err(_) => !settle.events.is_empty(),
    };
    let post_title = super::read_window_title(req.hwnd);

    let mut signals = Vec::new();
    if dhash_changed {
        signals.push("roi_dhash_changed".to_string());
    }
    if !settle.events.is_empty() {
        signals.push(format!("uia_events:{}", settle.events.len()));
    }

    let default_conf = if !settle.events.is_empty() {
        WitnessConfidence::Medium
    } else if dhash_changed {
        WitnessConfidence::LowVisualOnly
    } else {
        WitnessConfidence::None
    };
    let (verified, confidence, detail) = match &req.expect {
        None => (
            !signals.is_empty(),
            default_conf,
            format!(
                "visual pointer dispatched at ({cx},{cy}) [wgc={}]",
                pre_cap.used_wgc
            ),
        ),
        Some(ExpectCondition::AnyUiChange) if !signals.is_empty() => (
            true,
            default_conf,
            format!(
                "visual pointer dispatched at ({cx},{cy}) [wgc={}]",
                pre_cap.used_wgc
            ),
        ),
        Some(ExpectCondition::WindowTitleContains { substring })
            if post_title.contains(substring.as_str()) =>
        {
            (
                true,
                WitnessConfidence::High,
                format!(
                    "visual pointer dispatched at ({cx},{cy}) [wgc={}]; title matched",
                    pre_cap.used_wgc
                ),
            )
        }
        Some(_) => {
            signals.push("expect_unmet".to_string());
            (
                false,
                WitnessConfidence::None,
                format!("visual pointer dispatched at ({cx},{cy}) (expect_unmet)"),
            )
        }
    };

    Ok(ActionExecResult {
        channel,
        verified_by_readback: verified,
        detail,
        witness: EffectWitness {
            verified,
            confidence,
            signals,
            settle_elapsed_ms: settle.settle_elapsed_ms,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersect_rect_clamps_to_overlap_or_zero() {
        let a = Rect {
            left: 10,
            top: 20,
            right: 110,
            bottom: 120,
        };
        let b = Rect {
            left: 50,
            top: 0,
            right: 200,
            bottom: 80,
        };
        assert_eq!(
            intersect_rect(a, b),
            Rect {
                left: 50,
                top: 20,
                right: 110,
                bottom: 80
            }
        );
        assert_eq!(
            intersect_rect(
                a,
                Rect {
                    left: 200,
                    top: 200,
                    right: 300,
                    bottom: 300
                }
            )
            .width(),
            0
        );
    }

    #[test]
    fn build_ocr_marks_skips_password_overlap_and_scrubs_secrets() {
        let roi_phys = Rect {
            left: 100,
            top: 200,
            right: 400,
            bottom: 400,
        };
        let mut bgra = vec![240u8; 300 * 200 * 4];
        let pw_local = Rect {
            left: 10,
            top: 10,
            right: 90,
            bottom: 35,
        };
        som::fill_black_box(&mut bgra, 300, 200, pw_local);
        let lines = vec![
            capture::OcrLineBox {
                text: "secret_inside_pw".into(),
                rect_in_roi: Rect {
                    left: 12,
                    top: 12,
                    right: 80,
                    bottom: 30,
                },
            },
            capture::OcrLineBox {
                text: "token=abc123456789".into(),
                rect_in_roi: Rect {
                    left: 20,
                    top: 60,
                    right: 180,
                    bottom: 85,
                },
            },
        ];
        let marks = build_ocr_marks(&lines, &[pw_local], &bgra, 300, 200, roi_phys, 1.5, 1.5);
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].text, "token=[REDACTED:SECRET]");
        assert_eq!((marks[0].rect.left, marks[0].rect.top), (113, 240));
    }
}
