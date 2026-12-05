import { nextRunningThread } from "./nextRunningThread";
import { listen } from "@tauri-apps/api/event";
import { message } from "@tauri-apps/plugin-dialog";
import { createSignal, createStore, flush, onFlush, reconcile, snapshot } from "solid-js";
import { LruMap } from "./lruMap";
import { clearPendingWorkspaceBrowsers, openWorkspaceBrowser } from "./workspaceLayout";
import { api } from "./ipc";
import { migrateStoredModelSelections } from "./modelSelectionMigration";
import { rememberPromptDraft, saveSessionDraft, takeSessionDraft } from "./promptDraft";
import { fetchSimpleModeTarget, mergeSimpleModeServerScenes } from "./simpleMode";
import type {
  AgentKind,
  ApplyStagedUpdateResult,
  Item,
  LiveUsage,
  ModelChoice,
  ModelOptions,
  ModeChoice,
  PendingNewSessionSeed,
  PermissionRequest,
  PlanEntry,
  ProjectEntry,
  PromptImage,
  RelayStatus,
  Settings,
  SlashCommand,
  Status,
  Thread,
  ThreadMeta,
  TurnEvent,
  UpdateInfo,
  UpdateOp,
  UpdateProgress,
} from "./types";
import { ALL_AGENT_KINDS, isSupportedAgentKind, SCENES, type ModelTarget, type SceneKey, type SceneModels } from "./types";
export { ALL_AGENT_KINDS } from "./types";
import { isScratch } from "./utils";
import { taskChains } from "./taskChains";
import { latestFireStage } from "./threadDisplay";
import { buildEasyPrompt, buildIntegrateModelPrompt, buildPlanPrompt } from "./builtinPrompts";
import { rememberPromptDisplay } from "./promptDisplay";

/** 界面皮肤：深色（默认）/ 浅色 */
export type ThemePref = "ink-dark" | "ink-light";

const THEME_KEY = "fd:theme";
const MODEL_FAVORITES_KEY = "fd:modelFavorites";

function readThemePref(): ThemePref {
  return localStorage.getItem(THEME_KEY) === "ink-light" ? "ink-light" : "ink-dark";
}

function applyThemeToDom(theme: ThemePref) {
  document.documentElement.dataset.theme = theme;
}

function readModelFavorites(): string[] {
  try {
    const value = JSON.parse(localStorage.getItem(MODEL_FAVORITES_KEY) ?? "[]");
    return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
  } catch {
    return [];
  }
}

/** 模型收藏以 settings.json 为可靠存储，localStorage 仅用于升级兼容和即时兜底。 */
export const [modelFavoriteIds, setModelFavoriteIds] = createSignal(readModelFavorites());

let localModelMigration: Promise<void> | undefined;
let localModelMigrationFailed = false;
/** Main-window bootstrap awaits this before HomeView reads lastUsed. */
export function migrateLocalModelSelections(): Promise<void> {
  return (localModelMigration ??= migrateStoredModelSelections(localStorage, api.migrateModelSelections)
    .catch(() => {
      localModelMigrationFailed = true;
    })
    .then(() => {
      setModelFavoriteIds(readModelFavorites());
    }));
}

export function toggleModelFavorite(id: string) {
  const next = modelFavoriteIds().includes(id)
    ? modelFavoriteIds().filter((favorite) => favorite !== id)
    : [...modelFavoriteIds(), id];
  setModelFavoriteIds(next);
  localStorage.setItem(MODEL_FAVORITES_KEY, JSON.stringify(next));
  const settings = state.settings;
  if (!settings) return;
  const updated = { ...settings, modelFavorites: next };
  setState((s) => {
    s.settings = updated;
  });
  void api.setSettings(updated).catch(() => {});
}

/** 新会话页的无头浏览器开关：决定 chrome 工具是否走无头实例，并在侧栏「浏览器」页显示画面。 */
export function setHeadlessBrowserEnabled(enabled: boolean) {
  const settings = state.settings;
  if (!settings || settings.headlessBrowserEnabled === enabled) return;
  const updated = { ...settings, headlessBrowserEnabled: enabled };
  setState((s) => {
    s.settings = updated;
  });
  if (!enabled) clearPendingWorkspaceBrowsers();
  void api.setSettings(updated).catch((error) => showToast(`保存无头浏览器开关失败：${error}`));
}

/** 在首屏渲染前调用，按已保存偏好设置主题，避免明暗闪烁 */
export function initTheme() {
  applyThemeToDom(readThemePref());
}

interface AppStore {
  threads: ThreadMeta[];
  projects: ProjectEntry[];
  currentId: string | null;
  /** 当前打开线程的 transcript */
  items: Item[];
  plan: PlanEntry[] | null;
  /** Plan 模式产出的 proposed plan：非空时展示「实施此计划」选项 */
  proposedPlan: string | null;
  cwd: string;
  title: string;
  /** 当前线程的模型/模式（"" = 默认） */
  agentKind: AgentKind;
  model: string;
  mode: string;
  reasoningEffort: string;
  /** 各会话未读新轮次结论数 */
  unreadTurns: Record<string, number>;
  running: Record<string, boolean>;
  /** 后台正在整理该会话的项目记忆（做梦图标） */
  dreaming: Record<string, boolean>;
  /** 提示词队列仍有待发条目（未挂起）的会话 */
  promptQueued: Record<string, boolean>;
  permissions: PermissionRequest[];
  connected: boolean;
  agent: Status["agent"];
  settings: Settings | null;
  modelOptions: Record<AgentKind, ModelOptions | null>;
  logs: string[];
  loadingThread: boolean;
  liveUsage: LiveUsage | null;
  slashCommands: Record<AgentKind, SlashCommand[]>;
  relay: RelayStatus;
  expanded: Record<string, boolean>;
  titleTyping: Record<string, boolean>;
  /** 主区域视图（Nova Lite 仅保留首页与对话视图） */
  view: "home";
  pendingNewSessionSeed: PendingNewSessionSeed | null;
  homeComposerFocusAt: number;
  theme: ThemePref;
  backendAvailability: Record<string, boolean>;
  /** GitHub 自动增量更新状态（仅 staged === true 时才在左上角显示就绪角标） */
  update: UpdateInfo | null;
  updateStaging: boolean;
  updateProgress: UpdateProgress | null;
  /** 后端空闲提示时间戳（update:prompt 触发弹窗） */
  updatePromptAt: number;
}

export const [state, setState] = createStore<AppStore>({
  threads: [],
  projects: [],
  currentId: null,
  items: [],
  plan: null,
  proposedPlan: null,
  cwd: "",
  title: "",
  agentKind: "lyra",
  model: "",
  mode: "",
  reasoningEffort: "",
  running: {},
  dreaming: {},
  promptQueued: {},
  permissions: [],
  connected: false,
  agent: null,
  settings: null,
  modelOptions: { lyra: null },
  logs: [],
  loadingThread: false,
  liveUsage: null,
  slashCommands: { lyra: [] },
  relay: { enabled: false, connected: false },
  expanded: {},
  titleTyping: {},
  unreadTurns: {},
  view: "home",
  pendingNewSessionSeed: null,
  homeComposerFocusAt: 0,
  theme: readThemePref(),
  backendAvailability: {},
  update: null,
  updateStaging: false,
  updateProgress: null,
  updatePromptAt: 0,
});

function isThemePref(v: unknown): v is ThemePref {
  return v === "ink-dark" || v === "ink-light";
}

function persistThemeToBackend(theme: ThemePref) {
  const s = state.settings;
  if (!s || s.theme === theme) return;
  const next = { ...s, theme };
  setState((st) => {
    st.settings = next;
  });
  void api.setSettings(next).catch(() => {});
}

/** 切换并持久化界面皮肤，立即应用到 DOM */
export function setTheme(theme: ThemePref) {
  localStorage.setItem(THEME_KEY, theme);
  applyThemeToDom(theme);
  setState((s) => {
    s.theme = theme;
  });
  persistThemeToBackend(theme);
}

export function isExpanded(key: number | string, fallback = false): boolean {
  const v = state.expanded[String(key)];
  return v === undefined ? fallback : !!v;
}

/** 会话搜索点击命中后，由 ChatView 滚到对应消息并高亮关键词。 */
export const [searchReveal, setSearchReveal] = createSignal<{ threadId: string; itemId: number; query: string } | null>(
  null,
);

export function toggleExpanded(key: number | string, value?: boolean) {
  const k = String(key);
  setState((s) => {
    s.expanded[k] = value ?? !s.expanded[k];
  });
}

function resetExpanded(): void {
  setState((s) => {
    s.expanded = {};
  });
}

export function modelChoices(
  agentKind: AgentKind = state.agentKind,
  source?: ModelOptions | null,
): ModelChoice[] {
  const opts = (source !== undefined ? source : state.modelOptions[agentKind])?.configOptions;
  if (!opts) return [];
  const model = opts.find((o) => o.id === "model");
  return (model?.options as ModelChoice[]) ?? [];
}

export function resolveAvailableModel(
  agentKind: AgentKind,
  preferred: string,
  source?: ModelOptions | null,
): string {
  const choices = modelChoices(agentKind, source);
  if (choices.length === 0) return preferred;
  if (preferred && choices.some((c) => c.value === preferred)) return preferred;
  if (preferred) return preferred;
  const previous = lastUsed.model(agentKind);
  if (previous && choices.some((c) => c.value === previous)) return previous;
  return choices.find((c) => c.value)?.value ?? choices[0]?.value ?? "";
}

export const UNIFIED_MODES: ModeChoice[] = [{ id: "build", name: "Build" }];

export function modeChoices(
  _agentKind: AgentKind = state.agentKind,
  _source?: ModelOptions | null,
): ModeChoice[] {
  return UNIFIED_MODES;
}

export function normalizeUnifiedMode(m?: string | null): "build" | undefined {
  if (!m) return undefined;
  if (["build", "bypass", "bypassPermissions", "agent", "dontAsk", "fullAccess", "plan"].includes(m.toLowerCase())) {
    return "build";
  }
  return undefined;
}

const modelOptionsLoading = new Set<AgentKind>();
export const [lyraConfigDefaultModel, setLyraConfigDefaultModel] = createSignal("");

function setModelOptions(agentKind: AgentKind, opts: ModelOptions | null) {
  setState((s) => {
    s.modelOptions[agentKind] = opts && { pending: false, ...opts };
  });
}

export async function ensureModelOptions(agentKind: AgentKind) {
  if (!isSupportedAgentKind(agentKind)) return;
  const cached = state.modelOptions[agentKind];
  if ((cached && !cached.pending) || modelOptionsLoading.has(agentKind)) return;
  modelOptionsLoading.add(agentKind);
  try {
    const opts = await api.getModelOptions(agentKind);
    setModelOptions(agentKind, opts);
    syncLyraConfigDefaultModel(agentKind, opts);
    const model = lastUsed.model(agentKind);
    const name = modelChoices(agentKind).find((c) => c.value === model)?.name;
    if (model && name) lastUsed.setModelName(agentKind, name);
  } catch {
    // 模型列表拉取失败不影响会话发送
  } finally {
    modelOptionsLoading.delete(agentKind);
  }
}

function agentEnabled(s: Settings, k: AgentKind): boolean {
  if (k === "lyra") return s.lyraEnabled !== false;
  return false;
}

export function enabledAgentKinds(): AgentKind[] {
  const s = state.settings;
  if (!s) return [];
  return ALL_AGENT_KINDS.filter((k) => agentEnabled(s, k));
}

export function sceneModel(scene: SceneKey): ModelTarget {
  const enabled = enabledAgentKinds();
  const target = state.settings?.sceneModels?.[scene]?.find((t) => enabled.includes(t.agentKind));
  if (target) return target;
  const label = SCENES.find((item) => item.key === scene)?.label ?? scene;
  throw new Error(`「${label}」场景没有可用模型，请先完成服务端登录或检查设置`);
}

let refreshThreadsRequest = 0;
const runningEventVersions = new Map<string, number>();
const optimisticRunningThreads = new Set<string>();

