//! Pure-Rust Phase 3 visual fallback contracts: one-use `capture_id` store,
//! 64-bit `dHash` + Hamming distance staleness check, 3-step visual circuit breaker,
//! NMS candidate deduplication, password-region collection, and OCR text redaction.
//!
//! Zero Win32/COM calls so every invariant is deterministically testable in `wp-core`.

use crate::error::{ErrorCode, WpError};
use crate::protocol::{FlatNode, Rect};
use crate::redact::{scrub_secrets, strip_invisible_chars};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Visual escalation ladder stage (`V1` text-only OCR -> `V2` cropped SoM -> `V4` raw ROI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualStage {
    #[default]
    V1Ocr,
    V2Som,
    V4Raw,
}

impl VisualStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1Ocr => "v1_ocr",
            Self::V2Som => "v2_som",
            Self::V4Raw => "v4_raw",
        }
    }

    pub fn is_image_stage(self) -> bool {
        matches!(self, Self::V2Som | Self::V4Raw)
    }
}

/// Single OCR or hybrid Set-of-Marks (`SoM`) candidate mark bound to a `capture_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualMark {
    pub id: String,
    pub text: String,
    pub rect: Rect,
    pub dhash: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

/// One-use visual capture record minted by `inspect_visual`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualCapture {
    pub capture_id: String,
    pub hwnd: u64,
    pub stage: VisualStage,
    pub roi_phys: Rect,
    pub roi_dhash: u64,
    pub dpi: u32,
    pub created_ms: u64,
    pub ttl_ms: u64,
    pub used: bool,
    pub marks: Vec<VisualMark>,
    /// Physical screen rectangles of password fields redacted during capture (`v2.0`).
    #[serde(default)]
    pub password_rects_phys: Vec<Rect>,
    /// Optional 16x16 grid of local tile `dHash` values (`256` entries) for relative clicks.
    #[serde(default)]
    pub roi_tile_dhashes: Vec<u64>,
}

/// Bounded one-use `capture_id` registry enforcing TTL, HWND binding, and `dHash` freshness.
#[derive(Debug, Clone)]
pub struct VisualCaptureStore {
    next_seq: u64,
    max_captures: usize,
    default_ttl_ms: u64,
    max_dhash_distance: u32,
    captures: Vec<VisualCapture>,
}

impl Default for VisualCaptureStore {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualCaptureStore {
    pub fn new() -> Self {
        Self::with_limits(16, 5000, 4)
    }

    pub fn with_limits(max_captures: usize, default_ttl_ms: u64, max_dhash_distance: u32) -> Self {
        Self {
            next_seq: 0,
            max_captures: max_captures.max(1),
            default_ttl_ms: default_ttl_ms.max(250),
            max_dhash_distance,
            captures: Vec::new(),
        }
    }

    pub fn max_dhash_distance(&self) -> u32 {
        self.max_dhash_distance
    }

    pub fn live_count(&self) -> usize {
        self.captures.iter().filter(|c| !c.used).count()
    }

    /// Returns `true` if `capture_id` is still present and unconsumed in the store.
    pub fn contains_capture(&self, capture_id: &str) -> bool {
        self.captures
            .iter()
            .any(|c| c.capture_id == capture_id && !c.used)
    }

    /// Mint a monotonic non-recycled `capture_id` and store its marks.
    #[allow(clippy::too_many_arguments)]
    pub fn mint_capture(
        &mut self,
        hwnd: u64,
        stage: VisualStage,
        roi_phys: Rect,
        roi_dhash: u64,
        dpi: u32,
        now_ms: u64,
        marks: Vec<VisualMark>,
    ) -> VisualCapture {
        self.mint_capture_with_meta(
            hwnd,
            stage,
            roi_phys,
            roi_dhash,
            dpi,
            now_ms,
            marks,
            Vec::new(),
            Vec::new(),
        )
    }

