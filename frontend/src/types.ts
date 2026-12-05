/** IPC 保留原始后端标识供迁移错误定位；执行前必须通过 isSupportedAgentKind。 */
export type AgentKind = string;

/** Nova Lite 仅保留内置 Lyra 后端。 */
export const ALL_AGENT_KINDS: AgentKind[] = ["lyra"];
export const isSupportedAgentKind = (kind: unknown): kind is "lyra" => kind === "lyra";

export interface SlashCommand {
  name: string;
  description?: string;
  kind?: string;
  input?: string;
}

export interface ModelTarget {
  agentKind: AgentKind;
  /** 空 = 该后端默认模型 */
  model: string;
}

/** 预设场景：每个场景一个有序模型列表，按顺序取第一个可用的，失效时切换下一个。 */
export type SceneKey = "lightweight" | "coding" | "computer";
export type SceneModels = Record<SceneKey, ModelTarget[]>;
export const SCENES: { key: SceneKey; label: string; hint: string }[] = [
  { key: "lightweight", label: "轻量化", hint: "自动模式会话的起手模型；标题、摘要、上下文压缩、/stage" },
  { key: "coding", label: "编码", hint: "写代码、改仓库、调试和构建测试" },
  { key: "computer", label: "剑来", hint: "操作桌面应用与浏览器" },
];
export const scenesReady = (scenes?: Partial<SceneModels>) =>
  SCENES.every(({ key }) => scenes?.[key]?.some((target) => isSupportedAgentKind(target.agentKind)));

/** 项目选择器里的一条最近项目 */
export interface ProjectEntry {
  path: string;
}

export interface ThreadMeta {
  id: string;
  title: string;
  cwd: string;
  agentKind: AgentKind;
  model?: string | null;
  createdAt: number;
  updatedAt: number;
  running: boolean;
  /** 临时会话：程序关闭时自动删除 */
  ephemeral?: boolean;
  /** 用户星标：在所在项目内置顶 */
  starred: boolean;
  /** 尚未回看的收尾轮次数（随会话落盘，重启后仍能恢复未读点） */
  unreadTurns: number;
  /** 兼容旧版本训练记录，仅用于保持历史隔离。 */
  experienceThread?: boolean;
  /** 兼容旧版隐藏记录：不进普通列表。 */
  employeeThread?: boolean;
  /** 由主会话调度的子 Agent 执行记录，仅供查看。 */
  subagent?: boolean;
  /** 会话树父节点：预检会话后的开发子会话会指向预检会话 */
  parentThreadId?: string | null;
  /** 自动模式会话的场景 key；普通会话为空 */
  autoScene?: string | null;
  /** 普通 /stage 引用的源会话；用于导航显示 Stage 自己的会话名。 */
  stageSourceThreadId?: string | null;
}

export interface PromptImage {
  name: string;
  mimeType: string;
  data?: string;
  uri?: string;
  size?: number;
}

export interface UserItem {
  type: "user";
  id: number;
  text: string;
  ts: number;
  images?: PromptImage[];
}

export interface AssistantItem {
  type: "assistant";
  id: number;
  text: string;
  ts: number;
}

export interface ThoughtItem {
  type: "thought";
  id: number;
  text: string;
  ts: number;
}

export interface ToolItem {
  type: "tool";
  id: number;
  ts: number;
  toolCallId: string;
  title: string;
  kind: string;
  status: string;
  /** 与其他工具并行调度过；旧记录不带此字段。 */
  parallel?: boolean;
  content: ToolContent[];
  locations: { path?: string; line?: number }[];
  rawInput?: unknown;
  rawOutput?: unknown;
}

export interface SystemItem {
  type: "system";
  id: number;
  text: string;
  level: string;
  ts: number;
}

interface RequestPricing {
  /** 按实际请求累加的模型估价；旧轮次可能没有此字段。 */
  costUsd?: number;
  unpricedTokens?: number;
  unknownRequests?: number;
}

/** 轮次结束标记：耗时 + token 用量 */
export interface TurnItem extends RequestPricing {
  type: "turn";
  id: number;
  ts: number;
  durationMs: number;
  totalTokens?: number | null;
  inputTokens?: number | null;
  /** 最后一次模型请求实际携带的上下文；不同于本轮多次请求的累计输入。 */
  contextTokens?: number | null;
  outputTokens?: number | null;
  /** 后端支持时提供缓存读取/写入 token 明细 */
  cacheReadTokens?: number | null;
  cacheWriteTokens?: number | null;
  /** Auto 模式在本轮实际使用的模型及推理档位 */
  actualModel?: string | null;
  stopReason: string;
}