export async function refreshThreads() {
  const request = ++refreshThreadsRequest;
  const runningVersionsBeforeRequest = new Map(runningEventVersions);
  const optimisticBeforeRequest = new Set(optimisticRunningThreads);
  const threads = await api.listThreads();
  if (request !== refreshThreadsRequest) return;
  setState((s) => {
    reconcile(threads, "id")(s.threads);
  });
  for (const t of threads) {
    if (t.unreadTurns > 0 && state.unreadTurns[t.id] === undefined) {
      setState((s) => {
        s.unreadTurns[t.id] = t.unreadTurns;
      });
    }
  }
  const running: Record<string, boolean> = {};
  for (const t of threads) {
    const before = runningVersionsBeforeRequest.get(t.id) ?? 0;
    const current = runningEventVersions.get(t.id) ?? 0;
    const optimistic = optimisticRunningThreads.has(t.id);
    if (optimistic && optimisticBeforeRequest.has(t.id) && !t.running && current === before) {
      optimisticRunningThreads.delete(t.id);
    }
    running[t.id] = optimisticRunningThreads.has(t.id)
      ? true
      : current !== before
        ? !!state.running[t.id]
        : t.running;
  }
  setState((s) => {
    Object.assign(s.running, running);
  });
  const ids = new Set(threads.map((thread) => thread.id));
  for (const id of threadSnapshots.keys()) if (!ids.has(id)) threadSnapshots.delete(id);
  for (const thread of threads) {
    const snap = threadSnapshots.peek(thread.id);
    if (snap && thread.updatedAt > snap.updatedAt) staleThreadSnapshots.add(thread.id);
  }
}

export async function refreshProjects() {
  const projects = await api.listProjects();
  setState((s) => {
    s.projects = projects;
  });
}

export async function refreshRelayStatus() {
  try {
    const relay = await api.getRelayStatus();
    setState((s) => {
      s.relay = relay;
    });
  } catch {
    // 中转站不可用时静默
  }
}

export function setView(view: AppStore["view"]) {
  setState((s) => {
    s.view = view;
  });
}

/** 打开新会话页；若当前在会话中，把工作目录与模型带给 HomeView。 */
export function openNewSession(quote = "") {
  const id = state.currentId;
  if (id) {
    const cwd = state.cwd || "";
    const freshScratch = isScratch(cwd);
    const seed: PendingNewSessionSeed = {
      cwd: freshScratch ? "" : cwd,
      agentKind: state.agentKind,
      model: state.model,
      mode: state.mode,
      reasoningEffort: state.reasoningEffort,
      freshScratch,
      quote: quote.trim(),
    };
    setState((s) => {
      s.pendingNewSessionSeed = seed;
    });
  } else {
    setState((s) => {
      s.pendingNewSessionSeed = null;
    });
  }
  closeThread();
  setView("home");
  setState((s) => {
    s.homeComposerFocusAt = Date.now();
  });
}

/** HomeView 挂载时取走一次继承种子。 */
export function takePendingNewSessionSeed(): PendingNewSessionSeed | null {
  const seed = state.pendingNewSessionSeed;
  if (seed) queueMicrotask(() => setState((s) => { s.pendingNewSessionSeed = null; }));
  return seed;
}

const UI_UPDATE_RESTORE_KEY = "nova_lite_ui_update_restore_thread";

/** 将字节数格式化为易读的体积文案（KB / MB） */
export function formatUpdateSize(bytes?: number | null): string {
  if (!bytes || bytes <= 0) return "";
  if (bytes < 1024 * 1024) {
    return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  }
  return `${(bytes / 1048576).toFixed(1)} MB`;
}

/** 生成增量更新模式与体积标签（如「增量补丁 2.3 MB」「前端热更新 890 KB」「应用更新 8.5 MB」） */
export function describeUpdateBadge(info?: UpdateInfo | null): string {
  if (!info) return "";
  const bytes = info.downloadBytes ?? info.size;
  const sizeText = formatUpdateSize(bytes);
  const kind = info.uiOnly ? "前端热更新" : info.isDelta ? "增量补丁" : "应用更新";
  return sizeText ? `${kind} ${sizeText}` : kind;
}

/** 检查更新并静默下载暂存；返回给用户看的简短提示文案 */
export async function checkAndStageUpdate(): Promise<string> {
  const info = await api.checkUpdate();
  if (!info.hasUpdate) {
    setState((s) => {
      s.update = null;
      s.updateProgress = null;
    });
    return "已是最新版本";
  }
  if (info.staged) {
    setState((s) => {
      s.update = { ...info, staged: true };
    });
    return info.uiOnly ? "新版本已就绪，可立即刷新更新" : "新版本已就绪，可重启更新";
  }
  setState((s) => {
    s.update = info;
    s.updateProgress = null;
    s.updateStaging = true;
  });
  try {
    const res = await api.downloadStagedUpdate();
    if (res.ready) {
      const uiOnly = res.uiOnly ?? info.uiOnly;
      const downloadBytes = res.downloadBytes ?? info.downloadBytes ?? info.size;
      setState((s) => {
        s.update = {
          ...info,
          latest: res.version ?? info.latest,
          buildId: res.buildId ?? info.buildId,
          downloadBytes,
          size: downloadBytes,
          isDelta: res.isDelta ?? info.isDelta,
          uiOnly,
          changedComponents: res.changedComponents ?? info.changedComponents,
          staged: true,
        };
      });
      return uiOnly ? "新版本已下载好，可立即刷新更新" : "新版本已下载好，可重启更新";
    }
    return "已是最新版本";
  } finally {
    setState((s) => {
      s.updateStaging = false;
    });
  }
}

/** 应用已下载好的暂存更新：uiOnly 自动刷新页面秒更，含 exe 则交由后端原子替换并重启 */
export async function applyStagedUpdate(): Promise<ApplyStagedUpdateResult> {
  reportActivity(true);
  const currentThreadId = state.currentId;
  const res = await api.applyStagedUpdate();
  if (res.applied && res.uiOnly && !res.restarting) {
    if (currentThreadId) {
      try {
        sessionStorage.setItem(UI_UPDATE_RESTORE_KEY, currentThreadId);
      } catch {
        // 忽略存储限制
      }
    }
    setState((s) => {
      s.update = null;
      s.updateProgress = null;
    });
    window.location.reload();
  }
  return res;
}

let lastActivityReport = 0;
const ACTIVITY_REPORT_MS = 5000;

export function reportActivity(force = false) {
  const now = Date.now();
  if (!force && now - lastActivityReport < ACTIVITY_REPORT_MS) return;
  lastActivityReport = now;
  void api.reportActivity(state.currentId).catch(() => {});
}

let activityTrackingStarted = false;
function initActivityTracking() {
  if (activityTrackingStarted) return;
  activityTrackingStarted = true;
  const onActivity = () => reportActivity();
  for (const ev of ["pointerdown", "pointermove", "keydown", "wheel", "focus"]) {
    window.addEventListener(ev, onActivity, { passive: true });
  }
  reportActivity(true);
}

const THREAD_SNAPSHOT_LIMIT = 8;
const threadSnapshots = new LruMap<string, Thread>(THREAD_SNAPSHOT_LIMIT);
const staleThreadSnapshots = new Set<string>();
const liveUsageByThread = new Map<string, LiveUsage>();

function rememberThreadSnapshot(thread: Thread) {
  const evicted = threadSnapshots.set(thread.id, thread, state.currentId ?? undefined);
  staleThreadSnapshots.delete(thread.id);
  for (const id of evicted) staleThreadSnapshots.delete(id);
}

function getThreadSnapshot(id: string): Thread | undefined {
  return threadSnapshots.get(id);
}

function rememberCurrentThreadSnapshot() {
  const id = state.currentId;
  if (!id) return;
  const thread = threadSnapshots.peek(id);
  if (!thread) return;
  rememberThreadSnapshot({
    ...thread,
    title: state.title,
    cwd: state.cwd,
    agentKind: state.agentKind,
    model: state.model || null,
    mode: state.mode || null,
    reasoningEffort: state.reasoningEffort || null,
    items: snapshot(state.items),
    plan: state.plan ? snapshot(state.plan) : null,
  });
}

function showThreadSnapshot(thread: Thread, loadingThread: boolean, reconcileItems = false) {
  streamSeqByThread.delete(thread.id);
  flush(() =>
    setState((s) => {
      if (reconcileItems) reconcile(thread.items, "id")(s.items);
      else s.items = thread.items;
      Object.assign(s, {
        currentId: thread.id,
        plan: (thread.plan as PlanEntry[] | null) ?? null,
        proposedPlan: null,
        cwd: thread.cwd,
        title: thread.title,
        agentKind: thread.agentKind,
        model: thread.model ?? "",
        mode: thread.mode ?? "",
        reasoningEffort: thread.reasoningEffort ?? "",
        loadingThread,
        liveUsage: s.running[thread.id] ? (liveUsageByThread.get(thread.id) ?? null) : null,
      });
    }),
  );
}

let openThreadRequest = 0;
let snapshotToolUpdates:
  | {
      threadId: string;
      items: Map<number, Item>;
      deltaVersions: Map<number, number>;
      removed: Set<number>;
      version: number;
    }
  | undefined;

let switchTraceStart = 0;
let switchPointerDownAt = 0;
export function markThreadSwitchPointerDown() {
  switchPointerDownAt = performance.now();
}
export function markThreadSwitchStart() {
  switchTraceStart = performance.now();
  if (switchPointerDownAt) {
    const wait = Math.round(switchTraceStart - switchPointerDownAt);
    switchPointerDownAt = 0;
    if (wait >= 150) {
      setState((s) => {
        s.logs.push(`[切换卡顿] 点击→开始切换 等待 ${wait}ms（主线程被占）`);
      });
    }
  }
}
function traceThreadSwitch(id: string, phase: string) {
  if (!switchTraceStart) return;
  const ms = Math.round(performance.now() - switchTraceStart);
  if (ms < 150) return;
  setState((s) => {
    s.logs.push(`[切换卡顿] ${phase} +${ms}ms (会话 ${id.slice(0, 8)})`);
  });
}
export function traceThreadSwitchLayoutDone(threadId: string | null, groupCount: number) {
  if (!switchTraceStart || !threadId) return;
  const ms = Math.round(performance.now() - switchTraceStart);
  switchTraceStart = 0;
  if (ms < 150) return;
  setState((s) => {
    s.logs.push(`[切换卡顿] 布局+绘制落地 总${ms}ms (${groupCount} 组, 会话 ${threadId.slice(0, 8)})`);
  });
}

export function setUnreadTurns(id: string, count: number) {
  setState((s) => {
    s.unreadTurns[id] = count;
  });
  void api.setThreadUnread(id, count).catch(() => {});
}

export function setPromptQueuedThreads(ids: ReadonlySet<string>) {
  const cur = state.promptQueued;
  if (Object.keys(cur).length === ids.size && [...ids].every((id) => cur[id])) return;
  const next: Record<string, boolean> = {};
  for (const id of ids) next[id] = true;
  setState((s) => {
    reconcile(next)(s.promptQueued);
  });
}

const historyLoads = new Map<string, Promise<void>>();

export async function ensureHistoryItems(ids?: number[]) {
  const id = state.currentId;
  if (!id) return;
  const request = openThreadRequest;
  const wanted = ids ? new Set(ids) : undefined;
  const deferred = snapshot(state.items).filter((item) => item.deferred && (!wanted || wanted.has(item.id)));
  for (let offset = 0; offset < deferred.length; offset += 256) {
    if (state.currentId !== id || request !== openThreadRequest) return;
    const page = deferred.slice(offset, offset + 256);
    const key = `${id}:${request}:${page.map((item) => item.id).join(",")}`;
    let pending = historyLoads.get(key);
    if (!pending) {
      pending = (async () => {
        const loaded = await api.getThreadItems(id, page.map((item) => item.id));
        if (state.currentId !== id || request !== openThreadRequest) return;
        const originals = new Map(page.map((item) => [item.id, item]));
        const found = new Set(loaded.map((item) => item.id));
        if (page.some((item) => !found.has(item.id))) {
          staleThreadSnapshots.add(id);
          await openThread(id);
          return;
        }
        flush(() => {
          const current = snapshot(state.items);
          const positions = new Map(current.map((item, index) => [item.id, index]));
          const replacements = new Map<number, Item>();
          for (const item of loaded) {
            const index = positions.get(item.id);
            if (index == null || current[index] !== originals.get(item.id) || !current[index].deferred) continue;
            replacements.set(item.id, item);
          }
          if (replacements.size) {
            setState((s) => {
              s.items = current.map((item) => replacements.get(item.id) ?? item);
            });
          }
        });
        rememberCurrentThreadSnapshot();
      })().finally(() => historyLoads.delete(key));
      historyLoads.set(key, pending);
    }
    await pending;
    if (offset + 256 < deferred.length) await new Promise<void>((resolve) => setTimeout(resolve, 0));
  }
}