    /// Mint a `capture_id` including redacted password rects and optional `16x16` tile `dHash` grid.
    #[allow(clippy::too_many_arguments)]
    pub fn mint_capture_with_meta(
        &mut self,
        hwnd: u64,
        stage: VisualStage,
        roi_phys: Rect,
        roi_dhash: u64,
        dpi: u32,
        now_ms: u64,
        mut marks: Vec<VisualMark>,
        password_rects_phys: Vec<Rect>,
        roi_tile_dhashes: Vec<u64>,
    ) -> VisualCapture {
        redact_visual_marks(&mut marks);
        self.next_seq = self.next_seq.saturating_add(1);
        let capture_id = format!("cap_{}_{:x}", self.next_seq, hwnd);
        let cap = VisualCapture {
            capture_id,
            hwnd,
            stage,
            roi_phys,
            roi_dhash,
            dpi,
            created_ms: now_ms,
            ttl_ms: self.default_ttl_ms,
            used: false,
            marks,
            password_rects_phys,
            roi_tile_dhashes,
        };
        if self.captures.len() >= self.max_captures {
            self.captures.remove(0);
        }
        self.captures.push(cap.clone());
        cap
    }

    /// Validate a capture-bound normalized relative point `(0.0..=1.0)` on `V2Som`/`V4Raw`,
    /// rejecting `V1Ocr`, out-of-range coordinates, stale/consumed captures, and any overlap
    /// with redacted password boxes (`v2.0`). Returns `(capture, patch_rect, expected_dhash)`.
    pub fn resolve_relative_point(
        &self,
        capture_id: &str,
        x_norm: f32,
        y_norm: f32,
        patch_px: Option<u32>,
        expected_hwnd: Option<u64>,
        now_ms: u64,
    ) -> Result<(&VisualCapture, Rect, u64), WpError> {
        let (cap, patch, _dhash_rect, expected_dhash) = self.resolve_relative_point_with_tile(
            capture_id,
            x_norm,
            y_norm,
            patch_px,
            expected_hwnd,
            now_ms,
        )?;
        Ok((cap, patch, expected_dhash))
    }

