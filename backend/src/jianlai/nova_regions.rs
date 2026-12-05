//! Ignore visible Nova UI shell refreshes and the native taskbar clock, never foreign windows.
//! Win7-safe: uses dynamic DPI awareness (`DpiGuard`), treats `DWMWA_CLOAKED` errors as `cloaked = 0`,
//! and masks registered Nova UI shell PIDs (`crate::host::nova_ui_pids()`) without ever masking
//! user-controlled Supermium/Chrome browser windows.

use crate::visual_guard::Rect;

// Only the comparison copy is masked; screenshots and stale-target guards keep real pixels.
pub(super) fn comparison_pixels(
    image: &image::RgbaImage,
    regions: &[crate::visual_guard::PixelRect],
) -> image::RgbaImage {
    let mut pixels = image.clone();
    mask_in_place(&mut pixels, regions);
    pixels
}

pub(super) fn mask_in_place(
    pixels: &mut image::RgbaImage,
    regions: &[crate::visual_guard::PixelRect],
) {
    let (w, h) = pixels.dimensions();
    let raw: &mut [u8] = pixels.as_mut();
    for r in regions {
        for y in r.top.min(h)..r.bottom.min(h) {
            let start = (y as usize * w as usize + r.left.min(w) as usize) * 4;
            let end = (y as usize * w as usize + r.right.min(w) as usize) * 4;
            if start < end {
                raw[start..end].fill(0);
            }
        }
    }
}

/// Expand scaled exclusion regions outward by `ceil(1 / scale) + 1` pixels per axis
/// so masking AFTER a single `Triangle` resize never leaks animated self-UI edge bleed
/// into unchanged-frame comparisons.
pub(super) fn expand_scaled_regions(
    regions: &[crate::visual_guard::PixelRect],
    source_dims: (u32, u32),
    scaled_dims: (u32, u32),
) -> Vec<crate::visual_guard::PixelRect> {
    if regions.is_empty()
        || source_dims.0 == 0
        || source_dims.1 == 0
        || scaled_dims.0 == 0
        || scaled_dims.1 == 0
    {
        return Vec::new();
    }
    let scale_x = scaled_dims.0 as f64 / source_dims.0 as f64;
    let scale_y = scaled_dims.1 as f64 / source_dims.1 as f64;
    let pad_x = (1.0 / scale_x.min(1.0)).ceil() as u32 + 1;
    let pad_y = (1.0 / scale_y.min(1.0)).ceil() as u32 + 1;
    regions
        .iter()
        .filter_map(|r| {
            let left = r.left.saturating_sub(pad_x).min(scaled_dims.0);
            let top = r.top.saturating_sub(pad_y).min(scaled_dims.1);
            let right = r.right.saturating_add(pad_x).min(scaled_dims.0);
            let bottom = r.bottom.saturating_add(pad_y).min(scaled_dims.1);
            (left < right && top < bottom).then_some(crate::visual_guard::PixelRect {
                left,
                top,
                right,
                bottom,
            })
        })
        .collect()
}

#[cfg(any(windows, test))]
fn subtract(regions: Vec<Rect>, cover: Rect) -> Vec<Rect> {
    let mut visible = Vec::new();
    for r in regions {
        let (left, top, right, bottom) = (
            r.left.max(cover.left),
            r.top.max(cover.top),
            r.right.min(cover.right),
            r.bottom.min(cover.bottom),
        );
        if left >= right || top >= bottom {
            visible.push(r);
            continue;
        }
        visible.extend(
            [
                Rect { bottom: top, ..r },
                Rect { top: bottom, ..r },
                Rect {
                    top,
                    bottom,
                    right: left,
                    ..r
                },
                Rect {
                    top,
                    bottom,
                    left: right,
                    ..r
                },
            ]
            .into_iter()
            .filter(|r| r.left < r.right && r.top < r.bottom),
        );
    }
    visible
}

/// Keep only areas excluded both before and after capture. Changes on another screen
/// or a different enumeration order must not discard this screen's stable masks.
pub(super) fn stable(before: &[Rect], after: &[Rect]) -> Vec<Rect> {
    let mut regions = Vec::new();
    for a in before {
        for b in after {
            let r = Rect {
                left: a.left.max(b.left),
                top: a.top.max(b.top),
                right: a.right.min(b.right),
                bottom: a.bottom.min(b.bottom),
            };
            if r.left < r.right && r.top < r.bottom {
                regions.push(r);
            }
            if regions.len() > 1024 {
                return Vec::new();
            }
        }
    }
    regions.sort_unstable_by_key(|r| (r.left, r.top, r.right, r.bottom));
    regions.dedup();
    regions
}

#[cfg(not(windows))]
pub(super) fn visible() -> Vec<Rect> {
    Vec::new()
}

