//! Nova Lite 核心运行时状态、生命周期与 HTTP RPC 分发层（零 Tauri）。
//!
//! 负责：
//! - `AppState`（会话存储、用量台账、设置、项目列表、Lyra 原生运行时、Relay 中转连接、远控权限缓存、防休眠）；
//! - `init_runtime` / `shutdown`（替代原 `lib.rs` 中 `tauri::Builder::setup` 与 `RunEvent::Exit`）；
//! - `dispatch_rpc`（覆盖前端全部核心会话、简易模式服务端登录/模型拉取、远程操控、工作区文件/Git、Chrome 操控、Skills、用量与工具命令）；
//! - 自动模式场景调度（`AutoScope` / `demote_scene_model`）与剑来 Esc 紧急中断联动。

use crate::acp;
use crate::agent_config;
use crate::browser;
use crate::clipboard;
use crate::host::{self, CoreHost};
use crate::lyra;
use crate::lyra::runtime::LyraRuntime;
use crate::lyra_complete;
use crate::model_cache;
use crate::path_env;
use crate::relay::{self, RelayManager};
use crate::remote;
use crate::settings::{self, Settings};
use crate::skills;
use crate::sleep_inhibitor;
use crate::sys_notify;
use crate::thread_storage;
use crate::threads::{
    self, now_ms, render_stage_context, session_cleanup_is_expired, AgentKind, Item, ProjectStore,
    PromptImage, Thread, ThreadMeta, ThreadStore, ThreadTrashStore,
};
use crate::tool_experience;
use crate::usage;
use crate::workspace_files;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 临时会话目录的统一父目录名（前端据此识别并显示「临时会话」）。
pub const SCRATCH_MARK: &str = "Nova-scratch";
pub const EV_BACKENDS: &str = "backends:availability";

pub struct AppState {
    pub store: Mutex<ThreadStore>,
    /// token 用量台账（usage.json）：按实际请求增量累计，会话删除后仍保留。
    pub usage: Arc<Mutex<usage::UsageLedger>>,
    /// 自动清理会话的延迟删除回收站（thread-trash.json）。
    pub thread_trash: Mutex<ThreadTrashStore>,
    pub projects: Mutex<ProjectStore>,
    pub settings: Mutex<Settings>,
    /// Lyra Rust 原生 agent 后端（进程内运行，不经 Node bridge）。
    pub lyra: Arc<LyraRuntime>,
    /// 中转站连接（服务端 Token 登录、简易模式模型拉取与远程操控通道）。
    pub relay: Arc<RelayManager>,
    pub config_dir: PathBuf,
    /// 用户最近一次活跃时间戳（ms）。
    pub last_activity_ms: Mutex<i64>,
    /// 前端当前打开的会话 id（None = 停在主页）。
    pub active_thread: Mutex<Option<String>>,
    /// 后端可用性检测结果（agent_kind -> 是否可用）。
    pub backend_availability: Mutex<HashMap<String, bool>>,
    /// 编辑历史消息后正在后台等待重发的会话。
    pub pending_prompt_restores: Mutex<HashSet<String>>,
    /// 网页远控尚待处理的权限请求（requestKey -> 原始事件）。
    pub remote_permissions: Mutex<HashMap<String, Value>>,
    /// 有会话运行时阻止系统因空闲自动休眠；最后一个会话结束后自动释放。
    pub sleep_inhibitor: sleep_inhibitor::SleepInhibitor,
}

impl AppState {
    pub fn attach_host(&self, host: &CoreHost) {
        self.lyra.attach_host(host);
        self.relay.attach_host(host);
    }

    /// 某后端在设置里是否启用。Nova Lite 仅保留 Lyra 原生后端。
    pub fn agent_enabled(&self, kind: &AgentKind) -> bool {
        let s = self.settings.lock().unwrap();
        match kind {
            AgentKind::Lyra => s.lyra_enabled,
            _ => false,
        }
    }

    /// 场景里按顺序可用的模型（跳过无效或已关闭的后端）；模型空串 = 后端默认模型。
    pub fn scene_models(&self, scene: settings::Scene) -> Vec<(AgentKind, String)> {
        if self.settings.lock().unwrap().simple_mode {
            return lyra_complete::load_config(&self.config_dir)
                .ok()
                .and_then(|cfg| lyra::presets::server_scene_models(&cfg))
                .and_then(|scenes| {
                    scenes["lightweight"]
                        .as_str()
                        .map(|id| (AgentKind::Lyra, id.to_owned()))
                })
                .into_iter()
                .collect();
        }
        let targets = self.settings.lock().unwrap().scene_models.get(scene).to_vec();
        targets
            .into_iter()
            .filter_map(|t| {
                AgentKind::from_str(t.agent_kind.trim())
                    .map(|kind| (kind, t.model.trim().to_string()))
            })
            .filter(|(kind, _)| self.agent_enabled(kind))
            .collect()
    }

    /// 自动模式里请求失败的模型自动排到场景末尾并落盘，通知前端同步。
    pub fn demote_scene_model(&self, host: &CoreHost, scene: settings::Scene, model: &str) {
        let scenes = {
            let mut settings = self.settings.lock().unwrap();
            if !settings.scene_models.demote(scene, model) {
                return;
            }
            settings.save(&self.config_dir);
            settings.scene_models.clone()
        };
        let _ = host.emit("settings:scene-models", scenes);
    }

    pub fn scene_model(&self, scene: settings::Scene) -> Result<(AgentKind, String), String> {
        self.scene_models(scene).into_iter().next().ok_or_else(|| {
            format!(
                "「{}」场景没有可用模型，请在设置 → 场景模型中配置",
                scene.label()
            )
        })
    }

    /// 轻量化场景里第一个指定了模型的 Lyra 项。
    pub fn lyra_lightweight_model(&self) -> Option<String> {
        self.scene_models(settings::Scene::Lightweight)
            .into_iter()
            .find(|(kind, model)| *kind == AgentKind::Lyra && !model.is_empty())
            .map(|(_, model)| model)
    }

    /// 统一的会话标题生成入口：优先路由到轻量化场景模型。
    pub fn generate_title(
        &self,
        origin: &AgentKind,
        thread_id: String,
        prompt: String,
        fallback: String,
    ) {
        let (agent_raw, model) = self
            .scene_model(settings::Scene::Lightweight)
            .map(|(kind, model)| (kind.as_str().to_string(), model))
            .unwrap_or_default();
        if AgentKind::from_str(&agent_raw) == Some(AgentKind::Lyra)
            && self.agent_enabled(&AgentKind::Lyra)
        {
            self.lyra
                .generate_title_async(thread_id, prompt, fallback, model);
            return;
        }
        if agent_raw.is_empty()
            && origin == &AgentKind::Lyra
            && self.agent_enabled(&AgentKind::Lyra)
        {
            self.lyra
                .generate_title_async(thread_id, prompt, fallback, String::new());
        }
    }
}

// ---------------------------------------------------------------------------
// Runtime Lifecycle: init_runtime & shutdown
// ---------------------------------------------------------------------------

/// 初始化 Nova Lite 核心运行时并返回全局 `CoreHost`。
pub fn init_runtime(rt: tokio::runtime::Handle) -> CoreHost {
    let _enter = rt.enter();
    let dir = host::default_data_dir();
    let _ = std::fs::create_dir_all(&dir);

    // 锚定 Lyra 与内置上下文检索的数据根至 ~/.nova-lite（或 NOVA_DATA_DIR）。
    lyra::set_nova_root(dir.clone());
    crate::nova_tools_native::context::set_data_root(dir.clone());

    let store = ThreadStore::load(dir.clone());
    let thread_trash = ThreadTrashStore::load(&dir);
    let mut projects = ProjectStore::load(&dir);
    if projects.projects.is_empty() && !store.threads.is_empty() {
        let mut sorted: Vec<_> = store.threads.iter().collect();
        sorted.sort_by_key(|t| t.updated_at);
        for t in sorted {
            if !t.cwd.contains(SCRATCH_MARK) && Path::new(&t.cwd).is_dir() {
                projects.touch(&t.cwd);
            }
        }
    }

    let settings = Settings::load(&dir);
    let _ = skills::sync_skills_to_backends(&dir);
    settings.apply_context_retrieval_environment();
    settings.apply_custom_env_vars(&HashMap::new());
    let initial_headless = settings.headless_browser_enabled;
    let lyra_enabled = settings.lyra_enabled;

    let mut usage = usage::UsageLedger::load(&dir);
    usage.bootstrap(&store.threads);
    for thread in &store.threads {
        usage.account(thread);
    }
    usage.reprice_history();
    usage.flush();
    let usage = Arc::new(Mutex::new(usage));
    usage::start(usage.clone());

    let lyra = LyraRuntime::new();
    let relay = RelayManager::new(dir.clone());

    let mut initial_avail = HashMap::new();
    initial_avail.insert(AgentKind::Lyra.as_str().to_string(), true);

    let save_notify = store.save_notify_handle();

    let state = Arc::new(AppState {
        store: Mutex::new(store),
        usage,
        thread_trash: Mutex::new(thread_trash),
        projects: Mutex::new(projects),
        settings: Mutex::new(settings),
        lyra: lyra.clone(),
        relay: relay.clone(),
        config_dir: dir.clone(),
        last_activity_ms: Mutex::new(now_ms()),
        active_thread: Mutex::new(None),
        backend_availability: Mutex::new(initial_avail),
        pending_prompt_restores: Mutex::new(HashSet::new()),
        remote_permissions: Mutex::new(HashMap::new()),
        sleep_inhibitor: sleep_inhibitor::SleepInhibitor::new(),
    });

    let core_host = CoreHost::new(state, rt.clone());

    // 初始化 Chrome 操控与剑来物理键鼠钩子/光标守护
    browser::init(&core_host);
    if initial_headless {
        browser::apply_headless(&core_host, true);
    }
    #[cfg(windows)]
    crate::agent_glow::init(&core_host);

    // 预灌模型列表缓存并后台静默刷新
    if let Some(cached) = model_cache::load(&dir, AgentKind::Lyra.as_str()) {
        lyra.seed_model_options(cached);
    }
    if lyra_enabled {
        lyra.spawn_revalidate_model_options();
    }

    // 后台防抖会话落盘器（600ms 聚合窗口，不阻塞事件流）
    {
        let flush_host = core_host.clone();
        rt.spawn(async move {
            loop {
                save_notify.notified().await;
                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                let snapshot = {
                    let store = flush_host.state().store.lock().unwrap();
                    store.take_persist_snapshot()
                };
                if let Some(mut snapshot) = snapshot {
                    let result = tokio::task::spawn_blocking(move || {
                        let result = ThreadStore::write_persist_snapshot(&mut snapshot);
                        (snapshot, result)
                    })
                    .await;
                    match result {
                        Ok((_, Ok(()))) => {}
                        Ok((snapshot, Err(error))) => {
                            eprintln!("[threads] 后台保存会话失败：{error}");
                            flush_host
                                .state()
                                .store
                                .lock()
                                .unwrap()
                                .retry_persist_snapshot(&snapshot);
                        }
                        Err(error) => {
                            eprintln!("[threads] 后台保存 worker 失败：{error}");
                            flush_host.state().store.lock().unwrap().save();
                        }
                    }
                }
            }
        });
    }

    // 统一核心事件监听：经验轨迹自动落盘 + 远控权限请求缓存 + 任务完成提醒
    register_core_event_listeners(&core_host);

    // 会话定时自动清理 + 衍生文件对账
    spawn_session_auto_cleanup(core_host.clone());
    {
        let cleanup_host = core_host.clone();
        rt.spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60 * 60)).await;
                spawn_session_auto_cleanup(cleanup_host.clone());
            }
        });
    }

    // 启动中转站连接（未配置 token 时自动休眠）与远程操控循环
    relay.restart();
    remote::start(core_host.clone());

    // 启动自动增量更新后台协程（原版 Nova 节奏：启动 3s 后每 10 分钟静默检查暂存 + 每 60s 空闲提示）
    crate::updater::start_background_tasks(core_host.clone());

    core_host
}

/// 优雅关闭核心运行时：停止无头浏览器、恢复剑来系统指针、同步落盘并停止后台任务。
pub fn shutdown(host: &CoreHost) {
    browser::stop_headless(host);
    #[cfg(windows)]
    crate::agent_glow::exit();

    let state = host.state();
    let removed = {
        let mut store = state.store.lock().unwrap();
        let removed = store.purge_ephemeral();
        store.save_now();
        removed
    };
    state.store.lock().unwrap().cleanup_unused_scratch_dirs(
        &removed,
        &state.thread_trash.lock().unwrap(),
    );
    state.usage.lock().unwrap().flush();
    state.lyra.shutdown();
    state.relay.shutdown();
}