    /// Validate a capture-bound normalized relative point and also return the exact rectangle
    /// (`16x16` tile or whole ROI fallback) that `expected_dhash` was computed over (`v2.0`).
    pub fn resolve_relative_point_with_tile(
        &self,
        capture_id: &str,
        x_norm: f32,
        y_norm: f32,
        patch_px: Option<u32>,
        expected_hwnd: Option<u64>,
        now_ms: u64,
    ) -> Result<(&VisualCapture, Rect, Rect, u64), WpError> {
        if !x_norm.is_finite()
            || !y_norm.is_finite()
            || !(0.0..=1.0).contains(&x_norm)
            || !(0.0..=1.0).contains(&y_norm)
        {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("relative point ({x_norm}, {y_norm}) must be within [0.0, 1.0]"),
            ));
        }
        let cap = self
            .captures
            .iter()
            .find(|c| c.capture_id == capture_id)
            .ok_or_else(|| {
                WpError::new(
                    ErrorCode::CaptureStale,
                    format!(
                        "capture_id '{capture_id}' not found or evicted; re-run inspect_visual"
                    ),
                )
            })?;
        if cap.stage == VisualStage::V1Ocr {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "capture-bound relative clicks are only permitted on v2_som or v4_raw captures",
            ));
        }
        if cap.used {
            return Err(WpError::new(
                ErrorCode::CaptureStale,
                format!("capture_id '{capture_id}' was already consumed (one-use rule)"),
            ));
        }
        let age = now_ms.saturating_sub(cap.created_ms);
        if age > cap.ttl_ms {
            return Err(WpError::new(
                ErrorCode::CaptureStale,
                format!(
                    "capture_id '{capture_id}' expired ({age}ms > {}ms TTL); re-run inspect_visual",
                    cap.ttl_ms
                ),
            ));
        }
        if let Some(hwnd) = expected_hwnd {
            if cap.hwnd != hwnd {
                return Err(WpError::new(
                    ErrorCode::CaptureStale,
                    format!(
                        "capture_id '{capture_id}' belongs to hwnd 0x{:X}, not 0x{hwnd:X}",
                        cap.hwnd
                    ),
                ));
            }
        }
        let w = cap.roi_phys.width().max(1);
        let h = cap.roi_phys.height().max(1);
        let cx = cap.roi_phys.left + ((x_norm as f64) * ((w - 1).max(0) as f64)).round() as i32;
        let cy = cap.roi_phys.top + ((y_norm as f64) * ((h - 1).max(0) as f64)).round() as i32;
        let half = (patch_px.unwrap_or(32).clamp(16, 96) / 2) as i32;
        let patch = Rect {
            left: (cx - half).max(cap.roi_phys.left),
            top: (cy - half).max(cap.roi_phys.top),
            right: (cx + half).min(cap.roi_phys.right),
            bottom: (cy + half).min(cap.roi_phys.bottom),
        };
        if cap.password_rects_phys.iter().any(|pr| {
            let point_in = cx >= pr.left && cx <= pr.right && cy >= pr.top && cy <= pr.bottom;
            let overlap = patch.left < pr.right
                && patch.right > pr.left
                && patch.top < pr.bottom
                && patch.bottom > pr.top;
            point_in || overlap
        }) {
            return Err(WpError::new(
                ErrorCode::PrivacyAppBlocked,
                "relative click rejected: target falls inside a redacted password field",
            ));
        }
        let (dhash_rect, expected_dhash) = if cap.roi_tile_dhashes.len() == 256 {
            let tx = ((x_norm * 15.0).round() as usize).min(15);
            let ty = ((y_norm * 15.0).round() as usize).min(15);
            (
                tile_rect_for_index(cap.roi_phys, tx, ty),
                cap.roi_tile_dhashes[ty * 16 + tx],
            )
        } else {
            (cap.roi_phys, cap.roi_dhash)
        };
        Ok((cap, patch, dhash_rect, expected_dhash))
    }

    /// Validate `capture_id` + `mark_id` against one-use, TTL, HWND, and `dHash` constraints.
    pub fn resolve_mark(
        &self,
        capture_id: &str,
        mark_id: &str,
        expected_hwnd: Option<u64>,
        now_ms: u64,
        current_mark_dhash: Option<u64>,
    ) -> Result<(&VisualCapture, &VisualMark), WpError> {
        let cap = self
            .captures
            .iter()
            .find(|c| c.capture_id == capture_id)
            .ok_or_else(|| {
                WpError::new(
                    ErrorCode::CaptureStale,
                    format!(
                        "capture_id '{capture_id}' not found or evicted; re-run inspect_visual"
                    ),
                )
            })?;

        if cap.used {
            return Err(WpError::new(
                ErrorCode::CaptureStale,
                format!("capture_id '{capture_id}' was already consumed (one-use rule)"),
            ));
        }

        let age = now_ms.saturating_sub(cap.created_ms);
        if age > cap.ttl_ms {
            return Err(WpError::new(
                ErrorCode::CaptureStale,
                format!(
                    "capture_id '{capture_id}' expired ({age}ms > {}ms TTL); re-run inspect_visual",
                    cap.ttl_ms
                ),
            ));
        }

        if let Some(hwnd) = expected_hwnd {
            if cap.hwnd != hwnd {
                return Err(WpError::new(
                    ErrorCode::CaptureStale,
                    format!(
                        "capture_id '{capture_id}' belongs to hwnd 0x{:X}, not 0x{hwnd:X}",
                        cap.hwnd
                    ),
                ));
            }
        }

        let mark = cap.marks.iter().find(|m| m.id == mark_id).ok_or_else(|| {
            WpError::new(
                ErrorCode::RefNotFound,
                format!("visual mark '{mark_id}' not found in capture '{capture_id}'"),
            )
        })?;

        if let Some(cur_hash) = current_mark_dhash {
            let dist = hamming_distance(mark.dhash, cur_hash);
            if dist > self.max_dhash_distance {
                return Err(WpError::new(
                    ErrorCode::CaptureStale,
                    format!(
                        "visual mark '{mark_id}' pixels mutated (dHash distance {dist} > {})",
                        self.max_dhash_distance
                    ),
                ));
            }
        }

        Ok((cap, mark))
    }

    /// Consume a one-use `capture_id` so subsequent actions cannot replay it.
    pub fn consume_capture(&mut self, capture_id: &str) -> Result<(), WpError> {
        let cap = self
            .captures
            .iter_mut()
            .find(|c| c.capture_id == capture_id)
            .ok_or_else(|| {
                WpError::new(
                    ErrorCode::CaptureStale,
                    format!("capture_id '{capture_id}' not found or evicted"),
                )
            })?;
        if cap.used {
            return Err(WpError::new(
                ErrorCode::CaptureStale,
                format!("capture_id '{capture_id}' already consumed"),
            ));
        }
        cap.used = true;
        Ok(())
    }

    pub fn invalidate_hwnd(&mut self, hwnd: u64) {
        for cap in &mut self.captures {
            if cap.hwnd == hwnd {
                cap.used = true;
            }
        }
    }

    pub fn invalidate_all(&mut self) {
        for cap in &mut self.captures {
            cap.used = true;
        }
    }
}

