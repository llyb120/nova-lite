//! Local HTTP + WebSocket server replacing Tauri's IPC, Event Emitter, Asset Protocol,
//! and native File Dialog bridge.
//!
//! Protocol contract (aligned with `frontend/src/platform-web/`):
//! - `GET  /api/health`          (no auth) -> `{ ok: true, version, app }`
//! - `POST /api/auth/session`    (Bearer)  -> sets `HttpOnly; SameSite=Strict` cookie `nova_session`
//! - `POST /api/invoke/{cmd}`    (Bearer/Cookie + Origin) -> `core_ops::dispatch_rpc`
//! - `GET  /api/events`          (WS, `?token=`/Cookie/Bearer) -> broadcasts `{ event, payload }`
//! - `GET  /api/asset?path=...`  (Cookie/Bearer/`?token=`) -> streams local file with MIME
//! - `POST /api/dialog/open`     (Bearer/Cookie + Origin) -> `dialogs::open_dialog`
//! - `POST /api/dialog/save`     (Bearer/Cookie + Origin) -> `dialogs::save_dialog`
//! - `POST /api/upload`          (Bearer/Cookie + Origin) -> saves uploaded file to `<data_dir>/uploads`
//! - `POST /api/shutdown`        (Cookie/Bearer/`?token=`) -> initiates graceful shutdown grace timer
//! - `GET  /*`                   -> static SPA files from `ui_dir` with `index.html` fallback

use crate::dialogs::{OpenDialogOptions, SaveDialogOptions};
use crate::host::CoreHost;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, COOKIE, ORIGIN, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

const SESSION_COOKIE_NAME: &str = "nova_session";
const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024; // 50 MiB
const WS_HEARTBEAT_SECS: u64 = 20;

/// Coordinates browser-window lifecycle and graceful server shutdown (immune to
/// Chromium `ProcessSingleton` immediate-exit handoff and page refreshes).
#[derive(Clone, Default)]
pub struct LifecycleController {
    pub active_ws_count: Arc<AtomicUsize>,
    pub ever_connected_ws: Arc<AtomicBool>,
    pub shutdown_requested: Arc<AtomicBool>,
    pub notify: Arc<Notify>,
}

