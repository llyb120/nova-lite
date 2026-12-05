//! 剑来接手桌面时的可见提示与物理键鼠安全钩子（Nova Lite Win7 SP1 兼容版）。
//!
//! 保留：
//! - 剑形系统鼠标指针（Win7 原生 GDI `CreateDIBSection` + `CreateIconIndirect` + `SetSystemCursor`，
//!   系统截图本就不含鼠标指针，换指针样式不改变任何截图像素）；
//! - 低级键鼠钩子（`WH_KEYBOARD_LL` + `WH_MOUSE_LL`）：
//!   1) 所有真实物理键鼠输入（过滤 `INJECTED`/`LOWER_IL_INJECTED`）实时写 `LAST_PHYSICAL_USER_MS`，
//!      供 8ms 优雅退让；
//!   2) 剑来操控期间捕获用户亲手按下的物理 `Esc`，记下时刻并立即叫停当前回合（不传给前台程序）。
//!
//! 裁剪：
//! - 移除 Tauri WebView2 透明光效层（`WDA_EXCLUDEFROMCAPTURE` 需 Windows 10 2004+，且 Nova Lite 无 WebView2）；
//! - 移除剑谱录制暖金光效与录制指针。

#[cfg(windows)]
mod imp {
    use crate::host::CoreHost;
    use std::{
        ptr::null_mut,
        sync::{
            atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering},
            Mutex, OnceLock,
        },
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Graphics::Gdi::{
            CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS,
        },
        UI::WindowsAndMessaging::*,
    };

    /// 会话回合仍在运行时保持（模型看图思考、两次剑来调用之间不断开）；回合结束即收起。
    /// 回合还在跑但这么久没再碰桌面，说明已转去做别的事（或卡住），也收起。
    const IDLE_CAP: Duration = Duration::from_secs(60);
    /// 外部 MCP 调用方不是 Nova 会话，看不到回合状态，只能按时间保持。
    const EXTERNAL_LINGER: Duration = Duration::from_secs(20);
    const TICK: Duration = Duration::from_millis(500);

    static HOST: OnceLock<CoreHost> = OnceLock::new();
    struct State {
        holds: u32,
        generation: u64,
        last: Option<Instant>,
        watching: bool,
    }
    static STATE: Mutex<State> = Mutex::new(State {
        holds: 0,
        generation: 0,
        last: None,
        watching: false,
    });
    static CURSOR: AtomicBool = AtomicBool::new(false);
    /// 正在活跃的剑来操控轮数；>0 时用户按 Esc 才叫停（计数而非布尔：旧一轮收尾与新一轮启动可能交错）。
    static LIT: AtomicUsize = AtomicUsize::new(0);
    /// 操控期间用户亲手按下 Esc 的时刻（毫秒，0 为没有）；剑来注入的 Esc 带 INJECTED 标记，不算。
    static ESC_AT: AtomicI64 = AtomicI64::new(0);
    /// 用户最近一次真实物理键鼠输入时刻（毫秒，0 为未记录）；注入输入（INJECTED / LOWER_IL_INJECTED）绝不计入。
    static LAST_PHYSICAL_USER_MS: AtomicI64 = AtomicI64::new(0);
    static HAS_PHYS_POS: AtomicBool = AtomicBool::new(false);
    static LAST_PHYS_POS: AtomicU64 = AtomicU64::new(0);

    fn is_within_window(last_ms: i64, now_ms: i64, window_ms: u64) -> bool {
        last_ms > 0 && now_ms >= last_ms && (now_ms - last_ms) as u64 <= window_ms
    }

    /// 自 ms 起用户是否按 Esc 叫停过。
    pub(crate) fn escaped_since(ms: i64) -> bool {
        let at = ESC_AT.load(Ordering::Acquire);
        at != 0 && at >= ms
    }

    /// 最近 `window_ms` 毫秒内是否检测到用户真实物理键鼠输入（过滤一切注入事件与微小鼠标抖动）。
    pub(crate) fn user_intervened_recently(window_ms: u64) -> bool {
        let now = crate::threads::now_ms();
        let last = LAST_PHYSICAL_USER_MS.load(Ordering::Acquire);
        is_within_window(last, now, window_ms)
            || is_within_window(ESC_AT.load(Ordering::Acquire), now, window_ms)
    }

    #[cfg(test)]
    pub(crate) fn set_last_physical_user_ms_for_test(ms: i64) {
        LAST_PHYSICAL_USER_MS.store(ms, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn set_esc_at_for_test(ms: i64) {
        ESC_AT.store(ms, Ordering::Release);
    }

    fn is_physical_key_event(wparam: u32, flags: u32) -> bool {
        matches!(wparam, WM_KEYDOWN | WM_SYSKEYDOWN)
            && (flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED)) == 0
    }

    fn is_physical_mouse_event(
        wparam: u32,
        flags: u32,
        pt: (i32, i32),
        prev: Option<(i32, i32)>,
    ) -> (bool, Option<(i32, i32)>) {
        if (flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED)) != 0 {
            return (false, prev);
        }
        match wparam {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
            | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => (true, Some(pt)),
            WM_MOUSEMOVE => match prev {
                None => (false, Some(pt)),
                Some((px, py)) => {
                    if (pt.0 - px).abs() >= 4 || (pt.1 - py).abs() >= 4 {
                        (true, Some(pt))
                    } else {
                        (false, Some((px, py)))
                    }
                }
            },
            _ => (false, prev),
        }
    }

    pub(crate) fn init(host: &CoreHost) {
        let _ = HOST.set(host.clone());
        // 进程被强杀时品牌指针会留到下次启动/注销；这里无条件恢复用户的指针方案。
        restore_cursor();
        esc::install();
    }

    /// 只看窗口列表/截图不算接手：只给已点亮的操控状态续期，从不主动开启。
    pub(crate) fn touch() {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if s.watching {
            s.last = Some(Instant::now());
        }
    }

    /// 剑来拿到输入闸门（真正要动鼠标键盘/切窗）时才点亮；整批输入期间都保持，外部调用方也不会中途熄灭。
    /// 换指针在后台线程完成，从不阻塞工具。
    pub(crate) fn hold() {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        s.holds += 1;
        s.generation += 1;
        if !s.watching {
            s.watching = true;
            std::thread::spawn(watch);
        }
    }

    pub(crate) fn release() {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        s.holds = s.holds.saturating_sub(1);
        s.last = Some(Instant::now());
    }

    /// 退出时立即恢复系统指针。
    pub(crate) fn exit() {
        if CURSOR.load(Ordering::Acquire) {
            restore_cursor();
        }
    }

    fn any_running(host: &CoreHost) -> bool {
        host.any_thread_running()
    }

    fn wanted(holds: u32, idle: Duration, running: bool, saw_running: bool) -> bool {
        holds > 0
            || idle
                < if running {
                    IDLE_CAP
                } else if saw_running {
                    Duration::ZERO
                } else {
                    EXTERNAL_LINGER
                }
    }

    fn watch() {
        LIT.fetch_add(1, Ordering::AcqRel);
        watch_lit();
        LIT.fetch_sub(1, Ordering::AcqRel);
    }

    /// 低级键鼠钩子：常驻（启动时装好，避免操控刚开始时钩子还没就位、第一次按 Esc 落空），
    /// 1) 所有真实物理键鼠输入（过滤 INJECTED/LOWER_IL_INJECTED）立即写 `LAST_PHYSICAL_USER_MS` 供 8ms 优雅退让；
    /// 2) 剑来操控期间捕获用户亲手按的 Esc，记下时刻并叫停剑来（不传给前台程序）。
    mod esc {
        use super::{
            is_physical_key_event, is_physical_mouse_event, ESC_AT, HAS_PHYS_POS,
            LAST_PHYSICAL_USER_MS, LAST_PHYS_POS, LIT,
        };
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::{
            Foundation::{LPARAM, LRESULT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
            UI::{Input::KeyboardAndMouse::VK_ESCAPE, WindowsAndMessaging::*},
        };

        fn pack_pos(x: i32, y: i32) -> u64 {
            ((x as u32 as u64) << 32) | (y as u32 as u64)
        }

        fn unpack_pos(v: u64) -> (i32, i32) {
            ((v >> 32) as u32 as i32, (v & 0xFFFF_FFFF) as u32 as i32)
        }

        pub(super) fn install() {
            let _ = std::thread::Builder::new()
                .name("nova-glow-esc".into())
                .spawn(|| unsafe {
                    let hmod = GetModuleHandleW(std::ptr::null());
                    let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), hmod, 0);
                    let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), hmod, 0);
                    if kb_hook.is_null() && mouse_hook.is_null() {
                        eprintln!("[agent-glow] 无法监听物理键鼠钩子");
                        return;
                    }
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
                    if !kb_hook.is_null() {
                        UnhookWindowsHookEx(kb_hook);
                    }
                    if !mouse_hook.is_null() {
                        UnhookWindowsHookEx(mouse_hook);
                    }
                });
        }

        unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            if code >= 0 {
                let m = &*(lparam as *const MSLLHOOKSTRUCT);
                let prev = HAS_PHYS_POS
                    .load(Ordering::Acquire)
                    .then(|| unpack_pos(LAST_PHYS_POS.load(Ordering::Acquire)));
                let (intervened, next_pos) =
                    is_physical_mouse_event(wparam as u32, m.flags, (m.pt.x, m.pt.y), prev);
                if let Some((nx, ny)) = next_pos {
                    LAST_PHYS_POS.store(pack_pos(nx, ny), Ordering::Release);
                    HAS_PHYS_POS.store(true, Ordering::Release);
                }
                if intervened {
                    LAST_PHYSICAL_USER_MS.store(crate::threads::now_ms(), Ordering::Release);
                }
            }
            CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
        }

        unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            if code >= 0 && matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
                let k = &*(lparam as *const KBDLLHOOKSTRUCT);
                if is_physical_key_event(wparam as u32, k.flags) {
                    LAST_PHYSICAL_USER_MS.store(crate::threads::now_ms(), Ordering::Release);
                }
                if LIT.load(Ordering::Acquire) > 0 {
                    // 只认物理键盘：没有注入标记（含低完整性注入）、没有附加信息、扫描码就是 Esc 键本身。
                    // 远控/改键软件、输入法等生成的按键往往带其中某项，不当成用户叫停。
                    let physical = k.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) == 0
                        && k.dwExtraInfo == 0
                        && k.scanCode == 0x01;
                    if k.vkCode == VK_ESCAPE as u32 && !physical {
                        eprintln!(
                            "[agent-glow] 忽略非物理 Esc：flags={:#x} scan={:#x} extra={:#x}",
                            k.flags, k.scanCode, k.dwExtraInfo
                        );
                    }
                    if k.vkCode == VK_ESCAPE as u32 && physical {
                        eprintln!("[agent-glow] 用户按 Esc 叫停");
                        let now = crate::threads::now_ms();
                        // 按住不放的自动重复只算一次。
                        if now - ESC_AT.swap(now, Ordering::AcqRel) > 1000 {
                            if let Some(host) = super::HOST.get().cloned() {
                                std::thread::spawn(move || crate::jianlai::user_escaped(&host));
                            }
                        }
                        return 1;
                    }
                }
            }
            CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
        }
    }

    fn watch_lit() {
        let Some(host) = HOST.get() else {
            STATE.lock().unwrap_or_else(|e| e.into_inner()).watching = false;
            return;
        };
        let (mut shown, mut saw_running) = (0u64, false);
        loop {
            let running = any_running(host);
            saw_running |= running;
            let generation = {
                let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
                if !wanted(
                    s.holds,
                    s.last.map_or(Duration::ZERO, |t| t.elapsed()),
                    running,
                    saw_running,
                ) {
                    // 持锁收起：新的 hold 只能排在这次恢复指针之后再激活。
                    s.watching = false;
                    restore_cursor();
                    return;
                }
                s.generation
            };
            // 每次新的剑来调用都确保剑形指针已就位。
            if generation != shown {
                shown = generation;
                if !CURSOR.load(Ordering::Acquire) {
                    brand_cursor();
                }
            }
            std::thread::sleep(TICK);
        }
    }

    fn brand_cursor() {
        use crate::jianlai::{pointer_pixels, CURSOR_GLOW, POINTER_TIP};
        unsafe {
            let size = GetSystemMetrics(SM_CXCURSOR).clamp(32, 256);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits = null_mut();
            let color = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if color.is_null() || bits.is_null() {
                return;
            }
            let pixels = pointer_pixels(size, CURSOR_GLOW);
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, pixels.len());
            // 全 0 的 AND 掩码：像素完全由带 alpha 的彩色位图决定。
            let mask_bits = vec![0u8; (((size + 15) / 16) * 2 * size) as usize];
            let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr() as _);
            let hotspot = (POINTER_TIP * size as f32 / 32.0) as u32;
            let cursor = CreateIconIndirect(&ICONINFO {
                fIcon: 0,
                xHotspot: hotspot,
                yHotspot: hotspot,
                hbmMask: mask,
                hbmColor: color,
            });
            DeleteObject(color);
            DeleteObject(mask);
            if cursor.is_null() {
                return;
            }
            // SetSystemCursor 接管并销毁传入句柄，每个系统指针各给一份副本。
            for id in [OCR_NORMAL, OCR_IBEAM, OCR_HAND] {
                if SetSystemCursor(CopyIcon(cursor), id) != 0 {
                    CURSOR.store(true, Ordering::Release);
                }
            }
            DestroyIcon(cursor);
        }
    }

    fn restore_cursor() {
        // 从注册表重新加载用户自己的指针方案，而不是猜测默认值。
        unsafe {
            SystemParametersInfoW(SPI_SETCURSORS, 0, null_mut(), 0);
        }
        CURSOR.store(false, Ordering::Release);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sword_renders_blade_guard_and_an_ink_dot_glow_at_the_tip() {
            for size in [32, 48, 64] {
                let p = crate::jianlai::pointer_pixels(size, crate::jianlai::CURSOR_GLOW);
                let at = |x: f32, y: f32| {
                    p[((y * size as f32 / 32.0) as i32 * size + (x * size as f32 / 32.0) as i32)
                        as usize]
                };
                assert_eq!(at(31.0, 0.5), 0, "{size}px 右上角透明");
                assert_eq!(at(0.5, 31.0), 0, "{size}px 左下角透明");
                // 曜石暗黑左翼、拉丝钛青右翼均实心不透明，且右翼比左翼更亮带极光冰青光泽
                let left_facet = at(9.2, 19.0);
                let right_facet = at(14.5, 17.0);
                assert_eq!(left_facet >> 24, 255, "{size}px 左翼实心: {left_facet:08x}");
                assert_eq!(right_facet >> 24, 255, "{size}px 右翼实心: {right_facet:08x}");
                assert!(
                    (right_facet & 255) > (left_facet & 255) + 20,
                    "{size}px 右翼高光亮于左翼: {right_facet:08x} vs {left_facet:08x}"
                );
                // 尖端左上方微光由浓到淡
                let near = at(3.8, 4.2) >> 24;
                let far = at(1.5, 5.5) >> 24;
                assert!(
                    near > far && far > 0 && near < 255,
                    "{size}px 尖端微光由浓到淡: {near} -> {far}"
                );
            }
        }

        #[test]
        fn the_screenshot_marker_keeps_the_tip_readable() {
            let (cursor, marker) = (
                crate::jianlai::pointer_pixels(32, crate::jianlai::CURSOR_GLOW),
                crate::jianlai::pointer_pixels(32, crate::jianlai::MARKER_GLOW),
            );
            let alpha = |p: &Vec<u32>, x: usize, y: usize| p[y * 32 + x] >> 24;
            // 尖端左上微光区域：反馈图更淡，不挡文字。
            assert!(
                alpha(&marker, 3, 4) * 2 < alpha(&cursor, 3, 4) && alpha(&marker, 3, 4) < 64,
                "反馈图里的光晕明显更淡，不挡内容：{} vs {}",
                alpha(&marker, 3, 4),
                alpha(&cursor, 3, 4)
            );
            assert_eq!(alpha(&marker, 11, 17), 255, "箭身本身仍然实心可辨");
        }

        #[test]
        fn glow_follows_the_turn_not_each_call() {
            let s = Duration::from_secs;
            assert!(wanted(1, s(999), false, true), "正在输入");
            assert!(wanted(0, s(30), true, true), "回合仍在跑：调用之间不断开");
            assert!(!wanted(0, s(90), true, true), "回合在跑但久未操作桌面");
            touch();
            assert!(!STATE.lock().unwrap().watching, "只观察不点亮");
            assert!(!wanted(0, s(0), false, true), "回合结束立即收起");
            assert!(
                wanted(0, s(10), false, false) && !wanted(0, s(30), false, false),
                "外部调用方按时间"
            );
        }

        #[test]
        fn physical_user_hook_filters_injected_and_tiny_jitter() {
            // Injected keyboard and mouse events must NEVER register as physical user input.
            assert!(!is_physical_key_event(WM_KEYDOWN, LLKHF_INJECTED));
            assert!(!is_physical_key_event(WM_KEYDOWN, LLKHF_LOWER_IL_INJECTED));
            assert!(is_physical_key_event(WM_KEYDOWN, 0));
            assert!(is_physical_key_event(WM_SYSKEYDOWN, 0));
            assert!(!is_physical_key_event(WM_KEYUP, 0));

            assert_eq!(
                is_physical_mouse_event(WM_LBUTTONDOWN, LLMHF_INJECTED, (100, 100), None),
                (false, None)
            );
            assert_eq!(
                is_physical_mouse_event(
                    WM_MOUSEMOVE,
                    LLMHF_LOWER_IL_INJECTED,
                    (200, 200),
                    Some((100, 100))
                ),
                (false, Some((100, 100)))
            );
            // Initial physical mouse sample seeds anchor without false trigger; tiny <=3px jitter is ignored; >=4px triggers immediately.
            assert_eq!(
                is_physical_mouse_event(WM_MOUSEMOVE, 0, (100, 100), None),
                (false, Some((100, 100)))
            );
            assert_eq!(
                is_physical_mouse_event(WM_MOUSEMOVE, 0, (102, 103), Some((100, 100))),
                (false, Some((100, 100)))
            );
            assert_eq!(
                is_physical_mouse_event(WM_MOUSEMOVE, 0, (104, 100), Some((100, 100))),
                (true, Some((104, 100)))
            );
            assert_eq!(
                is_physical_mouse_event(WM_LBUTTONDOWN, 0, (100, 100), Some((100, 100))),
                (true, Some((100, 100)))
            );
            assert_eq!(
                is_physical_mouse_event(WM_MOUSEWHEEL, 0, (100, 100), Some((100, 100))),
                (true, Some((100, 100)))
            );

            // Window boundary checks.
            assert!(!is_within_window(0, 5000, 1500));
            assert!(is_within_window(4000, 5000, 1500));
            assert!(is_within_window(3500, 5000, 1500));
            assert!(!is_within_window(3499, 5000, 1500));
            assert!(!is_within_window(6000, 5000, 1500));
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::host::CoreHost;
    pub(crate) fn init(_host: &CoreHost) {}
    pub(crate) fn touch() {}
    pub(crate) fn hold() {}
    pub(crate) fn release() {}
    pub(crate) fn exit() {}
    pub(crate) fn escaped_since(_ms: i64) -> bool {
        false
    }
    pub(crate) fn user_intervened_recently(_window_ms: u64) -> bool {
        false
    }
    #[cfg(test)]
    pub(crate) fn set_last_physical_user_ms_for_test(_ms: i64) {}
    #[cfg(test)]
    pub(crate) fn set_esc_at_for_test(_ms: i64) {}
}

pub(crate) use imp::{
    escaped_since, exit, hold, init, release, touch, user_intervened_recently,
};
#[cfg(test)]
pub(crate) use imp::{set_esc_at_for_test, set_last_physical_user_ms_for_test};