export async function openThread(id: string) {
  if (state.unreadTurns[id]) setUnreadTurns(id, 0);
  const switching = state.currentId !== id;
  const request = ++openThreadRequest;
  const previousId = state.currentId;
  if (switching && !switchTraceStart) markThreadSwitchStart();
  flushPendingStreamUpdates();
  if (switching) {
    rememberCurrentThreadSnapshot();
    if (previousId && state.running[previousId] && threadSnapshots.has(previousId)) {
      staleThreadSnapshots.add(previousId);
    }
  }

  const cached = getThreadSnapshot(id);
  const staleCache = !!cached && (cached.subagent || staleThreadSnapshots.has(id));
  const commitSnapshot = (thread: Thread, loadingThread: boolean, reconcileItems = false) => {
    discardPendingStreamUpdates();
    flush(() => {
      resetExpanded();
      showThreadSnapshot(thread, loadingThread, reconcileItems);
    });
  };

  if (switching && (!cached || staleCache)) {
    const meta = state.threads.find((thread) => thread.id === id);
    discardPendingStreamUpdates();
    flush(() => {
      resetExpanded();
      setState((s) => {
        Object.assign(s, {
          currentId: id,
          items: [],
          plan: null,
          proposedPlan: null,
          cwd: meta?.cwd ?? "",
          title: meta?.title ?? "",
          agentKind: meta?.agentKind ?? "lyra",
          model: meta?.model ?? "",
          mode: "",
          reasoningEffort: "",
          loadingThread: true,
          liveUsage: s.running[id] ? (liveUsageByThread.get(id) ?? null) : null,
        });
      });
    });
  }

  if (cached && !staleCache) {
    commitSnapshot(cached, false);
    if (request !== openThreadRequest || state.currentId !== id) return;
  }

  const toolUpdates = {
    threadId: id,
    items: new Map<number, Item>(),
    deltaVersions: new Map<number, number>(),
    removed: new Set<number>(),
    version: 0,
  };
  snapshotToolUpdates = toolUpdates;
  try {
    await api.reportActivity(id);
    traceThreadSwitch(id, "reportActivity 返回");
    lastActivityReport = Date.now();
    if (request !== openThreadRequest) return;
    if (cached && switching && !cached.subagent && !staleThreadSnapshots.has(id)) {
      void ensureModelOptions(cached.agentKind);
      return;
    }
    const t = await api.getThreadView(id);
    traceThreadSwitch(id, "getThread(IPC) 返回");
    if (request !== openThreadRequest) return;
    rememberThreadSnapshot(t);
    const agentKind = t.agentKind;
    if (cached) {
      if (state.currentId !== id) return;
      showThreadSnapshot(t, false, true);
    } else {
      commitSnapshot(t, false);
      if (request !== openThreadRequest || state.currentId !== id) return;
    }
    flush(() => {
      for (const item of toolUpdates.items.values()) applyOp({ t: "upsert", item });
      for (const itemId of toolUpdates.removed) applyOp({ t: "remove", itemId });
    });
    while (toolUpdates.deltaVersions.size && request === openThreadRequest && state.currentId === id) {
      const versions = new Map([...toolUpdates.deltaVersions].slice(0, 256));
      const items = await api.getThreadItems(id, [...versions.keys()]);
      if (request !== openThreadRequest || state.currentId !== id) return;
      const byId = new Map(items.map((item) => [item.id, item]));
      flush(() => {
        for (const [itemId, version] of versions) {
          if (toolUpdates.deltaVersions.get(itemId) !== version) continue;
          toolUpdates.deltaVersions.delete(itemId);
          const item = byId.get(itemId);
          applyOp(item ? { t: "upsert", item } : { t: "remove", itemId });
        }
      });
    }
    void ensureModelOptions(agentKind);
  } catch {
    if (state.currentId === id) {
      setState((s) => {
        s.loadingThread = false;
      });
    }
  } finally {
    if (snapshotToolUpdates === toolUpdates) snapshotToolUpdates = undefined;
  }
}

export function closeThread() {
  flushPendingStreamUpdates();
  rememberCurrentThreadSnapshot();
  discardPendingStreamUpdates();
  resetExpanded();
  const agentKind = lastUsed.agentKind();
  flush(() =>
    setState((s) => {
      Object.assign(s, {
        currentId: null,
        items: [],
        plan: null,
        proposedPlan: null,
        cwd: "",
        title: "",
        agentKind,
        model: lastUsed.model(agentKind),
        mode: lastUsed.mode(agentKind),
        reasoningEffort: lastUsed.reasoningEffort(agentKind),
        liveUsage: null,
      });
    }),
  );
  reportActivity(true);
}

export async function createThread(
  cwd: string,
  agentKind: AgentKind,
  model: string,
  mode: string,
  reasoningEffort: string,
  ephemeral = false,
): Promise<string> {
  if (!isSupportedAgentKind(agentKind)) throw new Error(`不支持的后端：${agentKind || "未指定"}`);
  const t = await api.createThread(
    cwd,
    agentKind,
    model || null,
    mode || null,
    reasoningEffort || null,
    ephemeral,
  );
  rememberThreadSnapshot(t);
  const storedAgentKind = t.agentKind;
  lastUsed.setMode(storedAgentKind, t.mode ?? "");
  lastUsed.setReasoningEffort(storedAgentKind, t.reasoningEffort ?? "");
  flush(() =>
    setState((s) => {
      Object.assign(s, {
        expanded: {},
        currentId: t.id,
        items: t.items,
        plan: (t.plan as PlanEntry[] | null) ?? null,
        proposedPlan: null,
        cwd: t.cwd,
        title: t.title,
        agentKind: storedAgentKind,
        model: t.model ?? "",
        mode: t.mode ?? "",
        reasoningEffort: t.reasoningEffort ?? "",
        loadingThread: false,
      });
      s.running[t.id] = false;
    }),
  );
  reportActivity(true);
  void refreshThreads();
  void refreshProjects();
  void ensureModelOptions(storedAgentKind);
  return t.id;
}

export const PENDING_THREAD_PREFIX = "__pending__";
export const optimisticHandoffs = new Map<string, string>();

export function isPendingThreadId(id: string | null | undefined): boolean {
  return !!id && id.startsWith(PENDING_THREAD_PREFIX);
}

export function runningTaskChains(): { active: Set<string>; rootCount: number } {
  return taskChains({
    threads: state.threads,
    isRunning: (id) => !!state.running[id],
    queuedThreads: Object.keys(state.promptQueued),
  });
}

export function chainUnreadTurns(thread: ThreadMeta | undefined): number {
  if (!thread) return 0;
  const ids = new Set<string>([thread.id]);
  let changed = true;
  while (changed) {
    changed = false;
    for (const candidate of state.threads) {
      if (candidate.parentThreadId && ids.has(candidate.parentThreadId) && !ids.has(candidate.id)) {
        ids.add(candidate.id);
        changed = true;
      }
    }
  }
  return state.threads.reduce(
    (sum, candidate) => sum + (ids.has(candidate.id) ? (state.unreadTurns[candidate.id] ?? 0) : 0),
    0,
  );
}

export async function openNextUnreadThread(): Promise<void> {
  const visible = state.threads.filter((t) => !t.subagent && !t.experienceThread && !t.employeeThread);
  const visibleIds = new Set(visible.map((t) => t.id));
  const unreadRoots = visible.filter(
    (t) => (!t.parentThreadId || !visibleIds.has(t.parentThreadId)) && chainUnreadTurns(t) > 0,
  );
  if (unreadRoots.length === 0) {
    const target = nextRunningThread(
      state.threads.filter((thread) => !isPendingThreadId(thread.id)),
      state.currentId,
      state.running,
    );
    if (target) {
      setView("home");
      await openThread(target.id);
    }
    return;
  }
  const currentIndex = unreadRoots.findIndex((root) => {
    let node = state.threads.find((t) => t.id === state.currentId);
    const seen = new Set<string>();
    while (node && !seen.has(node.id)) {
      if (node.id === root.id) return true;
      seen.add(node.id);
      node = state.threads.find((t) => t.id === node?.parentThreadId);
    }
    return false;
  });
  const root = unreadRoots[(currentIndex + 1) % unreadRoots.length];
  const target =
    latestFireStage(
      state.threads,
      root,
      (id) => !!state.running[id],
      (id) => state.unreadTurns[id] ?? 0,
      "unread",
    ) ?? root;
  setView("home");
  await openThread(target.id);
}

export function createThreadOptimistic(
  cwd: string,
  agentKind: AgentKind,
  model: string,
  mode: string,
  reasoningEffort: string,
  text: string,
  images: PromptImage[],
  ephemeral: boolean,
  autoScene = "",
): void {
  if (!isSupportedAgentKind(agentKind)) throw new Error(`不支持的后端：${agentKind || "未指定"}`);
  const pendingId = PENDING_THREAD_PREFIX + crypto.randomUUID();
  setState((s) => {
    Object.assign(s, {
      expanded: {},
      currentId: pendingId,
      items: [],
      plan: null,
      proposedPlan: null,
      cwd,
      title: "",
      agentKind,
      model,
      mode,
      reasoningEffort,
      loadingThread: false,
    });
  });
  setState((s) => {
    s.items[0] = {
      type: "user",
      id: -Date.now(),
      text,
      images,
      ts: Date.now(),
    } as Item;
  });
  bumpChatScrollToBottom();
  void (async () => {
    let createdId: string | null = null;
    try {
      const t = await api.createThread(
        cwd,
        agentKind,
        model || null,
        mode || null,
        reasoningEffort || null,
        ephemeral,
        null,
        autoScene || null,
      );
      createdId = t.id;
      rememberThreadSnapshot(t);
      const storedAgentKind = t.agentKind;
      lastUsed.setMode(storedAgentKind, t.mode ?? "");
      lastUsed.setReasoningEffort(storedAgentKind, t.reasoningEffort ?? "");
      if (state.currentId === pendingId) {
        optimisticHandoffs.set(t.id, pendingId);
        flush(() =>
          setState((s) => {
            Object.assign(s, {
              currentId: t.id,
              items: t.items,
              plan: (t.plan as PlanEntry[] | null) ?? null,
              proposedPlan: null,
              cwd: t.cwd,
              title: t.title,
              agentKind: storedAgentKind,
              model: t.model ?? "",
              mode: t.mode ?? "",
              reasoningEffort: t.reasoningEffort ?? "",
              loadingThread: false,
            });
            s.running[t.id] = true;
          }),
        );
        reportActivity(true);
        await sendPromptTo(t.id, text, images);
      } else {
        await sendPromptTo(t.id, text, images);
      }
      void refreshThreads();
      void refreshProjects();
      void ensureModelOptions(storedAgentKind);
    } catch (error) {
      if (createdId) {
        const id = createdId;
        setState((s) => {
          s.running[id] = false;
        });
        optimisticRunningThreads.delete(createdId);
      }
      if (state.currentId === pendingId || (createdId && state.currentId === createdId)) {
        rememberPromptDraft(text, images);
        setState((s) => {
          s.items = [];
          s.currentId = null;
        });
        setView("home");
      }
      showToast(`${createdId ? "消息发送失败" : "会话创建失败"}：${String(error)}`);
      console.error("optimistic create_thread failed", error);
    }
  })();
}

export const lastUsed = {
  agentKind: (): AgentKind => {
    const kind = localStorage.getItem("fd:lastAgentKind");
    return kind === "alkaid" || !kind ? "lyra" : kind;
  },
  setAgentKind: (v: AgentKind) => localStorage.setItem("fd:lastAgentKind", v),
  model: (agentKind: AgentKind = "lyra") => {
    if (agentKind !== lastUsed.agentKind()) return "";
    return localStorage.getItem("fd:lastUsedModel") ?? localStorage.getItem(`fd:${agentKind}:lastModel`) ?? "";
  },
  modelName: (agentKind: AgentKind = "lyra") => {
    if (agentKind !== lastUsed.agentKind()) return "";
    return localStorage.getItem("fd:lastUsedModelName") ?? localStorage.getItem(`fd:${agentKind}:lastModelName`) ?? "";
  },
  mode: (agentKind: AgentKind = "lyra") => localStorage.getItem(`fd:${agentKind}:lastMode`) ?? "",
  reasoningEffort: (agentKind: AgentKind = "lyra") => localStorage.getItem(`fd:${agentKind}:lastReasoningEffort`) ?? "",
  setModel: (agentKind: AgentKind, v: string, name?: string | null) => {
    const prevModel = lastUsed.model(agentKind);
    const prevName = lastUsed.modelName(agentKind);
    lastUsed.setAgentKind(agentKind);
    localStorage.setItem("fd:lastUsedModel", v);
    const resolved =
      name?.trim() ||
      modelChoices(agentKind).find((c) => c.value === v)?.name ||
      (v && v === prevModel ? prevName : "");
    if (resolved) {
      localStorage.setItem("fd:lastUsedModelName", resolved);
    }
  },
  setModelName: (agentKind: AgentKind, name: string) => {
    const resolved = name.trim();
    if (!resolved) return;
    if (agentKind === lastUsed.agentKind()) localStorage.setItem("fd:lastUsedModelName", resolved);
  },
  setMode: (agentKind: AgentKind, v: string) => {
    localStorage.setItem(`fd:${agentKind}:lastMode`, v);
  },
  setReasoningEffort: (agentKind: AgentKind, v: string) =>
    localStorage.setItem(`fd:${agentKind}:lastReasoningEffort`, v),
};

