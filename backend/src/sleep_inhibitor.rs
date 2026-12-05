use std::collections::HashSet;
use std::sync::{mpsc, Mutex};

/// 在专用线程上创建和销毁系统唤醒锁。
///
/// Windows 的 `SetThreadExecutionState` 是线程级 API（Win2000 / Win7 原生，
/// 不依赖任何 WinRT / combase.dll），因此必须在固定后台线程上置位与清除，
/// 不能随 tokio 任务在工作线程间迁移。
pub struct SleepInhibitor {
    inner: Mutex<Inner>,
}

struct Inner {
    running_threads: HashSet<String>,
    tx: mpsc::Sender<bool>,
}

impl SleepInhibitor {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("nova-sleep-inhibitor".into())
            .spawn(move || {
                let mut active = false;
                while let Ok(should_inhibit) = rx.recv() {
                    if should_inhibit != active {
                        set_thread_sleep_inhibit(should_inhibit);
                        active = should_inhibit;
                    }
                }
                if active {
                    set_thread_sleep_inhibit(false);
                }
            })
            .expect("failed to start sleep inhibitor thread");

        Self {
            inner: Mutex::new(Inner {
                running_threads: HashSet::new(),
                tx,
            }),
        }
    }

    /// Tracks a logical session idempotently. Only the empty/non-empty transitions touch the OS.
    pub fn set_running(&self, thread_id: &str, running: bool) {
        let mut inner = self.inner.lock().unwrap();
        let was_active = !inner.running_threads.is_empty();
        if running {
            inner.running_threads.insert(thread_id.to_string());
        } else {
            inner.running_threads.remove(thread_id);
        }
        let is_active = !inner.running_threads.is_empty();
        if was_active != is_active {
            let _ = inner.tx.send(is_active);
        }
    }
}

#[cfg(windows)]
fn set_thread_sleep_inhibit(inhibit: bool) {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };
    let flags = if inhibit {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    unsafe {
        if SetThreadExecutionState(flags) == 0 {
            eprintln!("[sleep] SetThreadExecutionState({flags:#x}) failed");
        }
    }
}

#[cfg(not(windows))]
fn set_thread_sleep_inhibit(_inhibit: bool) {}