impl LifecycleController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Block until the process should shut down gracefully.
    ///
    /// - In `--no-launch` mode: waits for Ctrl+C or an authenticated `POST /api/shutdown`.
    /// - In normal desktop `--app` mode:
    ///   1. Waits up to 30s for the first UI WebSocket connection (prevents zombie backend if UI fails to open).
    ///   2. Once connected, exits cleanly if `active_ws_count` stays 0 for 8s (or 5s after `/api/shutdown`),
    ///      canceling shutdown if a page refresh reconnects within the grace window.
    pub async fn wait_for_exit(&self, no_launch: bool) {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        if no_launch {
            let shutdown_req = async {
                loop {
                    if self.shutdown_requested.load(Ordering::Acquire) {
                        return;
                    }
                    self.notify.notified().await;
                }
            };
            tokio::select! {
                _ = ctrl_c => return,
                _ = shutdown_req => {
                    tracing::info!("[lifecycle] --no-launch 模式收到 /api/shutdown，触发优雅退出");
                    return;
                }
            }
        }

        tokio::select! {
            _ = ctrl_c => return,
            _ = self.monitor_ui_sessions() => return,
        }
    }

    async fn monitor_ui_sessions(&self) {
        // Phase 1: Wait for first WS connection (up to 30s)
        let first_connect_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !self.ever_connected_ws.load(Ordering::Acquire) {
            if self.shutdown_requested.load(Ordering::Acquire) {
                break;
            }
            let remaining = first_connect_deadline
                .saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                tracing::warn!("[lifecycle] 未在 30 秒内收到 UI WebSocket 连接，准备退出");
                return;
            }
            let _ = tokio::time::timeout(remaining, self.notify.notified()).await;
        }

        // Phase 2: Monitor active WebSocket connections with reload grace period
        loop {
            let active = self.active_ws_count.load(Ordering::Acquire);
            let requested = self.shutdown_requested.load(Ordering::Acquire);
            if active > 0 && !requested {
                self.notify.notified().await;
                continue;
            }

            let grace = if requested {
                Duration::from_secs(5)
            } else {
                Duration::from_secs(8)
            };
            let deadline = tokio::time::Instant::now() + grace;

            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    if self.active_ws_count.load(Ordering::Acquire) == 0 {
                        tracing::info!("[lifecycle] UI 连接已断开且宽限期结束，触发优雅退出");
                        return;
                    }
                    // A fresh connection is still alive; clear shutdown request and resume watching.
                    self.shutdown_requested.store(false, Ordering::Release);
                    break;
                }
                let _ = tokio::time::timeout(remaining, self.notify.notified()).await;
                if self.active_ws_count.load(Ordering::Acquire) > 0
                    && !self.shutdown_requested.load(Ordering::Acquire)
                {
                    break;
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct ApiState {
    pub host: CoreHost,
    pub auth_token: String,
    pub port: u16,
    pub version: String,
    pub lifecycle: LifecycleController,
    pub allow_dev_cors: bool,
}

impl ApiState {
    pub fn new(host: CoreHost, auth_token: String, port: u16, lifecycle: LifecycleController) -> Self {
        let allow_dev_cors = cfg!(debug_assertions)
            || matches!(
                std::env::var("NOVA_DEV_CORS").ok().as_deref(),
                Some("1" | "true" | "TRUE")
            );
        Self {
            host,
            auth_token,
            port,
            version: env!("CARGO_PKG_VERSION").to_string(),
            lifecycle,
            allow_dev_cors,
        }
    }
}

/// Resolve the static frontend UI directory (`index.html`).
pub fn resolve_ui_dir() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("NOVA_UI_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(env_dir);
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("ui"));
            if let Some(p1) = exe_dir.parent() {
                candidates.push(p1.join("ui"));
                candidates.push(p1.join("frontend").join("dist"));
                if let Some(p2) = p1.parent() {
                    candidates.push(p2.join("frontend").join("dist"));
                    if let Some(p3) = p2.parent() {
                        candidates.push(p3.join("frontend").join("dist"));
                    }
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("ui"));
        candidates.push(cwd.join("frontend").join("dist"));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("frontend").join("dist"));
        }
    }

    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
}

/// Build the complete Axum router for the local Nova Lite server.
pub fn build_router(state: ApiState, ui_dir: Option<PathBuf>) -> Router {
    let api = Router::new()
        .route("/api/health", get(handle_health))
        .route("/api/auth/session", post(handle_auth_session))
        .route("/api/invoke/{cmd}", post(handle_invoke))
        .route("/api/events", get(handle_events_ws))
        .route("/api/asset", get(handle_asset))
        .route("/api/dialog/open", post(handle_dialog_open))
        .route("/api/dialog/save", post(handle_dialog_save))
        .route(
            "/api/upload",
            post(handle_upload).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/shutdown", post(handle_shutdown))
        .with_state(state.clone());

    let app = if let Some(dir) = ui_dir {
        let index = dir.join("index.html");
        api.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)))
    } else {
        api.fallback(get(handle_missing_ui))
    };

    if state.allow_dev_cors {
        let dev_origins = [
            HeaderValue::from_static("http://127.0.0.1:5173"),
            HeaderValue::from_static("http://localhost:5173"),
        ];
        app.layer(
            CorsLayer::new()
                .allow_origin(dev_origins)
                .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
                .allow_headers([AUTHORIZATION, CONTENT_TYPE, axum::http::header::HeaderName::from_static("x-filename")])
                .allow_credentials(true),
        )
    } else {
        app
    }
}

