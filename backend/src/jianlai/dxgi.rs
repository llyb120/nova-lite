//! Win7-native capture compatibility layer replacing DXGI Desktop Duplication (Win8+ only).
//! Keeps the exact interface expected by `jianlai.rs` (`GrabOutcome`, `try_grab_with_meta`,
//! `seed_cache`, `dirty_rects_tile_estimate`, `bgra_row_to_rgba`) with ZERO `windows` /
//! `windows-core` / `combase.dll` dependencies, cleanly routing capture to `win32_capture` GDI `BitBlt`.

use image::RgbaImage;
use std::sync::Arc;

/// Outcome struct preserved for API parity with `jianlai.rs` settle/capture pipeline.
#[allow(dead_code)]
pub(super) struct GrabOutcome {
    pub image: Arc<RgbaImage>,
    pub fresh: bool,
    pub dirty_rects: Option<Vec<(i32, i32, i32, i32)>>,
}

#[allow(dead_code)]
pub(super) fn bgra_row_to_rgba(src: &[u8], dst: &mut [u8]) {
    crate::win32_capture::bgra_row_to_rgba(src, dst);
}

/// Estimates how many 32×32 tiles are covered by dirty rects outside `exclude`.
pub(super) fn dirty_rects_tile_estimate(
    dirty_rects: &[(i32, i32, i32, i32)],
    width: u32,
    height: u32,
    exclude: Option<crate::visual_guard::PixelRect>,
) -> usize {
    if width == 0 || height == 0 || dirty_rects.is_empty() {
        return 0;
    }
    let cols = width.div_ceil(32) as usize;
    let rows = height.div_ceil(32) as usize;
    let mut touched = vec![false; cols * rows];
    let mut count = 0usize;
    for &(l, t, r, b) in dirty_rects {
        let x0 = l.clamp(0, width as i32) as u32;
        let y0 = t.clamp(0, height as i32) as u32;
        let x1 = r.clamp(0, width as i32) as u32;
        let y1 = b.clamp(0, height as i32) as u32;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        if let Some(ex) = exclude {
            if x0 >= ex.left && x1 <= ex.right && y0 >= ex.top && y1 <= ex.bottom {
                continue;
            }
        }
        let tc0 = (x0 / 32) as usize;
        let tc1 = ((x1 - 1) / 32) as usize;
        let tr0 = (y0 / 32) as usize;
        let tr1 = ((y1 - 1) / 32) as usize;
        for tr in tr0..=tr1.min(rows - 1) {
            for tc in tc0..=tc1.min(cols - 1) {
                let idx = tr * cols + tc;
                if !touched[idx] {
                    touched[idx] = true;
                    count += 1;
                }
            }
        }
    }
    count
}

/// Win7 SP1 does not support DXGI Desktop Duplication (`IDXGIOutput1::DuplicateOutput` is Win8+).
/// Returns `Ok(None)` immediately with zero overhead so `jianlai.rs` uses fast GDI `BitBlt` + CPU tile diff.
pub(super) fn try_grab_with_meta(
    _x: i32,
    _y: i32,
    _width: u32,
    _height: u32,
) -> Result<Option<GrabOutcome>, String> {
    Ok(None)
}

pub(super) fn seed_cache(_x: i32, _y: i32, _width: u32, _height: u32, _image: &Arc<RgbaImage>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_rect_tile_estimate_respects_excluded_overlay_and_bounds() {
        let ex = crate::visual_guard::PixelRect {
            left: 1700,
            top: 1030,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            dirty_rects_tile_estimate(&[(1750, 1040, 1850, 1075)], 1920, 1080, Some(ex)),
            0
        );
        assert_eq!(
            dirty_rects_tile_estimate(&[(10, 10, 40, 40)], 1920, 1080, Some(ex)),
            4
        );
        assert_eq!(
            dirty_rects_tile_estimate(&[(10, 10, 20, 20), (12, 12, 24, 24)], 1920, 1080, None),
            1
        );
    }

    #[test]
    fn try_grab_returns_none_for_gdi_fallback() {
        assert!(try_grab_with_meta(0, 0, 1920, 1080).unwrap().is_none());
    }
}
