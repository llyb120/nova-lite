//! 中转站连接（Nova Lite 精简版）：
//! - 保留服务器 Token 登录校验（`probe_relay`）、简易模式服务端模型路由（`resolve_relay_server`）
//!   以及面向远程操控（`remote.rs`）的 `/v2/ws` + `/v2/events` SSE 复用通道。
//! - 剥离全部团队协作能力：在线同伴名单（peers）、分享（share/inbox）、漫游（roaming）、成就（achievements）。

use crate::host::CoreHost;
use crate::http_stream::{decode_sse_json, SseDecoder, SSE_IDLE_TIMEOUT_SECS};
use crate::relay_socket::RelaySocket;
use crate::settings::Settings;
use crate::threads::now_ms;
use base64::Engine;
use flate2::read::DeflateDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};

pub const EV_RELAY_STATUS: &str = "relay:status";

#[derive(Deserialize)]
struct InEnvelope {
    #[serde(default)]
    seq: i64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    data: Value,
}

pub struct RelayManager {
    host: OnceLock<CoreHost>,
    config_dir: PathBuf,
    device_id: String,
    http: reqwest::Client,
    pub(crate) socket: Arc<RelaySocket>,
    connected: AtomicBool,
    last_seq: AtomicI64,
    server_epoch: StdMutex<String>,
    last_persist: StdMutex<Instant>,
    loop_handle: StdMutex<Option<tokio::task::JoinHandle<()>>>,
}

impl RelayManager {
    pub fn new(config_dir: PathBuf) -> Arc<Self> {
        let (last_seq, server_epoch) = read_relay_state(&config_dir);
        let device_id = read_or_create_device_id(&config_dir);
        let http = crate::path_env::apply_windows_system_proxy(
            reqwest::Client::builder().connect_timeout(Duration::from_secs(10)),
        )
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
        Arc::new(Self {
            host: OnceLock::new(),
            config_dir,
            device_id,
            http,
            socket: RelaySocket::new(),
            connected: AtomicBool::new(false),
            last_seq: AtomicI64::new(last_seq),
            server_epoch: StdMutex::new(server_epoch),
            last_persist: StdMutex::new(Instant::now()),
            loop_handle: StdMutex::new(None),
        })
    }

    pub fn attach_host(&self, host: &CoreHost) {
        let _ = self.host.set(host.clone());
    }

    fn host(&self) -> Option<&CoreHost> {
        self.host.get()
    }

    #[allow(dead_code)]
    pub(crate) fn socket(&self) -> Arc<RelaySocket> {
        self.socket.clone()
    }

    fn cfg(&self) -> Option<(String, String, String)> {
        let host = self.host()?;
        let state = host.state();
        let s = state.settings.lock().unwrap();
        let token = s.relay_token.trim().to_string();
        if token.is_empty() {
            return None;
        }
        let server = resolve_relay_server(&s.relay_server);
        if server.is_empty() {
            return None;
        }
        let name = relay_display_name(&s);
        Some((server, token, name))
    }

    fn groups_csv(&self) -> String {
        let Some(host) = self.host() else {
            return String::new();
        };
        let s = host.state().settings.lock().unwrap();
        normalize_groups_csv(&s.relay_groups)
    }