export type Item = (UserItem | AssistantItem | ThoughtItem | ToolItem | SystemItem | TurnItem) & { deferred?: boolean };

export type ToolContent =
  | { type: "content"; content: { type: string; text?: string; [k: string]: unknown } }
  | { type: "diff"; path: string; oldText?: string | null; newText: string }
  | { type: string; [k: string]: unknown };

export interface PlanEntry {
  content: string;
  priority?: string;
  status: string;
}

export interface Thread {
  id: string;
  title: string;
  cwd: string;
  agentKind: AgentKind;
  model?: string | null;
  mode?: string | null;
  reasoningEffort?: string | null;
  ephemeral?: boolean;
  starred?: boolean;
  /** 兼容旧版本训练记录，仅用于保持历史隔离。 */
  experienceThread?: boolean;
  /** 兼容旧版隐藏记录：不进普通列表。 */
  employeeThread?: boolean;
  /** 由主会话调度的子 Agent 执行记录，仅供查看。 */
  subagent?: boolean;
  /** 会话树父节点 */
  parentThreadId?: string | null;
  /** Stage 会话动态引用的源会话。 */
  stageSourceThreadId?: string | null;
  createdAt: number;
  updatedAt: number;
  items: Item[];
  plan?: PlanEntry[] | null;
}

export interface ModelChoice {
  value: string;
  name: string;
  description?: string;
  _meta?: Record<string, unknown>;
}

export interface ModeChoice {
  id: string;
  name: string;
}

/** 后端返回的可用模型与会话模式（configOptions） */
export interface ModelOptions {
  configOptions:
    | {
        id: string;
        name?: string;
        currentValue?: string;
        options?: { value: string; name: string; description?: string; _meta?: Record<string, unknown> }[];
      }[]
    | null;
  modes: {
    currentModeId?: string;
    availableModes?: { id: string; name: string }[];
  } | null;
  /** 后端还没拿到真实列表时给的占位；拿到之前不要当作已加载缓存住。 */
  pending?: boolean;
  /** 服务端 /v2/provider 明确指定的简易模式场景模型（简易模式开启时自动同步）。 */
  serverSceneModels?: {
    lightweight: string;
    coding: string;
    computer: string;
  } | null;
}

export interface PermissionOption {
  optionId: string;
  name: string;
  kind: string;
}

export interface QuestionInfo {
  header: string;
  question: string;
  options: Array<{ label: string; description: string }>;
  multiple?: boolean;
  custom?: boolean;
}

export interface PermissionRequest {
  threadId: string;
  agentKind?: AgentKind;
  requestKey: string;
  toolCall: {
    title?: string;
    kind?: string;
    rawInput?: unknown;
    content?: ToolContent[];
    [k: string]: unknown;
  } | null;
  options: PermissionOption[];
  questions?: QuestionInfo[];
}

export type SessionShortcutAction =
  | "selectProject"
  | "selectModel"
  | "newSession"
  /** 优先未读；无未读时循环打开进行中的会话；无 target。 */
  | "openUnread"
  | "insertText";

/** 会话快捷键：一键切到指定项目或模型、快速新会话、插入文本。 */
export interface SessionShortcut {
  id: string;
  /** 规范化按键，如 Ctrl+1 / Alt+P。 */
  keys: string;
  action: SessionShortcutAction;
  /** 本地项目路径、agentKind:model，或 insertText 的插入内容；newSession / openUnread 可为空。 */
  target: string;
}

/** 从当前会话进入新会话页时暂存的目录/模型，供 HomeView 继承。 */
export interface PendingNewSessionSeed {
  cwd: string;
  agentKind: AgentKind;
  model: string;
  mode: string;
  reasoningEffort: string;
  /** 源会话在临时目录里：新会话另建一个临时目录，不继承源目录。 */
  freshScratch: boolean;
  /** 快捷键触发时，聊天记录中选中的引用文本。 */
  quote: string;
}