function syncLyraConfigDefaultModel(agentKind: AgentKind, options: ModelOptions | null) {
  if (agentKind !== "lyra" || !options || options.pending) return;
  syncSimpleModeServerScenes(options);
  const configured = options.configOptions?.find((option) => option.id === "model")?.currentValue?.trim();
  if (!configured) return;

  const previous = lyraConfigDefaultModel();
  if (previous && previous !== configured && lastUsed.agentKind() === "lyra") {
    const remembered = lastUsed.model("lyra");
    if (!remembered || remembered === previous) {
      const choice = modelChoices("lyra").find((item) => item.value === configured);
      lastUsed.setModel("lyra", configured, choice?.name);
    }
  }
  setLyraConfigDefaultModel(configured);
}

function syncSimpleModeServerScenes(options: ModelOptions | null | undefined) {
  if (!options || options.pending || !options.serverSceneModels || !state.settings) return;
  const updated = mergeSimpleModeServerScenes(snapshot(state.settings), options.serverSceneModels);
  if (!updated) return;
  setState((s) => {
    s.settings = updated;
  });
  const nextModel = updated.sceneModels.lightweight[0]?.model;
  if (nextModel) {
    const choice = modelChoices("lyra").find((item) => item.value === nextModel);
    lastUsed.setAgentKind("lyra");
    lastUsed.setModel("lyra", nextModel, choice?.name);
  }
  void api.setSettings(updated).catch(() => {});
}

export function isSubagentThread(id: string | null = state.currentId): boolean {
  return !!id && !!state.threads.find((thread) => thread.id === id)?.subagent;
}

export async function setThreadModel(model: string) {
  const id = state.currentId;
  if (!id || isSubagentThread(id)) return;
  await assertThreadBackend(id);
  setState((s) => {
    s.model = model;
  });
  try {
    await api.setThreadModel(id, model || null);
  } catch (error) {
    await openThread(id).catch(() => {});
    void message(String(error), { kind: "error" });
  }
}

export async function pickThreadModel(agentKind: AgentKind, model: string) {
  if (state.settings?.simpleMode) return;
  if (!isSupportedAgentKind(agentKind)) throw new Error(`不支持的后端：${agentKind || "未指定"}`);
  const id = state.currentId;
  if (id && !isSubagentThread(id) && !isSupportedAgentKind(state.agentKind)) {
    try {
      if (!model) throw new Error("请选择一个具体的 Lyra 模型以完成迁移");
      await api.bindThreadToLyra(id, model);
    } catch (error) {
      void message(String(error), { kind: "error" });
      throw error;
    }
    await openThread(id);
    return;
  }
  if (id && !isSubagentThread(id) && agentKind !== state.agentKind) {
    try {
      await api.setThreadAgent(id, agentKind, model || null, state.mode || null, state.reasoningEffort || null);
    } catch (error) {
      await openThread(id).catch(() => {});
      void message(String(error), { kind: "error" });
      return;
    }
    await openThread(id);
    return;
  }
  await setThreadModel(model);
}

function syncThreadAgentFromMeta(meta: ThreadMeta) {
  const agentKind = meta.agentKind;
  if (agentKind === state.agentKind && (meta.model ?? "") === state.model) return;
  const switched = agentKind !== state.agentKind;
  setState((s) => {
    s.agentKind = agentKind;
    s.model = meta.model ?? "";
  });
  if (switched) {
    void ensureModelOptions(agentKind);
    void refreshSlashCommands(agentKind);
  }
}

export async function setThreadMode(mode: string) {
  const id = state.currentId;
  if (!id || isSubagentThread(id)) return;
  await assertThreadBackend(id);
  setState((s) => {
    s.mode = mode;
  });
  lastUsed.setMode(state.agentKind, mode);
  await api.setThreadMode(id, mode || null);
}

export async function implementProposedPlan() {
  const plan = state.proposedPlan;
  if (!plan || !state.currentId || isSubagentThread()) return;
  setState((s) => {
    s.proposedPlan = null;
  });
  await setThreadMode("build");
  await sendPrompt(`请按以下计划开始实施：\n\n${plan}`);
}

export function dismissProposedPlan() {
  setState((s) => {
    s.proposedPlan = null;
  });
}

export async function deleteThread(id: string) {
  await api.deleteThread(id);
  threadSnapshots.delete(id);
  if (state.currentId === id) closeThread();
  await refreshThreads();
}

export async function deleteThreads(ids: string[]): Promise<number> {
  const deleted = await api.deleteThreads(ids);
  for (const id of ids) {
    threadSnapshots.delete(id);
  }
  if (state.currentId && ids.includes(state.currentId)) closeThread();
  await refreshThreads();
  return deleted;
}

export async function deleteProjectThreads(ids: string[]): Promise<number> {
  const activeId = state.currentId;
  const deleted = await api.deleteProjectThreads(ids);
  for (const id of ids) {
    threadSnapshots.delete(id);
  }
  await refreshThreads();
  if (activeId && !state.threads.some((thread) => thread.id === activeId)) closeThread();
  return deleted;
}

export async function sendPrompt(text: string, images: PromptImage[] = []) {
  const id = state.currentId;
  if (!id || isSubagentThread(id) || (!text.trim() && images.length === 0)) return;
  if (await tryBuiltinPrompt(id, text, images)) return;
  await deliverPrompt(id, text, images);
}

type StageInput = { currentPrompt: string; stagePrompt: string; stageIndex: number };

export const STAGE_COMMAND_PATTERN = /(^|\s)\/stage(\d*)(?:[ \t]+|(?=\r?\n)|$)/i;

function parseStageInput(input: string): StageInput | null {
  const match = STAGE_COMMAND_PATTERN.exec(input);
  if (!match) return null;
  const commandStart = match.index + match[1].length;
  const stageNumber = match[2] ? Number(match[2]) : 1;
  if (!Number.isSafeInteger(stageNumber) || stageNumber < 1) {
    throw new Error("Stage 编号必须从 1 开始，例如 /stage2 复核当前方案");
  }
  const stagePrompt = input.slice(commandStart + match[0].length - match[1].length).trim();
  if (!stagePrompt) throw new Error("请在 /stage 后输入新会话提示词，例如 /stage 复核当前方案");
  return { currentPrompt: input.slice(0, commandStart).trim(), stagePrompt, stageIndex: stageNumber - 1 };
}

async function startStageThread(sourceThreadId: string, prompt: string): Promise<void> {
  const thread = await api.createStageThread(sourceThreadId);
  const ownTitle = prompt.split(/\r?\n/, 1)[0].trim().slice(0, 40) || "Stage";
  await api.renameThread(thread.id, ownTitle);
  thread.title = ownTitle;
  rememberThreadSnapshot(thread);
  await refreshThreads();
  await openThread(thread.id);
  setState((s) => {
    s.running[thread.id] = true;
  });
  void api.generateThreadTitle(thread.id, prompt.slice(0, 1200)).catch(() => {});
  try {
    await api.sendPrompt(thread.id, prompt);
  } catch (error) {
    setState((s) => {
      s.running[thread.id] = false;
    });
    throw error;
  }
}

async function assertThreadBackend(threadId: string) {
  const agentKind =
    threadId === state.currentId
      ? state.agentKind
      : state.threads.find((thread) => thread.id === threadId)?.agentKind ?? (await api.getThread(threadId)).agentKind;
  if (!isSupportedAgentKind(agentKind)) {
    throw new Error(`不支持的后端：${agentKind || "未指定"}，请改绑 Lyra 模型后继续`);
  }
}