    pub fn enabled(&self) -> bool {
        self.cfg().is_some()
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn status(&self) -> Value {
        json!({
            "enabled": self.enabled(),
            "connected": self.connected.load(Ordering::SeqCst),
        })
    }

    fn emit_status(&self) {
        if let Some(host) = self.host() {
            let _ = host.emit(EV_RELAY_STATUS, self.status());
        }
    }

    fn set_connected(&self, on: bool) {
        let prev = self.connected.swap(on, Ordering::SeqCst);
        if prev != on {
            self.emit_status();
        }
    }

    /// 启动/重启连接（设置变化或首启时调用）。
    pub fn restart(self: &Arc<Self>) {
        if let Some(h) = self.loop_handle.lock().unwrap().take() {
            h.abort();
        }
        self.set_connected(false);
        self.emit_status();
        let me = self.clone();
        let handle = if let Some(host) = self.host() {
            host.spawn_handle(async move {
                me.run_loop().await;
            })
        } else {
            tokio::spawn(async move {
                me.run_loop().await;
            })
        };
        *self.loop_handle.lock().unwrap() = Some(handle);
    }

    pub fn shutdown(&self) {
        if let Some(h) = self.loop_handle.lock().unwrap().take() {
            h.abort();
        }
        self.set_connected(false);
        self.persist_seq(true);
    }

    async fn run_loop(self: Arc<Self>) {
        let mut backoff = Duration::from_secs(1);
        let mut legacy = false;
        loop {
            let Some((server, token, name)) = self.cfg() else {
                self.set_connected(false);
                return;
            };
            let result = self.connect_once(&server, &token, &name, &mut legacy).await;
            let was_connected = self.connected.load(Ordering::SeqCst);
            self.set_connected(false);
            self.persist_seq(true);
            if was_connected {
                backoff = Duration::from_secs(1);
            }
            let jitter = Duration::from_millis((now_ms() % 500) as u64);
            let delay = backoff + jitter;
            match result {
                Ok(_) => self.log(format!(
                    "[relay] 连接已关闭，{:.1}s 后重连",
                    delay.as_secs_f32()
                )),
                Err(e) => self.log(format!(
                    "[relay] 连接断开：{e}；{:.1}s 后重连",
                    delay.as_secs_f32()
                )),
            }
            sleep(delay).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }

    async fn connect_once(
        &self,
        server: &str,
        token: &str,
        name: &str,
        legacy: &mut bool,
    ) -> Result<(), String> {
        self.socket.set_legacy(server, token, *legacy);
        let since = self.last_seq.load(Ordering::SeqCst);
        let previous_epoch = self.server_epoch.lock().unwrap().clone();
        let url = sse_url(server, since, &previous_epoch)?;
        let version = env!("CARGO_PKG_VERSION");

        if !*legacy {
            let request = self
                .http
                .get(format!(
                    "{}/v2/ws?since={since}&serverEpoch={}",
                    server.trim_end_matches('/'),
                    urlencode(&previous_epoch)
                ))
                .header("Authorization", format!("Bearer {token}"))
                .header("X-Relay-Name-Encoded", urlencode(name))
                .header("X-Relay-Groups-Encoded", urlencode(&self.groups_csv()))
                .header("X-Relay-Device", &self.device_id)
                .header("X-Relay-Version", version);
            if let Some(socket) = crate::relay_socket::upgrade(request).await? {
                return self
                    .socket
                    .run(
                        socket,
                        server,
                        token,
                        |frame| self.on_v2_frame(frame),
                        || self.connection_ready("WebSocket"),
                    )
                    .await;
            }
            *legacy = true;
            self.socket.set_legacy(server, token, true);
            self.log("[relay] 服务端未提供 /v2/ws，回退 HTTP + SSE".into());
        }

        let request = self
            .http
            .get(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Relay-Name-Encoded", urlencode(name))
            .header("X-Relay-Groups-Encoded", urlencode(&self.groups_csv()))
            .header("X-Relay-Device", &self.device_id)
            .header("X-Relay-Version", version)
            .header("Accept", "text/event-stream")
            .header("Accept-Encoding", "identity")
            .header("X-Nova-SSE-Topics", "relay,remote")
            .header("X-Nova-SSE-Encoding", "gzip-base64")
            .header("Cache-Control", "no-cache");
        let mut response = timeout(Duration::from_secs(20), request.send())
            .await
            .map_err(|_| "建立 v2 SSE 超时（20s）".to_string())?
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("v2 SSE 返回 HTTP {}", response.status()));
        }

        self.connection_ready("HTTP + SSE");

        let mut decoder = SseDecoder::new();
        loop {
            let chunk =
                match timeout(Duration::from_secs(SSE_IDLE_TIMEOUT_SECS), response.chunk()).await {
                    Ok(Ok(Some(chunk))) => chunk,
                    Ok(Ok(None)) => {
                        return decoder
                            .finish()
                            .and_then(|events| self.consume_v2_sse_events(events));
                    }
                    Ok(Err(error)) => return Err(error.to_string()),
                    Err(_) => {
                        return Err(format!(
                            "v2 SSE 接收空闲超时（{}s 无心跳/数据）",
                            SSE_IDLE_TIMEOUT_SECS
                        ));
                    }
                };
            let events = decoder.push(&chunk)?;
            self.consume_v2_sse_events(events)?;
        }
    }

    fn connection_ready(&self, transport: &str) {
        self.set_connected(true);
        self.log(format!("[relay] 已通过 v2 {transport} 连接中转站"));
    }

    fn consume_v2_sse_events(&self, events: Vec<String>) -> Result<(), String> {
        for event in events {
            self.on_v2_frame(decode_sse_json(&event)?);
        }
        Ok(())
    }

    fn on_v2_frame(&self, frame: Value) {
        // WS 和主 SSE 共用远控事件；command id/revision 去重保护传输切换窗口。
        if matches!(frame["op"].as_str(), Some("device" | "remote.device")) {
            crate::remote::publish_main_sse(frame);
            return;
        }
        match frame["op"].as_str().unwrap_or_default() {
            "ready" => {
                if let Some(last_seq) = frame["lastSeq"].as_i64() {
                    self.last_seq.store(last_seq, Ordering::SeqCst);
                }
                if let Some(epoch) = frame["serverEpoch"].as_str() {
                    let mut current = self.server_epoch.lock().unwrap();
                    if !current.is_empty() && *current != epoch {
                        self.log("[relay] 检测到 v2 服务端新纪元".into());
                    }
                    *current = epoch.to_string();
                    drop(current);
                    self.persist_seq(true);
                }
            }
            "event" => {
                let Ok(mut env) = serde_json::from_value::<InEnvelope>(frame["event"].clone())
                else {
                    return;
                };
                maybe_decompress(&mut env.data);
                if env.seq > 0 {
                    self.last_seq.store(env.seq, Ordering::SeqCst);
                    self.persist_seq(false);
                }
                if env.kind == "remote.device" {
                    crate::remote::publish_main_sse(env.data);
                }
            }
            "error" => {
                if let Some(error) = frame["error"].as_str() {
                    self.log(format!("[relay] v2 协议错误：{error}"));
                }
            }
            _ => {}
        }
    }

    fn persist_seq(&self, force: bool) {
        if !force {
            let mut last = self.last_persist.lock().unwrap();
            if last.elapsed() < Duration::from_millis(1000) {
                return;
            }
            *last = Instant::now();
        }
        let seq = self.last_seq.load(Ordering::SeqCst);
        let server_epoch = self.server_epoch.lock().unwrap().clone();
        write_relay_state(&self.config_dir, seq, &server_epoch);
    }

    fn log(&self, line: String) {
        if let Some(host) = self.host() {
            let _ = host.emit(crate::acp::EV_LOG, line);
        }
    }
}

fn maybe_decompress(data: &mut Value) {
    let Some(z) = data.get("_z").and_then(|v| v.as_str()) else {
        return;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(z) else {
        return;
    };
    let mut dec = DeflateDecoder::new(&bytes[..]);
    let mut out = Vec::new();
    if dec.read_to_end(&mut out).is_err() {
        return;
    }
    if let Ok(v) = serde_json::from_slice::<Value>(&out) {
        *data = v;
    }
}

pub(crate) fn gzip_json(value: &Value) -> Result<Vec<u8>, String> {
    let raw = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw).map_err(|e| e.to_string())?;
    enc.finish().map_err(|e| e.to_string())
}

/// 规范化群组字符串：按逗号/空白/分号拆分，去空、去重，重新用逗号连接。
pub fn normalize_groups_csv(raw: &str) -> String {
    let mut seen = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(|c: char| matches!(c, ',' | ';' | ' ' | '\t' | '\n' | '\r')) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if seen.insert(p.to_string()) {
            out.push(p.to_string());
        }
    }
    out.join(",")
}