// ---------------------------------------------------------------------------
// Auth & Origin Helpers
// ---------------------------------------------------------------------------

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let val = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    val.strip_prefix("Bearer ")
        .or_else(|| val.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_session_cookie(headers: &HeaderMap) -> Option<&str> {
    for raw in headers.get_all(COOKIE) {
        let Ok(s) = raw.to_str() else { continue };
        for pair in s.split(';') {
            let mut parts = pair.trim().splitn(2, '=');
            let name = parts.next().map(str::trim);
            let value = parts.next().map(str::trim);
            if name == Some(SESSION_COOKIE_NAME) {
                if let Some(v) = value.filter(|v| !v.is_empty()) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn check_token(state: &ApiState, headers: &HeaderMap, query_token: Option<&str>) -> bool {
    let expected = state.auth_token.as_bytes();
    if let Some(tok) = extract_bearer(headers) {
        if ct_eq(tok.as_bytes(), expected) {
            return true;
        }
    }
    if let Some(tok) = extract_session_cookie(headers) {
        if ct_eq(tok.as_bytes(), expected) {
            return true;
        }
    }
    if let Some(tok) = query_token.map(str::trim).filter(|s| !s.is_empty()) {
        if ct_eq(tok.as_bytes(), expected) {
            return true;
        }
    }
    false
}

fn check_origin(state: &ApiState, headers: &HeaderMap) -> bool {
    let Some(origin_hdr) = headers.get(ORIGIN) else {
        return true; // Non-CORS / same-origin / sendBeacon / native clients may omit Origin
    };
    let Ok(origin) = origin_hdr.to_str() else {
        return false;
    };
    let origin = origin.trim();
    if origin == format!("http://127.0.0.1:{}", state.port)
        || origin == format!("http://localhost:{}", state.port)
    {
        return true;
    }
    if state.allow_dev_cors
        && (origin == "http://127.0.0.1:5173" || origin == "http://localhost:5173")
    {
        return true;
    }
    false
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

// ---------------------------------------------------------------------------
// Route Handlers
// ---------------------------------------------------------------------------

async fn handle_health(State(state): State<ApiState>) -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "app": "nova-lite",
        "version": state.version,
    }))
}

async fn handle_auth_session(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !check_origin(&state, &headers) {
        return json_error(StatusCode::FORBIDDEN, "禁止的 Origin");
    }
    let query_token = query.get("token").map(String::as_str);
    if !check_token(&state, &headers, query_token) {
        return json_error(StatusCode::UNAUTHORIZED, "无效的认证 Token");
    }

    let cookie = format!(
        "{SESSION_COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/",
        state.auth_token
    );
    let mut resp = Json(json!({ "ok": true })).into_response();
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(SET_COOKIE, hv);
    }
    resp
}

async fn handle_invoke(
    State(state): State<ApiState>,
    AxumPath(cmd): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !check_origin(&state, &headers) {
        return json_error(StatusCode::FORBIDDEN, "禁止的 Origin");
    }
    if !check_token(&state, &headers, None) {
        return json_error(StatusCode::UNAUTHORIZED, "未授权请求");
    }

    let args: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("请求 JSON 解析失败：{e}")),
        }
    };

    match crate::core_ops::dispatch_rpc(&state.host, &cmd, args).await {
        Ok(value) => (StatusCode::OK, Json(value)).into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, err),
    }
}

async fn handle_events_ws(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if !check_origin(&state, &headers) {
        return json_error(StatusCode::FORBIDDEN, "禁止的 Origin");
    }
    let query_token = query.get("token").map(String::as_str);
    if !check_token(&state, &headers, query_token) {
        return json_error(StatusCode::UNAUTHORIZED, "WebSocket 鉴权失败");
    }

    ws.on_upgrade(move |socket| serve_ws(socket, state))
}

struct WsConnectionGuard {
    lifecycle: LifecycleController,
}

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        self.lifecycle
            .active_ws_count
            .fetch_sub(1, Ordering::AcqRel);
        self.lifecycle.notify.notify_waiters();
    }
}

