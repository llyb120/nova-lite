import { getVersion } from "@tauri-apps/api/app";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { confirm, message, open as openDialog } from "@tauri-apps/plugin-dialog";
import * as QRCode from "qrcode";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show, snapshot, untrack } from "solid-js";
import { api } from "../ipc";
import AppearanceLayoutSettings from "./AppearanceLayoutSettings";
import {
  ALL_AGENT_KINDS,
  checkAndStageUpdate,
  chromeExtStatus,
  deleteThreads,
  describeUpdateBadge,
  enabledAgentKinds,
  formatUpdateSize,
  installChromeExtensionWithJianlai,
  openChromeExtensionQuickGuide,
  refreshRelayStatus,
  setState,
  setTheme,
  state,
} from "../store";
import { agentLabel, isScratch, setFileDropBlocked } from "../utils";
import { ModelPicker } from "./ConfigSelects";
import { IconPlus, IconX } from "./icons";
import UsageStatsPanel from "./UsageStatsPanel";
import { LyraConfigPanel } from "./LyraConfigPanel";
import { ProjectPicker } from "./ProjectPicker";
import {
  encodeModelTarget,
  formatShortcutKeys,
  newSessionShortcutId,
  parseModelTarget,
  setShortcutRecordingActive,
} from "../sessionShortcuts";
import type {
  AgentInstructionTarget,
  AgentKind,
  PromptTrigger,
  SessionShortcut,
  SessionShortcutAction,
  Settings,
  SkillInfo,
} from "../types";
import { SCENES, scenesReady, type SceneKey, type SceneModels } from "../types";

function threadGroupName(cwd: string): string {
  if (isScratch(cwd)) return "临时会话";
  return cwd.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || cwd;
}

const RELAY_SERVER_PLACEHOLDER = "http://127.0.0.1:8320";

/** 点击后按下组合键录制快捷键。 */
function ShortcutKeyCapture(props: { value: string; onChange: (keys: string) => void }) {
  const [recording, setRecording] = createSignal(false);
  let listener: ((event: KeyboardEvent) => void) | null = null;

  const stopRecording = () => {
    if (!listener) return;
    window.removeEventListener("keydown", listener, true);
    window.removeEventListener("blur", stopRecording);
    listener = null;
    setShortcutRecordingActive(false);
    setRecording(false);
  };

  const startRecording = () => {
    stopRecording();
    setShortcutRecordingActive(true);
    setRecording(true);
    listener = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape") {
        stopRecording();
        return;
      }
      const keys = formatShortcutKeys(event);
      if (!keys) return;
      props.onChange(keys);
      stopRecording();
    };
    window.addEventListener("keydown", listener, true);
    window.addEventListener("blur", stopRecording);
  };

  onCleanup(() => stopRecording());

  return (
    <button
      type="button"
      class={{
        "btn secondary session-shortcut-keys": true,
        recording: recording(),
      }}
      onClick={() => {
        if (recording()) stopRecording();
        else startRecording();
      }}
      onBlur={stopRecording}
      aria-label="录制快捷键"
      title={recording() ? "按下组合键，Esc 取消" : "点击后按下组合键"}
    >
      {recording() ? "按下按键…" : props.value || "录制按键"}
    </button>
  );
}

export type SettingsTab =
  | "relay"
  | "jianlai"
  | "skills"
  | "general"
  | "appearance"
  | "lyra"
  | "mcp"
  | "subagents"
  | "instructions"
  | "scenes"
  | "advanced"
  | "env"
  | "usage"
  | "about";

const TABS: { id: SettingsTab; name: string; group: string }[] = [
  { id: "relay", name: "登录与远控", group: "账号与服务" },
  { id: "jianlai", name: "剑来与浏览器", group: "账号与服务" },
  { id: "skills", name: "Skills", group: "账号与服务" },
  { id: "lyra", name: "Lyra", group: "模型与 Agent" },
  { id: "scenes", name: "场景模型", group: "模型与 Agent" },
  { id: "general", name: "通用", group: "常规" },
  { id: "appearance", name: "外观", group: "常规" },
  { id: "advanced", name: "高级选项", group: "高级" },
  { id: "env", name: "环境变量", group: "高级" },
  { id: "usage", name: "用量统计", group: "" },
  { id: "about", name: "关于", group: "" },
];

const LYRA_TABS: { id: SettingsTab; name: string }[] = [
  { id: "lyra", name: "模型服务" },
  { id: "mcp", name: "MCP" },
  { id: "subagents", name: "分身" },
  { id: "instructions", name: "Agent 配置" },
];
const navTab = (id: SettingsTab): SettingsTab => (LYRA_TABS.some((t) => t.id === id) ? "lyra" : id);