/// 解析中转地址：空则回退默认，去掉尾部斜杠；ws(s):// 自动转 http(s)://。
pub fn resolve_relay_server(raw: &str) -> String {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        crate::settings::DEFAULT_RELAY_SERVER.to_string()
    } else if let Some(rest) = s.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if let Some(rest) = s.strip_prefix("wss://") {
        format!("https://{rest}")
    } else {
        s.to_string()
    }
}

/// 验证中转站连通性：用给定 server+token(+groups) 探测鉴权是否有效，返回同群组在线人数。
pub async fn probe_relay(server: &str, token: &str, groups: &str) -> Result<i64, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("请先填写 token".into());
    }
    let server = resolve_relay_server(server);
    if server.is_empty() {
        return Err("请先填写中转站地址".into());
    }
    let client = crate::path_env::apply_windows_system_proxy(
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15)),
    )
    .build()
    .map_err(|e| e.to_string())?;
    let resp = client
        .get(format!("{server}/v2/peers"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "X-Relay-Groups-Encoded",
            urlencode(&normalize_groups_csv(groups)),
        )
        .send()
        .await
        .map_err(|e| format!("连不上中转站：{e}"))?;
    let status = resp.status();
    if status.as_u16() == 401 {
        return Err("token 未授权（服务端开了白名单且未登记该 token）".into());
    }
    if !status.is_success() {
        return Err(format!("中转站返回 HTTP {status}"));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let online = body["peers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|p| p["online"].as_bool().unwrap_or(false))
                .count() as i64
        })
        .unwrap_or(0);
    Ok(online)
}

