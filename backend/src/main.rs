// Prevents an extra console window on Windows release builds unless NOVA_CONSOLE_SUBSYSTEM=1.
#![cfg_attr(
    all(windows, not(debug_assertions), not(nova_console_subsystem)),
    windows_subsystem = "windows"
)]

use nova_lite::http_api::{build_router, resolve_ui_dir, ApiState, LifecycleController};
use nova_lite::{core_ops, host, launcher, path_env};
use rand_core::{OsRng, RngCore};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;

struct CliOptions {
    port: u16,
    no_launch: bool,
    print_url: bool,
    browser: Option<PathBuf>,
}

fn parse_cli() -> CliOptions {
    let mut port: u16 = std::env::var("NOVA_PORT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let mut no_launch = matches!(
        std::env::var("NOVA_NO_LAUNCH").ok().as_deref(),
        Some("1" | "true" | "TRUE")
    );
    let mut print_url = no_launch;
    let mut browser: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--no-launch" => {
                no_launch = true;
                print_url = true;
            }
            "--print-url" => {
                print_url = true;
            }
            "--port" => {
                if let Some(val) = args.next() {
                    if let Ok(p) = val.trim().parse::<u16>() {
                        port = p;
                    }
                }
            }
            "--browser" => {
                if let Some(val) = args.next() {
                    if !val.trim().is_empty() {
                        browser = Some(PathBuf::from(val));
                    }
                }
            }
            other => {
                if let Some(val) = other.strip_prefix("--port=") {
                    if let Ok(p) = val.trim().parse::<u16>() {
                        port = p;
                    }
                } else if let Some(val) = other.strip_prefix("--browser=") {
                    if !val.trim().is_empty() {
                        browser = Some(PathBuf::from(val));
                    }
                }
            }
        }
    }

    CliOptions {
        port,
        no_launch,
        print_url,
        browser,
    }
}

fn generate_auth_token() -> String {
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let cli = parse_cli();

    // Enforce single GUI instance in release desktop mode; allow parallel runs in debug / --no-launch.
    let _single_instance = if !cli.no_launch && !cfg!(debug_assertions) {
        match launcher::acquire_single_instance() {
            Some(guard) => Some(guard),
            None => return,
        }
    } else {
        None
    };

    launcher::init_dpi_awareness();
    path_env::init_process_path();

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            launcher::show_fatal_error("Nova Lite 启动失败", &format!("无法创建异步运行时：{e}"));
            std::process::exit(1);
        }
    };

    let exit_code = rt.block_on(async_main(cli));
    // Ensure background Tokio tasks are dropped cleanly before process exit.
    rt.shutdown_timeout(std::time::Duration::from_secs(3));
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

async fn async_main(cli: CliOptions) -> i32 {
    let handle = tokio::runtime::Handle::current();
    let core_host = core_ops::init_runtime(handle);

    let bind_addr = SocketAddr::from(([127, 0, 0, 1], cli.port));
    let listener = match TcpListener::bind(bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            launcher::show_fatal_error(
                "Nova Lite 启动失败",
                &format!("无法监听本地端口 {bind_addr}：{e}"),
            );
            core_ops::shutdown(&core_host);
            return 1;
        }
    };

    let bound_port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(e) => {
            launcher::show_fatal_error("Nova Lite 启动失败", &format!("无法读取监听端口：{e}"));
            core_ops::shutdown(&core_host);
            return 1;
        }
    };

    let ui_origin = format!("http://127.0.0.1:{bound_port}");
    core_host.set_ui_origin(ui_origin.clone());
    nova_lite::browser::sync_ui_origin(&core_host);

    let auth_token = generate_auth_token();
    let lifecycle = LifecycleController::new();
    let ui_dir = resolve_ui_dir();
    if let Some(ref dir) = ui_dir {
        tracing::info!("[http] 静态 UI 目录：{}", dir.display());
    } else {
        tracing::warn!("[http] 未检测到已构建的前端目录 (ui/ 或 frontend/dist/)");
    }

    let api_state = ApiState::new(core_host.clone(), auth_token.clone(), bound_port, lifecycle.clone());
    let router = build_router(api_state, ui_dir);

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let server_task = tokio::spawn(async move {
        let serve = axum::serve(listener, router).with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        });
        if let Err(e) = serve.await {
            tracing::error!("[http] 本地服务异常退出：{e}");
        }
    });

    if !cli.no_launch {
        launcher::spawn_focus_listener();
    }

    let url_with_token = format!("{ui_origin}/#token={auth_token}");
    if cli.print_url {
        println!("NOVA_LITE_URL={url_with_token}");
        println!("NOVA_LITE_ORIGIN={ui_origin}");
        println!("NOVA_LITE_TOKEN={auth_token}");
    }

    let mut launched_ui = None;
    if !cli.no_launch {
        let data_dir = core_host.data_dir();
        match launcher::launch_ui_browser(
            bound_port,
            &auth_token,
            &data_dir,
            cli.browser.as_deref(),
        ) {
            Ok(ui) => {
                tracing::info!(
                    "[launcher] 已启动 UI 浏览器：{} (pid={})",
                    ui.browser_path.display(),
                    ui.pid
                );
                launched_ui = Some(ui);
            }
            Err(err) => {
                launcher::show_fatal_error("未找到 Supermium / Chrome 浏览器", &err);
                let _ = shutdown_tx.send(());
                let _ = server_task.await;
                core_ops::shutdown(&core_host);
                return 1;
            }
        }
    }

    // Wait for UI lifecycle completion (or Ctrl+C in --no-launch mode).
    lifecycle.wait_for_exit(cli.no_launch).await;

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), server_task).await;

    core_ops::shutdown(&core_host);
    if let Some(mut ui) = launched_ui {
        host::unregister_nova_ui_pid(ui.pid);
        // If the browser process hasn't exited on its own yet (e.g. Ctrl+C shutdown), avoid leaving zombies.
        let _ = ui.child.try_wait();
    }
    host::clear_nova_ui_pids();
    0
}