export interface Settings {
  devinPath?: string;
  workbuddyPath?: string;
  /** PowerShell 输出按 UTF-8 捕获，避免 GBK 与 UTF-8 解码错配乱码；默认开启。 */
  powershellUtf8Enabled: boolean;
  /** 是否允许 Lyra 自动切换当前项目和工具工作目录；默认开启。 */
  autoChangeProjectEnabled: boolean;
  /** ponytail 极简模式：system prompt 注入最小完整实现规则；默认开启。 */
  ponytailEnabled: boolean;
  /** ponytail 强度；旧配置缺省为 full。 */
  ponytailLevel: "lite" | "full" | "ultra";
  /** Lyra 循环内推理预算：默认关闭。 */
  effortGovernorEnabled: boolean;
  /** 代码上下文检索模式：无 / FastContext。 */
  contextRetrievalMode: "none" | "fast";
  /** Lyra 上下文压缩：模型主动压缩（acp，默认）/ 旧的自动摘要折叠。 */
  contextCompaction: "acp" | "legacy";
  /** 项目记忆：默认开启，下一轮生效；关闭不删除已保存的记忆。 */
  projectMemoryEnabled: boolean;
  defaultMode: string;
  /** 场景模型：轻量化 / 编码 / 剑来 */
  sceneModels: SceneModels;
  /** 打开文件用的编辑器命令（cursor / code / zed 等） */
  editor: string;
  /** 界面皮肤（ink-dark / ink-light，空 = 未设置） */
  theme: string;
  /** 简易模式（Nova Lite 默认开启）：登录服务端 Token 后自动使用服务端模型与临时项目，按时间展示会话。 */
  simpleMode: boolean;
  /** 会话历史展示方式（按项目 / 按时间） */
  historyDisplayMode: "project" | "time";
  /** 服务端中转地址（空 = 未登录/关闭） */
  relayServer: string;
  /** 服务端身份 token */
  relayToken: string;
  /** 归属的群组（可选） */
  relayGroups: string;
  /** 是否允许 server 端远程查看和控制本机会话 */
  remoteControlEnabled: boolean;
  /** 新建会话模型选择器中收藏的模型，键格式为 `<agentKind>:<modelId>` */
  modelFavorites: string[];
  /** 会话快捷键：按键一键切换项目或模型 */
  sessionShortcuts: SessionShortcut[];
  /** Lyra 后端开关（始终启用） */
  lyraEnabled: boolean;
  /** 是否自动清理长期未更新的会话 */
  sessionAutoCleanupEnabled: boolean;
  /** 自动清理会话的保留时长（小时） */
  sessionAutoCleanupHours: number;
  /** 命中这些关键字的模型才附带并行子 agent 工具 */
  subagentModelKeywords: string[];
  /** 无头浏览器开关：开启后 chrome 工具改用带本机登录态与 Nova 扩展的无头 Chrome。 */
  headlessBrowserEnabled: boolean;
  /** 用户自定义追加的环境变量（覆盖同名用户变量），注入 agent 进程。 */
  customEnvVars: Record<string, string>;
}

/** 侧栏无头浏览器面板的一帧：标签列表 + 当前标签画面。 */
export interface HeadlessBrowserView {
  enabled: boolean;
  running?: boolean;
  connected?: boolean;
  /** 启动失败或标签读取失败的原因（面板继续轮询）。 */
  error?: string | null;
  /** 本帧截图失败的原因。 */
  imageError?: string | null;
  /** 登录态同步告警（如真实 Chrome 未连扩展）。 */
  notice?: string | null;
  tabs?: { tag: string; title: string; url: string; active: boolean; loading: boolean }[];
  tabTag?: string | null;
  title?: string | null;
  url?: string | null;
  loading?: boolean | null;
  /** data:image/jpeg;base64 的一帧画面。 */
  image?: string | null;
}

export interface AgentInstructionTarget {
  agentKind: AgentKind;
  label: string;
  path: string;
  status: "inactive" | "pending" | "merged" | "managed" | "conflict" | "error";
  detail: string;
  enabled: boolean;
}

export interface GlobalAgentInstructions {
  content: string;
  path: string;
  targets: AgentInstructionTarget[];
  triggers: PromptTrigger[];
}

/** 提示词触发器：满足 when 时由 Agent 读取 prompt 正文（渐进披露） */
export interface PromptTrigger {
  when: string;
  prompt: string;
}