export function SettingsModal(props: {
  onClose: () => void;
  initialTab?: SettingsTab;
  onEnterSimpleMode?: () => void;
  onOpenUpdate?: () => void;
}) {
  const s = untrack(() => snapshot(state.settings));
  const [chromeDep, setChromeDep] = createSignal<Awaited<ReturnType<typeof api.chromeDependencyStatus>> | null>(null);
  const [chromeDepBusy, setChromeDepBusy] = createSignal(false);

  const checkChromeDep = async () => {
    setChromeDepBusy(true);
    try {
      setChromeDep(await api.chromeDependencyStatus());
    } catch (error) {
      void message(`检测失败：${String(error)}`, { kind: "error" });
    } finally {
      setChromeDepBusy(false);
    }
  };
  const installChromeDep = async () => {
    setChromeDepBusy(true);
    try {
      await installChromeExtensionWithJianlai(await api.chromeDependencyStatus(true));
      props.onClose();
    } catch (error) {
      void message(`启动安装会话失败：${String(error)}`, { kind: "error" });
    } finally {
      setChromeDepBusy(false);
    }
  };
  const openChromeDepQuick = async () => {
    setChromeDepBusy(true);
    try {
      const dep = await api.chromeDependencyStatus(true);
      setChromeDep((prev) => ({
        ...dep,
        connected: dep.connected ?? prev?.connected ?? false,
        incognitoAllowed: dep.incognitoAllowed ?? prev?.incognitoAllowed ?? null,
        installedVersion: dep.installedVersion ?? prev?.installedVersion ?? null,
        outdated: dep.outdated ?? prev?.outdated ?? false,
        upgraded: dep.upgraded ?? prev?.upgraded ?? [],
        extensions: dep.extensions ?? prev?.extensions ?? [],
      }));
      await openChromeExtensionQuickGuide(dep);
    } catch (error) {
      void message(`打开扩展目录失败：${String(error)}`, { kind: "error" });
    } finally {
      setChromeDepBusy(false);
    }
  };
  const launchControlledBrowser = async () => {
    setChromeDepBusy(true);
    try {
      await api.chromeBrowserUi("launch", {});
      setTimeout(() => {
        void api.chromeDependencyStatus().then(setChromeDep).catch(() => {});
      }, 1500);
    } catch (error) {
      void message(`启动受控浏览器失败：${String(error)}`, { kind: "error" });
    } finally {
      setChromeDepBusy(false);
    }
  };

  createEffect(chromeExtStatus, (live) => {
    if (!live) return;
    setChromeDep((prev) =>
      prev
        ? {
            ...prev,
            connected: live.connected,
            incognitoAllowed: live.connected ? (live.incognitoAllowed ?? prev.incognitoAllowed) : null,
            installedVersion: live.connected ? (live.installedVersion ?? prev.installedVersion) : null,
            bundledVersion: live.bundledVersion ?? prev.bundledVersion,
            outdated: live.connected ? (live.outdated ?? prev.outdated) : false,
          }
        : prev,
    );
  });

  const modelsLocked = () => state.settings?.simpleMode !== false;
  const allowedTab = (id: SettingsTab) => !modelsLocked() || !["lyra", "scenes"].includes(navTab(id));
  const visibleTabs = () => TABS.filter((t) => allowedTab(t.id));
  const [selectedTab, setTab] = createSignal<SettingsTab>(untrack(() => props.initialTab ?? "relay"));
  const tab = () => (allowedTab(selectedTab()) ? selectedTab() : "relay");

  const [powershellUtf8Enabled, setPowershellUtf8Enabled] = createSignal(s?.powershellUtf8Enabled ?? true);
  const [autoChangeProjectEnabled, setAutoChangeProjectEnabled] = createSignal(s?.autoChangeProjectEnabled !== false);
  const [ponytailEnabled, setPonytailEnabled] = createSignal(s?.ponytailEnabled ?? true);
  const [effortGovernorEnabled, setEffortGovernorEnabled] = createSignal(s?.effortGovernorEnabled ?? false);
  const [ponytailLevel, setPonytailLevel] = createSignal<"lite" | "full" | "ultra">(
    s?.ponytailLevel === "lite" ? "lite" : s?.ponytailLevel === "ultra" ? "ultra" : "full",
  );
  const [contextRetrievalMode, setContextRetrievalMode] = createSignal<"none" | "fast">(
    s?.contextRetrievalMode === "fast" ? "fast" : "none",
  );
  const [contextCompaction, setContextCompaction] = createSignal<"acp" | "legacy">(
    s?.contextCompaction === "legacy" ? "legacy" : "acp",
  );
  const [projectMemoryEnabled, setProjectMemoryEnabled] = createSignal(s?.projectMemoryEnabled ?? true);
  const [sessionShortcuts, setSessionShortcuts] = createSignal<SessionShortcut[]>(
    (s?.sessionShortcuts ?? []).map((item) => ({ ...item })),
  );
  const [customEnvVars, setCustomEnvVars] = createSignal<{ name: string; value: string }[]>(
    Object.entries(s?.customEnvVars ?? {}).map(([name, value]) => ({ name, value })),
  );
  const [lyraEnabled, setLyraEnabled] = createSignal(s?.lyraEnabled !== false);
  const [subagentKeywords, setSubagentKeywords] = createSignal((s?.subagentModelKeywords ?? []).join("\n"));
  const [sceneModels, setSceneModels] = createSignal<SceneModels>(
    Object.fromEntries(SCENES.map(({ key }) => [key, (s?.sceneModels?.[key] ?? []).map((t) => ({ ...t }))])) as SceneModels,
  );
  const [editor, setEditor] = createSignal(s?.editor ?? "code");
  const [sessionAutoCleanupEnabled, setSessionAutoCleanupEnabled] = createSignal(s?.sessionAutoCleanupEnabled ?? false);
  const [sessionAutoCleanupHours, setSessionAutoCleanupHours] = createSignal(s?.sessionAutoCleanupHours ?? 24 * 30);
  const [simpleMode, setSimpleMode] = createSignal(s?.simpleMode !== false);
  const [historyDisplayMode, setHistoryDisplayMode] = createSignal<"project" | "time">(
    s?.historyDisplayMode === "time" ? "time" : "project",
  );
  const [relayServer, setRelayServer] = createSignal(s?.relayServer ?? "");
  const [relayToken, setRelayToken] = createSignal(s?.relayToken ?? "");
  const [remoteControlEnabled, setRemoteControlEnabled] = createSignal(s?.remoteControlEnabled ?? true);
  const [remoteQr, setRemoteQr] = createSignal<{ url: string; dataUrl: string } | null>(null);

  const [globalInstructions, setGlobalInstructions] = createSignal("");
  const [globalInstructionsPath, setGlobalInstructionsPath] = createSignal("");
  const [globalInstructionTargets, setGlobalInstructionTargets] = createSignal<AgentInstructionTarget[]>([]);
  const [globalInstructionsLoading, setGlobalInstructionsLoading] = createSignal(false);
  const [globalInstructionsBusy, setGlobalInstructionsBusy] = createSignal(false);
  const [globalInstructionsDirty, setGlobalInstructionsDirty] = createSignal(false);
  const [globalInstructionsMsg, setGlobalInstructionsMsg] = createSignal("");
  const [promptTriggers, setPromptTriggers] = createSignal<PromptTrigger[]>([]);
  const editPromptTrigger = (index: number, patch: Partial<PromptTrigger> | null) => {
    setPromptTriggers((list) =>
      patch ? list.map((item, i) => (i === index ? { ...item, ...patch } : item)) : list.filter((_, i) => i !== index),
    );
    setGlobalInstructionsDirty(true);
    setGlobalInstructionsMsg("");
  };

  const [verifying, setVerifying] = createSignal(false);
  const [verifyMsg, setVerifyMsg] = createSignal("");
  const [showLogs, setShowLogs] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [restarting, setRestarting] = createSignal(false);
  const [restartMsg, setRestartMsg] = createSignal("");
  const [environmentRefreshing, setEnvironmentRefreshing] = createSignal(false);
  const [environmentRefreshMsg, setEnvironmentRefreshMsg] = createSignal("");
  const [environmentRefreshFailed, setEnvironmentRefreshFailed] = createSignal(false);

  const restartAgents = async () => {
    setRestarting(true);
    setRestartMsg("");
    try {
      await api.restartAgents();
      setRestartMsg("已重启所有 agent 进程");
      setTimeout(() => setRestartMsg(""), 4000);
    } catch (e) {
      setRestartMsg(`重启失败：${String(e)}`);
    } finally {
      setRestarting(false);
    }
  };

  const refreshEnvironmentVariables = async () => {
    setEnvironmentRefreshing(true);
    setEnvironmentRefreshMsg("");
    setEnvironmentRefreshFailed(false);
    try {
      const count = await api.refreshEnvironmentVariables();
      setEnvironmentRefreshMsg(`已刷新 ${count} 个环境变量`);
    } catch (e) {
      setEnvironmentRefreshFailed(true);
      setEnvironmentRefreshMsg(`刷新失败：${String(e)}`);
    } finally {
      setEnvironmentRefreshing(false);
    }
  };

  const sceneAgentKinds = createMemo<AgentKind[]>(() =>
    ALL_AGENT_KINDS.filter((kind) => (kind === "lyra" ? lyraEnabled() : false)),
  );
  const editScene = (key: SceneKey, edit: (list: SceneModels[SceneKey]) => SceneModels[SceneKey]) =>
    setSceneModels((current) => ({ ...current, [key]: edit(current[key]) }));
  const moveSceneModel = (key: SceneKey, index: number, delta: number) =>
    editScene(key, (list) => {
      const next = [...list];
      const target = index + delta;
      if (target < 0 || target >= next.length) return list;
      [next[index], next[target]] = [next[target], next[index]];
      return next;
    });

  const updateSessionShortcut = (
    index: number,
    patch: Partial<Pick<SessionShortcut, "keys" | "action" | "target">>,
  ) => {
    setSessionShortcuts((current) =>
      current.map((item, itemIndex) => (itemIndex === index ? { ...item, ...patch } : item)),
    );
  };
  const addSessionShortcut = () => {
    setSessionShortcuts((current) => [
      ...current,
      {
        id: newSessionShortcutId(),
        keys: "",
        action: modelsLocked() ? "newSession" : "selectModel",
        target: "",
      },
    ]);
  };
  const removeSessionShortcut = (index: number) => {
    setSessionShortcuts((current) => current.filter((_, itemIndex) => itemIndex !== index));
  };
  const draftSessionShortcuts = (): SessionShortcut[] =>
    sessionShortcuts()
      .map((item): SessionShortcut => ({
        id: item.id || newSessionShortcutId(),
        keys: item.keys.trim(),
        action:
          item.action === "selectProject"
            ? "selectProject"
            : item.action === "newSession"
              ? "newSession"
              : item.action === "openUnread"
                ? "openUnread"
                : item.action === "insertText"
                  ? "insertText"
                  : "selectModel",
        target: item.target.trim(),
      }))
      .filter((item) => {
        if (!item.keys) return false;
        if (item.action === "newSession" || item.action === "openUnread") return true;
        return item.target.length > 0;
      });

  let globalInstructionsLoaded = false;
  const loadGlobalInstructions = async () => {
    if (globalInstructionsLoaded || globalInstructionsLoading()) return;
    setGlobalInstructionsLoading(true);
    setGlobalInstructionsMsg("");
    try {
      const config = await api.getGlobalAgentInstructions();
      setGlobalInstructions(config.content);
      setGlobalInstructionsPath(config.path);
      setGlobalInstructionTargets(config.targets);
      setPromptTriggers(config.triggers);
      setGlobalInstructionsDirty(false);
      globalInstructionsLoaded = true;
    } catch (error) {
      setGlobalInstructionsMsg(`加载失败：${String(error)}`);
    } finally {
      setGlobalInstructionsLoading(false);
    }
  };
  const syncGlobalInstructions = async () => {
    setGlobalInstructionsBusy(true);
    setGlobalInstructionsMsg("");
    try {
      const enabledKinds = globalInstructionTargets()
        .filter((target) => target.enabled)
        .map((target) => target.agentKind);
      const config = await api.setGlobalAgentInstructions(globalInstructions(), enabledKinds, promptTriggers());
      setGlobalInstructions(config.content);
      setGlobalInstructionsPath(config.path);
      setGlobalInstructionTargets(config.targets);
      setPromptTriggers(config.triggers);
      setGlobalInstructionsDirty(false);
      const conflicts = config.targets.filter(
        (target) => target.status === "conflict" || target.status === "error",
      ).length;
      setGlobalInstructionsMsg(
        conflicts > 0
          ? `已同步，其余 ${conflicts} 个冲突入口未覆盖，请检查下方状态。`
          : "已同步到启用的后端；正在运行的 Agent 重启后读取新配置。",
      );
      return config;
    } finally {
      setGlobalInstructionsBusy(false);
    }
  };

  const verifyRelay = async () => {
    setVerifying(true);
    setVerifyMsg("");
    try {
      await api.verifyRelay(relayServer().trim(), relayToken().trim(), s?.relayGroups ?? "");
      setVerifyMsg("服务端 Token 验证通过 ✓");
    } catch (e) {
      setVerifyMsg(`✗ ${String(e)}`);
    } finally {
      setVerifying(false);
    }
  };

  const [version, setVersion] = createSignal("");
  const [checking, setChecking] = createSignal(false);
  const [checkResult, setCheckResult] = createSignal("");
  onSettled(() => {
    void getVersion().then(setVersion);
  });
  const checkNow = async () => {
    setChecking(true);
    setCheckResult("");
    try {
      setCheckResult(await checkAndStageUpdate());
    } catch (e) {
      setCheckResult(String(e));
    } finally {
      setChecking(false);
    }
  };
  const updatePercent = createMemo(() => {
    const p = state.updateProgress;
    if (!p || !p.total) return 0;
    return Math.min(100, Math.round((p.downloaded / p.total) * 100));
  });

  const draftSettings = (): Settings => ({
    devinPath: s?.devinPath ?? "devin",
    workbuddyPath: s?.workbuddyPath ?? "",
    powershellUtf8Enabled: powershellUtf8Enabled(),
    autoChangeProjectEnabled: autoChangeProjectEnabled(),
    ponytailEnabled: ponytailEnabled(),
    effortGovernorEnabled: effortGovernorEnabled(),
    ponytailLevel: ponytailLevel(),
    headlessBrowserEnabled: s?.headlessBrowserEnabled ?? false,
    contextRetrievalMode: contextRetrievalMode(),
    contextCompaction: contextCompaction(),
    projectMemoryEnabled: projectMemoryEnabled(),
    defaultMode: "build",
    sceneModels: modelsLocked() && state.settings ? snapshot(state.settings.sceneModels) : sceneModels(),
    editor: editor().trim() || "code",
    theme: state.theme,
    relayServer: relayServer().trim(),
    relayToken: relayToken().trim(),
    relayGroups: s?.relayGroups ?? "",
    remoteControlEnabled: remoteControlEnabled(),
    modelFavorites: state.settings?.modelFavorites ?? [],
    sessionShortcuts: draftSessionShortcuts(),
    lyraEnabled: lyraEnabled(),
    subagentModelKeywords: subagentKeywords()
      .split(/\r?\n/)
      .map((keyword) => keyword.trim())
      .filter((keyword) => keyword.length > 0),
    sessionAutoCleanupEnabled: sessionAutoCleanupEnabled(),
    sessionAutoCleanupHours: Math.max(1, Math.floor(sessionAutoCleanupHours() || 24 * 30)),
    simpleMode: simpleMode(),
    historyDisplayMode: historyDisplayMode(),
    customEnvVars: Object.fromEntries(
      customEnvVars()
        .map((item) => [item.name.trim(), item.value] as const)
        .filter(([name]) => name.length > 0),
    ),
  });

  createEffect(tab, (selected) => {
    if (selected === "instructions") void loadGlobalInstructions();
    if (selected === "jianlai" && !chromeDep()) void checkChromeDep();
  });

  // 会话批量管理
  const [managing, setManaging] = createSignal(false);
  const [sel, setSel] = createSignal<Record<string, boolean>>({});
  const [deleting, setDeleting] = createSignal(false);
  const deletable = createMemo(() => state.threads.filter((t) => !state.running[t.id]));
  const selectedIds = createMemo(() => deletable().filter((t) => sel()[t.id]).map((t) => t.id));
  const allSelected = createMemo(() => deletable().length > 0 && deletable().every((t) => sel()[t.id]));
  const toggleAll = () => {
    const on = !allSelected();
    const next: Record<string, boolean> = {};
    if (on) for (const t of deletable()) next[t.id] = true;
    setSel(next);
  };
  const removeSelected = async () => {
    const ids = selectedIds();
    if (ids.length === 0) return;
    const ok = await confirm(`删除选中的 ${ids.length} 个会话？聊天记录将一并删除。`, {
      title: "批量删除会话",
      kind: "warning",
    });
    if (!ok) return;
    setDeleting(true);
    try {
      await deleteThreads(ids);
      setSel({});
    } finally {
      setDeleting(false);
    }
  };

  // Skills 管理
  const [skillsDir, setSkillsDir] = createSignal("");
  const [skills, setSkills] = createSignal<SkillInfo[]>([]);
  const [skillsLoading, setSkillsLoading] = createSignal(false);
  const [skillsBusy, setSkillsBusy] = createSignal(false);
  const [skillsDragging, setSkillsDragging] = createSignal(false);
  const [skillsMsg, setSkillsMsg] = createSignal("");

  const refreshSkills = async () => {
    setSkillsLoading(true);
    try {
      const [dir, list] = await Promise.all([api.getSkillsDir(), api.listSkills()]);
      setSkillsDir(dir);
      setSkills(list);
    } catch (e) {
      setSkillsMsg(`加载失败：${String(e)}`);
    } finally {
      setSkillsLoading(false);
    }
  };
  createEffect(tab, (selected) => {
    if (selected === "skills") void refreshSkills();
  });

  const installSkillPaths = async (paths: string[]) => {
    if (paths.length === 0) return;
    setSkillsBusy(true);
    setSkillsMsg("");
    const okNames: string[] = [];
    const errors: string[] = [];
    for (const path of paths) {
      try {
        const info = await api.installSkill(path);
        okNames.push(info.name);
      } catch (e) {
        errors.push(`${path.split(/[\\/]/).pop()}: ${String(e)}`);
      }
    }
    await refreshSkills();
    setSkillsBusy(false);
    if (okNames.length > 0) setSkillsMsg(`已安装：${okNames.join("、")}`);
    if (errors.length > 0) setSkillsMsg((prev) => (prev ? `${prev}；` : "") + errors.join("；"));
  };

  const pickSkillZip = async () => {
    const selected = await openDialog({
      multiple: true,
      title: "选择 skill zip 或文件夹",
      filters: [{ name: "Skill 包", extensions: ["zip"] }],
    });
    const paths = Array.isArray(selected) ? selected : selected ? [selected] : [];
    await installSkillPaths(paths.filter((p): p is string => typeof p === "string"));
  };

  const pickSkillFolder = async () => {
    const dir = await openDialog({ directory: true, title: "选择 skill 文件夹（含 SKILL.md）" });
    if (typeof dir === "string" && dir) await installSkillPaths([dir]);
  };

  const removeSkillItem = async (sk: SkillInfo) => {
    const ok = await confirm(`删除 skill「${sk.name}」？`, { title: "删除 skill", kind: "warning" });
    if (!ok) return;
    setSkillsBusy(true);
    try {
      await api.removeSkill(sk.name);
      setSkillsMsg(`已删除：${sk.name}`);
      await refreshSkills();
    } catch (e) {
      await message(String(e), { kind: "error" });
    } finally {
      setSkillsBusy(false);
    }
  };

  const openSkillsDir = async () => {
    const dir = skillsDir() || (await api.getSkillsDir());
    if (!dir) return;
    try {
      await api.openInExplorer(dir);
    } catch (e) {
      await message(String(e), { kind: "error" });
    }
  };

  const resyncSkills = async () => {
    setSkillsBusy(true);
    try {
      await api.syncSkills();
      setSkillsMsg("已重新同步 skills 目录");
    } catch (e) {
      setSkillsMsg(`同步失败：${String(e)}`);
    } finally {
      setSkillsBusy(false);
    }
  };

  onSettled(() => {
    setFileDropBlocked(true);
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    try {
      void getCurrentWebview()
        .onDragDropEvent((event) => {
          if (tab() !== "skills") {
            if (event.payload.type === "drop" || event.payload.type === "leave") setSkillsDragging(false);
            return;
          }
          if (event.payload.type === "enter" || event.payload.type === "over") {
            setSkillsDragging(true);
          } else if (event.payload.type === "drop") {
            setSkillsDragging(false);
            void installSkillPaths(event.payload.paths);
          } else {
            setSkillsDragging(false);
          }
        })
        .then((fn) => {
          if (cancelled) fn();
          else unlisten = fn;
        })
        .catch(() => setSkillsDragging(false));
    } catch {
      setSkillsDragging(false);
    }
    return () => {
      cancelled = true;
      unlisten?.();
      setFileDropBlocked(false);
    };
  });

  let saveLyraConfig: (() => Promise<void>) | undefined;
  const save = async () => {
    if (!modelsLocked() && !scenesReady(sceneModels())) {
      setTab("scenes");
      await message("请为每个场景至少配置一个模型后再保存。", { title: "场景模型未配置", kind: "error" });
      return;
    }
    const draftedShortcuts = draftSessionShortcuts();
    const keyCounts = new Map<string, number>();
    for (const item of draftedShortcuts) {
      const key = item.keys.toLowerCase();
      keyCounts.set(key, (keyCounts.get(key) ?? 0) + 1);
    }
    if ([...keyCounts.values()].some((count) => count > 1)) {
      await message("会话快捷键存在重复按键，请修改后再保存。", { title: "保存设置失败", kind: "error" });
      return;
    }
    setSaving(true);
    const settings = draftSettings();
    try {
      if (!modelsLocked()) await saveLyraConfig?.();
      await api.setSettings(settings);
      setState((st) => {
        st.settings = settings;
        st.connected = settings.lyraEnabled !== false;
      });
      if (globalInstructionsLoaded && globalInstructionsDirty()) {
        await syncGlobalInstructions();
      }
      setTimeout(() => void refreshRelayStatus(), 800);
      props.onClose();
    } catch (error) {
      await message(String(error), { title: "保存设置失败", kind: "error" });
    } finally {
      setSaving(false);
    }
  };

  const openRemoteQr = async () => {
    const server = relayServer().trim().replace(/\/+$/, "");
    const token = relayToken().trim();
    if (!server || !token) {
      await message("请先填写服务端地址和身份 Token。", { title: "无法生成远控二维码", kind: "warning" });
      return;
    }
    const url = `${server}/remote/?token=${encodeURIComponent(token)}`;
    try {
      const dataUrl = await QRCode.toDataURL(url, {
        width: 280,
        margin: 1,
        errorCorrectionLevel: "M",
      });
      setRemoteQr({ url, dataUrl });
    } catch (error) {
      await message(String(error), { title: "生成远控二维码失败", kind: "error" });
    }
  };

  return (
    <div class="modal-backdrop">
      <div class="modal settings-modal">
        <div class="modal-head">
          <span>设置</span>
          <button class="icon-btn" onClick={props.onClose}>
            <IconX size={16} />
          </button>
        </div>

        <nav class="settings-tabs" aria-label="设置分类">
          <For each={visibleTabs()}>
            {(t, i) => (
              <>
                <Show when={i() === 0 || visibleTabs()[i() - 1].group !== t.group}>
                  <div class={["settings-tab-group", { gap: !t.group }]}>{t.group}</div>
                </Show>
                <button
                  type="button"
                  class={{ "settings-tab": true, active: navTab(tab()) === t.id }}
                  aria-current={navTab(tab()) === t.id ? "page" : undefined}
                  onClick={() => setTab(t.id)}
                >
                  {t.name}
                </button>
              </>
            )}
          </For>
        </nav>

        <div class="modal-body">
          <Show when={navTab(tab()) === "lyra"}>
            <div class="theme-seg" role="tablist" aria-label="Lyra 设置" style={{ "margin-bottom": "16px" }}>
              <For each={LYRA_TABS}>
                {(t) => (
                  <button
                    type="button"
                    role="tab"
                    aria-selected={tab() === t.id ? "true" : "false"}
                    class={{ "theme-seg-btn": true, active: tab() === t.id }}
                    onClick={() => setTab(t.id)}
                  >
                    {t.name}
                  </button>
                )}
              </For>
            </div>
          </Show>

          {/* ===== 登录与远控 ===== */}
          <Show when={tab() === "relay"}>
            <section class="settings-group">
              <h3 class="settings-group-title">
                服务端 Token 登录
                <Show when={state.settings?.relayToken}>
                  <span class={`relay-state ${state.relay.connected ? "on" : "off"}`}>
                    {state.relay.connected ? "已连接" : "未连接"}
                  </span>
                </Show>
              </h3>
              <p class="settings-group-desc">
                Nova Lite 默认采用简易模式，登录服务端 Token 后自动获取服务端下发的模型与配置，同时支持手机或网页远程控制本机执行任务。
              </p>
              <div class="field">
                <span class="field-label">服务端地址（URL）</span>
                <input
                  class="field-input"
                  value={relayServer()}
                  onInput={(e) => setRelayServer(e.currentTarget.value)}
                  placeholder={RELAY_SERVER_PLACEHOLDER}
                />
              </div>

              <label class="field">
                <span class="field-label">身份 Token</span>
                <div class="relay-token-row">
                  <input
                    class="field-input"
                    value={relayToken()}
                    onInput={(e) => setRelayToken(e.currentTarget.value)}
                    placeholder="填写服务端配置的 token"
                  />
                  <button
                    type="button"
                    class="btn secondary small"
                    disabled={verifying() || !relayToken().trim() || !relayServer().trim()}
                    onClick={() => void verifyRelay()}
                  >
                    {verifying() ? "验证中…" : "验证"}
                  </button>
                </div>
                <Show when={verifyMsg()}>
                  <span class={`relay-verify ${verifyMsg().startsWith("✗") ? "bad" : "ok"}`}>{verifyMsg()}</span>
                </Show>
              </label>

              <Show when={props.onEnterSimpleMode}>
                <div class="field">
                  <button
                    type="button"
                    class="btn secondary"
                    style={{ "align-self": "flex-start" }}
                    onClick={() => props.onEnterSimpleMode?.()}
                  >
                    重新运行一键登录与模型拉取向导
                  </button>
                </div>
              </Show>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">远程控制</h3>
              <div class="field">
                <div class="remote-control-row">
                  <label class="remote-control-toggle">
                    <input
                      type="checkbox"
                      checked={remoteControlEnabled()}
                      onChange={(event) => setRemoteControlEnabled(event.currentTarget.checked)}
                    />
                    <span>允许手机 / 网页端远程控制本机</span>
                  </label>
                  <button
                    type="button"
                    class="btn secondary small"
                    disabled={!remoteControlEnabled() || !relayServer().trim() || !relayToken().trim()}
                    onClick={() => void openRemoteQr()}
                  >
                    远控二维码
                  </button>
                </div>
                <span class="field-hint">
                  开启并保存后，可通过手机扫码或网页远控页面直接查看会话、向本机发送指令并调用 Chrome 与剑来桌面操控。
                </span>
              </div>
            </section>
          </Show>

          {/* ===== 剑来与浏览器 ===== */}
          <Show when={tab() === "jianlai"}>
            <section class="settings-group">
              <h3 class="settings-group-title">剑来 · 浏览器扩展（Supermium / Chrome）</h3>
              <p class="settings-group-desc">
                browser_* 工具操作真实浏览器时需要本机安装 Supermium 或 Chrome 并加载 Nova 自带扩展。Windows 7 推荐使用便携或已安装的 Supermium，支持点击下方按钮一键由剑来自动安装，或复制扩展目录手动加载（也支持带 <code>--load-extension</code> 参数直启）。
              </p>
              <div class="field">
                <div style={{ display: "flex", gap: "8px", "flex-wrap": "wrap" }}>
                  <button
                    type="button"
                    class="btn secondary"
                    disabled={chromeDepBusy()}
                    onClick={() => void checkChromeDep()}
                  >
                    检测浏览器与扩展
                  </button>
                  <button
                    type="button"
                    class="btn secondary"
                    disabled={chromeDepBusy()}
                    onClick={() => void openChromeDepQuick()}
                  >
                    复制路径并打开扩展目录
                  </button>
                  <button
                    type="button"
                    class="btn secondary"
                    disabled={chromeDepBusy() || chromeDep()?.chromePath === null}
                    onClick={() => void launchControlledBrowser()}
                  >
                    一键直启受控浏览器
                  </button>
                  <button
                    type="button"
                    class="btn primary"
                    disabled={chromeDepBusy() || chromeDep()?.chromePath === null}
                    onClick={() => void installChromeDep()}
                  >
                    用剑来自动安装
                  </button>
                </div>
                <Show when={chromeDep()}>
                  {(dep) => (
                    <span class="field-hint">
                      浏览器：{dep().chromePath ?? "未找到，请先安装 Supermium 或 Chrome"}
                      <br />
                      Nova Chrome 扩展：{dep().connected ? "已连接" : "未连接"}
                      {dep().connected
                        ? `（${dep().incognitoAllowed ? "已允许无痕" : "未允许无痕"}，版本 ${dep().installedVersion ?? "旧版"}${dep().outdated ? `，有新版 ${dep().bundledVersion}，点「用剑来自动安装」更新` : ""}${dep().upgraded?.length ? `，已直接升级：${dep().upgraded.join("、")}` : ""}）`
                        : ""}
                      <br />
                      扩展目录：{dep().extensionDir}
                    </span>
                  )}
                </Show>
              </div>
            </section>
          </Show>

          {/* ===== Skills ===== */}
          <Show when={tab() === "skills"}>
            <div class="field">
              <span class="field-label">集中目录</span>
              <div class="wt-dir-row">
                <input class="field-input" value={skillsDir()} readonly title={skillsDir()} />
                <button class="btn secondary" onClick={() => void openSkillsDir()}>
                  打开
                </button>
                <button class="btn secondary" disabled={skillsBusy()} onClick={() => void resyncSkills()}>
                  同步
                </button>
              </div>
              <span class="field-hint">Skill 统一存放在应用数据目录的 skills/ 下，供 Lyra 按需加载。</span>
            </div>

            <div class={{ "skills-drop": true, "is-dragging": skillsDragging(), busy: skillsBusy() }}>
              <div class="skills-drop-title">拖入 zip 文件安装 Skill</div>
              <div class="skills-drop-hint">也可使用下方按钮选择 zip 包或含 SKILL.md 的文件夹。</div>
              <div class="skills-drop-actions">
                <button class="btn secondary" disabled={skillsBusy()} onClick={() => void pickSkillZip()}>
                  上传 zip…
                </button>
                <button class="btn secondary" disabled={skillsBusy()} onClick={() => void pickSkillFolder()}>
                  选择文件夹…
                </button>
                <button class="link-btn" disabled={skillsLoading()} onClick={() => void refreshSkills()}>
                  刷新
                </button>
              </div>
            </div>

            <Show when={skillsMsg()}>
              <div class="field-hint">{skillsMsg()}</div>
            </Show>

            <div class="field">
              <span class="field-label">已安装（共 {skills().length} 个）</span>
              <Show
                when={skills().length > 0}
                fallback={<div class="sel-empty">{skillsLoading() ? "加载中…" : "暂无 skill，拖入或上传开始管理"}</div>}
              >
                <div class="wt-list">
                  <For each={skills()}>
                    {(sk) => (
                      <div class="wt-row">
                        <div class="wt-row-main">
                          <span class="wt-branch" title={sk.name}>
                            {sk.name}
                          </span>
                        </div>
                        <div class="wt-row-sub">
                          <span class="wt-path" title={sk.description || sk.path}>
                            {sk.description || sk.path}
                          </span>
                          <button
                            class="btn danger small"
                            disabled={skillsBusy()}
                            onClick={() => void removeSkillItem(sk)}
                          >
                            删除
                          </button>
                        </div>
                      </div>
                    )}
                  </For>
                </div>
              </Show>
            </div>
          </Show>

          {/* ===== 场景模型（仅非简易模式可见） ===== */}
          <Show when={tab() === "scenes"}>
            <section class="settings-group">
              <h3 class="settings-group-title">场景模型</h3>
              <p class="settings-group-desc">
                每个场景按顺序使用第一个可用的模型，失效时自动切换到下一个。每个场景至少配置一个模型。
              </p>
              <For each={SCENES}>
                {(scene) => (
                  <div class="field">
                    <span class="field-label">{scene.label}</span>
                    <span class="field-hint">{scene.hint}</span>
                    <div class="share-list">
                      <For keyed={false} each={sceneModels()[scene.key]}>
                        {(target, index) => (
                          <div class="share-row stage-model-row">
                            <span style={{ width: "28px", "flex-shrink": 0 }}>{index + 1}</span>
                            <ModelPicker
                              agentKind={target().agentKind}
                              agentKinds={sceneAgentKinds()}
                              model={target().model}
                              onPickModel={(agentKind, model) =>
                                editScene(scene.key, (list) =>
                                  list.map((t, i) => (i === index ? { agentKind, model } : t)),
                                )
                              }
                              title={`${scene.label}模型 ${index + 1}`}
                              portal
                            />
                            <button
                              type="button"
                              class="icon-btn"
                              title="上移"
                              aria-label="上移"
                              disabled={index === 0}
                              onClick={() => moveSceneModel(scene.key, index, -1)}
                            >
                              ↑
                            </button>
                            <button
                              type="button"
                              class="icon-btn share-row-remove"
                              title="移除该模型"
                              aria-label="移除该模型"
                              onClick={() => editScene(scene.key, (list) => list.filter((_, i) => i !== index))}
                            >
                              <IconX size={14} />
                            </button>
                          </div>
                        )}
                      </For>
                      <Show when={sceneModels()[scene.key].length === 0}>
                        <div class="share-empty">尚未配置，至少需要一个模型。</div>
                      </Show>
                      <Show when={sceneAgentKinds().length > 0}>
                        <div class="share-row share-row-add stage-model-row">
                          <span style={{ width: "28px", "flex-shrink": 0 }}>{sceneModels()[scene.key].length + 1}</span>
                          <ModelPicker
                            agentKind={sceneAgentKinds()[0]}
                            agentKinds={sceneAgentKinds()}
                            model=""
                            allowDefault
                            defaultLabel="选择并添加模型"
                            onPickModel={(agentKind, model) => {
                              if (model) editScene(scene.key, (list) => [...list, { agentKind, model }]);
                            }}
                            title={`添加${scene.label}模型`}
                            portal
                          />
                          <span class="share-row-plus" title="选择模型后自动加入列表">
                            <IconPlus size={13} />
                          </span>
                        </div>
                      </Show>
                    </div>
                  </div>
                )}
              </For>
            </section>
          </Show>

          {/* ===== 通用 ===== */}
          <Show when={tab() === "general"}>
            <section class="settings-group">
              <h3 class="settings-group-title">会话</h3>
              <div class="field">
                <span class="field-label">简易模式</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={simpleMode()}
                    onChange={(e) => {
                      if (e.currentTarget.checked && !modelsLocked() && props.onEnterSimpleMode) {
                        props.onEnterSimpleMode();
                      } else {
                        setSimpleMode(e.currentTarget.checked);
                      }
                    }}
                  />
                  <span>开启简易模式（推荐 · 登录即用服务端模型）</span>
                </label>
                <span class="field-hint">
                  开启后无需手动配置模型与项目，登录后直接使用服务端下发模型，会话按时间顺序展示。
                </span>
              </div>

              <label class="field">
                <span class="field-label">会话历史展示方式</span>
                <select
                  class="field-input"
                  value={historyDisplayMode()}
                  disabled={simpleMode()}
                  onChange={(e) => setHistoryDisplayMode(e.currentTarget.value === "time" ? "time" : "project")}
                >
                  <option value="project">按项目</option>
                  <option value="time">按时间</option>
                </select>
                <span class="field-hint">
                  {simpleMode()
                    ? "当前已开启简易模式，会话历史始终按时间展示。"
                    : "按时间会将普通会话按最近更新时间排列，并标出项目和模型。"}
                </span>
              </label>

              <label class="field">
                <span class="field-label">编辑器命令</span>
                <input
                  class="field-input"
                  value={editor()}
                  onInput={(e) => setEditor(e.currentTarget.value)}
                  placeholder="code"
                />
                <span class="field-hint">
                  点击文件路径时用它打开，如 code / notepad++ 等（需在 PATH 中）。
                </span>
              </label>

              <div class="field">
                <span class="field-label">自动清理过期会话</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={sessionAutoCleanupEnabled()}
                    onChange={(e) => setSessionAutoCleanupEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">启用后会在启动时及之后每小时检查一次，运行中的会话不会被清理。</span>
              </div>

              <label class="field">
                <span class="field-label">会话保留时间（小时）</span>
                <input
                  class="field-input"
                  type="number"
                  min="1"
                  step="1"
                  value={sessionAutoCleanupHours()}
                  onInput={(e) => setSessionAutoCleanupHours(Number(e.currentTarget.value))}
                />
              </label>

              <div class="session-shortcut-config">
                <div class="session-shortcut-head">
                  <div class="session-shortcut-copy">
                    <div class="field-label">会话快捷键</div>
                    <div class="field-hint">
                      在窗口内一键切换项目/模型、快速新会话、切换未读会话，或向输入框插入文本。
                    </div>
                  </div>
                  <button
                    type="button"
                    class="btn secondary session-shortcut-add"
                    onClick={addSessionShortcut}
                  >
                    添加
                  </button>
                </div>
                <Show
                  when={sessionShortcuts().length > 0}
                  fallback={<div class="session-shortcut-empty">暂无快捷键，点击右上角添加。</div>}
                >
                  <div class="session-shortcut-list">
                    <div class="session-shortcut-cols" aria-hidden="true">
                      <span>按键</span>
                      <span>动作</span>
                      <span>目标</span>
                      <span />
                    </div>
                    <For keyed={false} each={sessionShortcuts()}>
                      {(item, index) => {
                        const modelTarget = () =>
                          item().action === "selectModel" ? parseModelTarget(item().target) : null;
                        return (
                          <Show when={!modelsLocked() || item().action !== "selectModel"}>
                            <div class="session-shortcut-row">
                              <ShortcutKeyCapture
                                value={item().keys}
                                onChange={(keys) => updateSessionShortcut(index, { keys })}
                              />
                              <select
                                class="field-input session-shortcut-action"
                                value={item().action}
                                onChange={(event) => {
                                  const action = event.currentTarget.value as SessionShortcutAction;
                                  const nextAction: SessionShortcutAction =
                                    action === "selectProject"
                                      ? "selectProject"
                                      : action === "newSession"
                                        ? "newSession"
                                        : action === "openUnread"
                                          ? "openUnread"
                                          : action === "insertText"
                                            ? "insertText"
                                            : "selectModel";
                                  updateSessionShortcut(index, { action: nextAction, target: "" });
                                }}
                                aria-label="快捷键动作"
                              >
                                <Show when={!modelsLocked()}>
                                  <option value="selectModel">选择模型</option>
                                </Show>
                                <option value="selectProject">选择项目</option>
                                <option value="newSession">快速新会话</option>
                                <option value="openUnread">未读 / 进行中会话</option>
                                <option value="insertText">快捷输入</option>
                              </select>
                              <div class="session-shortcut-target">
                                <Show
                                  when={item().action === "newSession" || item().action === "openUnread"}
                                  fallback={
                                    <Show
                                      when={item().action === "insertText"}
                                      fallback={
                                        <Show
                                          when={item().action === "selectProject"}
                                          fallback={
                                            <ModelPicker
                                              agentKind={modelTarget()?.agentKind ?? (enabledAgentKinds()[0] ?? "lyra")}
                                              agentKinds={enabledAgentKinds()}
                                              model={modelTarget()?.model ?? ""}
                                              onPickModel={(agentKind, model) =>
                                                updateSessionShortcut(index, {
                                                  target: encodeModelTarget(agentKind, model),
                                                })
                                              }
                                              title="快捷键目标模型"
                                              portal
                                            />
                                          }
                                        >
                                          <ProjectPicker
                                            value={item().target}
                                            onChange={(path) => updateSessionShortcut(index, { target: path })}
                                            portal
                                          />
                                        </Show>
                                      }
                                    >
                                      <input
                                        class="field-input"
                                        type="text"
                                        value={item().target}
                                        placeholder="要插入的文本"
                                        onInput={(event) =>
                                          updateSessionShortcut(index, { target: event.currentTarget.value })
                                        }
                                        aria-label="快捷输入内容"
                                      />
                                    </Show>
                                  }
                                >
                                  <div class="session-shortcut-target-none">
                                    {item().action === "openUnread"
                                      ? "优先未读；无未读时循环切换进行中的会话"
                                      : "任意页 · 快速开启新会话"}
                                  </div>
                                </Show>
                              </div>
                              <button
                                type="button"
                                class="icon-btn session-shortcut-remove"
                                onClick={() => removeSessionShortcut(index)}
                                aria-label="删除会话快捷键"
                                title="删除"
                              >
                                <IconX size={14} />
                              </button>
                            </div>
                          </Show>
                        );
                      }}
                    </For>
                  </div>
                </Show>
              </div>
            </section>
          </Show>

          {/* ===== 高级 ===== */}
          <Show when={tab() === "advanced"}>
            <section class="settings-group">
              <h3 class="settings-group-title">上下文机制</h3>
              <label class="field">
                <span class="field-label">代码上下文检索</span>
                <select
                  class="field-input"
                  value={contextRetrievalMode()}
                  onChange={(e) => setContextRetrievalMode(e.currentTarget.value === "none" ? "none" : "fast")}
                >
                  <option value="none">无</option>
                  <option value="fast">polaris</option>
                </select>
              </label>
              <label class="field">
                <span class="field-label">Lyra 上下文压缩</span>
                <select
                  class="field-input"
                  value={contextCompaction()}
                  onChange={(e) => setContextCompaction(e.currentTarget.value === "legacy" ? "legacy" : "acp")}
                >
                  <option value="acp">ACP 主动压缩（默认）</option>
                  <option value="legacy">旧版自动摘要折叠</option>
                </select>
              </label>
              <div class="field">
                <span class="field-label">项目记忆</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={projectMemoryEnabled()}
                    onChange={(e) => setProjectMemoryEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
              </div>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">Agent 行为</h3>
              <div class="field">
                <span class="field-label">自动更换项目</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={autoChangeProjectEnabled()}
                    onChange={(e) => setAutoChangeProjectEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
              </div>
              <div class="field">
                <span class="field-label">ponytail 极简模式</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={ponytailEnabled()}
                    onChange={(e) => setPonytailEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
              </div>
              <label class="field">
                <span class="field-label">ponytail 强度</span>
                <select
                  class="field-input"
                  value={ponytailLevel()}
                  disabled={!ponytailEnabled()}
                  onChange={(e) =>
                    setPonytailLevel(
                      e.currentTarget.value === "lite"
                        ? "lite"
                        : e.currentTarget.value === "ultra"
                          ? "ultra"
                          : "full",
                    )
                  }
                >
                  <option value="lite">lite：先给出更小方案</option>
                  <option value="full">full：最小完整实现（默认）</option>
                  <option value="ultra">ultra：同时质疑不必要需求</option>
                </select>
              </label>
              <div class="field">
                <span class="field-label">循环内推理预算</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={effortGovernorEnabled()}
                    onChange={(e) => setEffortGovernorEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
              </div>
              <div class="field">
                <span class="field-label">PowerShell UTF-8 输出</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={powershellUtf8Enabled()}
                    onChange={(e) => setPowershellUtf8Enabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  默认开启。Windows 下按 UTF-8 捕获 PowerShell 输出，修复中文出现乱码问题（兼容 Win7 PowerShell 2.0+）。
                </span>
              </div>
            </section>
          </Show>

          {/* ===== Lyra（仅非简易模式） ===== */}
          <Show when={!modelsLocked()}>
            <div
              class="settings-tab-pane lyra-settings"
              hidden={tab() !== "lyra" && tab() !== "mcp" && tab() !== "subagents"}
            >
              <div class="lyra-overview" hidden={tab() !== "lyra"}>
                <div class="lyra-section-head">
                  <div class="lyra-heading">
                    <h3>Lyra</h3>
                    <p class="field-hint">连接模型服务，使用本机 Skills 开始工作。</p>
                  </div>
                  <label class="backend-switch">
                    <input
                      type="checkbox"
                      checked={lyraEnabled()}
                      disabled={lyraEnabled()}
                      onChange={(e) => setLyraEnabled(e.currentTarget.checked)}
                    />
                    <span>启用 Lyra</span>
                  </label>
                </div>
              </div>
              <Show when={tab() === "subagents"}>
                <label class="field">
                  <span class="field-label">并行分身模型关键字</span>
                  <textarea
                    class="field-input"
                    rows={5}
                    value={subagentKeywords()}
                    onInput={(event) => setSubagentKeywords(event.currentTarget.value)}
                    placeholder="gpt-5* *codex"
                  />
                </label>
              </Show>
              <LyraConfigPanel
                section={tab() === "mcp" ? "mcp" : tab() === "subagents" ? "subagents" : "providers"}
                onSaver={(fn) => (saveLyraConfig = fn)}
              />
            </div>
          </Show>

          {/* ===== Agent 全局配置 ===== */}
          <Show when={tab() === "instructions"}>
            <div class="field">
              <span class="field-label">集中配置</span>
              <input
                class="field-input"
                value={globalInstructionsPath()}
                readonly
                title={globalInstructionsPath()}
                placeholder={globalInstructionsLoading() ? "加载中…" : "~/.nova-lite/global-agent-instructions.md"}
              />
            </div>
            <label class="field">
              <span class="field-label">全局指令</span>
              <textarea
                class="field-input global-agent-instructions"
                value={globalInstructions()}
                disabled={globalInstructionsLoading()}
                onInput={(event) => {
                  setGlobalInstructions(event.currentTarget.value);
                  setGlobalInstructionsDirty(true);
                  setGlobalInstructionsMsg("");
                }}
                placeholder="例如：始终使用中文；修改代码后执行聚焦测试……"
              />
              <div class="global-agent-actions">
                <button
                  type="button"
                  class="btn secondary"
                  disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                  onClick={() =>
                    void syncGlobalInstructions().catch((error) => setGlobalInstructionsMsg(`同步失败：${String(error)}`))
                  }
                >
                  {globalInstructionsBusy() ? "同步中…" : "保存并同步"}
                </button>
                <Show when={globalInstructionsMsg()}>
                  <span class={`relay-verify ${globalInstructionsMsg().includes("失败") ? "bad" : "ok"}`}>
                    {globalInstructionsMsg()}
                  </span>
                </Show>
              </div>
            </label>
            <div class="field">
              <span class="field-label">提示词触发器</span>
              <For keyed={false} each={promptTriggers()}>
                {(trigger, index) => (
                  <div class="wt-row">
                    <div class="wt-row-main">
                      <input
                        class="field-input"
                        value={trigger().when}
                        aria-label={`触发器 ${index + 1} 的触发条件`}
                        placeholder="触发条件"
                        disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                        onInput={(event) => editPromptTrigger(index, { when: event.currentTarget.value })}
                      />
                      <button
                        type="button"
                        class="btn secondary"
                        disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                        onClick={() => editPromptTrigger(index, null)}
                      >
                        删除
                      </button>
                    </div>
                    <textarea
                      class="field-input"
                      rows={4}
                      value={trigger().prompt}
                      aria-label={`触发器 ${index + 1} 的提示词`}
                      placeholder="命中后加载的提示词……"
                      disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                      onInput={(event) => editPromptTrigger(index, { prompt: event.currentTarget.value })}
                    />
                  </div>
                )}
              </For>
              <button
                type="button"
                class="btn secondary"
                style={{ "align-self": "flex-start" }}
                disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                onClick={() => {
                  setPromptTriggers((list) => [...list, { when: "", prompt: "" }]);
                  setGlobalInstructionsDirty(true);
                }}
              >
                添加触发器
              </button>
            </div>
          </Show>

          {/* ===== 外观 ===== */}
          <Show when={tab() === "appearance"}>
            <section class="settings-group">
              <h3 class="settings-group-title">主题风格</h3>
              <p class="settings-group-desc">明暗两套主题互为镜像、即点即换，选择会自动记住。</p>
              <div class="theme-cards">
                <button
                  type="button"
                  class={{ "theme-card": true, "theme-card-light": true, active: state.theme === "ink-light" }}
                  aria-pressed={state.theme === "ink-light" ? "true" : "false"}
                  onClick={() => setTheme("ink-light")}
                >
                  <div class="theme-card-preview light" aria-hidden="true">
                    <span class="theme-preview-grid" />
                    <span class="theme-preview-bar" />
                    <span class="theme-preview-sheet" />
                    <span class="theme-preview-compass" />
                  </div>
                  <div class="theme-card-meta">
                    <span class="theme-card-title">浅色 · 工程图纸</span>
                    <span class="theme-card-sub">浅纸蓝墨 · 清晰精密</span>
                  </div>
                </button>
                <button
                  type="button"
                  class={{ "theme-card": true, "theme-card-dark": true, active: state.theme === "ink-dark" }}
                  aria-pressed={state.theme === "ink-dark" ? "true" : "false"}
                  onClick={() => setTheme("ink-dark")}
                >
                  <div class="theme-card-preview dark" aria-hidden="true">
                    <span class="theme-preview-stars" />
                    <span class="theme-preview-bar" />
                    <span class="theme-preview-sheet" />
                    <span class="theme-preview-constellation" />
                  </div>
                  <div class="theme-card-meta">
                    <span class="theme-card-title">深色 · 星座图</span>
                    <span class="theme-card-sub">深穹星野 · 静谧聚焦</span>
                  </div>
                </button>
              </div>
            </section>
            <AppearanceLayoutSettings />
          </Show>

          {/* ===== 环境变量 ===== */}
          <Show when={tab() === "env"}>
            <section class="settings-group">
              <h3 class="settings-group-title">自定义环境变量</h3>
              <div class="field">
                <span class="field-hint">追加到所有 agent 子进程的环境变量，同名时覆盖用户环境变量。</span>
                <div class="session-shortcut-list">
                  <For keyed={false} each={customEnvVars()}>
                    {(item, index) => (
                      <div class="session-shortcut-row env-var-row">
                        <input
                          class="field-input"
                          style={{ flex: "1" }}
                          placeholder="变量名，如 MY_API_KEY"
                          value={item().name}
                          onInput={(e) =>
                            setCustomEnvVars((list) =>
                              list.map((entry, i) =>
                                i === index ? { ...entry, name: e.currentTarget.value } : entry,
                              ),
                            )
                          }
                        />
                        <input
                          class="field-input"
                          style={{ flex: "2" }}
                          placeholder="变量值"
                          value={item().value}
                          onInput={(e) =>
                            setCustomEnvVars((list) =>
                              list.map((entry, i) =>
                                i === index ? { ...entry, value: e.currentTarget.value } : entry,
                              ),
                            )
                          }
                        />
                        <button
                          type="button"
                          class="btn secondary"
                          onClick={() => setCustomEnvVars((list) => list.filter((_, i) => i !== index))}
                        >
                          删除
                        </button>
                      </div>
                    )}
                  </For>
                </div>
                <button
                  type="button"
                  class="btn secondary"
                  style={{ "align-self": "flex-start" }}
                  onClick={() => setCustomEnvVars((list) => [...list, { name: "", value: "" }])}
                >
                  添加变量
                </button>
              </div>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">系统环境变量</h3>
              <div class="field">
                <span class="field-label">刷新 Windows 环境变量</span>
                <button
                  type="button"
                  class="btn secondary"
                  style={{ "align-self": "flex-start" }}
                  disabled={environmentRefreshing()}
                  onClick={() => void refreshEnvironmentVariables()}
                >
                  {environmentRefreshing() ? "刷新中…" : "刷新环境变量"}
                </button>
                <Show when={environmentRefreshMsg()}>
                  <span class={`relay-verify ${environmentRefreshFailed() ? "bad" : "ok"}`}>
                    {environmentRefreshMsg()}
                  </span>
                </Show>
                <span class="field-hint">
                  从 Windows 注册表重新读取系统和当前用户环境变量，之后新启动的 agent 进程会使用新值。
                </span>
              </div>
            </section>
          </Show>

          {/* ===== 用量统计 ===== */}
          <Show when={tab() === "usage"}>
            <UsageStatsPanel />
          </Show>

          {/* ===== 关于 ===== */}
          <Show when={tab() === "about"}>
            <div class="field">
              <span class="field-label">版本</span>
              <div class="version-row">
                <span>Nova Lite v{version() || "…"}（Windows 7 SP1 x64 精简版）</span>
                <button
                  type="button"
                  class="link-btn"
                  disabled={checking() || state.updateStaging}
                  onClick={() => void checkNow()}
                >
                  {checking() || state.updateStaging ? "检查中…" : "检查更新"}
                </button>
                <Show when={state.update?.staged && props.onOpenUpdate}>
                  <button
                    type="button"
                    class="btn primary small"
                    onClick={() => {
                      props.onClose();
                      props.onOpenUpdate?.();
                    }}
                  >
                    {state.update?.uiOnly ? "立即刷新更新" : "立即更新"}
                    <Show when={describeUpdateBadge(state.update)}>
                      <span>（{describeUpdateBadge(state.update)}）</span>
                    </Show>
                  </button>
                </Show>
              </div>
              <Show when={state.updateStaging}>
                <div class="update-progress">
                  <div class="update-bar">
                    <div class="update-bar-fill" style={{ width: `${updatePercent()}%` }} />
                  </div>
                  <div class="update-progress-text">
                    <span>
                      {state.updateProgress?.phase === "patching"
                        ? "合成增量补丁"
                        : state.updateProgress?.phase === "extracting"
                          ? "解压校验中"
                          : "正在下载增量更新"}
                      {state.updateProgress?.total ? ` ${updatePercent()}%` : "…"}
                    </span>
                    <Show when={state.updateProgress?.phase === "downloading" && state.updateProgress?.total}>
                      <span class="update-size">
                        {formatUpdateSize(state.updateProgress?.downloaded)} /{" "}
                        {formatUpdateSize(state.updateProgress?.total)}
                      </span>
                    </Show>
                  </div>
                </div>
              </Show>
              <Show when={checkResult()}>
                <span class="field-hint">{checkResult()}</span>
              </Show>
            </div>

            <div class="field">
              <button
                class="btn secondary"
                style={{ "align-self": "flex-start" }}
                disabled={restarting()}
                onClick={() => void restartAgents()}
              >
                {restarting() ? "重启中…" : "重启所有 agent 进程"}
              </button>
              <Show when={restartMsg()}>
                <span class={`relay-verify ${restartMsg().startsWith("重启失败") ? "bad" : "ok"}`}>
                  {restartMsg()}
                </span>
              </Show>
              <span class="field-hint">
                任务卡死（如后端网络重试不止）时使用：所有运行中的轮次会立即结束，会话上下文下次发消息时自动恢复。
              </span>
            </div>

            <div class="field">
              <span class="field-label">会话管理（共 {state.threads.length} 个）</span>
              <button
                class="btn secondary"
                style={{ "align-self": "flex-start" }}
                onClick={() => setManaging(!managing())}
              >
                {managing() ? "收起" : "批量管理会话"}
              </button>
              <Show when={managing()}>
                <div>
                  <div class="tm-toolbar">
                    <label>
                      <input type="checkbox" checked={allSelected()} onChange={toggleAll} />
                      全选
                    </label>
                    <span>已选 {selectedIds().length} 个</span>
                    <span class="tm-spacer" />
                    <button
                      class="btn danger small"
                      disabled={selectedIds().length === 0 || deleting()}
                      onClick={() => void removeSelected()}
                    >
                      {deleting() ? "删除中…" : "删除选中"}
                    </button>
                  </div>
                  <div class="tm-list">
                    <For each={state.threads}>
                      {(t) => {
                        const running = () => !!state.running[t.id];
                        return (
                          <label class={`tm-row ${running() ? "disabled" : ""}`}>
                            <input
                              type="checkbox"
                              disabled={running()}
                              checked={!!sel()[t.id]}
                              onChange={(e) => setSel({ ...sel(), [t.id]: e.currentTarget.checked })}
                            />
                            <span class="tm-title" title={t.title}>
                              {t.title}
                            </span>
                            <span class={`thread-agent ${t.agentKind}`}>{agentLabel(t.agentKind)}</span>
                            <span class="tm-meta" title={t.cwd}>
                              {threadGroupName(t.cwd)}
                            </span>
                            <Show when={running()}>
                              <span class="tm-running">运行中</span>
                            </Show>
                          </label>
                        );
                      }}
                    </For>
                    <Show when={state.threads.length === 0}>
                      <div class="sel-empty">暂无会话</div>
                    </Show>
                  </div>
                </div>
              </Show>
            </div>

            <div class="field">
              <button class="link-btn" onClick={() => setShowLogs(!showLogs())}>
                {showLogs() ? "隐藏 agent 日志" : `查看 agent 日志（${state.logs.length}）`}
              </button>
              <Show when={showLogs()}>
                <pre class="log-view">
                  <For each={state.logs.slice(-200)}>{(line) => <div>{line}</div>}</For>
                </pre>
              </Show>
            </div>
          </Show>
        </div>

        <div class="modal-foot">
          <button class="btn secondary" onClick={props.onClose}>
            取消
          </button>
          <button class="btn primary" disabled={saving()} onClick={() => void save()}>
            {saving() ? "保存中…" : "保存"}
          </button>
        </div>
      </div>

      <Show when={remoteQr()}>
        {(qr) => (
          <div class="modal-backdrop remote-qr-backdrop" onClick={() => setRemoteQr(null)}>
            <div class="modal remote-qr-modal" onClick={(event) => event.stopPropagation()}>
              <div class="modal-head">
                <span>远控二维码</span>
                <button class="icon-btn" onClick={() => setRemoteQr(null)}>
                  <IconX size={16} />
                </button>
              </div>
              <div class="modal-body remote-qr-body">
                <img src={qr().dataUrl} alt="远控二维码" />
                <span class="field-hint">使用手机扫码打开中转站远控页面。</span>
                <code class="remote-qr-url">{qr().url}</code>
              </div>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}
