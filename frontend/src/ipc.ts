import { invoke } from "@tauri-apps/api/core";
import type {
  AgentKind,
  ApplyStagedUpdateResult,
  DownloadStagedUpdateResult,
  GlobalAgentInstructions,
  HeadlessBrowserView,
  ModelOptions,
  ProjectEntry,
  PromptImage,
  PromptTrigger,
  RelayStatus,
  RevertChange,
  RevertResult,
  Settings,
  SkillInfo,
  SlashCommand,
  Status,
  Thread,
  ThreadMeta,
  UpdateInfo,
  UsageStats,
} from "./types";
import type { Preset } from "./lyraConfig";
import type { ModelSelectionMigrationTarget, ModelSelectionMigrationResult } from "./modelSelectionMigration";

export function fileUriPath(uri: string) {
  const raw = uri.replace(/^file:\/\//, "");
  let path = raw;
  try {
    path = decodeURIComponent(raw);
  } catch {
    /* Legacy URIs may contain literal %. */
  }
  return /^\/[A-Za-z]:\//.test(path) ? path.slice(1) : path;
}

export const api = {
  // 工作区文件与 Git Diff
  workspaceGitStatus: (threadId: string) =>
    invoke<{ repo: string; files: { path: string; oldPath: string | null; index: string; worktree: string }[] }>(
      "workspace_git_status",
      { threadId },
    ),
  workspaceGitDiff: (threadId: string, path: string, staged: boolean, fullContext = false) =>
    invoke<string>("workspace_git_diff", { threadId, path, staged, fullContext }),
  workspaceGitImage: (threadId: string, path: string, staged: boolean) =>
    invoke<{ before: string | null; after: string | null }>("workspace_git_image", { threadId, path, staged }),
  listWorkspaceDirectory: (threadId: string, path: string) =>
    invoke<{ entries: { name: string; path: string; directory: boolean }[]; truncated: boolean }>(
      "list_workspace_directory",
      { threadId, path },
    ),
  searchWorkspaceFiles: (threadId: string, query: string) =>
    invoke<{ entries: { name: string; path: string; directory: boolean }[]; truncated: boolean }>(
      "search_workspace_files",
      { threadId, query },
    ),
  previewWorkspaceFile: (threadId: string, path: string) =>
    invoke<{ path: string; kind: string; text: string | null; size: number; data: string | null }>(
      "preview_workspace_file",
      { threadId, path },
    ),
  saveWorkspaceFile: (threadId: string, path: string, original: string, text: string) =>
    invoke<void>("save_workspace_file", { threadId, path, original, text }),

  // 会话与历史
  listThreads: () => invoke<ThreadMeta[]>("list_threads"),
  loadThreads: () => invoke<[ThreadMeta[], Thread[]]>("load_threads"),
  searchThreads: (query: string) =>
    invoke<{ threadId: string; titleHit: boolean; hits: { itemId: number; snippet: string }[]; total: number }[]>(
      "search_threads",
      { query },
    ),
  getThread: (threadId: string) => invoke<Thread>("get_thread", { threadId }),
  getThreadView: (threadId: string) => invoke<Thread>("get_thread_view", { threadId }),
  getThreadItems: (threadId: string, itemIds: number[]) =>
    invoke<Thread["items"]>("get_thread_items", { threadId, itemIds }),
  inspectThreadContext: (threadId: string) =>
    invoke<{
      emptyReason?: string;
      memoryNote?: string;
      systemPrompt: string;
      prefix: { role: string; text: string }[];
      workspace: { role: string; text: string }[];
      projectMemory?: {
        enabled: boolean;
        projectKey: string;
        workspaceWindow: number;
        workspaceUsed: number;
        prefixTokens: number;
      };
    }>("inspect_thread_context", { threadId }),
  inspectProjectMemory: (threadId: string) =>
    invoke<{
      emptyReason?: string;
      projectKey?: string;
      updatedAt?: number;
      frozen: { role: string; text: string }[];
      shallow: { role: string; text: string }[];
      shallowEntries: { kind: string; text: string; path?: string; uses: number }[];
    }>("inspect_project_memory", { threadId }),

  createThread: (
    cwd: string,
    agentKind: AgentKind,
    model: string | null,
    mode: string | null,
    reasoningEffort: string | null,
    ephemeral = false,
    parentThreadId: string | null = null,
    autoScene: string | null = null,
  ) =>
    invoke<Thread>("create_thread", {
      cwd,
      agentKind,
      model,
      mode,
      reasoningEffort,
      ephemeral,
      parentThreadId,
      autoScene,
    }),
  autoFailover: (threadId: string) => invoke<boolean>("auto_failover", { threadId }),
  createStageThread: (sourceThreadId: string, inheritSourceModel = false) =>
    invoke<Thread>("create_stage_thread", { sourceThreadId, inheritSourceModel }),
  deleteThread: (threadId: string) => invoke<void>("delete_thread", { threadId }),
  deleteThreads: (threadIds: string[]) => invoke<number>("delete_threads", { threadIds }),
  deleteProjectThreads: (threadIds: string[]) => invoke<number>("delete_project_threads", { threadIds }),
  renameThread: (threadId: string, title: string) => invoke<void>("rename_thread", { threadId, title }),
  forkThread: (threadId: string, title: string) => invoke<Thread>("fork_thread", { threadId, title }),
  generateThreadTitle: (threadId: string, prompt: string) =>
    invoke<void>("generate_thread_title", { threadId, prompt }),
  notifyFireDone: (threadId: string, success: boolean) =>
    invoke<void>("notify_fire_done", { threadId, success }),
  setPromptQueuePending: (threadId: string, pending: boolean) =>
    invoke<void>("set_prompt_queue_pending", { threadId, pending }),
  sendPrompt: (threadId: string, text: string, images: PromptImage[] = []) =>
    invoke<void>("send_prompt", { threadId, text, images }),
  truncateThread: (threadId: string, itemId: number, text?: string, images: PromptImage[] = []) =>
    invoke<void>("truncate_thread", { threadId, itemId, text, images }),
  cancelTurn: (threadId: string, stopReason?: string | null, deleteWork = false) =>
    invoke<void>("cancel_turn", { threadId, stopReason: stopReason ?? null, deleteWork }),
  cancelBackgroundTask: (threadId: string, jobId: number) =>
    invoke<void>("cancel_background_task", { threadId, jobId }),
  respondPermission: (requestKey: string, optionId: string) =>
    invoke<void>("respond_permission", { requestKey, optionId }),
  revertFileChanges: (threadId: string, changes: RevertChange[]) =>
    invoke<RevertResult>("revert_file_changes", { threadId, changes }),
  setThreadModel: (threadId: string, model: string | null) =>
    invoke<void>("set_thread_model", { threadId, model }),
  setThreadAgent: (
    threadId: string,
    agentKind: AgentKind,
    model: string | null,
    mode: string | null = null,
    reasoningEffort: string | null = null,
  ) =>
    invoke<void>("set_thread_agent", {
      threadId,
      agentKind,
      model,
      mode,
      reasoningEffort,
    }),
  bindThreadToLyra: (threadId: string, model: string) =>
    invoke<void>("bind_thread_to_lyra", { threadId, model }),
  setThreadMode: (threadId: string, mode: string | null) =>
    invoke<void>("set_thread_mode", { threadId, mode }),
  setThreadStarred: (threadId: string, starred: boolean) =>
    invoke<void>("set_thread_starred", { threadId, starred }),
  setThreadUnread: (threadId: string, unread: number) =>
    invoke<void>("set_thread_unread", { threadId, unread }),
  reportActivity: (threadId: string | null) => invoke<void>("report_activity", { threadId }),

  // 用量统计与估价
  usageStats: (days: number | null) => invoke<UsageStats>("usage_stats", { days }),
  priceSession: (model: string, parts: { input: number; output: number; cacheRead: number; cacheWrite: number }[]) =>
    invoke<number | null>("price_session", { model, parts }),

  // 项目与本地文件/剪贴板工具
  listProjects: () => invoke<ProjectEntry[]>("list_projects"),
  removeProject: (cwd: string) => invoke<void>("remove_project", { cwd }),
  scratchDir: () => invoke<string>("scratch_dir"),
  directoryExists: (path: string) => invoke<boolean>("directory_exists", { path }),
  clipboardFilePaths: () => invoke<string[]>("clipboard_file_paths"),
  clipboardImage: () => invoke<PromptImage | null>("clipboard_image"),
  openInExplorer: (path: string) => invoke<void>("open_in_explorer", { path }),
  openInTerminal: (path: string) => invoke<void>("open_in_terminal", { path }),
  openUrl: (url: string) => invoke<void>("open_url", { url }),
  openInEditor: (threadId: string, path: string, line?: number) =>
    invoke<void>("open_in_editor", { threadId, path, line }),
  openFileDefault: (threadId: string, path: string) =>
    invoke<void>("open_file_default", { threadId, path }),
  readLocalAttachment: (path: string) => invoke<PromptImage>("read_local_attachment", { path }),

  // Chrome 操控与无头浏览器预览
  chromeDependencyStatus: (quick?: boolean) =>
    invoke<{
      chromePath: string | null;
      connected: boolean;
      incognitoAllowed: boolean | null;
      installedVersion: string | null;
      bundledVersion: string | null;
      outdated: boolean;
      upgraded: string[];
      extensions: { browser: string; version: string | null; incognitoAllowed: boolean; outdated: boolean }[];
      extensionDir: string;
      extensionId: string;
    }>("chrome_dependency_status", { quick }),
  chromeBrowserUi: (operation: string, args: Record<string, unknown> = {}) =>
    invoke<Record<string, unknown>>("chrome_browser_ui", { operation, args }),
  headlessBrowserView: (threadId: string, tabTag: string | null) =>
    invoke<HeadlessBrowserView>("headless_browser_view", { threadId, tabTag }),
  headlessBrowserOpen: (tabTag: string) =>
    invoke<{
      opened: boolean;
      browser: string;
      tabTag?: string | null;
      cookies: number;
      localStorage: number;
      warnings: string[];
    }>("headless_browser_open", { tabTag }),

  // Lyra 模型配置与登录
  getModelOptions: (agentKind: AgentKind, refresh = false) =>
    invoke<ModelOptions | null>("get_model_options", { agentKind, refresh }),
  refreshLyraConfig: () => invoke<void>("refresh_lyra_config"),
  getLyraConfig: () => invoke<Record<string, any>>("get_lyra_config"),
  getLyraPresets: () => invoke<Preset[]>("get_lyra_presets"),
  fetchLyraModels: (id: string, provider: Record<string, any>) =>
    invoke<Record<string, any>>("fetch_lyra_models", { id, provider }),
  saveLyraConfig: (config: Record<string, any>) => invoke<void>("save_lyra_config", { config }),
  lyraLoginStatus: (preset: string) => invoke<{ ok: boolean; error?: string }>("lyra_login_status", { preset }),
  lyraLoginStart: (preset: string, site: string) =>
    invoke<{ state: string; url: string }>("lyra_login_start", { preset, site }),
  lyraLoginPoll: (preset: string, site: string, loginState: string, pasted?: string) =>
    invoke<boolean>("lyra_login_poll", { preset, site, loginState, pasted: pasted || null }),
  getSlashCommands: (agentKind: AgentKind) => invoke<SlashCommand[]>("get_slash_commands", { agentKind }),
  migrateModelSelections: (targets: ModelSelectionMigrationTarget[]) =>
    invoke<ModelSelectionMigrationResult[]>("migrate_model_selections", { targets }),

  // 设置、环境、状态与日志
  getSettings: () => invoke<Settings>("get_settings"),
  setSettings: (settings: Settings) => invoke<void>("set_settings", { settings }),
  refreshEnvironmentVariables: () => invoke<number>("refresh_environment_variables"),
  getGlobalAgentInstructions: () => invoke<GlobalAgentInstructions>("get_global_agent_instructions"),
  setGlobalAgentInstructions: (
    content: string,
    enabledAgentKinds: AgentKind[],
    triggers: PromptTrigger[],
  ) => invoke<GlobalAgentInstructions>("set_global_agent_instructions", { content, enabledAgentKinds, triggers }),
  getBackendAvailability: () => invoke<Record<string, boolean>>("get_backend_availability"),
  restartAgents: () => invoke<void>("restart_agents"),
  getStatus: () => invoke<Status>("get_status"),
  getLogs: () => invoke<string[]>("get_logs"),

  // 服务端中转登录与远控状态
  getRelayStatus: () => invoke<RelayStatus>("get_relay_status"),
  verifyRelay: (server: string, token: string, groups: string) =>
    invoke<number>("verify_relay", { server, token, groups }),

  // Skills 管理
  listSkills: () => invoke<SkillInfo[]>("list_skills"),
  getSkillsDir: () => invoke<string>("get_skills_dir"),
  installSkill: (path: string) => invoke<SkillInfo>("install_skill", { path }),
  removeSkill: (name: string) => invoke<void>("remove_skill", { name }),
  syncSkills: () => invoke<void>("sync_skills"),

  // GitHub 自动增量更新
  getUpdateStatus: () => invoke<UpdateInfo>("get_update_status"),
  checkUpdate: () => invoke<UpdateInfo>("check_update"),
  downloadStagedUpdate: () => invoke<DownloadStagedUpdateResult>("download_staged_update"),
  applyStagedUpdate: () => invoke<ApplyStagedUpdateResult>("apply_staged_update"),
  takeRestoreThread: () => invoke<string | null>("take_restore_thread"),
};