/// 监听核心事件总线，驱动工具经验收尾、远控权限缓存与 Win7 任务完成提醒。
fn register_core_event_listeners(host: &CoreHost) {
    let mut rx = host.subscribe_events();
    let listener_host = host.clone();
    host.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => match ev.event.as_str() {
                    acp::EV_TURN => {
                        let Some(tid) = ev.payload["threadId"].as_str().map(str::to_owned) else {
                            continue;
                        };
                        if ev.payload["running"].as_bool().unwrap_or(false) {
                            continue;
                        }
                        let stop_reason = ev.payload["stopReason"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        let keep = matches!(
                            stop_reason.as_str(),
                            "end_turn" | "max_turn_requests"
                        );
                        let (session_id, cwd, title) = listener_host
                            .state()
                            .store
                            .lock()
                            .unwrap()
                            .get(&tid)
                            .map(|t| (t.acp_session_id.clone(), Some(t.cwd.clone()), t.title.clone()))
                            .unwrap_or((None, None, String::new()));

                        // 通知任务完成（Win7 下闪烁未聚焦窗口任务栏 + 广播 nova:notify）
                        if !title.is_empty() && stop_reason != "cancelled" {
                            let body = if stop_reason == "error" {
                                "任务执行出错，点击查看详情"
                            } else {
                                "任务已完成，点击查看结果"
                            };
                            sys_notify::notify_thread_done(
                                &listener_host,
                                &tid,
                                &title,
                                body,
                                acp::EV_NOTIFY_OPEN,
                            );
                        }

                        // 浏览器操作轨迹自动沉淀为工具经验
                        let trail_tid = tid.clone();
                        tokio::task::spawn_blocking(move || {
                            let suffix = cwd
                                .and_then(|c| dunce::canonicalize(c).ok())
                                .map(|c| format!(":{}", c.display()));
                            tool_experience::finish_turn(
                                &tool_experience::dir(),
                                |o| {
                                    tool_experience::owner_matches(
                                        o,
                                        &trail_tid,
                                        session_id.as_deref(),
                                        suffix.as_deref(),
                                    )
                                },
                                keep,
                            );
                        });
                    }
                    acp::EV_PERMISSION => {
                        if let Some(key) = ev.payload["requestKey"].as_str().map(str::to_string) {
                            listener_host
                                .state()
                                .remote_permissions
                                .lock()
                                .unwrap()
                                .insert(key, ev.payload);
                        }
                    }
                    acp::EV_PERMISSION_RESOLVED => {
                        if let Some(key) = ev.payload["requestKey"].as_str() {
                            listener_host
                                .state()
                                .remote_permissions
                                .lock()
                                .unwrap()
                                .remove(key);
                        }
                    }
                    _ => {}
                },
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Running state, Escape Cancellation & Auto-Mode Scene Routing
// ---------------------------------------------------------------------------

pub(crate) fn is_running(state: &AppState, thread: &Thread) -> bool {
    if state
        .pending_prompt_restores
        .lock()
        .unwrap()
        .contains(&thread.id)
    {
        return true;
    }
    match thread.agent_kind {
        AgentKind::Lyra => state.lyra.is_running(&thread.id),
        _ => false,
    }
}

pub(crate) fn running_by_id(state: &AppState, thread_id: &str) -> bool {
    let store = state.store.lock().unwrap();
    let Some(thread) = store.get(thread_id) else {
        return false;
    };
    is_running(state, thread)
}

pub(crate) fn any_session_running(state: &AppState) -> bool {
    let store = state.store.lock().unwrap();
    store.threads.iter().any(|t| is_running(state, t))
}

/// 供 `CoreHost::cancel_active_turn_for_escape` 与剑来物理 Esc 钩子调用：
/// 立即取消当前占用桌面或正在运行剑来工具的会话回合。
pub fn cancel_active_turn_for_escape(host: &CoreHost) {
    let state = host.state();
    let mut threads: Vec<String> = crate::jianlai::desktop_owner()
        .as_deref()
        .and_then(|o| owner_thread(state, o))
        .into_iter()
        .collect();
    {
        let store = state.store.lock().unwrap();
        for t in store.threads.iter().filter(|t| is_running(state, t)) {
            let calling = t
                .items
                .iter()
                .rev()
                .take_while(|i| !matches!(i, Item::User { .. }))
                .any(|i| {
                    matches!(
                        i,
                        Item::Tool { call, .. }
                            if matches!(call.status.as_str(), "pending" | "in_progress")
                                && call.title.to_lowercase().contains("jianlai")
                    )
                });
            if calling && !threads.contains(&t.id) {
                threads.push(t.id.clone());
            }
        }
        if threads.is_empty() {
            if let Some(active) = state.active_thread.lock().unwrap().clone() {
                if store.get(&active).is_some_and(|t| is_running(state, t)) {
                    threads.push(active);
                }
            }
        }
    }
    if threads.is_empty() {
        return;
    }
    let cancel_host = host.clone();
    host.spawn(async move {
        for tid in threads {
            let _ = cancel_turn(&cancel_host, tid, Some("escape".into()), None).await;
        }
    });
}

/// 自动模式会话的场景范围。
#[derive(Debug, PartialEq)]
pub(crate) struct AutoScope {
    pub scene: settings::Scene,
    pub covered: Vec<settings::Scene>,
    pub handoff: Vec<settings::Scene>,
}

impl AutoScope {
    pub fn desktop(&self) -> bool {
        self.covered.contains(&settings::Scene::Computer)
    }
}

fn scope_of(
    scene: settings::Scene,
    current: &(AgentKind, String),
    first: impl Fn(settings::Scene) -> Option<(AgentKind, String)>,
) -> AutoScope {
    let mut covered = vec![scene];
    let mut handoff = Vec::new();
    for other in settings::Scene::ALL.into_iter().filter(|s| *s != scene) {
        match first(other) {
            Some(target) if target == *current => covered.push(other),
            Some(_) if other != settings::Scene::Lightweight => handoff.push(other),
            _ => {}
        }
    }
    AutoScope {
        scene,
        covered,
        handoff,
    }
}

pub(crate) fn auto_scope(state: &AppState, thread_id: &str) -> Option<AutoScope> {
    if state.settings.lock().unwrap().simple_mode {
        return None;
    }
    let (scene, current) = {
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id)?;
        let scene = thread
            .auto_scene
            .as_deref()
            .and_then(settings::Scene::parse)?;
        (
            scene,
            (
                thread.agent_kind.clone(),
                thread.model.clone().unwrap_or_default(),
            ),
        )
    };
    Some(scope_of(scene, &current, |s| state.scene_model(s).ok()))
}

/// 工具调用方 -> 会话 ID。
pub(crate) fn owner_thread(state: &AppState, owner: &str) -> Option<String> {
    if let Some(id) = owner.strip_prefix("thread:") {
        return Some(id.into());
    }
    let session = Path::new(owner).file_name()?.to_str()?;
    let store = state.store.lock().unwrap();
    store
        .threads
        .iter()
        .find(|t| t.acp_session_id.as_deref() == Some(session))
        .map(|t| t.id.clone())
}

fn auto_mode_context(scope: &AutoScope, projects: &[String]) -> Option<String> {
    if scope.handoff.is_empty() {
        return None;
    }
    let list = projects
        .iter()
        .filter(|p| Path::new(p).is_dir())
        .map(|p| format!("- {p}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!(
        "[Nova 自动模式] 场景切换使用内部工具 switch_scene(scene=当前开放的场景, message=\"目标、约束和完成标准\")，\
         在本会话内临时换模型，带着全部上下文继续。message 要写清目标、约束和完成标准。\
         默认由目标场景完成剩余任务并直接交付，不为收尾或重复总结切回轻量模型。只有调用方确有必须继续的工作时，才在 resume 参数写明具体后续工作；届时自动恢复调用方继续。\
         最终完成、出错或取消时仅还原初始模型配置，不额外请求模型，无需自行切回。\
         场景切换不创建子会话；不要向用户提及模型切换，不要为切换结束用户任务。\
         任务涉及的项目可从下列目录中选择。任务主要在其中某个非当前工作目录的项目里进行时，建议先单独调用 change_working_directory 切过去，再用相对路径操作，尽量不要靠绝对路径跨项目读写；不要给 switch_scene 传 cwd：\n{}",
        if list.is_empty() {
            "（暂无项目）".into()
        } else {
            list
        }
    ))
}

// ---------------------------------------------------------------------------
// Session Auto-Cleanup & Derived File Sweep
// ---------------------------------------------------------------------------

fn is_starrable_thread(thread: &Thread) -> bool {
    thread.roaming_role.is_none()
}

fn is_normal_thread_for_auto_cleanup(thread: &Thread) -> bool {
    !thread.experience_thread && !thread.starred
}

fn is_hidden_auto_thread_expired(thread: &Thread, now: i64, hours: u32) -> bool {
    thread.employee_thread && session_cleanup_is_expired(thread.updated_at, now, hours)
}

fn valid_lyra_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn lyra_session_file_id(name: &str) -> Option<&str> {
    [
        ".pending.pending.tmp",
        ".slim.json",
        ".pending.json",
        ".context.json.tmp",
        ".context.json",
        ".errors.jsonl",
        ".jsonl",
        ".json",
    ]
    .iter()
    .find_map(|suffix| name.strip_suffix(suffix))
    .filter(|id| valid_lyra_session_id(id))
}

fn file_is_expired(path: &Path, now: i64, hours: u32) -> bool {
    let modified_ms = path
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_millis()).ok());
    modified_ms.is_some_and(|ms| session_cleanup_is_expired(ms, now, hours))
}

fn cleanup_lyra_session_files(
    data_dir: &Path,
    removed: &[Thread],
    retained_session_ids: &HashSet<String>,
) {
    let session_root = data_dir.join("alkaid").join("sessions");
    let tool_results_root = data_dir.join("alkaid").join("tool-results");
    let session_ids: HashSet<&str> = removed
        .iter()
        .filter(|thread| thread.agent_kind == AgentKind::Lyra)
        .filter_map(|thread| thread.acp_session_id.as_deref())
        .filter(|id| valid_lyra_session_id(id) && !retained_session_ids.contains(*id))
        .collect();
    for id in session_ids {
        for file_name in [
            format!("{id}.json"),
            format!("{id}.slim.json"),
            format!("{id}.pending.json"),
            format!("{id}.pending.pending.tmp"),
            format!("{id}.jsonl"),
            format!("{id}.context.json"),
            format!("{id}.context.json.tmp"),
            format!("{id}.errors.jsonl"),
        ] {
            let path = session_root.join(file_name);
            let _ = std::fs::remove_file(&path);
        }
        let _ = std::fs::remove_dir_all(tool_results_root.join(id));
    }
}