fn relay_display_name(s: &Settings) -> String {
    if let Some(name) = relay_token_username(&s.relay_token) {
        return name.to_string();
    }
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| "Nova".to_string())
}

fn relay_token_username(token: &str) -> Option<&str> {
    token.trim().split_once('/').map(|(username, _)| username)
}

pub(crate) fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn sse_url(server: &str, since: i64, server_epoch: &str) -> Result<String, String> {
    if !server.starts_with("http://") && !server.starts_with("https://") {
        return Err("中转站地址必须以 http:// 或 https:// 开头".into());
    }
    Ok(format!(
        "{}/v2/events?since={since}&serverEpoch={}",
        server.trim_end_matches('/'),
        urlencode(server_epoch),
    ))
}

fn read_relay_state(dir: &PathBuf) -> (i64, String) {
    let state = std::fs::read_to_string(dir.join("relay-state.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or_else(|| json!({}));
    (
        state["lastSeq"].as_i64().unwrap_or(0),
        state["serverEpoch"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    )
}

fn read_or_create_device_id(dir: &PathBuf) -> String {
    let path = dir.join("relay-device-id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if !id.is_empty() {
            return id.to_string();
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(path, &id);
    id
}

fn write_relay_state(dir: &PathBuf, seq: i64, server_epoch: &str) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(
        dir.join("relay-state.json"),
        json!({ "lastSeq": seq, "serverEpoch": server_epoch }).to_string(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_addresses_keep_http_endpoints_usable() {
        assert_eq!(
            resolve_relay_server(" ws://localhost:8320/base/ "),
            "http://localhost:8320/base"
        );
        assert_eq!(
            resolve_relay_server("wss://example.com"),
            "https://example.com"
        );
        assert_eq!(
            resolve_relay_server("https://example.com"),
            "https://example.com"
        );
    }

    #[test]
    fn v2_sse_url_keeps_cursor_and_server_epoch() {
        assert_eq!(
            sse_url("https://relay.example/base", 42, "epoch/a").unwrap(),
            "https://relay.example/base/v2/events?since=42&serverEpoch=epoch%2Fa"
        );
        assert_eq!(
            sse_url("http://127.0.0.1:8320/", 0, "").unwrap(),
            "http://127.0.0.1:8320/v2/events?since=0&serverEpoch="
        );
    }

    #[test]
    fn v2_http_gzip_round_trips() {
        let value = json!({ "text": "x".repeat(4096) });
        let compressed = gzip_json(&value).unwrap();
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&decoded).unwrap(), value);
    }

    #[test]
    fn relay_token_username_is_backward_compatible() {
        assert_eq!(relay_token_username("alice/random-id"), Some("alice"));
        assert_eq!(relay_token_username("legacy-token"), None);
    }
}
