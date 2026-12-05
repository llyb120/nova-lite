//! Windows single-instance guard, DPI init, Supermium/Chromium `--app` UI launcher,
//! and HWND discovery for dialog ownership & focus restoration.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[cfg(windows)]
const SINGLE_INSTANCE_MUTEX: &str = "Local\\NovaLiteSingleInstanceMutex";
#[cfg(windows)]
const FOCUS_EVENT: &str = "Local\\NovaLiteFocusEvent";

/// Handle representing the launched UI browser child process.
pub struct LaunchedUi {
    pub browser_path: PathBuf,
    pub profile_dir: PathBuf,
    pub pid: u32,
    pub child: Child,
}

/// Enable Win7-safe system DPI awareness (`SetProcessDPIAware` in `user32.dll`).
/// Never calls Win8.1/Win10-only `SetProcessDpiAwareness*` statically.
pub fn init_dpi_awareness() {
    #[cfg(windows)]
    unsafe {
        let _ = windows_sys::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
    }
}

#[cfg(windows)]
fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Guard holding the process-wide single-instance mutex and focus event handle.
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    mutex: isize,
    #[cfg(windows)]
    focus_event: isize,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe {
            if self.focus_event != 0 {
                CloseHandle(self.focus_event as _);
            }
            if self.mutex != 0 {
                CloseHandle(self.mutex as _);
            }
        }
    }
}

#[cfg(windows)]
fn signal_existing_instance() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;

    let name = wide_null(FOCUS_EVENT);
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
    if !event.is_null() {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetEvent(event);
            CloseHandle(event);
        }
    }
}

/// Try to acquire the single-instance lock.
/// Returns `None` if another Nova Lite instance is already running (after signaling it to focus).
pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
        };
        use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW};

        let mutex_name = wide_null(SINGLE_INSTANCE_MUTEX);
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 1, mutex_name.as_ptr()) };
        if mutex.is_null() {
            let err = unsafe { GetLastError() };
            if err == ERROR_ACCESS_DENIED {
                signal_existing_instance();
                return None;
            }
            return Some(SingleInstanceGuard {
                mutex: 0,
                focus_event: 0,
            });
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS || err == ERROR_ACCESS_DENIED {
            signal_existing_instance();
            unsafe {
                CloseHandle(mutex);
            }
            return None;
        }

        let event_name = wide_null(FOCUS_EVENT);
        let focus_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr()) };
        Some(SingleInstanceGuard {
            mutex: mutex as isize,
            focus_event: if focus_event.is_null() {
                0
            } else {
                focus_event as isize
            },
        })
    }

    #[cfg(not(windows))]
    {
        Some(SingleInstanceGuard {})
    }
}

/// Spawn a lightweight background thread that brings the Nova UI window to the foreground
/// whenever a second instance signals the focus event.
pub fn spawn_focus_listener() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            CreateEventW, WaitForSingleObject, INFINITE,
        };

        let _ = std::thread::Builder::new()
            .name("nova-focus-listener".into())
            .spawn(|| {
                let name = wide_null(FOCUS_EVENT);
                let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
                if event.is_null() {
                    return;
                }
                loop {
                    let wait = unsafe { WaitForSingleObject(event, INFINITE) };
                    if wait != WAIT_OBJECT_0 {
                        break;
                    }
                    focus_ui_window();
                }
                unsafe {
                    CloseHandle(event);
                }
            });
    }
}

/// Discover the UI browser executable in priority order:
/// 1. Explicit override (`explicit` arg or `NOVA_UI_BROWSER` env var)
/// 2. Portable Supermium next to `nova-lite.exe` (`<exe_dir>/supermium/chrome.exe`)
/// 3. System-installed Supermium (`%LOCALAPPDATA%` / `%ProgramFiles%`)
/// 4. System Chrome / Edge / Registry `App Paths` fallback
pub fn find_ui_browser(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|p| p.is_file()) {
        return Some(p.to_path_buf());
    }
    if let Some(env_path) = std::env::var_os("NOVA_UI_BROWSER")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        if env_path.is_file() {
            return Some(env_path);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("supermium").join("chrome.exe"));
            candidates.push(exe_dir.join("Supermium").join("chrome.exe"));
            if let Some(parent) = exe_dir.parent() {
                candidates.push(parent.join("supermium").join("chrome.exe"));
            }
        }
    }

    if let Some(local_app) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        candidates.push(local_app.join("Supermium").join("Application").join("chrome.exe"));
        candidates.push(local_app.join("Supermium").join("chrome.exe"));
    }
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(env_key).map(PathBuf::from) {
            candidates.push(pf.join("Supermium").join("Application").join("chrome.exe"));
            candidates.push(pf.join("Supermium").join("chrome.exe"));
        }
    }

    // System Chrome / Edge fallback (useful for dev on Win10/11 or Win7 with Chrome 109)
    for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(env_key).map(PathBuf::from) {
            candidates.push(base.join("Google").join("Chrome").join("Application").join("chrome.exe"));
            candidates.push(base.join("Chromium").join("Application").join("chrome.exe"));
            candidates.push(base.join("Microsoft").join("Edge").join("Application").join("msedge.exe"));
        }
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    #[cfg(windows)]
    {
        if let Some(reg_path) = find_browser_from_registry() {
            return Some(reg_path);
        }
    }

    None
}