/** 集中管理的 skill（~/.nova-lite/skills） */
export interface SkillInfo {
  name: string;
  description: string;
  path: string;
}

/** 中转站连接状态 */
export interface RelayStatus {
  enabled: boolean;
  connected: boolean;
}

/** 撤销一个文件的改动（回滚到本轮编辑前） */
export interface RevertChange {
  path: string;
  /** null 表示文件原本不存在，撤销 = 删除 */
  oldText: string | null;
  /** 期望的当前内容，用于冲突检测 */
  newText: string;
}

export interface RevertResult {
  reverted: string[];
  conflicts: string[];
  errors: string[];
}

export interface Status {
  connected: boolean;
  agent: { name?: string; title?: string; version?: string } | null;
}

/** 轮次进行中的实时累计用量（未落库；Turn 落定后由 TurnItem 接管展示） */
export interface LiveUsage extends RequestPricing {
  totalTokens?: number | null;
  inputTokens?: number | null;
  /** 最后一次模型请求实际携带的上下文；不同于当前轮次累计输入。 */
  contextTokens?: number | null;
  outputTokens?: number | null;
  /** 当前模型请求的服务端真实输出速率；仅在 usage 上报时更新。 */
  outputTokensPerSec?: number | null;
  cacheReadTokens?: number | null;
  cacheWriteTokens?: number | null;
}

/** 设置页「用量统计」的一组累计值；input 只算未命中缓存的新增输入，缓存另计。 */
export interface UsageBucket {
  turns: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  total: number;
  memory: number;
  memoryCacheRead: number;
  memoryPrefixTokens: number;
  memoryPrefixCacheRead: number;
  costUsd: number;
  unpricedTokens: number;
  unknownRequests: number;
}

/** 按天或按模型分组的用量，name 与 bucket 字段平铺在同一层。 */
export type UsageGroup = UsageBucket & { name: string };

/** 全部会话的 token 用量 */
export interface UsageStats {
  total: UsageBucket;
  days: UsageGroup[];
  models: UsageGroup[];
  legacyPricingPending: boolean;
}

export type UpdateOp =
  | { t: "upsert"; item: Item }
  | { t: "remove"; itemId: number }
  | { t: "delta"; itemId: number; text: string }
  | { t: "plan"; plan: PlanEntry[] }
  | { t: "proposed_plan"; text: string | null }
  | { t: "mode"; mode: string }
  | { t: "usage"; usage: LiveUsage };

export interface TurnEvent {
  threadId: string;
  running: boolean;
  stopReason?: string | null;
}

export type UpdateComponent = "exe" | "ui" | "ext";

/** 更新检查结果（对齐后端 updater.rs UpdateInfo） */
export interface UpdateInfo {
  current: string;
  currentVersion: string;
  currentSha?: string;
  latest?: string;
  buildId?: string;
  releaseTag?: string;
  releaseNotes?: string;
  publishedAt?: string;
  hasUpdate: boolean;
  /** true 时才展示角标与「立即更新 / 立即刷新更新」 */
  staged: boolean;
  /** 等于 downloadBytes，兼容原版字段 */
  size?: number;
  /** 本次增量实际需下载字节数 */
  downloadBytes?: number;
  /** 是否命中 exe 二进制差分补丁 */
  isDelta?: boolean;
  /** true = 仅 ui（或 ui+ext）变更，免重启热更新 */
  uiOnly?: boolean;
  changedComponents?: UpdateComponent[];
  downloadUrl?: string;
}

/** 增量下载暂存返回结果（download_staged_update） */
export interface DownloadStagedUpdateResult {
  ready: boolean;
  hasUpdate: boolean;
  version?: string;
  buildId?: string;
  downloadBytes?: number;
  isDelta?: boolean;
  uiOnly?: boolean;
  changedComponents?: UpdateComponent[];
}

/** 应用暂存更新返回结果（apply_staged_update） */
export interface ApplyStagedUpdateResult {
  applied: boolean;
  restarting: boolean;
  uiOnly: boolean;
  version?: string;
  buildId?: string;
}

/** 更新下载/安装进度（update:progress 事件） */
export interface UpdateProgress {
  phase: "downloading" | "patching" | "extracting" | "staged" | "applying" | "restarting";
  downloaded: number;
  total: number;
  version?: string;
  buildId?: string;
  isDelta?: boolean;
  uiOnly?: boolean;
}