/// Anti-loop visual circuit breaker: blocks `V2Som`/`V4Raw` after `max_consecutive`
/// image-emitting calls on the same HWND without a verified `EffectWitness` change.
#[derive(Debug, Clone)]
pub struct VisualCircuitBreaker {
    max_consecutive_image_calls: u32,
    consecutive_by_hwnd: HashMap<u64, u32>,
    total_trips: u64,
}

impl Default for VisualCircuitBreaker {
    fn default() -> Self {
        Self::new(3)
    }
}

impl VisualCircuitBreaker {
    pub fn new(max_consecutive_image_calls: u32) -> Self {
        Self {
            max_consecutive_image_calls: max_consecutive_image_calls.max(1),
            consecutive_by_hwnd: HashMap::new(),
            total_trips: 0,
        }
    }

    pub fn consecutive_count(&self, hwnd: u64) -> u32 {
        self.consecutive_by_hwnd.get(&hwnd).copied().unwrap_or(0)
    }

    pub fn total_trips(&self) -> u64 {
        self.total_trips
    }

    pub fn check_allowed(&mut self, hwnd: u64, stage: VisualStage) -> Result<(), WpError> {
        if !stage.is_image_stage() {
            return Ok(());
        }
        let count = self.consecutive_count(hwnd);
        if count >= self.max_consecutive_image_calls {
            self.total_trips = self.total_trips.saturating_add(1);
            return Err(WpError::new(
                ErrorCode::VisualCircuitOpen,
                format!(
                    "visual circuit breaker open for hwnd 0x{hwnd:X}: {count} consecutive image calls without verified UI change; switch to COM/CDP/sys or request human takeover"
                ),
            ));
        }
        Ok(())
    }

