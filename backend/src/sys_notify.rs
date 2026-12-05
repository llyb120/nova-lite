//! Win7 兼容的系统通知降级模块：零 WinRT / 零 Tauri 依赖。
//!
//! Windows 7 不支持 WinRT Toast (`tauri-winrt-notification`)，这里改为：
//! - 保留提示词队列静默过滤（`set_prompt_queue_pending` / `intermediate_turn`）；
//! - 窗口未聚焦时在 Windows 上通过 Win32 `FlashWindowEx` 闪烁任务栏图标提醒，
//!   同时通过 `CoreHost` 向前端广播 `nova:notify` 供浏览器端做轻量提醒。

use crate::host::CoreHost;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

fn prompt_queued_threads() -> &'static Mutex<HashSet<String>> {
    static THREADS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    THREADS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 记录前端提示词队列状态。队列未清空时，中间轮次结束不发送完成通知。
pub fn set_prompt_queue_pending(thread_id: &str, pending: bool) {
    let mut threads = prompt_queued_threads().lock().unwrap();
    if pending {
        threads.insert(thread_id.to_string());
    } else {
        threads.remove(thread_id);
    }
}

/// 窗口未聚焦时闪烁 Supermium UI 任务栏图标（Win32 原生 API，兼容 Win7）。
#[cfg(windows)]
fn flash_ui_taskbar_if_unfocused() {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, FlashWindowEx, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
        FLASHWINFO, FLASHW_ALL, FLASHW_TIMERNOFG,
    };

    unsafe extern "system" fn find_ui_hwnd(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if crate::host::is_nova_ui_pid(pid) {
            let slot = &mut *(lparam as *mut HWND);
            *slot = hwnd;
            return 0;
        }
        1
    }

    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_null() {
            let mut fg_pid: u32 = 0;
            GetWindowThreadProcessId(fg, &mut fg_pid);
            if crate::host::is_nova_ui_pid(fg_pid) {
                return;
            }
        }
        let mut target: HWND = std::ptr::null_mut();
        EnumWindows(Some(find_ui_hwnd), (&mut target as *mut HWND) as LPARAM);
        if !target.is_null() {
            let info = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd: target,
                dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
                uCount: 3,
                dwTimeout: 0,
            };
            FlashWindowEx(&info);
        }
    }
}

#[cfg(not(windows))]
fn flash_ui_taskbar_if_unfocused() {}

/// 任务结束通知的中间轮次过滤（Fire 阶段与提示词队列不逐轮打扰）。
pub fn intermediate_turn(thread_id: &str, title: &str) -> bool {
    title.starts_with("[Fire]") || prompt_queued_threads().lock().unwrap().contains(thread_id)
}

pub fn notify_thread_done(host: &CoreHost, thread_id: &str, title: &str, body: &str, event: &str) {
    if intermediate_turn(thread_id, title) {
        return;
    }
    notify_thread_done_unfiltered(host, thread_id, title, body, event);
}

pub fn notify_thread_done_unfiltered(
    host: &CoreHost,
    thread_id: &str,
    title: &str,
    body: &str,
    event: &str,
) {
    flash_ui_taskbar_if_unfocused();
    let _ = host.emit(
        "nova:notify",
        serde_json::json!({
            "threadId": thread_id,
            "title": title,
            "body": body,
            "event": event,
        }),
    );
}
