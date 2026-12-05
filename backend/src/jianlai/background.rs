//! 后台操作：Windows 只有一个交互输入队列，无不影响前台的无副作用输入通道，
//! 因此 Windows（含 Win7）始终拒绝 `background=true` 且绝不回退到真实输入。

use super::{Action, Result};
use serde_json::{json, Value};
use std::cell::Cell;

thread_local! { static ACTIVE: Cell<bool> = const { Cell::new(false) }; }

/// 当前线程正在执行后台请求。
pub(super) fn active() -> bool {
    ACTIVE.with(Cell::get)
}

pub(super) struct Scope(bool);
impl Drop for Scope {
    fn drop(&mut self) {
        if self.0 {
            ACTIVE.with(|a| a.set(false));
        }
    }
}

/// 进入后台模式；Windows 平台直接报错，调用方不得改走真实输入。
pub(super) fn enter(on: bool) -> Result<Scope> {
    if !on {
        return Ok(Scope(false));
    }
    Err(unsupported())
}

pub(super) fn check_scope(_window: bool) -> Result<()> {
    Err(unsupported())
}

pub(super) fn info() -> Result<Value> {
    Err(unsupported())
}

fn unsupported() -> String {
    "当前 Windows 系统没有不影响前台的输入通道（只有一个输入队列），后台操作仅支持 macOS 和 Linux；本次未执行，不会改用真实输入".into()
}

pub(super) fn seat_surface() -> Result<super::Surface> {
    Err("该平台没有后台座席".into())
}

pub(super) fn seat_grab() -> Result<image::RgbaImage> {
    Err("该平台没有后台座席".into())
}

pub(super) fn seat_settings() -> Result<crate::win32_input::Settings> {
    Err("该平台没有后台座席".into())
}

pub(super) fn validate(_a: &Action) -> Result<()> {
    Ok(())
}

pub(super) fn post(_: i32, _: u32, _: (i32, i32), _: (i32, i32), _: &Action) -> Result<()> {
    Err("该平台没有按进程投递事件的通道".into())
}

pub(super) fn foreground_notice(
    before: Option<(u32, u32)>,
    after: Option<(u32, u32)>,
) -> Option<Value> {
    (before != after).then(|| {
        json!({
            "before": before,
            "after": after,
            "notice": "应用在后台收到输入后自行把窗口提到了前台，影响了用户；改用键盘或换不抢前台的方式，不要重放整批"
        })
    })
}