    pub fn record_call(&mut self, hwnd: u64, stage: VisualStage) {
        if stage.is_image_stage() {
            let entry = self.consecutive_by_hwnd.entry(hwnd).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    pub fn record_verified_effect(&mut self, hwnd: u64) {
        self.consecutive_by_hwnd.remove(&hwnd);
    }

    pub fn reset_all(&mut self) {
        self.consecutive_by_hwnd.clear();
    }
}

/// Compute 64-bit `dHash` from an arbitrary 8-bit grayscale buffer by nearest-sampling to 9x8.
pub fn compute_dhash_from_luma(luma: &[u8], width: u32, height: u32) -> u64 {
    if width == 0 || height == 0 || luma.len() < (width as usize).saturating_mul(height as usize) {
        return 0;
    }

    let mut grid = [0u8; 9 * 8];
    for gy in 0..8u32 {
        let sy = ((gy as u64 * height as u64) / 8).min(height as u64 - 1) as usize;
        for gx in 0..9u32 {
            let sx = ((gx as u64 * width as u64) / 9).min(width as u64 - 1) as usize;
            grid[(gy * 9 + gx) as usize] = luma[sy * width as usize + sx];
        }
    }

    let mut hash = 0u64;
    let mut bit = 0u32;
    for gy in 0..8usize {
        for gx in 0..8usize {
            let left = grid[gy * 9 + gx];
            let right = grid[gy * 9 + gx + 1];
            if left > right {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

/// Compute 64-bit `dHash` directly on a cropped region of an `width x height` BGRA8 buffer.
pub fn compute_dhash_from_bgra(bgra: &[u8], width: u32, height: u32, roi: Option<Rect>) -> u64 {
    if width == 0
        || height == 0
        || bgra.len()
            < (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(4)
    {
        return 0;
    }

    let (rx0, ry0, rx1, ry1) = match roi {
        Some(r) => {
            let x0 = r.left.clamp(0, width as i32) as u32;
            let y0 = r.top.clamp(0, height as i32) as u32;
            let x1 = r.right.clamp(0, width as i32) as u32;
            let y1 = r.bottom.clamp(0, height as i32) as u32;
            if x1 <= x0 || y1 <= y0 {
                return 0;
            }
            (x0, y0, x1, y1)
        }
        None => (0, 0, width, height),
    };

    let rw = rx1 - rx0;
    let rh = ry1 - ry0;
    let mut grid = [0u8; 9 * 8];
    for gy in 0..8u32 {
        let sy = ry0 + ((gy as u64 * rh as u64) / 8).min(rh as u64 - 1) as u32;
        for gx in 0..9u32 {
            let sx = rx0 + ((gx as u64 * rw as u64) / 9).min(rw as u64 - 1) as u32;
            let idx = ((sy as usize) * (width as usize) + (sx as usize)) * 4;
            let b = bgra[idx] as u32;
            let g = bgra[idx + 1] as u32;
            let r = bgra[idx + 2] as u32;
            let luma = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
            grid[(gy * 9 + gx) as usize] = luma;
        }
    }

    let mut hash = 0u64;
    let mut bit = 0u32;
    for gy in 0..8usize {
        for gx in 0..8usize {
            if grid[gy * 9 + gx] > grid[gy * 9 + gx + 1] {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Map a `16x16` grid cell index `(tx, ty)` into a non-empty sub-rectangle of `roi` (`v2.0`).
pub fn tile_rect_for_index(roi: Rect, tx: usize, ty: usize) -> Rect {
    let w = roi.width().max(1) as i64;
    let h = roi.height().max(1) as i64;
    let ix = tx.min(15) as i64;
    let iy = ty.min(15) as i64;
    let x0 = roi.left as i64 + (ix * w) / 16;
    let y0 = roi.top as i64 + (iy * h) / 16;
    let max_r = (roi.right as i64).max(x0 + 1);
    let max_b = (roi.bottom as i64).max(y0 + 1);
    let x1 = (roi.left as i64 + ((ix + 1) * w) / 16)
        .max(x0 + 1)
        .min(max_r);
    let y1 = (roi.top as i64 + ((iy + 1) * h) / 16)
        .max(y0 + 1)
        .min(max_b);
    Rect {
        left: x0 as i32,
        top: y0 as i32,
        right: x1 as i32,
        bottom: y1 as i32,
    }
}

/// Compute a row-major `16x16` grid (`256` entries) of local tile `dHash` values from BGRA8 pixels.
/// Returns an empty `Vec` if the buffer is smaller than `16x16` or truncated.
pub fn compute_roi_tile_dhashes_bgra(bgra: &[u8], width: u32, height: u32) -> Vec<u64> {
    if width < 16
        || height < 16
        || bgra.len()
            < (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(4)
    {
        return Vec::new();
    }
    let bounds = Rect {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    };
    let mut out = Vec::with_capacity(256);
    for ty in 0..16usize {
        for tx in 0..16usize {
            let tile = tile_rect_for_index(bounds, tx, ty);
            out.push(compute_dhash_from_bgra(bgra, width, height, Some(tile)));
        }
    }
    out
}

/// Candidate box merged from UIA unnamed controls, WinRT OCR, or edge proposals for `SoM`.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateBox {
    pub rect: Rect,
    pub text: String,
    pub source: String,
    pub score: f32,
}

pub fn rect_iou(a: Rect, b: Rect) -> f32 {
    let inter_left = a.left.max(b.left);
    let inter_top = a.top.max(b.top);
    let inter_right = a.right.min(b.right);
    let inter_bottom = a.bottom.min(b.bottom);
    let inter_w = (inter_right - inter_left).max(0) as i64;
    let inter_h = (inter_bottom - inter_top).max(0) as i64;
    let inter_area = inter_w * inter_h;
    if inter_area <= 0 {
        return 0.0;
    }
    let union = a.area() + b.area() - inter_area;
    if union <= 0 {
        0.0
    } else {
        inter_area as f32 / union as f32
    }
}

/// Non-maximum suppression deduplication bounded to `max_marks` (default 25 for `SoM`).
pub fn nms_dedup(
    mut candidates: Vec<CandidateBox>,
    iou_thresh: f32,
    max_marks: usize,
) -> Vec<CandidateBox> {
    candidates.retain(|c| c.rect.width() > 1 && c.rect.height() > 1);
    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut kept: Vec<CandidateBox> = Vec::with_capacity(max_marks.min(candidates.len()));
    for cand in candidates {
        if kept.len() >= max_marks {
            break;
        }
        if kept
            .iter()
            .all(|k| rect_iou(k.rect, cand.rect) <= iou_thresh)
        {
            kept.push(cand);
        }
    }
    kept
}

/// Compute target dimensions preserving aspect ratio so `max(width, height) <= max_edge`.
pub fn resize_dims_max_edge(width: u32, height: u32, max_edge: u32) -> (u32, u32, f64) {
    if width == 0 || height == 0 || max_edge == 0 {
        return (width, height, 1.0);
    }
    let cur_max = width.max(height);
    if cur_max <= max_edge {
        return (width, height, 1.0);
    }
    let scale = max_edge as f64 / cur_max as f64;
    let nw = ((width as f64 * scale).round() as u32).max(1);
    let nh = ((height as f64 * scale).round() as u32).max(1);
    (nw, nh, scale)
}

/// Collect bounding rectangles of all password controls so capture black-boxes them pre-OCR.
pub fn collect_password_rects(nodes: &[FlatNode]) -> Vec<Rect> {
    nodes
        .iter()
        .filter(|n| n.is_password && n.rect.width() > 0 && n.rect.height() > 0)
        .map(|n| n.rect)
        .collect()
}

/// Scrub invisible Bidi/zero-width characters and secrets/cards from OCR/SoM mark labels.
pub fn redact_visual_marks(marks: &mut [VisualMark]) {
    for m in marks {
        m.text = scrub_secrets(&strip_invisible_chars(&m.text));
    }
}

/// Returns `true` when two rectangles overlap with positive area.
pub fn rects_intersect(a: Rect, b: Rect) -> bool {
    let inter_w = a.right.min(b.right) - a.left.max(b.left);
    let inter_h = a.bottom.min(b.bottom) - a.top.max(b.top);
    inter_w > 0 && inter_h > 0
}

/// Returns `true` if any edge of `actual` shifted beyond `tol_px` relative to `expected`.
pub fn win_rect_shifted(expected: Rect, actual: Rect, tol_px: i32) -> bool {
    let tol = tol_px.max(0) as u32;
    expected.left.abs_diff(actual.left) > tol
        || expected.top.abs_diff(actual.top) > tol
        || expected.right.abs_diff(actual.right) > tol
        || expected.bottom.abs_diff(actual.bottom) > tol
}

/// Map a physical screen rectangle relative to `origin` into capture-buffer pixels,
/// clamped to `[0..buf_w, 0..buf_h]`.
pub fn scale_rect_to_buffer(
    rect: Rect,
    origin: Rect,
    scale_x: f64,
    scale_y: f64,
    buf_w: u32,
    buf_h: u32,
) -> Rect {
    let sx = if scale_x.is_finite() && scale_x > 0.0 {
        scale_x
    } else {
        1.0
    };
    let sy = if scale_y.is_finite() && scale_y > 0.0 {
        scale_y
    } else {
        1.0
    };
    let max_w = buf_w.min(i32::MAX as u32) as f64;
    let max_h = buf_h.min(i32::MAX as u32) as f64;
    let left = (((rect.left - origin.left) as f64) * sx)
        .round()
        .clamp(0.0, max_w) as i32;
    let top = (((rect.top - origin.top) as f64) * sy)
        .round()
        .clamp(0.0, max_h) as i32;
    let right = (((rect.right - origin.left) as f64) * sx)
        .round()
        .clamp(0.0, max_w) as i32;
    let bottom = (((rect.bottom - origin.top) as f64) * sy)
        .round()
        .clamp(0.0, max_h) as i32;
    Rect {
        left,
        top,
        right: right.max(left),
        bottom: bottom.max(top),
    }
}

/// Map a capture/ROI buffer rectangle back into unscaled physical screen coordinates
/// relative to `origin`.
pub fn unscale_rect_from_buffer(buf_rect: Rect, origin: Rect, scale_x: f64, scale_y: f64) -> Rect {
    let sx = if scale_x.is_finite() && scale_x > 0.0 {
        scale_x
    } else {
        1.0
    };
    let sy = if scale_y.is_finite() && scale_y > 0.0 {
        scale_y
    } else {
        1.0
    };
    let left = origin.left + ((buf_rect.left as f64) / sx).round() as i32;
    let top = origin.top + ((buf_rect.top as f64) / sy).round() as i32;
    let right = origin.left + ((buf_rect.right as f64) / sx).round() as i32;
    let bottom = origin.top + ((buf_rect.bottom as f64) / sy).round() as i32;
    Rect {
        left,
        top,
        right: right.max(left),
        bottom: bottom.max(top),
    }
}
