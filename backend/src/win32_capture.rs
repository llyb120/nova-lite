//! Pure `windows-sys` (Win7 SP1+ native) monitor/window enumeration, GDI `BitBlt` screen capture,
//! and dynamic DPI awareness helpers. Replaces `xcap 0.9.8` with zero `windows-core` / `combase.dll`
//! / WinRT imports, fixes `xcap`'s Win7 Aero-off empty window list bug, and excludes Nova UI PIDs.

/// Fast single-pass BGRA -> RGBA converter with alpha forced to 255 (also fixes Win7 GDI alpha=0).
pub(crate) fn bgra_row_to_rgba(src: &[u8], dst: &mut [u8]) {
    let pixel_count = (src.len().min(dst.len())) / 4;
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    let mut i = 0usize;
    unsafe {
        while i + 4 <= pixel_count {
            for k in 0..4 {
                let off = (i + k) * 4;
                let px = std::ptr::read_unaligned(src_ptr.add(off) as *const u32);
                let swapped = (px & 0x0000_FF00)
                    | ((px & 0x00FF_0000) >> 16)
                    | ((px & 0x0000_00FF) << 16)
                    | 0xFF00_0000;
                std::ptr::write_unaligned(dst_ptr.add(off) as *mut u32, swapped);
            }
            i += 4;
        }
        while i < pixel_count {
            let off = i * 4;
            let px = std::ptr::read_unaligned(src_ptr.add(off) as *const u32);
            let swapped = (px & 0x0000_FF00)
                | ((px & 0x00FF_0000) >> 16)
                | ((px & 0x0000_00FF) << 16)
                | 0xFF00_0000;
            std::ptr::write_unaligned(dst_ptr.add(off) as *mut u32, swapped);
            i += 1;
        }
    }
}

/// In-place BGRA -> RGBA conversion forcing alpha to 255.
pub(crate) fn bgra_to_rgba_in_place(buf: &mut [u8]) {
    let pixel_count = buf.len() / 4;
    let ptr = buf.as_mut_ptr();
    let mut i = 0usize;
    unsafe {
        while i + 4 <= pixel_count {
            for k in 0..4 {
                let off = (i + k) * 4;
                let px = std::ptr::read_unaligned(ptr.add(off) as *const u32);
                let swapped = (px & 0x0000_FF00)
                    | ((px & 0x00FF_0000) >> 16)
                    | ((px & 0x0000_00FF) << 16)
                    | 0xFF00_0000;
                std::ptr::write_unaligned(ptr.add(off) as *mut u32, swapped);
            }
            i += 4;
        }
        while i < pixel_count {
            let off = i * 4;
            let px = std::ptr::read_unaligned(ptr.add(off) as *const u32);
            let swapped = (px & 0x0000_FF00)
                | ((px & 0x00FF_0000) >> 16)
                | ((px & 0x0000_00FF) << 16)
                | 0xFF00_0000;
            std::ptr::write_unaligned(ptr.add(off) as *mut u32, swapped);
            i += 1;
        }
    }
}

// ───────────────────── Dynamic Win7-safe DPI Awareness ─────────────────────

#[cfg(windows)]
mod dpi {
    use std::sync::{Once, OnceLock};
    use windows_sys::Win32::{
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        UI::WindowsAndMessaging::SetProcessDPIAware,
    };

    type DpiAwarenessContext = isize;
    type SetThreadDpiAwarenessContextFn =
        unsafe extern "system" fn(DpiAwarenessContext) -> DpiAwarenessContext;

    const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE: DpiAwarenessContext = -3;
    const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: DpiAwarenessContext = -4;

    static SET_THREAD_DPI_FN: OnceLock<Option<SetThreadDpiAwarenessContextFn>> = OnceLock::new();
    static PROCESS_DPI_ONCE: Once = Once::new();

    fn load_set_thread_dpi_fn() -> Option<SetThreadDpiAwarenessContextFn> {
        *SET_THREAD_DPI_FN.get_or_init(|| unsafe {
            let user32: Vec<u16> = "user32.dll\0".encode_utf16().collect();
            let hmod = GetModuleHandleW(user32.as_ptr());
            if hmod.is_null() {
                return None;
            }
            let proc = GetProcAddress(hmod, b"SetThreadDpiAwarenessContext\0".as_ptr());
            proc.map(|p| std::mem::transmute::<_, SetThreadDpiAwarenessContextFn>(p))
        })
    }