#[cfg(windows)]
fn find_browser_from_registry() -> Option<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let subkeys = [
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\supermium.exe",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\msedge.exe",
    ];
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let hive = RegKey::predef(root);
        for sub in subkeys {
            if let Ok(key) = hive.open_subkey(sub) {
                if let Ok(val) = key.get_value::<String, _>("") {
                    let trimmed = val.trim().trim_matches('"');
                    let path = PathBuf::from(trimmed);
                    if path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

/// Launch the isolated Supermium/Chromium `--app` window pointing at the local Nova Lite server.
///
/// Uses a dedicated `--user-data-dir=<data_dir>/ui-profile` and hard isolation flags
/// (`--disable-extensions`, `--disable-background-mode`, `--disable-sync`, `--no-first-run`)
/// so the UI shell never merges with or loads extensions from the controlled browser profile.
pub fn launch_ui_browser(
    port: u16,
    auth_token: &str,
    data_dir: &Path,
    explicit_browser: Option<&Path>,
) -> Result<LaunchedUi, String> {
    let browser_path = find_ui_browser(explicit_browser).ok_or_else(|| {
        "未找到可用的 Supermium / Chrome 浏览器。请将便携版 Supermium 解压到同级 supermium\\ 目录，或设置环境变量 NOVA_UI_BROWSER。"
            .to_string()
    })?;

    let profile_dir = data_dir.join("ui-profile");
    std::fs::create_dir_all(&profile_dir)
        .map_err(|e| format!("无法创建 UI 独立配置目录 {}: {e}", profile_dir.display()))?;

    let app_url = format!("http://127.0.0.1:{port}/#token={auth_token}");

    let mut cmd = Command::new(&browser_path);
    cmd.arg(format!("--app={app_url}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--window-size=1280,850")
        .arg("--disable-extensions")
        .arg("--disable-background-mode")
        .arg("--disable-sync")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-features=Translate")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let child = cmd.spawn().map_err(|e| {
        format!(
            "启动 Supermium UI 窗口失败 ({}): {e}",
            browser_path.display()
        )
    })?;

    let pid = child.id();
    crate::host::register_nova_ui_pid(pid);

    Ok(LaunchedUi {
        browser_path,
        profile_dir,
        pid,
        child,
    })
}

/// Locate the top-level visible Win32 HWND belonging to any registered Nova UI shell PID.
/// Prefers `Chrome_WidgetWin_1` windows.
pub fn find_nova_ui_hwnd() -> Option<isize> {
    #[cfg(windows)]
    {
        use windows_sys::core::BOOL;
        use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
        };

        let pids = crate::host::nova_ui_pids();
        if pids.is_empty() {
            return None;
        }

        struct Search {
            pids: Vec<u32>,
            preferred: isize,
            fallback: isize,
        }

        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let search = &mut *(lparam as *mut Search);
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if !search.pids.contains(&pid) {
                return 1;
            }
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut rect) == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }

            let mut class_buf = [0u16; 64];
            let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
            let class_name = if len > 0 {
                String::from_utf16_lossy(&class_buf[..len as usize])
            } else {
                String::new()
            };

            if class_name == "Chrome_WidgetWin_1" {
                search.preferred = hwnd as isize;
                return 0; // stop enumeration on exact match
            }
            if search.fallback == 0 {
                search.fallback = hwnd as isize;
            }
            1
        }

        let mut search = Search {
            pids,
            preferred: 0,
            fallback: 0,
        };
        unsafe {
            EnumWindows(Some(enum_proc), &mut search as *mut Search as LPARAM);
        }
        if search.preferred != 0 {
            Some(search.preferred)
        } else if search.fallback != 0 {
            Some(search.fallback)
        } else {
            None
        }
    }

    #[cfg(not(windows))]
    {
        None
    }
}

/// Restore and focus the Nova UI Supermium window if present.
pub fn focus_ui_window() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
        };

        if let Some(raw) = find_nova_ui_hwnd() {
            let hwnd = raw as HWND;
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

/// Show a native Win32 error box when startup fails before the UI window opens (GUI subsystem).
pub fn show_fatal_error(title: &str, message: &str) {
    eprintln!("[nova-lite] {title}: {message}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let t = wide_null(title);
        let m = wide_null(message);
        unsafe {
            MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }
}