async fn serve_ws(socket: WebSocket, state: ApiState) {
    state
        .lifecycle
        .active_ws_count
        .fetch_add(1, Ordering::AcqRel);
    state
        .lifecycle
        .ever_connected_ws
        .store(true, Ordering::Release);
    // Cancel any pending shutdown grace timer triggered by a page refresh.
    state
        .lifecycle
        .shutdown_requested
        .store(false, Ordering::Release);
    state.lifecycle.notify.notify_waiters();

    let _guard = WsConnectionGuard {
        lifecycle: state.lifecycle.clone(),
    };

    let (mut sender, mut receiver) = socket.split();
    let mut events_rx = state.host.subscribe_events();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(WS_HEARTBEAT_SECS));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            recv = events_rx.recv() => {
                match recv {
                    Ok(ev) => {
                        if let Ok(text) = serde_json::to_string(&ev) {
                            if sender.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!("[ws] 跳过滞后事件 {skipped} 条");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Ping(data))) => {
                        if sender.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(txt))) => {
                        let trimmed = txt.trim();
                        if trimmed == "ping" || trimmed.contains("\"ping\"") {
                            if sender.send(Message::Text("{\"type\":\"pong\"}".into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
            _ = heartbeat.tick() => {
                if sender.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct AssetQuery {
    path: String,
    token: Option<String>,
}

async fn handle_asset(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<AssetQuery>,
) -> Response {
    if !check_token(&state, &headers, query.token.as_deref()) {
        return json_error(StatusCode::UNAUTHORIZED, "未授权访问本地资源");
    }

    let raw = query.path.trim();
    if raw.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "缺少 path 参数");
    }

    let canonical = match dunce::canonicalize(raw) {
        Ok(p) => p,
        Err(_) => return json_error(StatusCode::NOT_FOUND, "文件不存在"),
    };
    if !canonical.is_file() {
        return json_error(StatusCode::NOT_FOUND, "目标不是文件");
    }

    // Security gate: only serve whitelisted preview/image extensions or files inside Nova's own data dir.
    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let allowed_ext = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "ico" | "avif" | "pdf"
    );
    let inside_data_dir = dunce::canonicalize(state.host.data_dir())
        .ok()
        .is_some_and(|root| canonical.starts_with(root));
    if !allowed_ext && !inside_data_dir {
        return json_error(StatusCode::FORBIDDEN, "该文件类型不允许通过本地资产协议读取");
    }

    let bytes = match tokio::fs::read(&canonical).await {
        Ok(b) => b,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, format!("读取文件失败：{e}")),
    };

    let mime = mime_for_ext(&ext);
    let mut resp = Response::new(axum::body::Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    resp.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "txt" | "md" | "log" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn handle_dialog_open(
    State(state): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !check_origin(&state, &headers) {
        return json_error(StatusCode::FORBIDDEN, "禁止的 Origin");
    }
    if !check_token(&state, &headers, None) {
        return json_error(StatusCode::UNAUTHORIZED, "未授权请求");
    }
    let opts: OpenDialogOptions = if body.is_empty() {
        OpenDialogOptions::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("对话框参数无效：{e}")),
        }
    };
    match crate::dialogs::open_dialog(opts).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn handle_dialog_save(
    State(state): State<ApiState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !check_origin(&state, &headers) {
        return json_error(StatusCode::FORBIDDEN, "禁止的 Origin");
    }
    if !check_token(&state, &headers, None) {
        return json_error(StatusCode::UNAUTHORIZED, "未授权请求");
    }
    let opts: SaveDialogOptions = if body.is_empty() {
        SaveDialogOptions::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("保存对话框参数无效：{e}")),
        }
    };
    match crate::dialogs::save_dialog(opts).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn handle_upload(
    State(state): State<ApiState>,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Response {
    if !check_origin(&state, &headers) {
        return json_error(StatusCode::FORBIDDEN, "禁止的 Origin");
    }
    if !check_token(&state, &headers, None) {
        return json_error(StatusCode::UNAUTHORIZED, "未授权上传");
    }

    let is_multipart = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"));

    let (raw_name, data): (String, Vec<u8>) = if is_multipart {
        let mut mp = match <Multipart as axum::extract::FromRequest<_>>::from_request(
            request, &state,
        )
        .await
        {
            Ok(m) => m,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("multipart 解析失败：{e}")),
        };
        let mut picked: Option<(String, Vec<u8>)> = None;
        while let Ok(Some(field)) = mp.next_field().await {
            let fname = field
                .file_name()
                .map(str::to_string)
                .unwrap_or_else(|| "upload.bin".to_string());
            match field.bytes().await {
                Ok(b) => {
                    picked = Some((fname, b.to_vec()));
                    break;
                }
                Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("读取上传内容失败：{e}")),
            }
        }
        match picked {
            Some(p) => p,
            None => return json_error(StatusCode::BAD_REQUEST, "multipart 中未找到文件字段"),
        }
    } else {
        let raw_hdr = headers
            .get("x-filename")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("upload.bin");
        let decoded_name = percent_decode_utf8(raw_hdr);
        let bytes = match axum::body::to_bytes(request.into_body(), MAX_UPLOAD_BYTES).await {
            Ok(b) => b.to_vec(),
            Err(e) => return json_error(StatusCode::PAYLOAD_TOO_LARGE, format!("上传内容读取失败：{e}")),
        };
        (decoded_name, bytes)
    };

    let safe_name = sanitize_filename(&raw_name);
    let uploads_dir = state.host.data_dir().join("uploads");
    if let Err(e) = tokio::fs::create_dir_all(&uploads_dir).await {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, format!("无法创建上传目录：{e}"));
    }

    let id = uuid::Uuid::new_v4().simple().to_string();
    let short_id = &id[..12];
    let dest = uploads_dir.join(format!("{short_id}-{safe_name}"));
    let size = data.len();
    if let Err(e) = tokio::fs::write(&dest, &data).await {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, format!("保存上传文件失败：{e}"));
    }

    let path_str = dest.to_string_lossy().into_owned();
    (
        StatusCode::OK,
        Json(json!({
            "path": path_str,
            "name": safe_name,
            "size": size,
        })),
    )
        .into_response()
}