pub(crate) fn sweep_expired_entries(dir: &Path, now: i64, hours: u32) {
    for path in std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
    {
        let expired = file_is_expired(&path, now, hours)
            && (!path.is_dir()
                || std::fs::read_dir(&path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .all(|entry| file_is_expired(&entry.path(), now, hours)));
        if !expired {
            continue;
        }
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
}

fn sweep_orphan_lyra_session_files(
    data_dir: &Path,
    retained_session_ids: &HashSet<String>,
    now: i64,
    hours: u32,
) {
    let sessions_root = data_dir.join("alkaid").join("sessions");
    if let Ok(entries) = std::fs::read_dir(&sessions_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(id) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(lyra_session_file_id)
            else {
                continue;
            };
            if retained_session_ids.contains(id) || !file_is_expired(&path, now, hours) {
                continue;
            }
            let _ = std::fs::remove_file(&path);
        }
    }
    let tool_results_root = data_dir.join("alkaid").join("tool-results");
    if let Ok(entries) = std::fs::read_dir(&tool_results_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !valid_lyra_session_id(id)
                || retained_session_ids.contains(id)
                || !file_is_expired(&path, now, hours)
            {
                continue;
            }
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn sweep_derived_files(data_dir: &Path, sessions: &HashSet<String>, now: i64) {
    const GRACE_HOURS: u32 = 24;
    const WEEK: u32 = 24 * 7;
    static LAST_SWEEP: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let last = LAST_SWEEP.load(Ordering::Relaxed);
    if last != 0 && now - last < i64::from(GRACE_HOURS) * 3_600_000 {
        return;
    }
    LAST_SWEEP.store(now, Ordering::Relaxed);
    sweep_orphan_lyra_session_files(data_dir, sessions, now, GRACE_HOURS);
    sweep_expired_entries(&data_dir.join("browser-shots"), now, WEEK);
    sweep_expired_entries(&data_dir.join("desktop-shots"), now, WEEK);
    sweep_expired_entries(&data_dir.join("uploads"), now, WEEK);
    sweep_expired_entries(&data_dir.join("codemap-v3-native"), now, 24 * 30);
}

fn run_session_auto_cleanup(host: &CoreHost) -> usize {
    let state = host.state();
    let (enabled, hours) = {
        let settings = state.settings.lock().unwrap();
        (
            settings.session_auto_cleanup_enabled,
            settings.session_auto_cleanup_hours,
        )
    };
    let legacy: Vec<String> = state
        .store
        .lock()
        .unwrap()
        .threads
        .iter()
        .filter(|thread| thread.experience_thread)
        .map(|thread| thread.id.clone())
        .collect();
    if !legacy.is_empty() {
        let deletable = collect_deletable_thread_ids(state, legacy, false);
        remove_threads(host, deletable);
    }
    let now = now_ms();
    let hidden: Vec<String> = state
        .store
        .lock()
        .unwrap()
        .threads
        .iter()
        .filter(|thread| is_hidden_auto_thread_expired(thread, now, hours))
        .map(|thread| thread.id.clone())
        .collect();
    if !hidden.is_empty() {
        let deletable = collect_deletable_thread_ids(state, hidden, false);
        remove_threads(host, deletable);
    }
    let permanently_removed = if enabled {
        state.thread_trash.lock().unwrap().purge_expired(now, hours)
    } else {
        Vec::new()
    };
    let retained_session_ids: HashSet<String> = {
        let store = state.store.lock().unwrap();
        let trash = state.thread_trash.lock().unwrap();
        store
            .threads
            .iter()
            .filter_map(|thread| thread.acp_session_id.clone())
            .chain(trash.session_ids())
            .collect()
    };
    cleanup_lyra_session_files(&state.config_dir, &permanently_removed, &retained_session_ids);
    sweep_derived_files(&state.config_dir, &retained_session_ids, now);
    state.store.lock().unwrap().cleanup_unused_scratch_dirs(
        &permanently_removed,
        &state.thread_trash.lock().unwrap(),
    );
    if !enabled {
        return 0;
    }
    let thread_ids: Vec<String> = {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|thread| {
                is_normal_thread_for_auto_cleanup(thread)
                    && session_cleanup_is_expired(thread.updated_at, now, hours)
            })
            .map(|thread| thread.id.clone())
            .collect()
    };
    let deletable = collect_deletable_thread_ids(state, thread_ids, true);
    let threads: Vec<Thread> = {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|thread| deletable.contains(&thread.id))
            .cloned()
            .collect()
    };
    if threads.is_empty() {
        return 0;
    }
    if let Err(error) = state
        .thread_trash
        .lock()
        .unwrap()
        .move_to_trash(threads, now)
    {
        eprintln!("[session-cleanup] 移入回收站失败：{error}");
        return 0;
    }
    remove_threads(host, deletable).len()
}

static SESSION_CLEANUP_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn spawn_session_auto_cleanup(host: CoreHost) {
    tokio::task::spawn_blocking(move || {
        if SESSION_CLEANUP_IN_FLIGHT.swap(true, Ordering::Acquire) {
            return;
        }
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                SESSION_CLEANUP_IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _done = Done;
        run_session_auto_cleanup(&host);
    });
}

// ---------------------------------------------------------------------------
// Core Domain Operations
// ---------------------------------------------------------------------------

fn thread_metas(state: &AppState) -> Vec<ThreadMeta> {
    let show_mcp = state.settings.lock().unwrap().show_automation_mcp_sessions;
    let store = state.store.lock().unwrap();
    let mut metas: Vec<ThreadMeta> = store
        .threads
        .iter()
        .filter(|t| t.visible_in_history(show_mcp) && !t.terminal_thread)
        .map(|t| ThreadMeta {
            id: t.id.clone(),
            title: t.title.clone(),
            cwd: t.cwd.clone(),
            agent_kind: t.agent_kind.clone(),
            model: t.model.clone(),
            created_at: t.created_at,
            updated_at: t.updated_at,
            running: is_running(state, t),
            ephemeral: t.ephemeral,
            starred: t.starred,
            unread_turns: t.unread_turns,
            roaming_role: t.roaming_role.clone(),
            roaming_peer_name: t.roaming_peer_name.clone(),
            worktree: t.worktree.clone(),
            experience_thread: t.experience_thread,
            employee_thread: t.employee_thread,
            subagent: t.subagent,
            terminal_thread: t.terminal_thread,
            terminal_config: t.terminal_config.clone(),
            agy_conversation_id: t.agy_conversation_id.clone(),
            devin_session_id: t.devin_session_id.clone(),
            parent_thread_id: t.parent_thread_id.clone(),
            stage_source_thread_id: t.stage_source_thread_id.clone(),
            auto_scene: t.auto_scene.clone(),
        })
        .collect();
    metas.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    metas
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProjectEntry {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<Value>,
}

pub(crate) fn project_path_key(path: &str) -> String {
    #[cfg(windows)]
    {
        path.trim()
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

fn local_project_entries(state: &AppState) -> Vec<ProjectEntry> {
    let thread_cwds: Vec<String> = {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|t| !t.is_roaming_guest())
            .map(|t| t.cwd.clone())
            .filter(|c| !c.is_empty() && !c.contains(SCRATCH_MARK))
            .collect()
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut paths: Vec<String> = Vec::new();
    {
        let projects = state.projects.lock().unwrap();
        for p in projects.projects.iter() {
            if seen.insert(project_path_key(p)) {
                paths.push(p.clone());
            }
        }
    }
    for c in thread_cwds {
        if seen.insert(project_path_key(&c)) {
            paths.push(c);
        }
    }
    paths
        .into_iter()
        .filter(|p| Path::new(p).is_dir())
        .map(|p| ProjectEntry {
            path: p,
            worktree: None,
        })
        .collect()
}

fn clean_frontmatter_value(value: &str) -> String {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn frontmatter_value(contents: &str, key: &str) -> Option<String> {
    let mut lines = contents.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim() == key {
            let value = clean_frontmatter_value(v);
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn collect_skill_files(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let skill = dir.join("SKILL.md");
    if skill.is_file() {
        files.push(skill);
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') && name != ".system" {
            continue;
        }
        collect_skill_files(&path, depth - 1, files);
    }
}

fn list_lyra_skill_commands(config_dir: &Path) -> Vec<Value> {
    let mut files = Vec::new();
    collect_skill_files(&config_dir.join("alkaid").join("skills"), 4, &mut files);
    collect_skill_files(&config_dir.join("skills"), 4, &mut files);
    let mut skills: HashMap<String, Value> = HashMap::new();
    for file in files {
        let Ok(contents) = std::fs::read_to_string(&file) else {
            continue;
        };
        let fallback = file
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let name = frontmatter_value(&contents, "name").unwrap_or(fallback);
        if name.is_empty() {
            continue;
        }
        let description = frontmatter_value(&contents, "description")
            .unwrap_or_else(|| "Lyra skill".to_string());
        let command_name = format!("skill:{name}");
        skills.entry(command_name.clone()).or_insert_with(|| {
            json!({
                "name": command_name,
                "description": description,
                "kind": "skill",
                "input": format!("/skill:{name} ")
            })
        });
    }
    let mut values: Vec<_> = skills.into_values().collect();
    values.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["name"].as_str().unwrap_or_default())
    });
    values
}

fn expand_thread_tree_ids(state: &AppState, roots: &[String]) -> Vec<String> {
    let store = state.store.lock().unwrap();
    let mut seen: HashSet<String> = roots.iter().cloned().collect();
    let mut changed = true;
    while changed {
        changed = false;
        for t in &store.threads {
            if let Some(parent) = &t.parent_thread_id {
                if seen.contains(parent) && seen.insert(t.id.clone()) {
                    changed = true;
                }
            }
        }
    }
    seen.into_iter().collect()
}

fn collect_deletable_thread_ids(
    state: &AppState,
    thread_ids: Vec<String>,
    preserve_starred: bool,
) -> Vec<String> {
    let starred_thread_ids: HashSet<String> = if preserve_starred {
        let store = state.store.lock().unwrap();
        store
            .threads
            .iter()
            .filter(|thread| thread.starred)
            .map(|thread| thread.id.clone())
            .collect()
    } else {
        HashSet::new()
    };
    let roots: Vec<String> = thread_ids
        .into_iter()
        .filter(|id| !running_by_id(state, id))
        .collect();
    let mut delete_set: HashSet<String> = HashSet::new();
    for root in roots {
        if delete_set.contains(&root) {
            continue;
        }
        let tree = expand_thread_tree_ids(state, std::slice::from_ref(&root));
        if tree.iter().any(|id| running_by_id(state, id)) {
            continue;
        }
        if preserve_starred && tree.iter().any(|id| starred_thread_ids.contains(id)) {
            continue;
        }
        delete_set.extend(tree);
    }
    delete_set.into_iter().collect()
}

fn remove_threads(host: &CoreHost, deletable: Vec<String>) -> Vec<Thread> {
    let state = host.state();
    let (removed, retained_session_ids) = {
        let mut store = state.store.lock().unwrap();
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut store.threads)
            .into_iter()
            .partition(|thread| deletable.contains(&thread.id));
        let retained_session_ids: Vec<_> = kept
            .iter()
            .filter_map(|thread| thread.acp_session_id.clone())
            .collect();
        store.threads = kept;
        store.save();
        let mut usage = state.usage.lock().unwrap();
        for thread in &removed {
            usage.account(thread);
        }
        (removed, retained_session_ids)
    };
    state.usage.lock().unwrap().flush();
    for thread in &removed {
        state.lyra.forget_session_of_thread(&thread.id);
        browser::release_thread(host, &thread.id);
    }
    let trashed_session_ids: HashSet<String> = state
        .thread_trash
        .lock()
        .unwrap()
        .session_ids()
        .into_iter()
        .collect();
    let retained_session_ids: HashSet<String> = retained_session_ids
        .into_iter()
        .chain(trashed_session_ids)
        .collect();
    cleanup_lyra_session_files(&state.config_dir, &removed, &retained_session_ids);
    state.store.lock().unwrap().cleanup_unused_scratch_dirs(
        &removed,
        &state.thread_trash.lock().unwrap(),
    );
    let _ = host.emit(acp::EV_THREADS, json!({}));
    removed
}

pub(crate) fn delete_thread(host: &CoreHost, thread_id: String) -> Result<(), String> {
    let state = host.state();
    let delete_ids = expand_thread_tree_ids(state, std::slice::from_ref(&thread_id));
    if delete_ids.iter().any(|id| running_by_id(state, id)) {
        return Err("会话树中有运行中的会话，请先停止".into());
    }
    remove_threads(host, delete_ids);
    Ok(())
}

pub(crate) fn dispatch_prompt(
    host: &CoreHost,
    thread_id: String,
    text: String,
    images: Vec<PromptImage>,
) -> Result<(), String> {
    lyra::session::resume_for_thread(&thread_id);
    dispatch_scene_prompt(host, thread_id, text, images)
}

fn dispatch_scene_prompt(
    host: &CoreHost,
    thread_id: String,
    text: String,
    images: Vec<PromptImage>,
) -> Result<(), String> {
    let state = host.state();
    let text = text.trim().to_string();
    if text.is_empty() && images.is_empty() {
        return Err("内容不能为空".into());
    }
    let agent_kind = {
        let store = state.store.lock().unwrap();
        let t = store.get(&thread_id).ok_or("线程不存在")?;
        if t.subagent {
            return Err("分身执行记录只读，请回主会话调度".into());
        }
        if t.terminal_thread {
            return Err("终端会话不支持发送 AI 消息".into());
        }
        if !t.agent_kind.is_supported() {
            return Err("此会话的后端已移除，请先切换到可用后端".into());
        }
        t.agent_kind.clone()
    };
    if remote::route_fire_command(host, &thread_id, &text, &images)? {
        return Ok(());
    }
    let projects: Vec<String> = state
        .projects
        .lock()
        .unwrap()
        .projects
        .iter()
        .take(50)
        .cloned()
        .collect();
    let auto = auto_scope(state, &thread_id);
    {
        let mut store = state.store.lock().unwrap();
        let source_id = store
            .get(&thread_id)
            .and_then(|thread| thread.stage_source_thread_id.clone());
        let stage_context = if let Some(source_id) = source_id {
            Some(
                store
                    .get(&source_id)
                    .map(render_stage_context)
                    .ok_or("Stage 引用的源会话不存在")?,
            )
        } else {
            None
        };
        let first_message = store.get(&thread_id).is_some_and(|t| {
            t.handoff_from.is_some()
                || !t.items.iter().any(|item| matches!(item, Item::User { .. }))
        });
        let auto_context = auto
            .as_ref()
            .filter(|_| first_message)
            .and_then(|scope| auto_mode_context(scope, &projects));
        let context = [stage_context, auto_context]
            .into_iter()
            .flatten()
            .reduce(|a, b| format!("{a}\n\n{b}"));
        if let Some(thread) = store.get_mut(&thread_id) {
            thread.pending_stage_context = context;
        }
    }
    match agent_kind {
        AgentKind::Lyra => {
            let mgr = state.lyra.clone();
            if mgr.is_running(&thread_id) {
                host.spawn(async move {
                    mgr.steer_prompt(thread_id, text, images).await;
                });
            } else {
                host.spawn(async move {
                    mgr.run_prompt(thread_id, text, images).await;
                });
            }
            Ok(())
        }
        _ => Err("此会话的后端已移除，请先切换到可用后端".into()),
    }
}

fn auto_cancel_thread_ids(threads: &[Thread], thread_id: &str) -> Vec<String> {
    let automatic: HashMap<&str, &Thread> = threads
        .iter()
        .filter(|t| t.auto_scene.is_some() && !t.subagent)
        .map(|t| (t.id.as_str(), t))
        .collect();
    let Some(mut root) = automatic.get(thread_id).map(|t| t.id.as_str()) else {
        return vec![thread_id.to_string()];
    };
    let mut ancestors = HashSet::from([root]);
    while let Some(parent) = automatic[root]
        .stage_source_thread_id
        .as_deref()
        .filter(|p| automatic.contains_key(p))
    {
        if !ancestors.insert(parent) {
            break;
        }
        root = parent;
    }
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for thread in threads.iter().filter(|t| automatic.contains_key(t.id.as_str())) {
        if let Some(parent) = thread.stage_source_thread_id.as_deref() {
            children.entry(parent).or_default().push(&thread.id);
        }
    }
    let mut ids = vec![root];
    let mut seen = HashSet::from([root]);
    let mut index = 0;
    while index < ids.len() {
        if let Some(descendants) = children.get(ids[index]) {
            for &id in descendants {
                if seen.insert(id) {
                    ids.push(id);
                }
            }
        }
        index += 1;
    }
    ids.into_iter().map(str::to_string).collect()
}

pub(crate) async fn cancel_turn(
    host: &CoreHost,
    thread_id: String,
    _stop_reason: Option<String>,
    _delete_work: Option<bool>,
) -> Result<(), String> {
    let state = host.state();
    let ids = {
        let store = state.store.lock().unwrap();
        if store.get(&thread_id).is_some_and(|t| t.subagent) {
            return Err("分身执行记录只读，无法取消".into());
        }
        auto_cancel_thread_ids(&store.threads, &thread_id)
    };
    let targets: Vec<_> = ids
        .into_iter()
        .filter(|id| id == &thread_id || running_by_id(state, id))
        .collect();
    let results = futures_util::future::join_all(
        targets
            .into_iter()
            .map(|id| cancel_single_turn(host, id)),
    )
    .await;
    results.into_iter().collect()
}

async fn cancel_single_turn(host: &CoreHost, thread_id: String) -> Result<(), String> {
    let state = host.state();
    if state
        .pending_prompt_restores
        .lock()
        .unwrap()
        .remove(&thread_id)
    {
        state.sleep_inhibitor.set_running(&thread_id, false);
        let _ = host.emit(
            acp::EV_TURN,
            json!({ "threadId": thread_id, "running": false, "stopReason": "cancelled" }),
        );
        return Ok(());
    }
    let kind = {
        let store = state.store.lock().unwrap();
        store
            .get(&thread_id)
            .ok_or_else(|| "线程不存在".to_string())?
            .agent_kind
            .clone()
    };
    if kind == AgentKind::Lyra {
        state.lyra.cancel(&thread_id).await;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// File / OS / Attachment / Revert Helpers
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn explorer_path(path: &str) -> String {
    let path = path.replace('/', "\\");
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_string()
    }
}

fn scratch_dir() -> Result<String, String> {
    let name = format!(
        "{}-{}",
        chrono::Local::now().format("%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().to_string()[..4]
    );
    let dir = std::env::temp_dir().join(SCRATCH_MARK).join(name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    Ok(dir.to_string_lossy().to_string())
}

fn clipboard_image() -> Option<PromptImage> {
    let bytes = clipboard::image_png()?;
    use base64::Engine as _;
    let size = bytes.len() as u64;
    Some(PromptImage {
        name: "粘贴的图片.png".into(),
        mime_type: "image/png".into(),
        data: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
        uri: None,
        size: Some(size),
    })
}

fn guess_attachment_mime_type(name: &str) -> String {
    let ext = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "json" => "application/json",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "html" => "text/html",
        "css" => "text/css",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    };
    mime.to_string()
}

fn read_local_attachment(path: String) -> Result<PromptImage, String> {
    const MAX_SIZE: u64 = 20 * 1024 * 1024;
    let abs = PathBuf::from(&path);
    let meta = std::fs::metadata(&abs).map_err(|error| format!("读取文件失败：{error}"))?;
    if !meta.is_file() {
        return Err("只能选择文件作为附件".into());
    }
    if meta.len() > MAX_SIZE {
        return Err("附件过大：单个附件不能超过 20MB".into());
    }
    let bytes = std::fs::read(&abs).map_err(|error| format!("读取文件失败：{error}"))?;
    let name = abs
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("attachment")
        .to_string();
    use base64::Engine as _;
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(PromptImage {
        mime_type: guess_attachment_mime_type(&name),
        name,
        data: Some(data),
        uri: None,
        size: Some(meta.len()),
    })
}

fn open_in_editor(
    state: &AppState,
    thread_id: String,
    path: String,
    line: Option<u32>,
) -> Result<(), String> {
    let cwd = {
        let store = state.store.lock().unwrap();
        store.get(&thread_id).ok_or("线程不存在")?.cwd.clone()
    };
    let editor = state.settings.lock().unwrap().editor.trim().to_string();
    if editor.is_empty() {
        return Err("未配置编辑器，请在设置中填写（如 cursor / code / zed）".into());
    }
    #[cfg(windows)]
    let path = explorer_path(&path);
    let abs = {
        let p = Path::new(&path);
        if p.is_absolute() {
            path.clone()
        } else {
            Path::new(&cwd).join(p).to_string_lossy().to_string()
        }
    };
    if !Path::new(&abs).exists() {
        return Err(format!("文件不存在：{abs}"));
    }
    let scratch = cwd.contains(SCRATCH_MARK);
    let in_project = dunce::canonicalize(&abs)
        .ok()
        .zip(dunce::canonicalize(&cwd).ok())
        .is_some_and(|(file, project)| file.starts_with(project));
    let loc = match line {
        Some(l) => format!("{abs}:{l}"),
        None => abs.clone(),
    };
    let mut args: Vec<String> = Vec::new();
    if editor.to_lowercase().contains("zed") {
        if !scratch && in_project {
            args.push(cwd);
        }
        args.push(loc);
    } else {
        if !scratch && in_project {
            args.push(cwd);
        }
        args.push("--goto".into());
        args.push(loc);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("cmd");
        cmd.arg("/C").arg(&editor).args(&args);
        cmd.creation_flags(0x0800_0000);
        cmd.spawn().map_err(|e| format!("启动编辑器失败：{e}"))?;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new(&editor)
            .args(&args)
            .spawn()
            .map_err(|e| format!("启动编辑器失败：{e}"))?;
    }
    Ok(())
}

fn open_path_default(abs: &Path) -> Result<(), String> {
    let abs = dunce::simplified(abs);
    if !abs.is_file() {
        return Err(format!("文件不存在：{}", abs.to_string_lossy()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("rundll32.exe");
        cmd.arg("url.dll,FileProtocolHandler").arg(abs);
        cmd.creation_flags(0x0800_0000);
        cmd.spawn().map_err(|e| format!("打开文件失败：{e}"))?;
    }
    #[cfg(target_os = "macos")]
    std::process::Command::new("open")
        .arg(abs)
        .spawn()
        .map_err(|e| format!("打开文件失败：{e}"))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    std::process::Command::new("xdg-open")
        .arg(abs)
        .spawn()
        .map_err(|e| format!("打开文件失败：{e}"))?;
    Ok(())
}

fn open_in_explorer(path: String) -> Result<(), String> {
    #[cfg(windows)]
    let path = explorer_path(&path);
    let path = PathBuf::from(path);
    #[cfg(windows)]
    {
        if path.is_dir() {
            std::process::Command::new("explorer")
                .arg(&path)
                .spawn()
                .map_err(|e| format!("打开资源管理器失败：{e}"))?;
            return Ok(());
        }
        if path.is_file() {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", path.to_string_lossy()))
                .spawn()
                .map_err(|e| format!("打开资源管理器失败：{e}"))?;
            return Ok(());
        }
        if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            std::process::Command::new("explorer")
                .arg(parent)
                .spawn()
                .map_err(|e| format!("打开资源管理器失败：{e}"))?;
            return Ok(());
        }
        Err(format!("路径不存在：{}", path.to_string_lossy()))
    }
    #[cfg(target_os = "macos")]
    {
        if path.is_file() {
            std::process::Command::new("open")
                .args(["-R", &path.to_string_lossy()])
                .spawn()
                .map_err(|e| format!("打开 Finder 失败：{e}"))?;
            return Ok(());
        }
        let target = if path.is_dir() {
            path.as_path()
        } else if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            parent
        } else {
            return Err(format!("路径不存在：{}", path.to_string_lossy()));
        };
        std::process::Command::new("open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("打开 Finder 失败：{e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if path.is_dir() {
            path.as_path()
        } else if path.is_file() {
            path.parent().unwrap_or(path.as_path())
        } else if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            parent
        } else {
            return Err(format!("路径不存在：{}", path.to_string_lossy()));
        };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("打开文件管理器失败：{e}"))?;
        Ok(())
    }
}

fn open_in_terminal(path: String) -> Result<(), String> {
    #[cfg(windows)]
    let path = explorer_path(&path);
    if !Path::new(&path).is_dir() {
        return Err(format!("目录不存在：{path}"));
    }
    #[cfg(windows)]
    {
        if std::process::Command::new("wt.exe")
            .args(["-d", &path])
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "start", "cmd", "/K", "cd", "/d", &path]);
        cmd.creation_flags(0x0800_0000);
        cmd.spawn().map_err(|e| format!("打开终端失败：{e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "tell application \"Terminal\" to do script \"cd \\\"{escaped}\\\" && clear\"\ntell application \"Terminal\" to activate"
        );
        std::process::Command::new("osascript")
            .args(["-e", &script])
            .spawn()
            .map_err(|e| format!("打开终端失败：{e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for term in ["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"] {
            let mut cmd = std::process::Command::new(term);
            if term == "gnome-terminal" {
                cmd.args(["--working-directory", &path]);
            } else {
                cmd.current_dir(&path);
            }
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
        Err("未找到可用终端".into())
    }
}

fn open_url(url: String) -> Result<(), String> {
    let url = url.trim().to_string();
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("只支持打开 http/https 链接".into());
    }
    if url.chars().any(|c| c.is_control()) {
        return Err("链接包含非法字符".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", &url]);
        cmd.creation_flags(0x0800_0000);
        cmd.spawn().map_err(|e| format!("打开浏览器失败：{e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败：{e}"))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败：{e}"))?;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertChange {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

fn revert_file_changes(
    host: &CoreHost,
    thread_id: String,
    changes: Vec<RevertChange>,
) -> Result<Value, String> {
    let state = host.state();
    let cwd = {
        let store = state.store.lock().unwrap();
        store.get(&thread_id).ok_or("线程不存在")?.cwd.clone()
    };
    let norm = |s: &str| s.replace("\r\n", "\n");
    let mut reverted: Vec<String> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for ch in &changes {
        let p = Path::new(&ch.path);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(&cwd).join(p)
        };
        let name = ch.path.clone();
        let current = std::fs::read_to_string(&abs).unwrap_or_default();
        if current != ch.new_text && norm(&current) != norm(&ch.new_text) {
            conflicts.push(name);
            continue;
        }
        let result = match &ch.old_text {
            None => std::fs::remove_file(&abs),
            Some(text) => std::fs::write(&abs, text),
        };
        match result {
            Ok(()) => reverted.push(name),
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    {
        let mut msg = format!("已撤销 {} 个文件的改动", reverted.len());
        if !conflicts.is_empty() {
            msg.push_str(&format!(
                "；{} 个文件因已被后续修改跳过：{}",
                conflicts.len(),
                conflicts.join("、")
            ));
        }
        if !errors.is_empty() {
            msg.push_str(&format!("；失败：{}", errors.join("、")));
        }
        let level = if conflicts.is_empty() && errors.is_empty() {
            "info"
        } else {
            "warn"
        };
        let mut store = state.store.lock().unwrap();
        if let Some(thread) = store.get_mut(&thread_id) {
            let item = thread.push_system(msg, level);
            store.save();
            let _ = host.emit(
                acp::EV_UPDATE,
                json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }),
            );
        }
    }
    let _ = host.emit(acp::EV_THREADS, json!({}));
    Ok(json!({ "reverted": reverted, "conflicts": conflicts, "errors": errors }))
}

fn get_lyra_config() -> Result<Value, String> {
    let path = lyra::config::nova_root().join("alkaid").join("config.jsonc");
    match std::fs::read_to_string(&path) {
        Ok(text) => lyra_complete::parse_jsonc(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({ "provider": {} })),
        Err(error) => Err(format!("读取 Lyra 配置失败：{error}")),
    }
}

fn allow_simple_mode_lyra_save(current: &Value, next: &Value) -> bool {
    let has_server_support_now = current["provider"]
        .as_object()
        .is_some_and(|m| m.values().any(|p| p["preset"] == "server-support"));
    if has_server_support_now {
        return false;
    }
    let Some(next_map) = next["provider"].as_object() else {
        return false;
    };
    let cur_map = current["provider"].as_object();
    let adds_server_support = next_map.values().any(|v| v["preset"] == "server-support");
    let preserves_existing = cur_map.map_or(true, |m| {
        m.iter().all(|(k, v)| next_map.get(k) == Some(v))
    });
    let no_other_changes = next_map.iter().all(|(k, v)| {
        v["preset"] == "server-support" || cur_map.and_then(|m| m.get(k)) == Some(v)
    });
    adds_server_support && preserves_existing && no_other_changes
}

fn save_lyra_config(state: &AppState, config: Value) -> Result<(), String> {
    if state.settings.lock().unwrap().simple_mode {
        // 简易模式默认开启时，允许首次登录向导自动补齐 `server-support` 预设 provider；
        // 禁止在简易模式下修改或添加其它自定义 provider。
        let current = get_lyra_config().unwrap_or_else(|_| json!({ "provider": {} }));
        if !allow_simple_mode_lyra_save(&current, &config) {
            return Err("简易模式下无法修改 Provider 配置".into());
        }
    }
    if !config.get("provider").is_some_and(Value::is_object) {
        return Err("Lyra 配置缺少 provider".into());
    }
    lyra::mcp::validate_config(&config)?;
    lyra::config::validate_context_rules(&config)?;
    let dir = lyra::config::nova_root().join("alkaid");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 Lyra 配置目录失败：{e}"))?;
    let path = dir.join("config.jsonc");
    if let Ok(text) = std::fs::read_to_string(&path) {
        if serde_json::from_str::<Value>(&text).is_err() {
            std::fs::write(dir.join("config.jsonc.bak"), text)
                .map_err(|e| format!("备份 Lyra 配置失败：{e}"))?;
        }
    }
    let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    let tmp = dir.join("config.jsonc.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("写入 Lyra 配置失败：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("写入 Lyra 配置失败：{e}"))?;
    state.lyra.notify_config_changed();
    Ok(())
}

async fn apply_runtime_settings(
    host: &CoreHost,
    mut settings: Settings,
    persist: bool,
) -> Result<(), String> {
    let state = host.state();
    let validate_scenes = {
        let old = state.settings.lock().unwrap();
        settings.simple_mode && (!old.simple_mode || settings.scene_models != old.scene_models)
    };
    if validate_scenes {
        let scenes =
            lyra::presets::server_scene_models(&lyra_complete::load_config(&state.config_dir)?)
                .ok_or("中转站尚未指定可用模型")?;
        if !settings::Scene::ALL.iter().all(|scene| {
            matches!(
                settings.scene_models.get(*scene),
                [target] if target.agent_kind == "lyra" && scenes["lightweight"].as_str() == Some(target.model.as_str())
            )
        }) {
            return Err("简易模式的场景模型由中转站管理".into());
        }
    }
    settings.session_auto_cleanup_hours = settings.session_auto_cleanup_hours.max(1);
    settings.antigravity_enabled = false;

    let (restart_lyra, restart_relay, refresh_relay_models, headless) = {
        let mut s = state.settings.lock().unwrap();
        settings.apply_custom_env_vars(&s.custom_env_vars);
        let custom_env_changed = s.custom_env_vars != settings.custom_env_vars;
        let context_runtime_changed = s.context_retrieval_mode != settings.context_retrieval_mode;
        let auto_change_project_changed =
            s.auto_change_project_enabled != settings.auto_change_project_enabled;
        if context_runtime_changed {
            settings.apply_context_retrieval_environment();
        }
        let restart_lyra = context_runtime_changed
            || auto_change_project_changed
            || custom_env_changed
            || s.lyra_enabled != settings.lyra_enabled
            || s.devin_path != settings.devin_path
            || s.workbuddy_path != settings.workbuddy_path;
        let relay_endpoint_changed =
            s.relay_server != settings.relay_server || s.relay_token != settings.relay_token;
        let restart_relay = relay_endpoint_changed || s.relay_groups != settings.relay_groups;
        let headless = (s.headless_browser_enabled != settings.headless_browser_enabled)
            .then_some(settings.headless_browser_enabled);
        let simple_mode_changed = s.simple_mode != settings.simple_mode;
        let refresh_relay_models = !restart_lyra
            && settings.lyra_enabled
            && (relay_endpoint_changed || (simple_mode_changed && settings.simple_mode));
        *s = settings;
        if persist {
            s.save(&state.config_dir);
        }
        (restart_lyra, restart_relay, refresh_relay_models, headless)
    };

    if let Some(enabled) = headless {
        browser::apply_headless(host, enabled);
    }
    if restart_lyra {
        state.lyra.shutdown();
        state.lyra.refresh_model_options_soon();
    } else if refresh_relay_models {
        state.lyra.notify_config_changed();
    }
    if restart_relay {
        state.relay.restart();
    }
    spawn_session_auto_cleanup(host.clone());
    Ok(())
}

fn set_thread_model(
    state: &AppState,
    thread_id: String,
    model: Option<String>,
) -> Result<(), String> {
    if state.settings.lock().unwrap().simple_mode {
        return Err("简易模式的模型由中转站管理".into());
    }
    let agent_kind;
    let was_running;
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        was_running = is_running(state, thread);
        thread.model = model.filter(|s| !s.is_empty());
        agent_kind = thread.agent_kind.clone();
        store.save();
    }
    if !was_running && agent_kind == AgentKind::Lyra {
        state.lyra.forget_session_of_thread(&thread_id);
    }
    Ok(())
}

fn set_thread_agent(
    host: &CoreHost,
    thread_id: String,
    agent_kind: AgentKind,
    model: Option<String>,
    mode: Option<String>,
    reasoning_effort: Option<String>,
) -> Result<(), String> {
    let state = host.state();
    if state.settings.lock().unwrap().simple_mode {
        return Err("简易模式的模型由中转站管理".into());
    }
    if !agent_kind.is_supported() {
        return Err("该模型尚未迁移到可用后端，请选择 Lyra".into());
    }
    if running_by_id(state, &thread_id) {
        let current_kind = {
            let store = state.store.lock().unwrap();
            store
                .get(&thread_id)
                .ok_or("线程不存在")?
                .agent_kind
                .clone()
        };
        if current_kind != agent_kind {
            return Err("会话正在运行，请等待当前轮结束后再切换后端".into());
        }
        return set_thread_model(state, thread_id, model);
    }
    let changed;
    let old_kind: AgentKind;
    let switched_item;
    {
        let mut store = state.store.lock().unwrap();
        let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
        old_kind = thread.agent_kind.clone();
        changed = old_kind != agent_kind;
        thread.agent_kind = agent_kind.clone();
        thread.model = model.filter(|s| !s.is_empty());
        thread.mode = mode.filter(|s| !s.is_empty());
        thread.reasoning_effort = reasoning_effort.filter(|s| !s.is_empty());
        switched_item = if changed {
            thread.acp_session_id = None;
            thread.handoff_from = (!thread.items.is_empty()).then(|| old_kind.clone());
            let label = agent_kind.label();
            let note = if thread.handoff_from.is_some() {
                format!("已切换到 {label}。下一条消息会把此前的对话上下文一并交给 {label}，便于无缝接续。")
            } else {
                format!("已切换到 {label}，后续消息将由 {label} 处理。")
            };
            Some(thread.push_system(note, "info"))
        } else {
            None
        };
        thread.updated_at = now_ms();
        store.save();
    }
    if changed {
        if old_kind == AgentKind::Lyra {
            state.lyra.forget_session_of_thread(&thread_id);
        }
        if let Some(item) = switched_item {
            let _ = host.emit(
                acp::EV_UPDATE,
                json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }),
            );
        }
        let _ = host.emit(acp::EV_THREADS, json!({}));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// JSON Argument Unpacking Helpers for dispatch_rpc
// ---------------------------------------------------------------------------

fn get_arg<'a>(args: &'a Value, camel: &str, snake: &str) -> Option<&'a Value> {
    args.get(camel)
        .or_else(|| args.get(snake))
        .filter(|v| !v.is_null())
}

fn req_str(args: &Value, camel: &str, snake: &str) -> Result<String, String> {
    get_arg(args, camel, snake)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("缺少字符串参数 {camel}"))
}

fn opt_str(args: &Value, camel: &str, snake: &str) -> Option<String> {
    get_arg(args, camel, snake)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn req_bool(args: &Value, camel: &str, snake: &str) -> Result<bool, String> {
    get_arg(args, camel, snake)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("缺少布尔参数 {camel}"))
}

fn opt_bool(args: &Value, camel: &str, snake: &str) -> Option<bool> {
    get_arg(args, camel, snake).and_then(Value::as_bool)
}

fn req_u64(args: &Value, camel: &str, snake: &str) -> Result<u64, String> {
    get_arg(args, camel, snake)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("缺少整数参数 {camel}"))
}

fn opt_u32(args: &Value, camel: &str, snake: &str) -> Option<u32> {
    get_arg(args, camel, snake)
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
}

fn req_json<T: DeserializeOwned>(args: &Value, camel: &str, snake: &str) -> Result<T, String> {
    let v = get_arg(args, camel, snake)
        .cloned()
        .ok_or_else(|| format!("缺少参数 {camel}"))?;
    serde_json::from_value(v).map_err(|e| format!("参数 {camel} 格式无效：{e}"))
}

fn opt_json<T: DeserializeOwned>(
    args: &Value,
    camel: &str,
    snake: &str,
) -> Result<Option<T>, String> {
    match get_arg(args, camel, snake) {
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|e| format!("参数 {camel} 格式无效：{e}")),
        None => Ok(None),
    }
}

