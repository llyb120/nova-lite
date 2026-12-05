//! Native Win32 file/folder picker dialogs backed by `rfd = "=0.16.0"` (Vista/Win7 `IFileDialog`).
//!
//! Runs each dialog on a dedicated STA-clean OS thread so COM apartment initialization never
//! collides with Tokio's thread pool, and attaches the primary Nova UI window (`Chrome_WidgetWin_1`)
//! as the owner HWND so dialogs never open behind the Supermium `--app` window on Windows 7.

use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DialogFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenDialogOptions {
    pub title: Option<String>,
    pub default_path: Option<String>,
    pub directory: bool,
    pub multiple: bool,
    pub filters: Vec<DialogFilter>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SaveDialogOptions {
    pub title: Option<String>,
    pub default_path: Option<String>,
    pub filters: Vec<DialogFilter>,
}

/// Show a native open file / folder dialog and return `@tauri-apps/plugin-dialog`-compatible JSON:
/// `null`, `"C:\\path"`, or `["C:\\a", "C:\\b"]`.
pub async fn open_dialog(opts: OpenDialogOptions) -> Result<Value, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("nova-dialog-open".into())
        .spawn(move || {
            let result = run_open_dialog(opts);
            let _ = tx.send(result);
        })
        .map_err(|e| format!("无法创建文件对话框线程：{e}"))?;

    rx.await
        .map_err(|_| "文件对话框线程意外终止".to_string())?
}

/// Show a native save file dialog and return `null` or `"C:\\path"`.
pub async fn save_dialog(opts: SaveDialogOptions) -> Result<Value, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("nova-dialog-save".into())
        .spawn(move || {
            let result = run_save_dialog(opts);
            let _ = tx.send(result);
        })
        .map_err(|e| format!("无法创建保存对话框线程：{e}"))?;

    rx.await
        .map_err(|_| "保存对话框线程意外终止".to_string())?
}

fn apply_default_path(mut dialog: rfd::FileDialog, default_path: Option<&str>, is_save: bool) -> rfd::FileDialog {
    let Some(raw) = default_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return dialog;
    };
    let path = PathBuf::from(raw);
    if path.is_dir() {
        dialog = dialog.set_directory(&path);
    } else {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty() && p.is_dir()) {
            dialog = dialog.set_directory(parent);
        }
        if is_save {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()).filter(|s| !s.is_empty()) {
                dialog = dialog.set_file_name(name);
            }
        }
    }
    dialog
}

fn apply_filters(mut dialog: rfd::FileDialog, filters: &[DialogFilter]) -> rfd::FileDialog {
    for filter in filters {
        if filter.extensions.is_empty() {
            continue;
        }
        let exts: Vec<&str> = filter
            .extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.'))
            .filter(|e| !e.is_empty())
            .collect();
        if exts.is_empty() {
            continue;
        }
        let name = if filter.name.trim().is_empty() {
            "Files"
        } else {
            filter.name.trim()
        };
        dialog = dialog.add_filter(name, &exts);
    }
    dialog
}

fn attach_ui_owner(dialog: rfd::FileDialog) -> rfd::FileDialog {
    #[cfg(windows)]
    {
        if let Some(owner) = Win32OwnerWindow::from_primary_ui() {
            return dialog.set_parent(&owner);
        }
    }
    dialog
}

fn run_open_dialog(opts: OpenDialogOptions) -> Result<Value, String> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(title) = opts.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        dialog = dialog.set_title(title);
    }
    dialog = apply_default_path(dialog, opts.default_path.as_deref(), false);
    if !opts.directory {
        dialog = apply_filters(dialog, &opts.filters);
    }
    dialog = attach_ui_owner(dialog);

    let value = match (opts.directory, opts.multiple) {
        (true, true) => match dialog.pick_folders() {
            Some(paths) => Value::Array(
                paths
                    .into_iter()
                    .map(|p| Value::String(p.to_string_lossy().into_owned()))
                    .collect(),
            ),
            None => Value::Null,
        },
        (true, false) => match dialog.pick_folder() {
            Some(path) => Value::String(path.to_string_lossy().into_owned()),
            None => Value::Null,
        },
        (false, true) => match dialog.pick_files() {
            Some(paths) => Value::Array(
                paths
                    .into_iter()
                    .map(|p| Value::String(p.to_string_lossy().into_owned()))
                    .collect(),
            ),
            None => Value::Null,
        },
        (false, false) => match dialog.pick_file() {
            Some(path) => Value::String(path.to_string_lossy().into_owned()),
            None => Value::Null,
        },
    };
    Ok(value)
}

fn run_save_dialog(opts: SaveDialogOptions) -> Result<Value, String> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(title) = opts.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        dialog = dialog.set_title(title);
    }
    dialog = apply_default_path(dialog, opts.default_path.as_deref(), true);
    dialog = apply_filters(dialog, &opts.filters);
    dialog = attach_ui_owner(dialog);

    Ok(match dialog.save_file() {
        Some(path) => Value::String(path.to_string_lossy().into_owned()),
        None => Value::Null,
    })
}

#[cfg(windows)]
struct Win32OwnerWindow {
    hwnd: std::num::NonZeroIsize,
}

#[cfg(windows)]
impl Win32OwnerWindow {
    fn from_primary_ui() -> Option<Self> {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow,
        };

        let raw = crate::launcher::find_nova_ui_hwnd()?;
        let hwnd = raw as HWND;
        unsafe {
            if hwnd.is_null()
                || IsWindow(hwnd) == 0
                || IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
            {
                return None;
            }
            // Gently bring owner forward so the modal dialog appears visibly on top.
            let _ = SetForegroundWindow(hwnd);
        }
        std::num::NonZeroIsize::new(raw).map(|hwnd| Self { hwnd })
    }
}

#[cfg(windows)]
impl raw_window_handle::HasWindowHandle for Win32OwnerWindow {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let handle = raw_window_handle::Win32WindowHandle::new(self.hwnd);
        Ok(unsafe {
            raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::RawWindowHandle::Win32(
                handle,
            ))
        })
    }
}

#[cfg(windows)]
impl raw_window_handle::HasDisplayHandle for Win32OwnerWindow {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        let handle = raw_window_handle::WindowsDisplayHandle::new();
        Ok(unsafe {
            raw_window_handle::DisplayHandle::borrow_raw(
                raw_window_handle::RawDisplayHandle::Windows(handle),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_tauri_dialog_payloads() {
        let open: OpenDialogOptions = serde_json::from_value(serde_json::json!({
            "directory": true,
            "multiple": false,
            "title": "选择项目目录",
            "defaultPath": "C:\\Users",
            "filters": [{ "name": "Images", "extensions": [".png", "jpg"] }]
        }))
        .unwrap();
        assert!(open.directory);
        assert!(!open.multiple);
        assert_eq!(open.title.as_deref(), Some("选择项目目录"));
        assert_eq!(open.filters.len(), 1);

        let save: SaveDialogOptions = serde_json::from_value(serde_json::json!({
            "title": "导出诊断",
            "defaultPath": "C:\\temp\\diag.json"
        }))
        .unwrap();
        assert_eq!(save.default_path.as_deref(), Some("C:\\temp\\diag.json"));
    }
}