async fn handle_shutdown(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !check_origin(&state, &headers) {
        return json_error(StatusCode::FORBIDDEN, "禁止的 Origin");
    }
    let query_token = query.get("token").map(String::as_str);
    if !check_token(&state, &headers, query_token) {
        return json_error(StatusCode::UNAUTHORIZED, "未授权退出请求");
    }

    state
        .lifecycle
        .shutdown_requested
        .store(true, Ordering::Release);
    state.lifecycle.notify.notify_waiters();
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn handle_missing_ui() -> impl IntoResponse {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Html(
            "<!doctype html><meta charset=\"utf-8\"><title>Nova Lite</title>\
             <body style=\"font-family:sans-serif;padding:32px;background:#12151b;color:#eff2f8\">\
             <h2>Nova Lite 前端资源未就绪</h2>\
             <p>未找到 <code>ui/index.html</code>（或 <code>frontend/dist/index.html</code>）。\
             请先在 <code>frontend/</code> 目录执行 <code>npm run build</code>，或通过 <code>NOVA_UI_DIR</code> 指定路径。</p>\
             </body>",
        ),
    )
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "upload.bin".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_strips_traversal_and_illegal_chars() {
        assert_eq!(sanitize_filename("../../evil:name?.png"), "evil_name_.png");
        assert_eq!(sanitize_filename("截图 2026.png"), "截图 2026.png");
        assert_eq!(sanitize_filename("..."), "upload.bin");
    }

    #[test]
    fn percent_decode_handles_utf8_headers() {
        assert_eq!(percent_decode_utf8("%E6%B5%8B%E8%AF%95.png"), "测试.png");
        assert_eq!(percent_decode_utf8("plain.jpg"), "plain.jpg");
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(ct_eq(b"secret123", b"secret123"));
        assert!(!ct_eq(b"secret123", b"secret124"));
        assert!(!ct_eq(b"short", b"longer"));
    }
}