    /// Ensures process-level DPI awareness (Vista/Win7+ safe via `SetProcessDPIAware`).
    pub(crate) fn ensure_process_dpi_aware() {
        PROCESS_DPI_ONCE.call_once(|| unsafe {
            let _ = SetProcessDPIAware();
        });
    }

    /// RAII thread DPI guard:
    /// - Win10 1703+: enters `PER_MONITOR_AWARE_V2` (or `PER_MONITOR_AWARE` on 1607) and restores on drop.
    /// - Win7/Win8/Win8.1: dynamically detects missing `SetThreadDpiAwarenessContext`, ensures
    ///   process-level `SetProcessDPIAware()`, and operates cleanly as a no-op without crashing.
    pub(crate) struct DpiGuard {
        previous: DpiAwarenessContext,
        setter: Option<SetThreadDpiAwarenessContextFn>,
    }

    impl DpiGuard {
        pub(crate) fn enter_physical() -> Self {
            ensure_process_dpi_aware();
            let Some(setter) = load_set_thread_dpi_fn() else {
                return Self {
                    previous: 0,
                    setter: None,
                };
            };
            unsafe {
                let mut prev = setter(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                if prev == 0 {
                    prev = setter(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
                }
                Self {
                    previous: prev,
                    setter: (prev != 0).then_some(setter),
                }
            }
        }
    }

    impl Drop for DpiGuard {
        fn drop(&mut self) {
            if let Some(setter) = self.setter {
                if self.previous != 0 {
                    unsafe {
                        let _ = setter(self.previous);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub(crate) use dpi::{ensure_process_dpi_aware, DpiGuard};

#[cfg(not(windows))]
pub(crate) struct DpiGuard;
#[cfg(not(windows))]
impl DpiGuard {
    pub(crate) fn enter_physical() -> Self {
        Self
    }
}
#[cfg(not(windows))]
#[allow(dead_code)]
pub(crate) fn ensure_process_dpi_aware() {}

// ───────────────────── Windows Monitor & Window Capture ─────────────────────

#[cfg(windows)]
mod platform {
    use super::bgra_to_rgba_in_place;
    use image::RgbaImage;
    use std::{
        collections::HashMap,
        ffi::c_void,
        mem::size_of,
        ptr::null_mut,
        sync::{LazyLock, Mutex},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, HWND, LPARAM, POINT, RECT},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{
                BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
                EnumDisplayMonitors, EnumDisplaySettingsW, GetDIBits, GetMonitorInfoW,
                GetWindowDC, MonitorFromPoint, MonitorFromWindow, ReleaseDC, SelectObject,
                BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEVMODEW, DIB_RGB_COLORS,
                ENUM_CURRENT_SETTINGS, HBITMAP, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
                MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, SRCCOPY,
            },
        },
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetWindowLongPtrW,
            GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
            IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE, MONITORINFOF_PRIMARY,
            WS_EX_TOOLWINDOW,
        },
    };

    #[derive(Clone, Debug)]
    pub(crate) struct Monitor {
        hmon: HMONITOR,
    }

    // HMONITOR is an immutable kernel handle identifier; safe to send across blocking tasks.
    unsafe impl Send for Monitor {}
    unsafe impl Sync for Monitor {}

    #[derive(Clone, Debug)]
    pub(crate) struct Window {
        hwnd: HWND,
    }

    unsafe impl Send for Window {}
    unsafe impl Sync for Window {}

    struct DcGuard {
        hwnd: HWND,
        hdc: HDC,
    }
    impl Drop for DcGuard {
        fn drop(&mut self) {
            if !self.hdc.is_null() {
                unsafe {
                    let _ = ReleaseDC(self.hwnd, self.hdc);
                }
            }
        }
    }

    struct MemDcGuard(HDC);
    impl Drop for MemDcGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = DeleteObject(self.0 as _);
                }
            }
        }
    }

    unsafe extern "system" fn monitor_enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> i32 {
        let list = &mut *(lparam as *mut Vec<HMONITOR>);
        list.push(hmon);
        1
    }