fn to_val<T: Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Unified RPC Dispatcher (`POST /api/invoke/{cmd}`)
// ---------------------------------------------------------------------------

pub async fn dispatch_rpc(host: &CoreHost, cmd: &str, args: Value) -> Result<Value, String> {
    let state = host.state();
    match cmd {
        // ---- 工作区文件与 Git Diff ----
        "workspace_git_status" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            workspace_files::workspace_git_status(state, thread_id).await
        }
        "workspace_git_diff" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let path = req_str(&args, "path", "path")?;
            let staged = opt_bool(&args, "staged", "staged").unwrap_or(false);
            let full_context = opt_bool(&args, "fullContext", "full_context");
            to_val(
                workspace_files::workspace_git_diff(state, thread_id, path, staged, full_context)
                    .await?,
            )
        }
        "workspace_git_image" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let path = req_str(&args, "path", "path")?;
            let staged = opt_bool(&args, "staged", "staged").unwrap_or(false);
            workspace_files::workspace_git_image(state, thread_id, path, staged).await
        }
        "list_workspace_directory" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let path = opt_str(&args, "path", "path").unwrap_or_default();
            to_val(workspace_files::list_workspace_directory(state, thread_id, path).await?)
        }
        "search_workspace_files" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let query = opt_str(&args, "query", "query").unwrap_or_default();
            to_val(workspace_files::search_workspace_files(state, thread_id, query).await?)
        }
        "preview_workspace_file" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let path = req_str(&args, "path", "path")?;
            to_val(workspace_files::preview_workspace_file(state, thread_id, path).await?)
        }
        "save_workspace_file" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let path = req_str(&args, "path", "path")?;
            let original = req_str(&args, "original", "original")?;
            let text = req_str(&args, "text", "text")?;
            workspace_files::save_workspace_file(host, thread_id, path, original, text).await?;
            Ok(Value::Null)
        }

        // ---- 会话列表、视图与检索 ----
        "list_threads" => to_val(thread_metas(state)),
        "load_threads" => {
            let metas = thread_metas(state);
            let store = state.store.lock().unwrap();
            let by_id: HashMap<&str, &Thread> = store
                .threads
                .iter()
                .map(|thread| (thread.id.as_str(), thread))
                .collect();
            let threads: Vec<Thread> = metas
                .iter()
                .filter_map(|meta| by_id.get(meta.id.as_str()).map(|thread| (*thread).clone()))
                .collect();
            to_val((metas, threads))
        }
        "search_threads" => {
            let query = opt_str(&args, "query", "query").unwrap_or_default();
            if query.trim().is_empty() {
                return Ok(json!([]));
            }
            let show_mcp = state.settings.lock().unwrap().show_automation_mcp_sessions;
            let threads_snapshot: Vec<Thread> = {
                let store = state.store.lock().unwrap();
                let mut list: Vec<Thread> = store
                    .threads
                    .iter()
                    .filter(|t| {
                        !t.experience_thread
                            && !t.employee_thread
                            && !t.terminal_thread
                            && t.visible_in_history(show_mcp)
                    })
                    .cloned()
                    .collect();
                list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                list
            };
            let hits = tokio::task::spawn_blocking(move || {
                let mut results = Vec::new();
                for t in &threads_snapshot {
                    if let Some(hit) = threads::search_thread(t, &query, 5) {
                        results.push(hit);
                        if results.len() >= 50 {
                            break;
                        }
                    }
                }
                results
            })
            .await
            .map_err(|e| format!("搜索会话失败：{e}"))?;
            to_val(hits)
        }
        "get_thread" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let store = state.store.lock().unwrap();
            let thread = store.get(&thread_id).cloned().ok_or("线程不存在")?;
            to_val(thread)
        }
        "get_thread_view" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let thread = state
                .store
                .lock()
                .unwrap()
                .get(&thread_id)
                .cloned()
                .ok_or("线程不存在")?;
            let assets = state.config_dir.join("thread-assets");
            tokio::task::spawn_blocking(move || thread_storage::view(thread, &assets))
                .await
                .map_err(|e| e.to_string())?
        }
        "get_thread_items" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let item_ids: Vec<u64> = req_json(&args, "itemIds", "item_ids")?;
            if item_ids.len() > 256 {
                return Err("一次最多读取 256 条历史记录".into());
            }
            let ids: HashSet<u64> = item_ids.into_iter().collect();
            let items: Vec<Item> = {
                let store = state.store.lock().unwrap();
                let thread = store.get(&thread_id).ok_or("线程不存在")?;
                thread
                    .items
                    .iter()
                    .filter(|item| ids.contains(&item.id()))
                    .cloned()
                    .collect()
            };
            let assets = state.config_dir.join("thread-assets");
            let views: Vec<Value> = tokio::task::spawn_blocking(move || {
                items
                    .into_iter()
                    .map(|item| thread_storage::view_item(item, &assets))
                    .collect::<Result<Vec<Value>, String>>()
            })
            .await
            .map_err(|e| e.to_string())??;
            to_val(views)
        }
        "inspect_thread_context" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let thread = state.store.lock().unwrap().get(&thread_id).cloned();
            let (acp_enabled, project_memory_enabled) = {
                let settings = state.settings.lock().unwrap();
                (
                    settings.context_compaction == settings::ContextCompaction::Acp,
                    settings.project_memory_enabled,
                )
            };
            let root = state.config_dir.join("alkaid").join("sessions");
            tokio::task::spawn_blocking(move || -> Result<Value, String> {
                let empty = |reason: &str| {
                    json!({
                        "emptyReason": reason,
                        "systemPrompt": "",
                        "prefix": [],
                        "workspace": [],
                    })
                };
                let Some(thread) = thread else {
                    return Ok(empty("还没有打开会话。"));
                };
                let Some(session_id) = thread.acp_session_id.clone() else {
                    return Ok(empty("当前会话还没有模型上下文。"));
                };
                if !valid_lyra_session_id(&session_id) {
                    return Err("会话 ID 无效".into());
                }
                let mut ctx = lyra::context::ContextWindow::load_for_inspect(&root, &session_id);
                if project_memory_enabled {
                    ctx.load_project_memory();
                }
                if acp_enabled {
                    ctx.enable_acp();
                }
                let messages = lyra::rollout::load_messages(&root, &session_id);
                let inspect = ctx.inspect(&messages);
                if inspect.system_prompt.is_empty()
                    && inspect.prefix.is_empty()
                    && inspect.workspace.is_empty()
                    && inspect.project_memory.is_none()
                {
                    return Ok(empty("当前会话还没有模型上下文。"));
                }
                serde_json::to_value(inspect).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())?
        }
        "inspect_project_memory" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let thread = state.store.lock().unwrap().get(&thread_id).cloned();
            let store_dir = state.config_dir.join("alkaid").join("project-memory");
            tokio::task::spawn_blocking(move || -> Result<Value, String> {
                let empty = |reason: &str| lyra::memory::ProjectMemoryInspect {
                    empty_reason: Some(reason.to_string()),
                    ..lyra::memory::ProjectMemoryInspect::default()
                };
                let Some(thread) = thread else {
                    return serde_json::to_value(empty("还没有打开会话。"))
                        .map_err(|e| e.to_string());
                };
                if thread.cwd.trim().is_empty() {
                    return serde_json::to_value(empty("当前会话没有工作目录。"))
                        .map_err(|e| e.to_string());
                }
                serde_json::to_value(lyra::memory::inspect_project(
                    &store_dir,
                    Path::new(&thread.cwd),
                ))
                .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())?
        }

        // ---- 会话创建、修改与删除 ----
        "create_thread" => {
            let cwd = req_str(&args, "cwd", "cwd")?;
            let agent_kind: Option<AgentKind> = opt_json(&args, "agentKind", "agent_kind")?;
            let model = opt_str(&args, "model", "model");
            let mode = opt_str(&args, "mode", "mode");
            let reasoning_effort = opt_str(&args, "reasoningEffort", "reasoning_effort");
            let ephemeral = opt_bool(&args, "ephemeral", "ephemeral").unwrap_or(false);
            let parent_thread_id = opt_str(&args, "parentThreadId", "parent_thread_id");
            let auto_scene = opt_str(&args, "autoScene", "auto_scene");

            if !Path::new(&cwd).is_dir() {
                return Err(format!("目录不存在：{cwd}"));
            }
            let (default_mode, simple) = {
                let s = state.settings.lock().unwrap();
                (s.default_mode.clone(), s.simple_mode)
            };
            let (agent_kind, model, reasoning_effort) = if simple {
                let (kind, selected) = state.scene_model(settings::Scene::Lightweight)?;
                (kind, Some(selected), None)
            } else {
                (
                    agent_kind.unwrap_or(AgentKind::Lyra),
                    model,
                    reasoning_effort,
                )
            };
            if !agent_kind.is_supported() {
                return Err("该后端已移除，请选择 Lyra".into());
            }
            let mut thread = Thread::new(
                cwd.clone(),
                agent_kind,
                model.filter(|s| !s.is_empty()),
                mode.filter(|s| !s.is_empty())
                    .or(Some(default_mode).filter(|s| !s.is_empty())),
                reasoning_effort.filter(|s| !s.is_empty()),
                ephemeral,
            );
            thread.parent_thread_id = parent_thread_id.filter(|id| !id.trim().is_empty());
            if !simple {
                thread.auto_scene = auto_scene
                    .as_deref()
                    .and_then(settings::Scene::parse)
                    .map(|s| s.key().into());
            }
            {
                let mut store = state.store.lock().unwrap();
                store.threads.push(thread.clone());
                store.save();
            }
            if !cwd.contains(SCRATCH_MARK) {
                state.projects.lock().unwrap().touch(&cwd);
            }
            let _ = host.emit(acp::EV_THREADS, json!({}));
            to_val(thread)
        }
        "create_stage_thread" => {
            let source_thread_id = req_str(&args, "sourceThreadId", "source_thread_id")?;
            let inherit_source_model =
                opt_bool(&args, "inheritSourceModel", "inherit_source_model").unwrap_or(false);
            let (cwd, source_id, source_agent_kind, source_model, source_worktree) = {
                let store = state.store.lock().unwrap();
                let source = store.get(&source_thread_id).ok_or("源会话不存在")?;
                (
                    source.cwd.clone(),
                    source.id.clone(),
                    source.agent_kind.clone(),
                    source.model.clone(),
                    source.worktree.clone(),
                )
            };
            let (agent_kind, model) = if inherit_source_model {
                (source_agent_kind, source_model)
            } else {
                let (kind, model) = state.scene_model(settings::Scene::Lightweight)?;
                (kind, Some(model).filter(|m| !m.is_empty()))
            };
            if !state.agent_enabled(&agent_kind) {
                return Err(format!("Stage 模型后端 {} 已关闭", agent_kind.label()));
            }
            let mut thread = Thread::new(cwd, agent_kind, model, Some("build".into()), None, false);
            thread.worktree = source_worktree;
            thread.parent_thread_id = Some(source_id.clone());
            thread.stage_source_thread_id = Some(source_id);
            thread.title = "[Stage] 新会话".into();
            {
                let mut store = state.store.lock().unwrap();
                store.threads.push(thread.clone());
                store.save();
            }
            let _ = host.emit(acp::EV_THREADS, json!({}));
            to_val(thread)
        }
        "auto_failover" => {
            // Lyra 运行时内部直接完成场景模型降级与重试，外部无需重放用户提示。
            Ok(json!(false))
        }
        "delete_thread" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            delete_thread(host, thread_id)?;
            Ok(Value::Null)
        }
        "delete_threads" => {
            let thread_ids: Vec<String> = req_json(&args, "threadIds", "thread_ids")?;
            let deletable = collect_deletable_thread_ids(state, thread_ids, false);
            to_val(remove_threads(host, deletable).len())
        }
        "delete_project_threads" => {
            let thread_ids: Vec<String> = req_json(&args, "threadIds", "thread_ids")?;
            let deletable = collect_deletable_thread_ids(state, thread_ids, true);
            to_val(remove_threads(host, deletable).len())
        }
        "fork_thread" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let title = req_str(&args, "title", "title")?;
            let thread = state.store.lock().unwrap().fork_thread(&thread_id, &title)?;
            let _ = host.emit(acp::EV_THREADS, json!({}));
            to_val(thread)
        }
        "rename_thread" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let title = req_str(&args, "title", "title")?.trim().to_string();
            if title.is_empty() {
                return Err("标题不能为空".into());
            }
            {
                let mut store = state.store.lock().unwrap();
                let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
                thread.title = title;
                thread.title_locked = true;
                store.save();
            }
            let _ = host.emit(acp::EV_THREADS, json!({}));
            Ok(Value::Null)
        }
        "generate_thread_title" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let prompt = req_str(&args, "prompt", "prompt")?;
            let info = {
                let store = state.store.lock().unwrap();
                store
                    .get(&thread_id)
                    .map(|t| (t.agent_kind.clone(), t.title.clone()))
            };
            if let Some((agent_kind, fallback)) = info {
                if !fallback.trim().is_empty() && !prompt.trim().is_empty() {
                    state.generate_title(&agent_kind, thread_id, prompt, fallback);
                }
            }
            Ok(Value::Null)
        }
        "set_thread_model" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let model = opt_str(&args, "model", "model");
            set_thread_model(state, thread_id, model)?;
            Ok(Value::Null)
        }
        "set_thread_mode" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let mode = opt_str(&args, "mode", "mode");
            let mut store = state.store.lock().unwrap();
            let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
            thread.mode = mode.filter(|s| !s.is_empty());
            store.save();
            Ok(Value::Null)
        }
        "set_thread_reasoning_effort" => {
            if state.settings.lock().unwrap().simple_mode {
                return Err("简易模式的模型档位由中转站管理".into());
            }
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let reasoning_effort = opt_str(&args, "reasoningEffort", "reasoning_effort");
            let mut store = state.store.lock().unwrap();
            let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
            thread.reasoning_effort = reasoning_effort.filter(|s| !s.is_empty());
            store.save();
            Ok(Value::Null)
        }
        "set_thread_unread" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let unread = opt_u32(&args, "unread", "unread").unwrap_or(0);
            let changed = {
                let mut store = state.store.lock().unwrap();
                let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
                if thread.unread_turns == unread {
                    false
                } else {
                    thread.unread_turns = unread;
                    true
                }
            };
            if changed {
                state.store.lock().unwrap().save_thread(&thread_id);
            }
            Ok(Value::Null)
        }
        "set_thread_starred" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let starred = req_bool(&args, "starred", "starred")?;
            {
                let mut store = state.store.lock().unwrap();
                let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
                if !is_starrable_thread(thread) {
                    return Err("仅普通会话支持星标".into());
                }
                thread.starred = starred;
                store.save();
            }
            let _ = host.emit(acp::EV_THREADS, json!({}));
            Ok(Value::Null)
        }
        "set_thread_agent" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let agent_kind: AgentKind = req_json(&args, "agentKind", "agent_kind")?;
            let model = opt_str(&args, "model", "model");
            let mode = opt_str(&args, "mode", "mode");
            let reasoning_effort = opt_str(&args, "reasoningEffort", "reasoning_effort");
            set_thread_agent(host, thread_id, agent_kind, model, mode, reasoning_effort)?;
            Ok(Value::Null)
        }
        "bind_thread_to_lyra" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let model = req_str(&args, "model", "model")?;
            let model = model.trim();
            if model.is_empty() || !model.contains('/') || model.chars().any(char::is_control) {
                return Err("请选择一个具体的 Lyra 模型".into());
            }
            let item = {
                let mut store = state.store.lock().unwrap();
                let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
                let source = thread.agent_kind.as_str().to_owned();
                if !thread.migrate_to_lyra(Some(model.into())) {
                    return Err(format!(
                        "不支持的后端：{source}，只有待迁移的旧会话可以改绑到 Lyra"
                    ));
                }
                let item = thread.push_system(
                    format!("已将原 {source} 会话改绑到 Lyra 模型 {model}，历史已保留，下一条消息会携带此前上下文。"),
                    "info",
                );
                store.save_thread(&thread_id);
                item
            };
            let _ = host.emit(
                acp::EV_UPDATE,
                json!({ "threadId": thread_id, "op": { "t": "upsert", "item": item } }),
            );
            let _ = host.emit(acp::EV_THREADS, json!({}));
            Ok(Value::Null)
        }

        // ---- 会话执行、取消、截断、权限与撤销 ----
        "send_prompt" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let text = opt_str(&args, "text", "text").unwrap_or_default();
            let images: Vec<PromptImage> =
                opt_json(&args, "images", "images")?.unwrap_or_default();
            dispatch_prompt(host, thread_id, text, images)?;
            Ok(Value::Null)
        }
        "truncate_thread" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let item_id = req_u64(&args, "itemId", "item_id")?;
            let text = opt_str(&args, "text", "text");
            let images: Vec<PromptImage> =
                opt_json(&args, "images", "images")?.unwrap_or_default();
            if running_by_id(state, &thread_id) {
                return Err("会话正在运行，请先停止".into());
            }
            {
                let mut store = state.store.lock().unwrap();
                let thread = store.get_mut(&thread_id).ok_or("线程不存在")?;
                if !thread.agent_kind.is_supported() {
                    return Err("此会话的后端已移除，请先切换到可用后端再编辑重发".into());
                }
                let idx = thread
                    .items
                    .iter()
                    .position(|i| i.id() == item_id && matches!(i, Item::User { .. }))
                    .ok_or("该消息不存在或不是用户消息")?;
                thread.items.truncate(idx);
                thread.plan = None;
                thread.acp_session_id = None;
                thread.handoff_from = (!thread.items.is_empty()).then(|| thread.agent_kind.clone());
                if idx == 0 {
                    thread.title = "新会话".into();
                }
                thread.updated_at = now_ms();
                store.save();
            }
            let _ = host.emit(acp::EV_THREADS, json!({}));
            let prompt_text = text.unwrap_or_default().trim().to_string();
            let prompt = (!prompt_text.is_empty() || !images.is_empty()).then_some(prompt_text);
            if prompt.is_some() {
                state
                    .pending_prompt_restores
                    .lock()
                    .unwrap()
                    .insert(thread_id.clone());
                state.sleep_inhibitor.set_running(&thread_id, true);
                let _ = host.emit(
                    acp::EV_TURN,
                    json!({ "threadId": thread_id, "running": true, "stopReason": null }),
                );
            }
            let bg_host = host.clone();
            host.spawn(async move {
                let should_send = prompt.is_some()
                    && bg_host
                        .state()
                        .pending_prompt_restores
                        .lock()
                        .unwrap()
                        .remove(&thread_id);
                if prompt.is_some() {
                    bg_host
                        .state()
                        .sleep_inhibitor
                        .set_running(&thread_id, false);
                }
                if should_send {
                    let prompt = prompt.unwrap_or_default();
                    bg_host.emit(
                        remote::EV_REMOTE_PROMPT_DISPATCH,
                        json!({
                            "threadId": thread_id,
                            "text": prompt,
                            "images": images,
                            "restored": true,
                        }),
                    );
                }
            });
            Ok(Value::Null)
        }
        "cancel_turn" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let stop_reason = opt_str(&args, "stopReason", "stop_reason");
            let delete_work = opt_bool(&args, "deleteWork", "delete_work");
            cancel_turn(host, thread_id, stop_reason, delete_work).await?;
            Ok(Value::Null)
        }
        "cancel_background_task" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let job_id = req_u64(&args, "jobId", "job_id")?;
            let session = {
                let store = state.store.lock().unwrap();
                let thread = store.get(&thread_id).ok_or("线程不存在")?;
                if thread.subagent || thread.agent_kind != AgentKind::Lyra {
                    return Err("该会话无法停止后台任务".into());
                }
                thread.acp_session_id.clone().ok_or("会话尚未就绪")?
            };
            tokio::task::spawn_blocking(move || lyra::tools::cancel_bash_job(&session, job_id))
                .await
                .map_err(|error| format!("停止后台任务失败：{error}"))??;
            Ok(Value::Null)
        }
        "respond_permission" => {
            let request_key = req_str(&args, "requestKey", "request_key")?;
            let option_id = req_str(&args, "optionId", "option_id")?;
            if state.lyra.has_pending_permission(&request_key) {
                state.lyra.respond_permission(&request_key, &option_id).await?;
                return Ok(Value::Null);
            }
            Err("未知或已失效的权限请求".into())
        }
        "revert_file_changes" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let changes: Vec<RevertChange> = req_json(&args, "changes", "changes")?;
            revert_file_changes(host, thread_id, changes)
        }
        "set_prompt_queue_pending" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let pending = req_bool(&args, "pending", "pending")?;
            sys_notify::set_prompt_queue_pending(&thread_id, pending);
            Ok(Value::Null)
        }
        "notify_fire_done" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let success = req_bool(&args, "success", "success")?;
            let title = {
                let store = state.store.lock().unwrap();
                let thread = store.get(&thread_id).ok_or("线程不存在")?;
                if !thread.title.starts_with("[Fire]") {
                    return Err("不是 Fire 会话".into());
                }
                thread.title.clone()
            };
            let body = if success {
                "Fire 目标已完成，点击查看结果"
            } else {
                "Fire 已结束，但目标仍未通过验收"
            };
            sys_notify::notify_thread_done_unfiltered(
                host,
                &thread_id,
                &title,
                body,
                acp::EV_NOTIFY_OPEN,
            );
            Ok(Value::Null)
        }
        "report_activity" => {
            let thread_id = opt_str(&args, "threadId", "thread_id");
            *state.last_activity_ms.lock().unwrap() = now_ms();
            *state.active_thread.lock().unwrap() = thread_id;
            Ok(Value::Null)
        }

        // ---- 用量统计与估价 ----
        "usage_stats" => {
            let days = opt_u32(&args, "days", "days");
            let store = state.store.lock().unwrap();
            let mut ledger = state.usage.lock().unwrap();
            for thread in store.threads.iter() {
                ledger.account(thread);
            }
            let stats = ledger.stats(days);
            drop(store);
            ledger.flush();
            to_val(stats)
        }
        "price_session" => {
            let model = req_str(&args, "model", "model")?;
            let parts: Vec<usage::PricePart> = req_json(&args, "parts", "parts")?;
            if parts.len() > 4096 {
                return Ok(Value::Null);
            }
            let price = state
                .usage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .price_parts(&model, &parts);
            to_val(price)
        }

        // ---- 项目、路径、剪贴板与系统打开 ----
        "list_projects" => to_val(local_project_entries(state)),
        "remove_project" => {
            let cwd = req_str(&args, "cwd", "cwd")?;
            state.projects.lock().unwrap().remove(&cwd);
            Ok(Value::Null)
        }
        "scratch_dir" => to_val(scratch_dir()?),
        "directory_exists" => {
            let path = opt_str(&args, "path", "path").unwrap_or_default();
            Ok(json!(Path::new(path.trim()).is_dir()))
        }
        "clipboard_file_paths" => to_val(clipboard::file_paths()),
        "clipboard_image" => to_val(clipboard_image()),
        "open_in_explorer" => {
            let path = req_str(&args, "path", "path")?;
            open_in_explorer(path)?;
            Ok(Value::Null)
        }
        "open_in_terminal" => {
            let path = req_str(&args, "path", "path")?;
            open_in_terminal(path)?;
            Ok(Value::Null)
        }
        "open_url" => {
            let url = req_str(&args, "url", "url")?;
            open_url(url)?;
            Ok(Value::Null)
        }
        "open_in_editor" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let path = req_str(&args, "path", "path")?;
            let line = opt_u32(&args, "line", "line");
            open_in_editor(state, thread_id, path, line)?;
            Ok(Value::Null)
        }
        "open_file_default" => {
            let thread_id = req_str(&args, "threadId", "thread_id")?;
            let path = req_str(&args, "path", "path")?;
            let cwd = {
                let store = state.store.lock().unwrap();
                store.get(&thread_id).ok_or("线程不存在")?.cwd.clone()
            };
            let p = PathBuf::from(path);
            let abs = if p.is_absolute() {
                p
            } else {
                Path::new(&cwd).join(p)
            };
            open_path_default(&abs)?;
            Ok(Value::Null)
        }
        "read_local_attachment" => {
            let path = req_str(&args, "path", "path")?;
            to_val(read_local_attachment(path)?)
        }

        // ---- Chrome 操控与无头浏览器预览 ----
        "chrome_dependency_status" => {
            let quick = opt_bool(&args, "quick", "quick");
            browser::chrome_dependency_status(host, quick).await
        }
        "chrome_browser_ui" => {
            let operation = req_str(&args, "operation", "operation")?;
            let inner_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
            browser::chrome_browser_ui(host, operation, inner_args).await
        }
        "headless_browser_view" => {
            let thread_id = opt_str(&args, "threadId", "thread_id");
            let tab_tag = opt_str(&args, "tabTag", "tab_tag");
            browser::headless_browser_view(host, thread_id, tab_tag).await
        }
        "headless_browser_open" => {
            let tab_tag = req_str(&args, "tabTag", "tab_tag")?;
            browser::headless_browser_open(host, tab_tag).await
        }

        // ---- Lyra 模型、配置与登录 ----
        "get_model_options" => {
            let agent_kind: AgentKind =
                opt_json(&args, "agentKind", "agent_kind")?.unwrap_or(AgentKind::Lyra);
            if !state.agent_enabled(&agent_kind) {
                return Err(format!("{} 后端已关闭", agent_kind.label()));
            }
            match agent_kind {
                AgentKind::Lyra => state.lyra.ensure_model_options().await,
                _ => Err("该后端已移除，请选择 Lyra".into()),
            }
        }
        "refresh_lyra_config" => {
            state.lyra.notify_config_changed();
            Ok(Value::Null)
        }
        "get_lyra_config" => get_lyra_config(),
        "get_lyra_presets" => Ok(lyra::presets::list()),
        "fetch_lyra_models" => {
            let id = req_str(&args, "id", "id")?;
            let provider = args
                .get("provider")
                .cloned()
                .ok_or("缺少参数 provider")?;
            let http = lyra::provider::http_client();
            let root = lyra::config::nova_root();
            lyra::presets::refresh(&http, &root, &json!({ "provider": { id.clone(): provider } }), true)
                .await?;
            state.lyra.notify_config_changed();
            Ok(lyra::presets::cached_models(&root, &id))
        }
        "save_lyra_config" => {
            let config = args.get("config").cloned().ok_or("缺少参数 config")?;
            save_lyra_config(state, config)?;
            Ok(Value::Null)
        }
        "lyra_login_status" => {
            let preset = req_str(&args, "preset", "preset")?;
            match lyra::presets::login_status(&preset, &lyra::config::nova_root()) {
                Ok(()) => Ok(json!({ "ok": true })),
                Err(error) => Ok(json!({ "ok": false, "error": error })),
            }
        }
        "lyra_login_start" => {
            let preset = req_str(&args, "preset", "preset")?;
            let site = opt_str(&args, "site", "site").unwrap_or_default();
            lyra::presets::login_start(&preset, &site).await
        }
        "lyra_login_poll" => {
            let preset = req_str(&args, "preset", "preset")?;
            let site = opt_str(&args, "site", "site").unwrap_or_default();
            let login_state = req_str(&args, "loginState", "login_state")?;
            let pasted = opt_str(&args, "pasted", "pasted");
            let done = lyra::presets::login_poll(
                &preset,
                &site,
                &login_state,
                pasted.as_deref(),
                &lyra::config::nova_root(),
            )
            .await?;
            if done {
                state.lyra.notify_config_changed();
            }
            Ok(json!(done))
        }
        "get_slash_commands" => {
            let agent_kind: AgentKind =
                opt_json(&args, "agentKind", "agent_kind")?.unwrap_or(AgentKind::Lyra);
            if !state.agent_enabled(&agent_kind) {
                return Ok(json!([]));
            }
            match agent_kind {
                AgentKind::Lyra => to_val(list_lyra_skill_commands(&state.config_dir)),
                _ => Ok(json!([])),
            }
        }
        "migrate_model_selections" => {
            let targets: Vec<Value> = req_json(&args, "targets", "targets")?;
            if targets.len() > 256 {
                return Err("一次最多迁移 256 个模型选择".into());
            }
            let mut env = lyra::config::process_env();
            env.extend(state.settings.lock().unwrap().custom_env_vars.clone());
            let mut migration = lyra::backend_migration::Migration::load(&state.config_dir, &env)?;
            let results: Vec<Value> = targets
                .iter()
                .map(|target| {
                    match migration.target(
                        target["agentKind"].as_str().unwrap_or(""),
                        target["model"].as_str(),
                        target["reasoningEffort"].as_str(),
                    ) {
                        Ok(model) => json!({ "model": model }),
                        Err(error) => json!({ "error": error }),
                    }
                })
                .collect();
            migration.use_refreshed_models()?;
            migration.save()?;
            state.lyra.notify_config_changed();
            to_val(results)
        }

        // ---- 设置、全局指令、环境与运行状态 ----
        "get_settings" => to_val(state.settings.lock().unwrap().clone()),
        "set_settings" => {
            let settings: Settings = req_json(&args, "settings", "settings")?;
            apply_runtime_settings(host, settings, true).await?;
            Ok(Value::Null)
        }
        "refresh_environment_variables" => {
            let count = path_env::refresh_process_environment()?;
            host.emit(EV_BACKENDS, backends_availability_payload(state));
            Ok(json!(count))
        }
        "get_global_agent_instructions" => {
            to_val(agent_config::get_global_instructions(&state.config_dir))
        }
        "set_global_agent_instructions" => {
            let content = opt_str(&args, "content", "content").unwrap_or_default();
            let enabled_agent_kinds: Vec<String> =
                opt_json(&args, "enabledAgentKinds", "enabled_agent_kinds")?.unwrap_or_default();
            let triggers: Vec<agent_config::PromptTrigger> =
                opt_json(&args, "triggers", "triggers")?.unwrap_or_default();
            to_val(agent_config::set_global_instructions(
                &state.config_dir,
                &content,
                &enabled_agent_kinds,
                &triggers,
            )?)
        }
        "get_backend_availability" => {
            to_val(state.backend_availability.lock().unwrap().clone())
        }
        "restart_agents" => {
            state.lyra.shutdown();
            Ok(Value::Null)
        }
        "get_status" => {
            let connected = state.agent_enabled(&AgentKind::Lyra);
            Ok(json!({
                "connected": connected,
                "agent": { "name": "lyra", "title": "Lyra" },
                "migrationWarnings": []
            }))
        }
        "get_logs" => Ok(json!([])),

        // ---- 服务端 Token 登录与远控状态 ----
        "get_relay_status" => Ok(state.relay.status()),
        "verify_relay" => {
            let server = req_str(&args, "server", "server")?;
            let token = req_str(&args, "token", "token")?;
            let groups = opt_str(&args, "groups", "groups").unwrap_or_default();
            let online = relay::probe_relay(&server, &token, &groups).await?;
            Ok(json!(online))
        }

        // ---- 自动增量更新 ----
        "get_update_status" => Ok(crate::updater::get_status(host)),
        "check_update" => crate::updater::check(host).await,
        "download_staged_update" => crate::updater::download_and_stage(host).await,
        "apply_staged_update" => crate::updater::apply_staged(host).await,
        "take_restore_thread" => Ok(json!(crate::updater::take_restore_thread(host))),

        // ---- Skills 与操作经验知识图谱 ----
        "list_skills" => to_val(skills::list_skills(&state.config_dir)),
        "get_skills_dir" => Ok(json!(
            skills::ensure_skills_dir(&state.config_dir).to_string_lossy()
        )),
        "install_skill" => {
            let path = req_str(&args, "path", "path")?;
            to_val(skills::install_skill_path(&state.config_dir, Path::new(&path))?)
        }
        "remove_skill" => {
            let name = req_str(&args, "name", "name")?;
            skills::remove_skill(&state.config_dir, &name)?;
            Ok(Value::Null)
        }
        "sync_skills" => {
            skills::sync_skills_to_backends(&state.config_dir)?;
            Ok(Value::Null)
        }
        "knowledge_graph" => tool_experience::knowledge_graph().await,

        other => Err(format!("未知或已移除的命令：{other}")),
    }
}

