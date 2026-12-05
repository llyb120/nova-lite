//! Nova Lite — Windows 7 SP1 x64 lightweight edition library root.
//!
//! Pure-Rust core runtime (zero Tauri, zero WebView2, zero `windows`/`windows-core`, zero `combase.dll`):
//! - Core Lyra native agent engine (`lyra`, `lyra_complete`, `http_stream`, `nova_tools_native`)
//! - Session & config persistence (`threads`, `thread_storage`, `settings`, `skills`, `agent_config`, `usage`, `workspace_files`, `tool_experience`)
//! - Server token login, Simple Mode provisioning & Remote Control (`relay`, `relay_socket`, `remote`)
//! - Chrome / Supermium automation (`browser`)
//! - Jianlai desktop automation (`jianlai`, `jianlai_tools`, `agent_glow`, `visual_guard`, `win32_capture`, `win32_input`)
//! - Local HTTP/WS shell & native Win32 dialogs (`http_api`, `launcher`, `dialogs`)

pub mod acp;
pub mod agent_config;
pub mod agent_glow;
pub mod automation_schema;
pub mod browser;
pub mod clipboard;
pub mod core_ops;
pub mod dialogs;
pub mod host;
pub mod http_api;
pub mod http_stream;
pub mod jianlai;
pub mod jianlai_tools;
pub mod launcher;
pub mod lyra;
pub mod lyra_complete;
pub mod model_cache;
pub mod nova_tools_native;
pub mod path_env;
pub mod relay;
pub mod relay_socket;
pub mod remote;
pub mod settings;
pub mod skills;
pub mod sleep_inhibitor;
pub mod sys_notify;
pub mod thread_storage;
pub mod threads;
pub mod tool_experience;
pub mod updater;
pub mod usage;
pub mod visual_guard;
pub mod win32_capture;
pub mod win32_input;
pub mod workspace_files;

// Crate-root re-exports for internal modules migrated from upstream `src-tauri/src/lib.rs`.
pub use core_ops::{AppState, SCRATCH_MARK};
pub(crate) use core_ops::{project_path_key, sweep_expired_entries};
pub use path_env::init_process_path;