    fn monitor_info_ex(hmon: HMONITOR) -> Result<MONITORINFOEXW, String> {
        unsafe {
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmon, (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>()) == 0
            {
                return Err(format!("GetMonitorInfoW 失败（Windows {}）", GetLastError()));
            }
            Ok(info)
        }
    }

    fn monitor_geometry(hmon: HMONITOR) -> Result<(i32, i32, u32, u32, bool), String> {
        let info = monitor_info_ex(hmon)?;
        let primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
        let rc = info.monitorInfo.rcMonitor;
        unsafe {
            let mut dm: DEVMODEW = std::mem::zeroed();
            dm.dmSize = size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) != 0
                && dm.dmPelsWidth > 0
                && dm.dmPelsHeight > 0
            {
                let pos = dm.Anonymous1.Anonymous2.dmPosition;
                return Ok((pos.x, pos.y, dm.dmPelsWidth, dm.dmPelsHeight, primary));
            }
        }
        let w = rc.right.saturating_sub(rc.left).max(0) as u32;
        let h = rc.bottom.saturating_sub(rc.top).max(0) as u32;
        if w == 0 || h == 0 {
            return Err("显示器尺寸无效".into());
        }
        Ok((rc.left, rc.top, w, h, primary))
    }

    impl Monitor {
        pub(crate) fn all() -> Result<Vec<Self>, String> {
            let mut list: Vec<HMONITOR> = Vec::new();
            unsafe {
                if EnumDisplayMonitors(
                    null_mut(),
                    std::ptr::null(),
                    Some(monitor_enum_proc),
                    (&mut list as *mut Vec<HMONITOR>) as isize,
                ) == 0
                {
                    return Err(format!(
                        "EnumDisplayMonitors 失败（Windows {}）",
                        GetLastError()
                    ));
                }
            }
            Ok(list.into_iter().map(|hmon| Self { hmon }).collect())
        }

        #[allow(dead_code)]
        pub(crate) fn from_point(x: i32, y: i32) -> Result<Self, String> {
            let hmon = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
            if hmon.is_null() {
                return Err("未找到坐标所在显示器".into());
            }
            Ok(Self { hmon })
        }

        pub(crate) fn id(&self) -> Result<u32, String> {
            Ok(self.hmon as usize as u32)
        }

        pub(crate) fn x(&self) -> Result<i32, String> {
            Ok(monitor_geometry(self.hmon)?.0)
        }

        pub(crate) fn y(&self) -> Result<i32, String> {
            Ok(monitor_geometry(self.hmon)?.1)
        }

        pub(crate) fn width(&self) -> Result<u32, String> {
            Ok(monitor_geometry(self.hmon)?.2)
        }

        pub(crate) fn height(&self) -> Result<u32, String> {
            Ok(monitor_geometry(self.hmon)?.3)
        }

        #[allow(dead_code)]
        pub(crate) fn is_primary(&self) -> Result<bool, String> {
            Ok(monitor_geometry(self.hmon)?.4)
        }

        #[allow(dead_code)]
        pub(crate) fn scale_factor(&self) -> Result<f32, String> {
            Ok(1.0)
        }

        /// Captures the monitor's visible desktop rectangle via Win32 GDI `BitBlt` + `GetDIBits`.
        /// Works on Win7 SP1 through Win11, regardless of Aero/DWM composition state.
        pub(crate) fn capture_image(&self) -> Result<RgbaImage, String> {
            let (x, y, width, height, _) = monitor_geometry(self.hmon)?;
            capture_screen_rect(x, y, width, height)
        }
    }