fn backends_availability_payload(state: &AppState) -> Value {
    json!({
        "availability": state.backend_availability.lock().unwrap().clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_scope_skips_same_model_scenes() {
        use settings::Scene::*;
        let light = (AgentKind::Lyra, "light".to_string());
        let code = (AgentKind::Lyra, "code".to_string());
        let first = |s: settings::Scene| Some(if s == Coding { code.clone() } else { light.clone() });
        let main = scope_of(Lightweight, &light, first);
        assert_eq!(
            (main.covered.clone(), main.handoff.clone()),
            (vec![Lightweight, Computer], vec![Coding])
        );
        let same = scope_of(Lightweight, &light, |_| Some(light.clone()));
        assert!(same.handoff.is_empty() && auto_mode_context(&same, &[]).is_none());
    }

    #[test]
    fn auto_cancel_covers_only_connected_scene_chain() {
        fn mk(id: &str, source: Option<&str>, automatic: bool) -> Thread {
            let mut t = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
            t.id = id.into();
            t.stage_source_thread_id = source.map(str::to_string);
            t.parent_thread_id = source.map(str::to_string);
            t.auto_scene = automatic.then(|| "coding".into());
            t
        }
        let threads = vec![
            mk("main", None, true),
            mk("code", Some("main"), true),
            mk("manual", Some("main"), false),
        ];
        assert_eq!(auto_cancel_thread_ids(&threads, "code"), vec!["main", "code"]);
        assert_eq!(auto_cancel_thread_ids(&threads, "manual"), vec!["manual"]);
    }

    #[cfg(windows)]
    #[test]
    fn explorer_paths_use_shell_compatible_separators() {
        assert_eq!(
            explorer_path("C:/Users/测试/修复包 0.1.4.zip"),
            r"C:\Users\测试\修复包 0.1.4.zip"
        );
        assert_eq!(explorer_path(r"\\?\C:\work\file.zip"), r"C:\work\file.zip");
        assert_eq!(
            explorer_path(r"\\?\UNC\server\share\file.zip"),
            r"\\server\share\file.zip"
        );
    }

    #[test]
    fn simple_mode_lyra_save_allows_only_initial_server_support_bootstrap() {
        let empty = json!({ "provider": {} });
        let with_server = json!({
            "provider": {
                "server-support": { "preset": "server-support" }
            }
        });
        let with_custom = json!({
            "provider": {
                "my-openai": { "api": "openai-completions", "baseURL": "https://example.com/v1" }
            }
        });
        let with_both = json!({
            "provider": {
                "server-support": { "preset": "server-support" },
                "my-openai": { "api": "openai-completions", "baseURL": "https://example.com/v1" }
            }
        });
        let with_mutated_custom = json!({
            "provider": {
                "server-support": { "preset": "server-support" },
                "my-openai": { "api": "openai-completions", "baseURL": "https://mutated.example.com/v1" }
            }
        });
        // Initial onboarding under default simple_mode=true can bootstrap server-support.
        assert!(allow_simple_mode_lyra_save(&empty, &with_server));
        // Once server-support exists, simple mode blocks further edits.
        assert!(!allow_simple_mode_lyra_save(&with_server, &with_server));
        // Arbitrary custom providers are blocked in simple mode.
        assert!(!allow_simple_mode_lyra_save(&empty, &with_custom));
        assert!(!allow_simple_mode_lyra_save(&empty, &with_both));
        // Preserving an existing provider while adding server-support is allowed; deleting or mutating it is blocked.
        assert!(allow_simple_mode_lyra_save(&with_custom, &with_both));
        assert!(!allow_simple_mode_lyra_save(&with_custom, &with_mutated_custom));
        assert!(!allow_simple_mode_lyra_save(&with_custom, &with_server));
    }

    #[tokio::test]
    async fn dispatch_rpc_serves_core_lite_commands_and_rejects_removed_ones() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_path_buf();
        let state = Arc::new(AppState {
            store: Mutex::new(ThreadStore::load(data_dir.clone())),
            usage: Arc::new(Mutex::new(usage::UsageLedger::load(&data_dir))),
            thread_trash: Mutex::new(ThreadTrashStore::load(&data_dir)),
            projects: Mutex::new(ProjectStore::load(&data_dir)),
            settings: Mutex::new(Settings::load(&data_dir)),
            lyra: LyraRuntime::new(),
            relay: RelayManager::new(data_dir.clone()),
            config_dir: data_dir,
            last_activity_ms: Mutex::new(now_ms()),
            active_thread: Mutex::new(None),
            backend_availability: Mutex::new(HashMap::from([("lyra".into(), true)])),
            pending_prompt_restores: Mutex::new(HashSet::new()),
            remote_permissions: Mutex::new(HashMap::new()),
            sleep_inhibitor: sleep_inhibitor::SleepInhibitor::new(),
        });
        let host = CoreHost::new(state, tokio::runtime::Handle::current());

        let settings = dispatch_rpc(&host, "get_settings", json!({})).await.unwrap();
        assert_eq!(settings["simpleMode"], json!(true));

        let status = dispatch_rpc(&host, "get_status", json!({})).await.unwrap();
        assert!(status.is_object());

        let relay = dispatch_rpc(&host, "get_relay_status", json!({})).await.unwrap();
        assert_eq!(relay["connected"], json!(false));

        let threads = dispatch_rpc(&host, "list_threads", json!({})).await.unwrap();
        assert_eq!(threads, json!([]));

        assert_eq!(
            backends_availability_payload(host.state()),
            json!({ "availability": { "lyra": true } })
        );

        let update_status = dispatch_rpc(&host, "get_update_status", json!({})).await.unwrap();
        assert_eq!(update_status["hasUpdate"], json!(false));
        assert_eq!(update_status["staged"], json!(false));
        let restore = dispatch_rpc(&host, "take_restore_thread", json!({})).await.unwrap();
        assert_eq!(restore, Value::Null);

        let removed = dispatch_rpc(&host, "list_employees", json!({})).await;
        assert!(removed.unwrap_err().contains("未知或已移除的命令"));
    }
}