#[cfg(windows)]
pub(super) fn visible() -> Vec<Rect> {
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        UI::WindowsAndMessaging::*,
    };

    unsafe fn children(
        parent: HWND,
        bounds: Rect,
        above: &[Rect],
        shell_pid: u32,
        remaining: &mut usize,
    ) -> Option<Vec<Rect>> {
        let mut covers = above.to_vec();
        let mut ignored = Vec::new();
        let mut child = GetTopWindow(parent);
        while !child.is_null() && *remaining > 0 {
            *remaining -= 1;
            let next = GetWindow(child, GW_HWNDNEXT);
            if IsWindowVisible(child) != 0 {
                let mut r = RECT::default();
                let mut class = [0u16; 64];
                let len = GetClassNameW(child, class.as_mut_ptr(), class.len() as i32);
                let mut pid = 0;
                if GetWindowRect(child, &mut r) == 0
                    || len <= 0
                    || GetWindowThreadProcessId(child, &mut pid) == 0
                {
                    child = next;
                    continue;
                }
                let class = String::from_utf16_lossy(&class[..len as usize]);
                let rect = Rect {
                    left: r.left.max(bounds.left),
                    top: r.top.max(bounds.top),
                    right: r.right.min(bounds.right),
                    bottom: r.bottom.min(bounds.bottom),
                };
                if rect.left < rect.right && rect.top < rect.bottom {
                    if pid == shell_pid && class == "TrayClockWClass" {
                        let mut parts = vec![rect];
                        for cover in &covers {
                            parts = subtract(parts, *cover);
                            if parts.len() + ignored.len() > 1024 {
                                return None;
                            }
                            if parts.is_empty() {
                                break;
                            }
                        }
                        ignored.extend(parts);
                    } else if pid == shell_pid && class == "TrayNotifyWnd" {
                        // The native clock is nested here; never mask the whole notification area.
                        ignored.extend(children(child, rect, &covers, shell_pid, remaining)?);
                    }
                    covers.push(rect);
                }
            }
            child = next;
        }
        Some(ignored)
    }

    let _dpi = crate::win32_capture::DpiGuard::enter_physical();
    unsafe {
        let regions = (|| {
            let mut pid = 0u32;
            let taskbar_cls: Vec<u16> = "Shell_TrayWnd\0".encode_utf16().collect();
            let taskbar = FindWindowW(taskbar_cls.as_ptr(), std::ptr::null());
            let mut shell_pid = 0;
            if !taskbar.is_null() {
                GetWindowThreadProcessId(taskbar, &mut shell_pid);
            }
            // Include both the Rust backend PID and all registered Nova UI shell (Supermium `--app`) PIDs.
            let mut nova_pids = crate::host::nova_ui_pids();
            let own = std::process::id();
            if !nova_pids.contains(&own) {
                nova_pids.push(own);
            }

            let mut above = Vec::new();
            let mut ignored = Vec::new();
            let mut hwnd = GetTopWindow(std::ptr::null_mut());
            for _ in 0..256 {
                if hwnd.is_null() {
                    return Some(ignored);
                }
                let next = GetWindow(hwnd, GW_HWNDNEXT);
                if IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 {
                    // Win7 fix: DWMWA_CLOAKED (14) was added in Win8 and returns E_INVALIDARG (< 0) on Win7.
                    // Treat error as `cloaked = 0` so Win7 does NOT skip every window!
                    let mut cloaked = 0u32;
                    let is_cloaked = DwmGetWindowAttribute(
                        hwnd,
                        DWMWA_CLOAKED as u32,
                        &mut cloaked as *mut _ as _,
                        4,
                    ) == 0
                        && cloaked != 0;
                    if !is_cloaked {
                        let mut bounds = RECT::default();
                        let dwm_ok = DwmGetWindowAttribute(
                            hwnd,
                            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                            &mut bounds as *mut _ as _,
                            std::mem::size_of::<RECT>() as u32,
                        ) == 0;
                        if !dwm_ok && GetWindowRect(hwnd, &mut bounds) == 0 {
                            hwnd = next;
                            continue;
                        }
                        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 {
                            hwnd = next;
                            continue;
                        }
                        let mut affinity = 0;
                        let capture_excluded = GetWindowDisplayAffinity(hwnd, &mut affinity) != 0
                            && affinity == WDA_EXCLUDEFROMCAPTURE;
                        if !capture_excluded
                            && bounds.left < bounds.right
                            && bounds.top < bounds.bottom
                        {
                            let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                            if nova_pids.contains(&pid)
                                && style & (WS_EX_LAYERED | WS_EX_TRANSPARENT) == 0
                            {
                                let mut parts = vec![Rect {
                                    left: bounds.left,
                                    top: bounds.top,
                                    right: bounds.right,
                                    bottom: bounds.bottom,
                                }];
                                for cover in &above {
                                    parts = subtract(parts, *cover);
                                    if parts.len() + ignored.len() > 1024 {
                                        return None;
                                    }
                                    if parts.is_empty() {
                                        break;
                                    }
                                }
                                ignored.extend(parts);
                            }
                            if !taskbar.is_null() && hwnd == taskbar {
                                let rect = Rect {
                                    left: bounds.left,
                                    top: bounds.top,
                                    right: bounds.right,
                                    bottom: bounds.bottom,
                                };
                                ignored.extend(children(
                                    hwnd,
                                    rect,
                                    &above,
                                    shell_pid,
                                    &mut 256,
                                )?);
                            }
                            above.push(Rect {
                                left: bounds.left,
                                top: bounds.top,
                                right: bounds.right,
                                bottom: bounds.bottom,
                            });
                        }
                    }
                }
                hwnd = next;
            }
            Some(ignored)
        })();
        regions.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_masks_do_not_depend_on_other_screens_or_enumeration_order() {
        let chip = Rect {
            left: 1290,
            top: 1046,
            right: 1590,
            bottom: 1074,
        };
        let clock = Rect {
            left: 1794,
            top: 1040,
            right: 1867,
            bottom: 1080,
        };
        let nova = Rect {
            left: -1600,
            top: 100,
            right: -200,
            bottom: 900,
        };
        assert_eq!(stable(&[nova, chip, clock], &[clock, chip]), vec![chip, clock]);
        assert_eq!(stable(&[chip, clock], &[clock, chip]), vec![chip, clock]);
        let menu = Rect {
            left: 1400,
            top: 1000,
            right: 1500,
            bottom: 1080,
        };
        let visible = subtract(vec![chip], menu);
        assert_eq!(
            stable(&[chip], &visible)
                .iter()
                .map(|r| (r.right - r.left) * (r.bottom - r.top))
                .sum::<i32>(),
            200 * 28
        );
        assert!(
            stable(&[chip], &[]).is_empty(),
            "a disappeared mask must expose new content"
        );
    }

    #[test]
    fn native_mask_ignores_self_refresh_without_hiding_neighbouring_pixels() {
        use crate::visual_guard::PixelRect;
        use image::{
            imageops::{resize, FilterType},
            Rgba, RgbaImage,
        };
        let page = RgbaImage::from_pixel(1920, 1080, Rgba([255, 255, 255, 255]));
        let chip = PixelRect {
            left: 1290,
            top: 1046,
            right: 1590,
            bottom: 1074,
        };
        let clock = PixelRect {
            left: 1794,
            top: 1040,
            right: 1867,
            bottom: 1080,
        };
        let mut refresh = page.clone();
        for r in [chip, clock] {
            for y in r.top..r.bottom {
                for x in r.left..r.right {
                    refresh.put_pixel(x, y, Rgba([0, 0, 0, 255]));
                }
            }
        }
        let compare = |img: &RgbaImage| {
            resize(
                &comparison_pixels(img, &[chip, clock]),
                1600,
                900,
                FilterType::Triangle,
            )
        };
        assert_eq!(compare(&page), compare(&refresh));
        refresh.put_pixel(chip.left - 1, chip.top, Rgba([0, 0, 0, 255]));
        assert_ne!(compare(&page), compare(&refresh));
    }

    #[test]
    fn single_resize_with_expanded_mask_prevents_triangle_filter_bleed() {
        use crate::visual_guard::PixelRect;
        use image::{
            imageops::{resize, FilterType},
            Rgba, RgbaImage,
        };
        for ((sw, sh), (dw, dh), src_rect) in [
            (
                (1920u32, 1080u32),
                (1600u32, 900u32),
                PixelRect {
                    left: 1794,
                    top: 1040,
                    right: 1867,
                    bottom: 1080,
                },
            ),
            (
                (2560, 1440),
                (1600, 900),
                PixelRect {
                    left: 2390,
                    top: 1380,
                    right: 2510,
                    bottom: 1440,
                },
            ),
        ] {
            let page = RgbaImage::from_pixel(sw, sh, Rgba([255, 255, 255, 255]));
            let mut refresh = page.clone();
            for y in src_rect.top..src_rect.bottom {
                for x in src_rect.left..src_rect.right {
                    refresh.put_pixel(x, y, Rgba([0, 0, 0, 255]));
                }
            }
            let scaled_rect = PixelRect {
                left: (src_rect.left as u64 * dw as u64 / sw as u64) as u32,
                top: (src_rect.top as u64 * dh as u64 / sh as u64) as u32,
                right: (src_rect.right as u64 * dw as u64).div_ceil(sw as u64) as u32,
                bottom: (src_rect.bottom as u64 * dh as u64).div_ceil(sh as u64) as u32,
            };
            let padded = expand_scaled_regions(&[scaled_rect], (sw, sh), (dw, dh));
            let mut a = resize(&page, dw, dh, FilterType::Triangle);
            let mut b = resize(&refresh, dw, dh, FilterType::Triangle);
            mask_in_place(&mut a, &padded);
            mask_in_place(&mut b, &padded);
            assert_eq!(a, b);
        }
    }
}