    pub(crate) fn capture_screen_rect(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<RgbaImage, String> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(format!("无效截屏尺寸：{width}x{height}"));
        }
        unsafe {
            let desktop = GetDesktopWindow();
            let hdc_screen = GetWindowDC(desktop);
            if hdc_screen.is_null() {
                return Err(format!("GetWindowDC 失败（Windows {}）", GetLastError()));
            }
            let _screen_guard = DcGuard {
                hwnd: desktop,
                hdc: hdc_screen,
            };

            let hdc_mem = CreateCompatibleDC(hdc_screen);
            if hdc_mem.is_null() {
                return Err(format!(
                    "CreateCompatibleDC 失败（Windows {}）",
                    GetLastError()
                ));
            }
            let _mem_guard = MemDcGuard(hdc_mem);

            let hbmp = CreateCompatibleBitmap(hdc_screen, width as i32, height as i32);
            if hbmp.is_null() {
                return Err(format!(
                    "CreateCompatibleBitmap 失败（Windows {}）",
                    GetLastError()
                ));
            }
            let _bmp_guard = BitmapGuard(hbmp);

            let old_obj = SelectObject(hdc_mem, hbmp as _);
            let blt_ok = BitBlt(
                hdc_mem,
                0,
                0,
                width as i32,
                height as i32,
                hdc_screen,
                x,
                y,
                SRCCOPY,
            );
            SelectObject(hdc_mem, old_obj);
            if blt_ok == 0 {
                return Err(format!("BitBlt 截屏失败（Windows {}）", GetLastError()));
            }

            let byte_len = (width as usize)
                .checked_mul(height as usize)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| "截屏缓冲区尺寸溢出".to_string())?;
            let mut buf = vec![0u8; byte_len];
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // Top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: byte_len as u32,
                ..std::mem::zeroed()
            };

            let lines = GetDIBits(
                hdc_mem,
                hbmp,
                0,
                height,
                buf.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines == 0 {
                return Err(format!("GetDIBits 读取像素失败（Windows {}）", GetLastError()));
            }
            bgra_to_rgba_in_place(&mut buf);
            RgbaImage::from_raw(width, height, buf).ok_or_else(|| "构建截屏图像失败".into())
        }
    }

    // ───────────────────── Window Enumeration (Aero-safe + UI-PID isolated) ─────────────────────

    /// Returns visible window bounds, preferring `DWMWA_EXTENDED_FRAME_BOUNDS` and falling back
    /// to `GetWindowRect` so Win7 Basic/Classic theme & RDP (DWM off) never fail!
    fn window_bounds(hwnd: HWND) -> Result<RECT, String> {
        unsafe {
            let mut rect: RECT = std::mem::zeroed();
            let dwm_ok = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut rect as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            ) == 0;
            if dwm_ok && rect.right > rect.left && rect.bottom > rect.top {
                return Ok(rect);
            }
            if GetWindowRect(hwnd, &mut rect) != 0 {
                return Ok(rect);
            }
            Err(format!("获取窗口边界失败（Windows {}）", GetLastError()))
        }
    }

    fn is_window_cloaked(hwnd: HWND) -> bool {
        unsafe {
            let mut cloaked = 0u32;
            // On Win7, DWMWA_CLOAKED (14) returns E_INVALIDARG (!= 0), so we treat non-zero HRESULT as NOT cloaked.
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            ) == 0
                && cloaked != 0
        }
    }

    fn read_window_title(hwnd: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let read = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if read > 0 {
                String::from_utf16_lossy(&buf[..read as usize])
            } else {
                String::new()
            }
        }
    }

    fn read_window_class(hwnd: HWND) -> String {
        unsafe {
            let mut buf = [0u16; 256];
            let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                String::from_utf16_lossy(&buf[..len as usize])
            } else {
                String::new()
            }
        }
    }

    fn read_pe_description(path: &str) -> Option<String> {
        static CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> =
            LazyLock::new(|| Mutex::new(HashMap::new()));
        {
            let guard = CACHE.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(hit) = guard.get(path) {
                return hit.clone();
            }
        }
        let val = unsafe { read_pe_description_uncached(path) };
        let mut guard = CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if guard.len() >= 128 {
            guard.clear();
        }
        guard.insert(path.to_string(), val.clone());
        val
    }

    unsafe fn read_pe_description_uncached(path: &str) -> Option<String> {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle);
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let mut trans_ptr: *mut c_void = null_mut();
        let mut trans_len = 0u32;
        let trans_key: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
        let mut lang_pages: Vec<(u16, u16)> = Vec::new();
        if VerQueryValueW(
            data.as_ptr().cast(),
            trans_key.as_ptr(),
            &mut trans_ptr,
            &mut trans_len,
        ) != 0
            && !trans_ptr.is_null()
            && trans_len >= 4
        {
            let count = (trans_len as usize) / 4;
            let pairs = std::slice::from_raw_parts(trans_ptr.cast::<[u16; 2]>(), count);
            for &[lang, cp] in pairs {
                lang_pages.push((lang, cp));
            }
        }
        if lang_pages.is_empty() {
            lang_pages.push((0x0409, 0x04B0));
            lang_pages.push((0x0804, 0x04B0));
        }
        for key in [
            "FileDescription",
            "ProductName",
            "ProductShortName",
            "InternalName",
            "OriginalFilename",
        ] {
            for &(lang, cp) in &lang_pages {
                let sub = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{key}\0");
                let sub_w: Vec<u16> = sub.encode_utf16().collect();
                let mut val_ptr: *mut c_void = null_mut();
                let mut val_len = 0u32;
                if VerQueryValueW(
                    data.as_ptr().cast(),
                    sub_w.as_ptr(),
                    &mut val_ptr,
                    &mut val_len,
                ) != 0
                    && !val_ptr.is_null()
                    && val_len > 0
                {
                    let slice =
                        std::slice::from_raw_parts(val_ptr.cast::<u16>(), val_len as usize);
                    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let text = String::from_utf16_lossy(&slice[..end]).trim().to_string();
                    if !text.is_empty() {
                        return Some(text);
                    }
                }
            }
        }
        None
    }

    fn process_app_name(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        unsafe {
            let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if proc.is_null() {
                return String::new();
            }
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(proc, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(proc);
            if ok == 0 || len == 0 {
                return String::new();
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            if let Some(desc) = read_pe_description(&path) {
                return desc;
            }
            std::path::Path::new(&path)
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| {
                    s.strip_suffix(".exe")
                        .or_else(|| s.strip_suffix(".EXE"))
                        .unwrap_or(s)
                        .to_string()
                })
                .unwrap_or_default()
        }
    }

    fn is_valid_window(hwnd: HWND) -> bool {
        unsafe {
            if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 {
                return false;
            }
            let class = read_window_class(hwnd);
            if class.is_empty() {
                return false;
            }
            // Skip desktop shell wallpaper & Win7 Start Orb button.
            if class == "Progman" || class == "Button" {
                return false;
            }
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW) != 0
                && class != "Shell_TrayWnd"
                && read_window_title(hwnd).is_empty()
            {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            // Exclude both the Rust backend process and any registered Nova UI shell (Supermium `--app`) PIDs!
            if pid == 0 || pid == std::process::id() || crate::host::is_nova_ui_pid(pid) {
                return false;
            }
            if is_window_cloaked(hwnd) {
                return false;
            }
            match window_bounds(hwnd) {
                Ok(r) => r.right > r.left && r.bottom > r.top,
                Err(_) => false,
            }
        }
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        let list = &mut *(lparam as *mut Vec<HWND>);
        if is_valid_window(hwnd) {
            list.push(hwnd);
        }
        1
    }

    impl Window {
        pub(crate) fn all() -> Result<Vec<Self>, String> {
            let mut list: Vec<HWND> = Vec::new();
            unsafe {
                if EnumWindows(
                    Some(enum_windows_proc),
                    (&mut list as *mut Vec<HWND>) as isize,
                ) == 0
                {
                    return Err(format!("EnumWindows 失败（Windows {}）", GetLastError()));
                }
            }
            Ok(list.into_iter().map(|hwnd| Self { hwnd }).collect())
        }

        pub(crate) fn id(&self) -> Result<u32, String> {
            Ok(self.hwnd as usize as u32)
        }

        pub(crate) fn pid(&self) -> Result<u32, String> {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(self.hwnd, &mut pid);
            }
            Ok(pid)
        }

        pub(crate) fn x(&self) -> Result<i32, String> {
            Ok(window_bounds(self.hwnd)?.left)
        }

        pub(crate) fn y(&self) -> Result<i32, String> {
            Ok(window_bounds(self.hwnd)?.top)
        }

        pub(crate) fn width(&self) -> Result<u32, String> {
            let r = window_bounds(self.hwnd)?;
            Ok(r.right.saturating_sub(r.left).max(0) as u32)
        }

        pub(crate) fn height(&self) -> Result<u32, String> {
            let r = window_bounds(self.hwnd)?;
            Ok(r.bottom.saturating_sub(r.top).max(0) as u32)
        }

        pub(crate) fn title(&self) -> Result<String, String> {
            Ok(read_window_title(self.hwnd))
        }

        pub(crate) fn app_name(&self) -> Result<String, String> {
            let pid = self.pid()?;
            Ok(process_app_name(pid))
        }

        pub(crate) fn is_focused(&self) -> Result<bool, String> {
            Ok(unsafe { GetForegroundWindow() == self.hwnd })
        }

        pub(crate) fn is_minimized(&self) -> Result<bool, String> {
            Ok(unsafe { IsIconic(self.hwnd) != 0 })
        }

        pub(crate) fn current_monitor(&self) -> Result<Monitor, String> {
            let hmon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
            if hmon.is_null() {
                return Err("未找到窗口所在显示器".into());
            }
            Ok(Monitor { hmon })
        }

        pub(crate) fn capture_image(&self) -> Result<RgbaImage, String> {
            let r = window_bounds(self.hwnd)?;
            let w = r.right.saturating_sub(r.left).max(0) as u32;
            let h = r.bottom.saturating_sub(r.top).max(0) as u32;
            capture_screen_rect(r.left, r.top, w, h)
        }
    }
}