async function tryBuiltinPrompt(threadId: string, text: string, images: PromptImage[]): Promise<boolean> {
  await assertThreadBackend(threadId);
  const builtInInput = text.trim();
  const stage = parseStageInput(builtInInput);
  if (stage) {
    if (images.length > 0) throw new Error("/stage 暂不支持附件");
    if (stage.currentPrompt) await deliverPrompt(threadId, stage.currentPrompt, []);
    await startStageThread(threadId, stage.stagePrompt);
    return true;
  }
  if (/^\/plan(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/plan(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /plan 后输入规划目标，例如 /plan 设计登录流程");
    await deliverPrompt(threadId, buildPlanPrompt(goal), images, builtInInput);
    return true;
  }
  if (/^\/easy(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/easy(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /easy 后输入明确的小修改目标，例如 /easy 修复这个类型错误");
    await deliverPrompt(threadId, buildEasyPrompt(goal), images, builtInInput);
    return true;
  }
  if (/^\/fire(?:\s|$)/i.test(builtInInput)) {
    if (images.length > 0) throw new Error("/fire 暂不支持附件");
    const parsed = parseFireInput(builtInInput);
    await startFireRelay(parsed.goal, parsed.acceptanceCriteria, threadId, builtInInput);
    return true;
  }
  if (/^\/setup(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/setup(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /setup 后输入要接入的模型，例如 /setup qwen3.8");
    pendingSetupConfigRefresh.add(threadId);
    try {
      await deliverPrompt(threadId, buildIntegrateModelPrompt(goal), images, builtInInput);
    } catch (error) {
      pendingSetupConfigRefresh.delete(threadId);
      throw error;
    }
    return true;
  }
  if (/^\/target(?:\s|$)/i.test(builtInInput)) {
    throw new Error("/target 只能与 /fire 一起发送");
  }
  return false;
}

export function assertBuiltinPrompt(text: string, images: PromptImage[] = []) {
  const builtInInput = text.trim();
  const stage = parseStageInput(builtInInput);
  if (stage) {
    if (images.length > 0) throw new Error("/stage 暂不支持附件");
    return;
  }
  if (/^\/plan(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/plan(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /plan 后输入规划目标，例如 /plan 设计登录流程");
    return;
  }
  if (/^\/easy(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/easy(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /easy 后输入明确的小修改目标，例如 /easy 修复这个类型错误");
    return;
  }
  if (/^\/fire(?:\s|$)/i.test(builtInInput)) {
    if (images.length > 0) throw new Error("/fire 暂不支持附件");
    parseFireInput(builtInInput);
    return;
  }
  if (/^\/setup(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/setup(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /setup 后输入要接入的模型，例如 /setup qwen3.8");
    return;
  }
  if (/^\/target(?:\s|$)/i.test(builtInInput)) {
    throw new Error("/target 只能与 /fire 一起发送");
  }
}

async function deliverPrompt(threadId: string, text: string, images: PromptImage[], typed = text) {
  if (isSubagentThread(threadId)) return;
  await assertThreadBackend(threadId);
  rememberPromptDisplay(text, typed);
  const optimisticId = state.currentId === threadId ? -Date.now() : null;
  if (optimisticId !== null) {
    setState((s) => {
      s.items.push({
        type: "user",
        id: optimisticId,
        text,
        images,
        ts: Date.now(),
      } as Item);
    });
    bumpChatScrollToBottom();
  }

  const resumedFireStep = resumeFireRelay(threadId);
  const currentMode = state.currentId === threadId ? state.mode : "";
  setState((s) => {
    s.proposedPlan = null;
  });
  optimisticRunningThreads.add(threadId);
  setState((s) => {
    s.running[threadId] = true;
  });
  try {
    if ((currentMode || "").toLowerCase() !== "build") {
      await api.setThreadMode(threadId, "build");
      if (state.currentId === threadId) {
        setState((s) => {
          s.mode = "build";
        });
        lastUsed.setMode(state.agentKind, "build");
      }
    }
    const outbound = resumedFireStep?.role === "judge" ? fireJudgeResumePrompt(text) : text;
    rememberPromptDisplay(outbound, typed);
    await api.sendPrompt(threadId, outbound, images);
  } catch (e) {
    optimisticRunningThreads.delete(threadId);
    if (optimisticId !== null && state.currentId === threadId) {
      setState((s) => {
        s.items = s.items.filter((item) => item.id !== optimisticId);
      });
    }
    if (resumedFireStep && fireRelaySteps.get(threadId) === resumedFireStep) {
      fireRelaySteps.delete(threadId);
      suspendedFireRelaySteps.set(threadId, resumedFireStep);
      persistFireRelayState();
    }
    setState((s) => {
      s.running[threadId] = false;
    });
    throw e;
  }
}

type FireRelayStep = {
  rootId: string;
  goal: string;
  acceptanceCriteria: string | null;
  role: "work" | "judge";
  attempt: number;
};

const fireRelaySteps = new Map<string, FireRelayStep>();
const pendingSetupConfigRefresh = new Set<string>();
const suspendedFireRelaySteps = new Map<string, FireRelayStep>();
const fireRelayStepHistory = new Map<string, FireRelayStep>();
const latestFireThreadByRoot = new Map<string, string>();
const completedFireRoots = new Set<string>();
const FIRE_RELAY_STATE_KEY = "fd:fireRelayState:v1";
const FIRE_MAX_ATTEMPTS = 20;

type PersistedFireRelayState = {
  steps: [string, FireRelayStep][];
  latest: [string, string][];
  completed: string[];
};

function persistFireRelayState() {
  const steps = new Map(fireRelayStepHistory);
  for (const [threadId, step] of fireRelaySteps) steps.set(threadId, step);
  for (const [threadId, step] of suspendedFireRelaySteps) steps.set(threadId, step);
  const snap: PersistedFireRelayState = {
    steps: [...steps],
    latest: [...latestFireThreadByRoot],
    completed: [...completedFireRoots],
  };
  try {
    localStorage.setItem(FIRE_RELAY_STATE_KEY, JSON.stringify(snap));
  } catch {
    // ignore
  }
}

function restoreFireRelayState() {
  try {
    const snap = JSON.parse(localStorage.getItem(FIRE_RELAY_STATE_KEY) ?? "null") as PersistedFireRelayState | null;
    if (!snap || !Array.isArray(snap.steps) || !Array.isArray(snap.latest)) return;
    for (const [threadId, step] of snap.steps) {
      if (
        !threadId ||
        !step?.rootId ||
        !step.goal ||
        (step.role !== "work" && step.role !== "judge") ||
        !Number.isInteger(step.attempt)
      ) {
        continue;
      }
      suspendedFireRelaySteps.set(threadId, step);
      fireRelayStepHistory.set(threadId, step);
    }
    for (const [rootId, threadId] of snap.latest) {
      if (rootId && threadId) latestFireThreadByRoot.set(rootId, threadId);
    }
    if (Array.isArray(snap.completed)) {
      for (const rootId of snap.completed) if (rootId) completedFireRoots.add(rootId);
    }
  } catch {
    localStorage.removeItem(FIRE_RELAY_STATE_KEY);
  }
}

restoreFireRelayState();

type ParsedFireInput = {
  goal: string;
  acceptanceCriteria: string | null;
};

function parseFireInput(input: string): ParsedFireInput {
  const body = input.replace(/^\/fire(?:[ \t]+|(?=\r?\n)|$)/i, "");
  const targetMatches = [...body.matchAll(/^\/target(?:[ \t]+(.*)|[ \t]*)$/gim)];
  if (targetMatches.length > 1) throw new Error("每个 /fire 只能指定一次 /target");

  const target = targetMatches[0];
  if (!target || target.index === undefined) {
    return { goal: body.trim(), acceptanceCriteria: null };
  }

  const goal = body.slice(0, target.index).trim();
  const firstRule = target[1]?.trim() ?? "";
  const remainingRules = body.slice(target.index + target[0].length).trim();
  const acceptanceCriteria = [firstRule, remainingRules].filter(Boolean).join("\n");
  if (!acceptanceCriteria) throw new Error("请在 /target 后输入验收规则");
  return { goal, acceptanceCriteria };
}

function fireConclusion(thread: Thread): string {
  return (
    [...thread.items]
      .reverse()
      .find((item): item is Extract<Item, { type: "assistant" }> => item.type === "assistant" && !!item.text.trim())
      ?.text.trim() ?? "（会话没有给出结论）"
  );
}

function fireWorkPrompt(goal: string, previousVerdict?: string): string {
  const resultNote = `最终回复保持简短、只写可核实的信息：完成结果、实际改动的文件或产物、验证结果；只有确实存在时才写未完成项或阻塞。不要复述任务、输出泛泛总结或编造后续建议。`;

  if (!previousVerdict) {
    return `直接在当前项目中完成下面的目标，不要只给建议或方案。开始前先检查项目现状、已有实现和未提交改动，在已有基础上推进并避免覆盖现有成果。\n\n目标：\n${goal}\n\n${resultNote}`;
  }

  return `这是一个独立的后续执行阶段，你看不到之前阶段的完整对话。先检查当前项目状态、版本控制差异和相关文件，确认已有成果；不要从零重做，只处理上次验收明确指出的未满足项。验收内容是线索而不是项目事实，修改前请自行核实。\n\n目标：\n${goal}\n\n上次验收结果：\n${previousVerdict}\n\n${resultNote}`;
}

function fireJudgePrompt(step: FireRelayStep, conclusion: string): string {
  const criteria = step.acceptanceCriteria
    ? `以下验收规则具有最高优先级且每一条都必须满足：\n${step.acceptanceCriteria}\n\n逐条核验这些规则；任何一条不满足或无法从项目状态中确认，都必须判定为不符合。目标描述和执行阶段说明不能替代、弱化或改写验收规则。`
    : `根据目标逐项核验实际完成情况；任何关键要求不满足或无法确认，都必须判定为不符合。`;
  return `你是独立验收者，不要继续实现或修改任务。\n\n目标：\n${step.goal}\n\n${criteria}\n\n执行阶段的最终说明（仅作为定位线索，不是完成证据）：\n${conclusion}\n\n请检查当前项目的实际状态、版本控制差异、相关文件和可用的验证结果，不要依据执行阶段回复的篇幅、格式或自述做判断。最后必须单独输出一行 FIRE_ACCEPTED 或 FIRE_REJECTED，且该标记必须是回复的最后一行。`;
}

function fireJudgeResumePrompt(text: string): string {
  return `当前会话仍处于 Fire 自动验收流程的判断阶段：你只做核验，不要实现功能、修改文件或执行任何写操作，需要改动的部分会由下一个执行阶段完成。\n\n用户补充：\n${text}\n\n请结合该补充重新核验当前项目的实际状态。最后必须单独输出一行 FIRE_ACCEPTED 或 FIRE_REJECTED，且该标记必须是回复的最后一行。`;
}

function fireStepTitle(step: FireRelayStep, status = ""): string {
  let base: string;
  if (step.role === "judge") {
    base = `[Fire] 判断 ${step.attempt}`;
  } else if (step.attempt === 1) {
    base = `[Fire] 目标 · ${step.goal.slice(0, 28)}`;
  } else {
    base = `[Fire] 阶段 ${step.attempt}`;
  }
  return status ? `${base} · ${status}` : base;
}

function resumeFireRelay(threadId: string): FireRelayStep | null {
  const step =
    fireRelaySteps.get(threadId) ?? suspendedFireRelaySteps.get(threadId) ?? fireRelayStepHistory.get(threadId);
  if (!step || latestFireThreadByRoot.get(step.rootId) !== threadId) return null;

  const wasCompleted = completedFireRoots.delete(step.rootId);
  for (const [activeId, activeStep] of fireRelaySteps) {
    if (activeId !== threadId && activeStep.rootId === step.rootId) {
      fireRelaySteps.delete(activeId);
      suspendedFireRelaySteps.set(activeId, activeStep);
    }
  }
  const wasSuspended = suspendedFireRelaySteps.delete(threadId);
  fireRelaySteps.set(threadId, step);
  if (wasSuspended || wasCompleted) {
    void api.renameThread(threadId, fireStepTitle(step)).then(refreshThreads).catch(() => {});
  }
  persistFireRelayState();
  return step;
}

async function createFireThread(step: FireRelayStep, title: string, prompt: string): Promise<string> {
  const root = await api.getThread(step.rootId);
  if (!isSupportedAgentKind(root.agentKind)) throw new Error(`不支持的后端：${root.agentKind || "未指定"}`);
  const thread = await api.createThread(root.cwd, root.agentKind, root.model ?? null, "build", null, false, step.rootId);
  await api.renameThread(thread.id, title);
  fireRelaySteps.set(thread.id, step);
  fireRelayStepHistory.set(thread.id, step);
  latestFireThreadByRoot.set(step.rootId, thread.id);
  persistFireRelayState();
  await refreshThreads();
  if (isViewingFireChain(step.rootId)) await openThread(thread.id);
  setState((s) => {
    s.running[thread.id] = true;
  });
  await api.sendPrompt(thread.id, prompt);
  return thread.id;
}

function isViewingFireChain(rootId: string): boolean {
  const currentId = state.currentId;
  if (!currentId) return false;
  if (currentId === rootId) return true;
  const step =
    fireRelayStepHistory.get(currentId) ?? fireRelaySteps.get(currentId) ?? suspendedFireRelaySteps.get(currentId);
  return step?.rootId === rootId;
}

async function advanceFireRelay(threadId: string) {
  const step = fireRelaySteps.get(threadId);
  if (!step) return;
  fireRelaySteps.delete(threadId);
  persistFireRelayState();
  const thread = await api.getThread(threadId);
  if (step.role === "work") {
    const conclusion = fireConclusion(thread);
    await createFireThread(
      { ...step, role: "judge" },
      `[Fire] 判断 ${step.attempt}`,
      fireJudgePrompt(step, conclusion),
    );
    return;
  }

  const verdict = fireConclusion(thread);
  if (/FIRE_ACCEPTED\s*$/i.test(verdict)) {
    completedFireRoots.add(step.rootId);
    persistFireRelayState();
    await api.renameThread(thread.id, `[Fire] 判断 ${step.attempt} · 符合`);
    await refreshThreads();
    await api.notifyFireDone(thread.id, true);
    return;
  }
  if (step.attempt >= FIRE_MAX_ATTEMPTS) {
    completedFireRoots.add(step.rootId);
    persistFireRelayState();
    await api.renameThread(thread.id, `[Fire] 判断 ${step.attempt} · 已停止`);
    await refreshThreads();
    await api.notifyFireDone(thread.id, false);
    return;
  }
  await createFireThread(
    {
      rootId: step.rootId,
      goal: step.goal,
      acceptanceCriteria: step.acceptanceCriteria,
      role: "work",
      attempt: step.attempt + 1,
    },
    `[Fire] 阶段 ${step.attempt + 1}`,
    fireWorkPrompt(step.goal, verdict),
  );
}

async function suspendFireRelay(threadId: string, manual: boolean) {
  const step = fireRelaySteps.get(threadId);
  if (!step) return;
  fireRelaySteps.delete(threadId);
  suspendedFireRelaySteps.set(threadId, step);
  persistFireRelayState();
  await api.renameThread(threadId, fireStepTitle(step, manual ? "已暂停" : "异常暂停"));
  await refreshThreads();
}

export async function startFireRelay(
  goal: string,
  acceptanceCriteria: string | null = null,
  threadId?: string | null,
  typed = goal,
) {
  const rootId = threadId ?? state.currentId;
  if (isSubagentThread(rootId)) return;
  const trimmed = goal.trim();
  if (!rootId || !trimmed) throw new Error("请在 /fire 后输入目标");
  const root = await api.getThread(rootId);
  if (!isSupportedAgentKind(root.agentKind)) throw new Error(`不支持的后端：${root.agentKind || "未指定"}`);
  if (state.running[rootId]) throw new Error("请等待当前会话结束后再启动 /fire");
  await api.setThreadMode(rootId, "build");
  if (state.currentId === rootId) {
    setState((s) => {
      s.mode = "build";
    });
  }
  await api.renameThread(rootId, `[Fire] 目标 · ${trimmed.slice(0, 28)}`);
  suspendedFireRelaySteps.delete(rootId);
  completedFireRoots.delete(rootId);
  const rootStep: FireRelayStep = {
    rootId,
    goal: trimmed,
    acceptanceCriteria,
    role: "work",
    attempt: 1,
  };
  fireRelaySteps.set(rootId, rootStep);
  fireRelayStepHistory.set(rootId, rootStep);
  latestFireThreadByRoot.set(rootId, rootId);
  persistFireRelayState();
  await refreshThreads();
  if (state.currentId === rootId) bumpChatScrollToBottom();
  setState((s) => {
    s.proposedPlan = null;
    s.running[rootId] = true;
  });
  try {
    const prompt = fireWorkPrompt(trimmed);
    rememberPromptDisplay(prompt, typed);
    await api.sendPrompt(rootId, prompt, []);
  } catch (e) {
    if (fireRelaySteps.get(rootId) === rootStep) {
      fireRelaySteps.delete(rootId);
      suspendedFireRelaySteps.set(rootId, rootStep);
      persistFireRelayState();
    }
    setState((s) => {
      s.running[rootId] = false;
    });
    throw e;
  }
}

async function handleFireStart(threadId: string, text: string) {
  const parsed = parseFireInput(text.trim());
  await startFireRelay(parsed.goal, parsed.acceptanceCriteria, threadId, text);
}

const [chatScrollToBottomTick, setChatScrollToBottomTick] = createSignal(0);

const [toastMessage, setToastMessage] = createSignal<string | null>(null);
let toastTimer: ReturnType<typeof setTimeout> | undefined;
export function toastMessageSignal() {
  return toastMessage();
}
export function showToast(text: string, ms = 3600) {
  setToastMessage(text);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => setToastMessage(null), ms);
}

export function chatScrollToBottomSignal() {
  return chatScrollToBottomTick();
}
function bumpChatScrollToBottom() {
  setChatScrollToBottomTick((n) => n + 1);
}

export async function sendPromptTo(threadId: string, text: string, images: PromptImage[]) {
  if (isSubagentThread(threadId) || (!text.trim() && images.length === 0)) return;
  if (await tryBuiltinPrompt(threadId, text, images)) return;
  await deliverPrompt(threadId, text, images);
}

export interface ChromeExtLiveStatus {
  connected: boolean;
  browser?: string | null;
  browsers?: string[];
  incognitoAllowed?: boolean | null;
  installedVersion?: string | null;
  bundledVersion?: string | null;
  outdated?: boolean;
  extensionDir?: string;
  extensionId?: string;
}

/** 实时 Chrome / Supermium 扩展连接状态（由后端 `browser:ext-status` 事件主动推送）。 */
export const [chromeExtStatus, setChromeExtStatus] = createSignal<ChromeExtLiveStatus | null>(null);

/** 0-LLM 确定性冷启动：复制扩展路径并在资源管理器打开扩展目录（兼容 Supermium 与 Chrome）。 */
export async function openChromeExtensionQuickGuide(status: {
  extensionDir: string;
  bundledVersion?: string | null;
}): Promise<void> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(status.extensionDir);
    }
  } catch {
    // 忽略无焦点剪贴板权限错误，仍然打开目录
  }
  try {
    await api.openInExplorer(status.extensionDir);
  } catch {
    // 忽略打开目录失败
  }
  showToast(
    `已复制扩展目录并打开文件夹：在 Supermium / Chrome 地址栏打开 chrome://extensions → 开启「开发者模式 / Developer mode」→ 点「加载已解压的扩展程序 / Load unpacked」粘贴路径即可（版本 ${status.bundledVersion ?? "最新"}；也可用 --load-extension="${status.extensionDir}" 参数直启）`,
    10_000,
  );
}

/** 启动剑来辅助安装 Nova Chrome 扩展（兼容 Supermium / Chrome 及中英文 UI）。 */
export async function installChromeExtensionWithJianlai(
  status: {
    chromePath: string | null;
    extensionDir: string;
    extensionId: string;
    bundledVersion?: string | null;
    connected?: boolean;
    incognitoAllowed?: boolean | null;
    outdated?: boolean;
  },
  options?: { useJianlaiAssist?: boolean },
) {
  if (status.connected && status.incognitoAllowed && status.outdated === false) {
    showToast("Nova Chrome 扩展已是最新版本并已开启无痕模式 ✓", 4000);
    return;
  }
  if (options?.useJianlaiAssist === false) {
    await openChromeExtensionQuickGuide(status);
    return;
  }
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(status.extensionDir);
    }
  } catch {
    // ignore
  }
  const version = status.bundledVersion ?? "Nova 自带版本";
  const { agentKind, model } = state.settings?.simpleMode
    ? await fetchSimpleModeTarget(api)
    : sceneModel("computer");
  const id = await createThread(await api.scratchDir(), agentKind, model, "build", "");
  await sendPromptTo(
    id,
    [
      `请为用户的 Supermium 或 Chrome 浏览器安装 Nova 自带的 Chrome 扩展（目标版本 ${version}）。速度优先：已确定的动作尽量合并在一次 jianlai_act 的 actions 数组中，不为经验搜索、保存或反馈增加任何检查。`,
      `0. 先调用 browser_debug(kind="status") 检测真实浏览器扩展连接状态（即使开启了无头模式也会直接返回扩展状态；禁止调用旧的工具名或通过 shell 探测本地端口/配置）：若 connected === true、incognitoAllowed === true、outdated === false，且 version 等于 "${version}"（若返回 extensions 列表，其中每项的 version 也都等于 "${version}"），则说明已是最新且无痕已开，立即用一句话汇报并结束，不要调用 jianlai_*。否则记下不符合的项（未连接 / 过期 / 未允许无痕 / 哪些浏览器），继续下面步骤。`,
      `以下用剑来工具（jianlai_windows / jianlai_view / jianlai_act）操作桌面（兼容中文与英文界面）；优先使用返回 elements 里的 [id]（其中 jianlai_windows(action="activate") 和 jianlai_act 默认已返回最新截图与 [1][2] 控件清单，不要紧接着重复调用 jianlai_view）；输入文字必须用 action="type"（配合 id、clear=true、text，可加 submit=true），不要用 click 传 text：`,
      `1. 先调用 jianlai_windows(action="list", query="Supermium")，若未找到再调用 jianlai_windows(action="list", query="Chrome") 查找已有用户浏览器窗口（后端已自动过滤掉 Nova Lite 自身界面窗口）。若有合适窗口则用 jianlai_windows(action="activate", windowId=...) 切到前台（若不在扩展页则合并 press Ctrl+T + type "chrome://extensions" submit=true）；若没有窗口，用 shell 启动 ${status.chromePath ? `"${status.chromePath}"` : "Supermium 或 Chrome"} 并传入参数 \`--load-extension="${status.extensionDir}"\` 与 \`"chrome://extensions"\`，再用 jianlai_view() 观察。注意 chrome:// 页面无法用 browser_* 操作，全程用剑来。`,
      `2. 若右上角「开发者模式 / Developer mode」开关为 [unchecked]，点击其对应 id 开启。`,
      `3. 查看列表中是否已有 Nova Chrome（ID ${status.extensionId}）：`,
      `   - 若已有：先核对来源路径是否为 ${status.extensionDir}；一致则直接点该卡片的「重新加载 / Reload」按钮；不一致（旧位置或损坏）则先点「移除 / Remove」并确认删除后按下面未安装步骤重新加载。`,
      `   - 若没有：点击「加载未打包的扩展程序 / 加载已解压的扩展程序 / Load unpacked」，在弹出的文件夹选择对话框中，在同一次 jianlai_act 里合并两步：对「文件夹: / Folder:」输入框执行 action="type"（id=输入框id, clear=true, text="${status.extensionDir}"）+ 对「选择文件夹 / Select Folder」按钮执行 action="click"（id=按钮id）+ action="wait"（ms=1200）。`,
      `4. 点击 Nova Chrome 卡片上的「详情 / 详细信息 / Details」；若「在无痕模式下启用 / Allow in Incognito」开关在可视区域下方，先用 jianlai_act 执行 action="scroll"（delta=6）向下滚动；若该开关为 [unchecked]，点击其 id 并 wait(1000) 等待扩展重连（若已为 [checked] 切勿重复点击关闭）。`,
      `若第 0 步返回的 extensions 列表中显示 Edge 等其它浏览器也装了该扩展且 outdated 为 true：对每个过期浏览器在其扩展页（如 edge://extensions）按第 2–3 步同样重载或重新加载。`,
      `5. 最后只调用一次 browser_debug(kind="status") 核对：connected === true、incognitoAllowed === true、outdated === false，且 version 等于 "${version}"（有 extensions 列表时每项也等于 "${version}"）。全部满足后立即用一句话汇报结果并结束，严禁再额外截图、用 shell 探测端口或做其他检查；若仍有失败项，仅针对该失败项修正一次后再调用一次 browser_debug(kind="status")，仍不符合则如实报告具体失败项并停止。`,
    ].join("\n"),
    [],
  );
}

export async function editUserMessage(itemId: number, text: string, images: PromptImage[] = []) {
  const id = state.currentId;
  if (!id || isSubagentThread(id) || (!text.trim() && images.length === 0)) return;
  await assertThreadBackend(id);
  assertBuiltinPrompt(text, images);
  const targetIndex = state.items.findIndex((item) => item.id === itemId);
  const retained = targetIndex < 0 ? state.items : state.items.slice(0, targetIndex);
  const optimisticId = -Date.now();
  setState((s) => {
    s.items = [...retained, { type: "user", id: optimisticId, text, images, ts: Date.now() } as Item];
    s.plan = s.proposedPlan = null;
    s.expanded = {};
    s.running[id] = true;
  });
  const { releasePromptQueue } = await import("./promptQueue");
  releasePromptQueue(id);
  bumpChatScrollToBottom();
  for (let attempt = 0; ; attempt++) {
    try {
      await api.truncateThread(id, itemId, text, images);
      break;
    } catch (e) {
      if (attempt >= 10) {
        setState((s) => {
          s.running[id] = false;
        });
        if (state.currentId === id) await openThread(id);
        throw e;
      }
      await new Promise((r) => setTimeout(r, 300));
      if (state.currentId !== id) return;
    }
  }
}

export async function cancelTurn(stopReason?: string, deleteWork = false) {
  const id = state.currentId;
  if (!id || isSubagentThread(id)) return;
  optimisticRunningThreads.delete(id);
  await api.cancelTurn(id, stopReason, deleteWork);
  setState((s) => {
    s.running[id] = false;
  });
}

export async function respondPermission(requestKey: string, optionId: string) {
  try {
    await api.respondPermission(requestKey, optionId);
  } finally {
    setState((s) => {
      s.permissions = s.permissions.filter((p) => p.requestKey !== requestKey);
    });
  }
}

const pendingDeltas = new Map<number, string>();
const RATE_WINDOW_MS = 500;
const RATE_SMOOTHING = 0.3;
function estimateOutputTokens(text: string): number {
  const cjk = text.match(/[\u3040-\u30ff\u3400-\u9fff\uac00-\ud7af\uf900-\ufaff]/g)?.length ?? 0;
  return cjk + (text.length - cjk) / 4;
}
const rateWindows = new Map<string, { tokens: number; since: number; tokensPerSec: number }>();
const rateUpdatedAt = new Map<string, number>();
const reportedOutputRates = new Map<string, number>();
export const [outputRates, setOutputRates] = createSignal<Record<string, number>>({});

function trackDeltaRate(threadId: string, text: string) {
  const reported = reportedOutputRates.get(threadId);
  if (reported !== undefined) return;
  const now = performance.now();
  if (text) rateUpdatedAt.set(threadId, now);
  let w = rateWindows.get(threadId);
  if (!w) {
    w = { tokens: 0, since: now, tokensPerSec: 0 };
    rateWindows.set(threadId, w);
  }
  if (now - w.since >= RATE_WINDOW_MS) {
    const inst = w.tokens / ((now - w.since) / 1000);
    if (w.tokens > 0) {
      w.tokensPerSec = w.tokensPerSec ? w.tokensPerSec + (inst - w.tokensPerSec) * RATE_SMOOTHING : inst;
    } else if (now - (rateUpdatedAt.get(threadId) ?? now) >= 1_500) {
      w.tokensPerSec = 0;
    }
    w.tokens = 0;
    w.since = now;
    const rounded = Math.round(w.tokensPerSec);
    setOutputRates((rates) => (rates[threadId] === rounded ? rates : { ...rates, [threadId]: rounded }));
  }
  w.tokens += estimateOutputTokens(text);
}

function publishReportedOutputRate(threadId: string, usage: LiveUsage) {
  const rate = usage.outputTokensPerSec;
  if (rate == null || !Number.isFinite(rate) || rate < 0) return;
  reportedOutputRates.delete(threadId);
  rateWindows.delete(threadId);
  rateUpdatedAt.delete(threadId);
  if (rate > 0) reportedOutputRates.set(threadId, rate);
  const rounded = Math.round(rate);
  setOutputRates((rates) => (rates[threadId] === rounded ? rates : { ...rates, [threadId]: rounded }));
}

export function getOutputRate(threadId: string | null | undefined): number {
  const rates = outputRates();
  if (!threadId) return 0;
  return rates[threadId] ?? 0;
}

function clearDeltaRate(threadId: string) {
  reportedOutputRates.delete(threadId);
  rateUpdatedAt.delete(threadId);
  rateWindows.delete(threadId);
  setOutputRates((rates) => {
    if (!(threadId in rates)) return rates;
    const { [threadId]: _dropped, ...rest } = rates;
    return rest;
  });
}

let deltaFlushTimer: number | undefined;
let lastDeltaFlush = 0;
const DELTA_FLUSH_MS = 33;
const pendingToolItems = new Map<number, Extract<Item, { type: "tool" }>>();
let toolUpdateFlushTimer: number | undefined;
let lastToolUpdateFlush = 0;
const TOOL_UPDATE_FLUSH_MS = 50;

function discardPendingDeltas() {
  if (deltaFlushTimer !== undefined) {
    window.clearTimeout(deltaFlushTimer);
    deltaFlushTimer = undefined;
  }
  pendingDeltas.clear();
}

function discardPendingToolUpserts() {
  if (toolUpdateFlushTimer !== undefined) {
    window.clearTimeout(toolUpdateFlushTimer);
    toolUpdateFlushTimer = undefined;
  }
  pendingToolItems.clear();
}

function discardPendingStreamUpdates() {
  discardPendingDeltas();
  discardPendingToolUpserts();
}

function flushPendingDeltas() {
  if (deltaFlushTimer !== undefined) {
    window.clearTimeout(deltaFlushTimer);
    deltaFlushTimer = undefined;
  }
  if (pendingDeltas.size === 0) return;
  lastDeltaFlush = performance.now();
  const deltas = Array.from(pendingDeltas.entries());
  pendingDeltas.clear();
  setState((s) => {
    for (const [itemId, text] of deltas) {
      for (let i = s.items.length - 1; i >= 0; i--) {
        const it = s.items[i];
        if (it.id === itemId && "text" in it) {
          it.text += text;
          break;
        }
      }
    }
  });
}

function queueDelta(op: Extract<UpdateOp, { t: "delta" }>) {
  pendingDeltas.set(op.itemId, (pendingDeltas.get(op.itemId) ?? "") + op.text);
  if (deltaFlushTimer !== undefined) return;
  const wait = Math.max(0, DELTA_FLUSH_MS - (performance.now() - lastDeltaFlush));
  deltaFlushTimer = window.setTimeout(flushPendingDeltas, wait);
}

const imageProjectionTickets = new WeakMap<Item, object>();
function projectLiveImages(item: Item) {
  const id = state.currentId;
  if (!id) return;
  const request = openThreadRequest;
  const original = snapshot(state.items).find((current) => current.id === item.id);
  if (!original) return;
  const ticket = {};
  imageProjectionTickets.set(original, ticket);
  if (item.type !== "user" || !item.images?.some((image) => image.mimeType.startsWith("image/") && image.data)) return;
  void api
    .getThreadItems(id, [item.id])
    .then(([projected]) => {
      if (state.currentId !== id || request !== openThreadRequest || projected?.type !== "user") return;
      const current = snapshot(state.items);
      const index = current.findIndex((value) => value.id === item.id);
      if (index < 0 || current[index] !== original || imageProjectionTickets.get(original) !== ticket) return;
      flush(() =>
        setState((s) => {
          s.items = current.map((value, i) => (i === index ? projected : value));
        }),
      );
      rememberCurrentThreadSnapshot();
    })
    .catch((error) => console.error("Image display projection failed", error));
}

function applyUpsert(item: Item) {
  setState((s) => {
    if (item.type === "turn") {
      if (s.currentId) liveUsageByThread.delete(s.currentId);
      s.liveUsage = null;
    }
    if (item.type === "user") {
      const optimistic = s.items.findIndex((current) => current.type === "user" && current.id < 0);
      if (optimistic >= 0) s.items.splice(optimistic, 1);
    }
    const idx = s.items.findIndex((current) => current.id === item.id);
    if (s.currentId && s.running[s.currentId]) {
      const outputText = (value: Item | undefined): string => {
        if (value?.type === "assistant" || value?.type === "thought") {
          return value.text === "思考中…" ? "" : value.text;
        }
        if (value?.type !== "tool" || value.rawInput == null) return "";
        return typeof value.rawInput === "string" ? value.rawInput : JSON.stringify(value.rawInput) ?? "";
      };
      const previousText = outputText(idx >= 0 ? s.items[idx] : undefined);
      const text = outputText(item);
      const added = text.startsWith(previousText) ? text.slice(previousText.length) : "";
      if (added) trackDeltaRate(s.currentId, added);
    }
    if (idx >= 0) reconcile(item)(s.items[idx]);
    else s.items.push(item);
  });
  if (item.type === "user") {
    const threadId = state.currentId;
    onFlush(() => {
      if (state.currentId === threadId) projectLiveImages(item);
    });
  }
}

function flushPendingToolUpserts() {
  if (toolUpdateFlushTimer !== undefined) {
    window.clearTimeout(toolUpdateFlushTimer);
    toolUpdateFlushTimer = undefined;
  }
  if (pendingToolItems.size === 0) return;
  lastToolUpdateFlush = performance.now();
  const items = Array.from(pendingToolItems.values());
  pendingToolItems.clear();
  flush(() => {
    for (const item of items) applyUpsert(item);
  });
}

function queueToolItem(item: Extract<Item, { type: "tool" }>) {
  pendingToolItems.set(item.id, item);
  if (toolUpdateFlushTimer !== undefined) return;
  const wait = Math.max(0, TOOL_UPDATE_FLUSH_MS - (performance.now() - lastToolUpdateFlush));
  toolUpdateFlushTimer = window.setTimeout(flushPendingToolUpserts, wait);
}

function flushPendingStreamUpdates() {
  flush(() => {
    flushPendingDeltas();
    flushPendingToolUpserts();
  });
}

function applyOp(op: UpdateOp) {
  if (op.t === "usage") {
    if (state.currentId) liveUsageByThread.set(state.currentId, op.usage);
    setState((s) => {
      s.liveUsage = op.usage;
    });
    return;
  }
  if (op.t === "plan") {
    flushPendingStreamUpdates();
    setState((s) => {
      s.plan = op.plan;
    });
    return;
  }
  if (op.t === "proposed_plan") {
    flushPendingStreamUpdates();
    setState((s) => {
      s.proposedPlan = op.text;
    });
    return;
  }
  if (op.t === "mode") {
    flushPendingStreamUpdates();
    const mode = normalizeUnifiedMode(op.mode) ?? "build";
    setState((s) => {
      s.mode = mode;
    });
    lastUsed.setMode(state.agentKind, mode);
    return;
  }
  if (op.t === "delta") {
    queueDelta(op);
    return;
  }
  if (op.t === "remove") {
    flushPendingStreamUpdates();
    setState((s) => {
      s.items = s.items.filter((item) => item.id !== op.itemId);
    });
    return;
  }
  if (op.item.type === "tool") {
    queueToolItem(op.item);
    if (op.item.status !== "pending" && op.item.status !== "in_progress") {
      flushPendingStreamUpdates();
    }
    return;
  }
  flushPendingStreamUpdates();
  applyUpsert(op.item);
}

async function resyncFinishedTurn(threadId: string) {
  if (threadId !== state.currentId || state.loadingThread) {
    lostStreamOps.delete(threadId);
    return;
  }
  lostStreamOps.delete(threadId);
  const request = openThreadRequest;
  try {
    const thread = await api.getThreadView(threadId);
    if (request !== openThreadRequest || state.currentId !== threadId || state.running[threadId]) return;
    discardPendingStreamUpdates();
    rememberThreadSnapshot(thread);
    showThreadSnapshot(thread, false, true);
  } catch (error) {
    console.error("Turn end resync failed", error);
  }
}

const streamSeqByThread = new Map<string, number>();
const lostStreamOps = new Set<string>();
let streamResyncTimer: number | undefined;

function noteStreamSeq(threadId: string, seq: number) {
  const last = streamSeqByThread.get(threadId);
  streamSeqByThread.set(threadId, seq);
  if (last === undefined || seq <= last + 1 || lostStreamOps.has(threadId)) return;
  lostStreamOps.add(threadId);
  setState((s) => {
    s.logs.push(`[推流] 会话 ${threadId.slice(0, 8)} 跳过 ${seq - last - 1} 条增量，本轮收尾时补快照`);
    if (s.logs.length > 500) s.logs.splice(0, s.logs.length - 500);
  });
  if (threadId !== state.currentId || state.running[threadId]) return;
  if (streamResyncTimer !== undefined) return;
  streamResyncTimer = window.setTimeout(() => {
    streamResyncTimer = undefined;
    if (state.currentId) void resyncFinishedTurn(state.currentId);
  }, 300);
}

let initialized = false;

type OptionsEvent =
  | ModelOptions
  | {
      agentKind: AgentKind;
      options: ModelOptions;
    };

function firstString(...values: unknown[]): string | undefined {
  return values.find((v): v is string => typeof v === "string");
}

function normalizeSlashCommand(raw: unknown): SlashCommand | null {
  if (typeof raw === "string") {
    const name = raw.replace(/^\/+/, "").trim();
    return name ? { name } : null;
  }
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const name = firstString(obj.name, obj.command, obj.id, obj.title) ?? "";
  const cleanName = name.replace(/^\/+/, "").trim();
  if (!cleanName) return null;
  const description = firstString(obj.description, obj.summary);
  const kind = firstString(obj.kind, obj.type);
  const input = firstString(obj.input, obj.insertText);
  return { name: cleanName, description, kind, input };
}

function normalizeSlashCommands(commands: unknown): SlashCommand[] {
  const values = Array.isArray(commands) ? commands : [];
  return values.map(normalizeSlashCommand).filter((c): c is SlashCommand => !!c);
}

export async function refreshSlashCommands(agentKind: AgentKind) {
  if (!isSupportedAgentKind(agentKind)) return;
  try {
    const commands = await api.getSlashCommands(agentKind);
    const list = normalizeSlashCommands(commands);
    setState((s) => {
      s.slashCommands[agentKind] = list;
    });
  } catch (err) {
    console.warn(`拉取 ${agentKind} 斜杠命令失败`, err);
  }
}

export async function initStore() {
  if (initialized) return;
  initialized = true;
  await migrateLocalModelSelections();
  setInterval(() => {
    for (const threadId of rateWindows.keys()) {
      if (state.running[threadId]) trackDeltaRate(threadId, "");
      else clearDeltaRate(threadId);
    }
  }, RATE_WINDOW_MS);

  await listen<OptionsEvent>("acp:options", (e) => {
    const payload = e.payload;
    if ("options" in payload && "agentKind" in payload && isSupportedAgentKind(payload.agentKind)) {
      setModelOptions(payload.agentKind, payload.options);
      syncLyraConfigDefaultModel(payload.agentKind, payload.options);
      const model = lastUsed.model(payload.agentKind);
      const name = modelChoices(payload.agentKind).find((c) => c.value === model)?.name;
      if (model && name) lastUsed.setModelName(payload.agentKind, name);
    }
  });

  const settingsReady = api
    .getSettings()
    .then((settings) => {
      let resolvedSettings = settings;
      const favorites = [...new Set([...(settings.modelFavorites ?? []), ...modelFavoriteIds()])];
      setModelFavoriteIds(favorites);
      if (!localModelMigrationFailed) localStorage.setItem(MODEL_FAVORITES_KEY, JSON.stringify(favorites));
      if (!localModelMigrationFailed && JSON.stringify(favorites) !== JSON.stringify(settings.modelFavorites)) {
        resolvedSettings = { ...settings, modelFavorites: favorites };
        void api.setSettings(resolvedSettings).catch((error) => {
          showToast(`模型收藏保存失败，本地副本已保留：${String(error)}`, 10_000);
        });
      }
      const initialAgent: AgentKind = "lyra";
      if (isThemePref(resolvedSettings.theme) && resolvedSettings.theme !== state.theme) {
        setTheme(resolvedSettings.theme);
      }
      setState((s) => {
        s.settings = resolvedSettings;
        s.agentKind = initialAgent;
      });
      syncSimpleModeServerScenes(state.modelOptions.lyra);
      void ensureModelOptions(initialAgent);
      return { settings: resolvedSettings, initialAgent };
    })
    .catch((error: unknown) => {
      return { error };
    });

  await Promise.all([
    listen<{ threadId: string; seq?: number; op?: UpdateOp; ops?: UpdateOp[] }>("acp:update", (e) => {
      const ops = e.payload.ops ?? (e.payload.op ? [e.payload.op] : []);
      if (typeof e.payload.seq === "number") noteStreamSeq(e.payload.threadId, e.payload.seq);
      for (const op of ops) {
        if (op.t === "usage") {
          liveUsageByThread.set(e.payload.threadId, op.usage);
          publishReportedOutputRate(e.payload.threadId, op.usage);
        } else if (op.t === "delta") trackDeltaRate(e.payload.threadId, op.text);
        else if (op.t === "upsert" && op.item.type === "turn") liveUsageByThread.delete(e.payload.threadId);
        else if (op.t === "upsert" && op.item.type === "user") setUnreadTurns(e.payload.threadId, 0);
      }
      if (e.payload.threadId !== state.currentId) {
        if (threadSnapshots.has(e.payload.threadId)) staleThreadSnapshots.add(e.payload.threadId);
        return;
      }
      const apply = (op: UpdateOp) => {
        if (snapshotToolUpdates?.threadId === e.payload.threadId) {
          if (op.t === "upsert") {
            snapshotToolUpdates.items.set(op.item.id, op.item);
            snapshotToolUpdates.deltaVersions.delete(op.item.id);
            snapshotToolUpdates.removed.delete(op.item.id);
          } else if (op.t === "delta") {
            const versions = snapshotToolUpdates.deltaVersions;
            versions.set(op.itemId, ++snapshotToolUpdates.version);
          } else if (op.t === "remove") {
            snapshotToolUpdates.removed.add(op.itemId);
            snapshotToolUpdates.items.delete(op.itemId);
            snapshotToolUpdates.deltaVersions.delete(op.itemId);
          }
        }
        if (state.loadingThread && op.t !== "mode" && op.t !== "proposed_plan" && op.t !== "plan") {
          return;
        }
        applyOp(op);
      };
      if (ops.length > 1) {
        flush(() => {
          for (const op of ops) apply(op);
        });
      } else if (ops[0]) {
        apply(ops[0]);
      }
    }),

    listen<{ threadId: string; cwd: string }>("thread:cwd-changed", (e) => {
      const { threadId, cwd } = e.payload;
      const cached = threadSnapshots.peek(threadId);
      if (cached) rememberThreadSnapshot({ ...cached, cwd });
      setState((s) => {
        for (const thread of s.threads) if (thread.id === threadId) thread.cwd = cwd;
      });
      if (state.currentId === threadId) {
        setState((s) => {
          s.cwd = cwd;
        });
      }
    }),

    listen<TurnEvent>("acp:turn", (e) => {
      const threadId = e.payload.threadId;
      const wasRunning = !!state.running[threadId];
      runningEventVersions.set(threadId, (runningEventVersions.get(threadId) ?? 0) + 1);
      optimisticRunningThreads.delete(threadId);
      setState((s) => {
        s.running[threadId] = e.payload.running;
      });
      if (threadId !== state.currentId && threadSnapshots.has(threadId)) {
        staleThreadSnapshots.add(threadId);
      }
      if (e.payload.running) {
        if (!wasRunning) {
          liveUsageByThread.delete(threadId);
          clearDeltaRate(threadId);
          if (threadId === state.currentId) {
            setState((s) => {
              s.liveUsage = null;
            });
          }
        }
        resumeFireRelay(e.payload.threadId);
      } else {
        const manuallyInterrupted =
          e.payload.stopReason === "cancelled" || e.payload.stopReason === "force_cancelled";
        if (!manuallyInterrupted && threadId !== state.currentId) {
          setUnreadTurns(threadId, (state.unreadTurns[threadId] ?? 0) + 1);
        }
        liveUsageByThread.delete(threadId);
        clearDeltaRate(threadId);
        if (threadId === state.currentId) {
          setState((s) => {
            s.liveUsage = null;
          });
        }
        if (pendingSetupConfigRefresh.delete(threadId)) {
          void api
            .refreshLyraConfig()
            .catch((error) => console.error("Refresh Lyra config after /setup failed", error));
        }
        if (fireRelaySteps.has(e.payload.threadId)) {
          const reason = e.payload.stopReason;
          const completedNormally = reason === "end_turn" || reason === "max_turn_requests";
          const action = completedNormally
            ? advanceFireRelay(e.payload.threadId)
            : suspendFireRelay(e.payload.threadId, manuallyInterrupted);
          void action.catch((error) => console.error("Fire relay failed", error));
        }
        const failedAgent =
          threadId === state.currentId
            ? state.agentKind
            : state.threads.find((thread) => thread.id === threadId)?.agentKind;
        if (e.payload.stopReason === "error" && isSupportedAgentKind(failedAgent)) {
          void api.autoFailover(threadId).catch((error) => console.error("Auto failover failed", error));
        }
        if (e.payload.threadId === state.currentId && state.items.some((item) => item.id < 0)) {
          void openThread(e.payload.threadId);
        } else if (wasRunning) {
          if (
            threadId === state.currentId &&
            !lostStreamOps.has(threadId) &&
            state.items.at(-1)?.type === "turn"
          ) {
            lostStreamOps.delete(threadId);
          } else {
            void resyncFinishedTurn(threadId);
          }
        }
      }
    }),

    listen<{ threadId: string; text: string }>("fire:start", (e) => {
      void handleFireStart(e.payload.threadId, e.payload.text).catch((error) =>
        console.error("Fire start failed", error),
      );
    }),

    // 远程控制 / 后端触发的提示词投递
    listen<{ threadId: string | null; text: string; images?: PromptImage[]; restored?: boolean }>(
      "remote-prompt:dispatch",
      (e) => {
        const { threadId, text, images = [], restored } = e.payload;
        if (restored && state.currentId === threadId) {
          setState((s) => {
            s.items = s.items.filter((item) => item.id >= 0);
          });
        }
        void (async () => {
          let target = threadId;
          if (target === null) {
            const { agentKind, model } = state.settings?.simpleMode
              ? await fetchSimpleModeTarget(api)
              : sceneModel("lightweight");
            target = await createThread(await api.scratchDir(), agentKind, model, "build", "");
          }
          await sendPromptTo(target, text, images);
        })().catch((error) => {
          if (restored && threadId) {
            setState((s) => {
              s.running[threadId] = false;
            });
          }
          showToast(`${restored ? "编辑后重新发送" : "消息发送"}失败：${String(error)}`);
          console.error("Prompt dispatch failed", error);
        });
      },
    ),

    listen<PermissionRequest>("acp:permission", (e) => {
      setState((s) => {
        s.permissions.push(e.payload);
      });
    }),

    listen<{ requestKey: string }>("acp:permission-resolved", (e) => {
      setState((s) => {
        s.permissions = s.permissions.filter((p) => p.requestKey !== e.payload.requestKey);
      });
    }),

    listen<ChromeExtLiveStatus>("browser:ext-status", (e) => {
      if (e.payload && typeof e.payload.connected === "boolean") {
        setChromeExtStatus(e.payload);
      }
    }),

    listen<{ availability: Record<string, boolean> }>("backends:availability", (e) => {
      setState((s) => {
        reconcile(e.payload.availability ?? {})(s.backendAvailability);
      });
    }),

    listen<string>("acp:log", (e) => {
      setState((s) => {
        s.logs.push(e.payload);
        if (s.logs.length > 500) s.logs.splice(0, s.logs.length - 500);
      });
    }),

    listen<{ threadId: string; dreaming: boolean }>("lyra:memory-dream", (e) => {
      const { threadId, dreaming } = e.payload;
      if (!threadId) return;
      setState((s) => {
        s.dreaming[threadId] = !!dreaming;
      });
    }),

    listen<{ threadId: string }>("headless:opened", (e) => {
      const threadId = e.payload?.threadId;
      if (!threadId) return;
      void settingsReady.then(() => {
        if (state.settings?.headlessBrowserEnabled) openWorkspaceBrowser(threadId, state.currentId);
      });
    }),

    listen<{ threadId: string }>("threads:title-generated", (e) => {
      const id = e.payload.threadId;
      setState((s) => {
        s.titleTyping[id] = true;
      });
      window.setTimeout(() => {
        setState((s) => {
          s.titleTyping[id] = false;
        });
      }, 3000);
    }),

    listen<SceneModels>("settings:scene-models", (event) => {
      if (state.settings) {
        setState((s) => {
          if (s.settings) s.settings.sceneModels = event.payload;
        });
      }
    }),

    listen("threads:changed", () => {
      void refreshThreads().then(() => {
        const id = state.currentId;
        if (!id) return;
        const meta = state.threads.find((t) => t.id === id);
        if (!meta) return;
        if (meta.title !== state.title) {
          setState((s) => {
            s.title = meta.title;
          });
        }
        syncThreadAgentFromMeta(meta);
      });
      void refreshProjects();
    }),

    listen("projects:changed", () => {
      void refreshProjects();
    }),

    listen<{ threadId: string }>("acp:notify-open", (e) => {
      void openThread(e.payload.threadId);
    }),

    listen<{ threadId: string }>("acp:reload", (e) => {
      const id = e.payload.threadId;
      if (state.currentId !== id) return;
      void api.getThread(id).then((t) => {
        if (state.currentId !== id) return;
        flushPendingStreamUpdates();
        setState((s) => {
          reconcile(t.items, "id")(s.items);
          s.plan = (t.plan as PlanEntry[] | null) ?? null;
          s.title = t.title;
        });
      });
    }),

    // 中转站 / 远控连接状态
    listen<RelayStatus>("relay:status", (e) => {
      setState((s) => {
        Object.assign(s.relay, e.payload);
      });
    }),

    // GitHub 自动增量更新：检测与静默下载由后端定时器驱动，前端仅响应进度/就绪/空闲提示事件
    listen<UpdateProgress>("update:progress", (e) => {
      setState((s) => {
        s.updateProgress = e.payload;
      });
    }),
    listen<UpdateInfo>("update:available", (e) => {
      setState((s) => {
        s.update = { ...e.payload, staged: true };
        s.updateStaging = false;
      });
    }),
    listen<UpdateInfo>("update:prompt", (e) => {
      setState((s) => {
        s.update = { ...e.payload, staged: true };
        s.updateStaging = false;
        s.updatePromptAt = Date.now();
      });
    }),
  ]);

  // 启动即零联网读取本地暂存状态，若已有暂存就绪版本立刻亮起角标（在线检测交给后端 3s 延迟定时器）
  void api
    .getUpdateStatus()
    .then((info) => {
      if (info.hasUpdate && info.staged) {
        setState((s) => {
          s.update = { ...info, staged: true };
        });
      }
    })
    .catch(() => {});

  const settingsResult = await settingsReady;
  if ("error" in settingsResult) throw settingsResult.error;
  const { settings, initialAgent } = settingsResult;

  void api
    .getBackendAvailability()
    .then((a) => {
      if (Object.keys(a).length > 0) {
        setState((s) => {
          reconcile(a)(s.backendAvailability);
        });
      }
    })
    .catch(() => {});

  if (!isThemePref(settings.theme)) {
    persistThemeToBackend(state.theme);
  }

  void refreshRelayStatus();

  await Promise.all([refreshThreads(), refreshProjects()]);

  // 升级（uiOnly 热刷新或 exe 重启）后自动恢复升级前打开的会话
  let uiRestoreId: string | null = null;
  try {
    uiRestoreId = sessionStorage.getItem(UI_UPDATE_RESTORE_KEY);
    if (uiRestoreId) sessionStorage.removeItem(UI_UPDATE_RESTORE_KEY);
  } catch {
    uiRestoreId = null;
  }
  void api
    .takeRestoreThread()
    .catch(() => null)
    .then(async (backendRestoreId) => {
      const targetId = backendRestoreId || uiRestoreId;
      if (targetId && !state.currentId && state.threads.some((t) => t.id === targetId)) {
        await openThread(targetId).catch(() => {});
      }
    });

  void api
    .getStatus()
    .then((status) =>
      setState((s) => {
        s.connected = status.connected;
        s.agent = status.agent;
      }),
    )
    .catch(() => {});
  void api
    .getLogs()
    .then((logs) =>
      setState((s) => {
        s.logs = logs;
      }),
    )
    .catch(() => {});
  void refreshSlashCommands(initialAgent);

  initActivityTracking();
}