#[cfg(windows)]
pub(crate) use platform::{Monitor, Window};

#[cfg(not(windows))]
mod stub {
    use image::RgbaImage;

    #[derive(Clone, Debug)]
    pub(crate) struct Monitor;
    impl Monitor {
        pub(crate) fn all() -> Result<Vec<Self>, String> {
            Err("当前版本仅支持 Windows 截屏".into())
        }
        pub(crate) fn from_point(_x: i32, _y: i32) -> Result<Self, String> {
            Err("当前版本仅支持 Windows 截屏".into())
        }
        pub(crate) fn id(&self) -> Result<u32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn x(&self) -> Result<i32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn y(&self) -> Result<i32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn width(&self) -> Result<u32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn height(&self) -> Result<u32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn scale_factor(&self) -> Result<f32, String> {
            Ok(1.0)
        }
        pub(crate) fn capture_image(&self) -> Result<RgbaImage, String> {
            Err("unsupported".into())
        }
    }

    #[derive(Clone, Debug)]
    pub(crate) struct Window;
    impl Window {
        pub(crate) fn all() -> Result<Vec<Self>, String> {
            Err("当前版本仅支持 Windows 窗口枚举".into())
        }
        pub(crate) fn id(&self) -> Result<u32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn pid(&self) -> Result<u32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn x(&self) -> Result<i32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn y(&self) -> Result<i32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn width(&self) -> Result<u32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn height(&self) -> Result<u32, String> {
            Err("unsupported".into())
        }
        pub(crate) fn title(&self) -> Result<String, String> {
            Err("unsupported".into())
        }
        pub(crate) fn app_name(&self) -> Result<String, String> {
            Err("unsupported".into())
        }
        pub(crate) fn is_focused(&self) -> Result<bool, String> {
            Err("unsupported".into())
        }
        pub(crate) fn is_minimized(&self) -> Result<bool, String> {
            Err("unsupported".into())
        }
        pub(crate) fn current_monitor(&self) -> Result<Monitor, String> {
            Err("unsupported".into())
        }
        pub(crate) fn capture_image(&self) -> Result<RgbaImage, String> {
            Err("unsupported".into())
        }
    }
}

#[cfg(not(windows))]
pub(crate) use stub::{Monitor, Window};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_converters_swap_rb_and_force_opaque_alpha() {
        let src = [
            10u8, 20, 30, 0, // pixel 0 (Win7 GDI alpha=0)
            1, 2, 3, 128, // pixel 1
            255, 128, 64, 5, // pixel 2
            0, 0, 0, 0, // pixel 3
            9, 8, 7, 6, // pixel 4 (tail)
        ];
        let expected = vec![
            30, 20, 10, 255, 3, 2, 1, 255, 64, 128, 255, 255, 0, 0, 0, 255, 7, 8, 9, 255,
        ];
        let mut dst = vec![0u8; src.len()];
        bgra_row_to_rgba(&src, &mut dst);
        assert_eq!(dst, expected);

        let mut inplace = src.to_vec();
        bgra_to_rgba_in_place(&mut inplace);
        assert_eq!(inplace, expected);
    }

    #[test]
    fn dynamic_dpi_guard_enters_and_restores_without_panicking() {
        let _guard = DpiGuard::enter_physical();
    }
}
