import { onSettled } from "solid-js";
import { ALL_AGENT_KINDS, state } from "./store";
import type { AgentKind, SessionShortcut, SessionShortcutAction } from "./types";

const MODIFIER_KEYS = new Set(["Control", "Shift", "Alt", "Meta", "OS"]);

/** 暂停页面内快捷键（弹窗打开或快捷键录制时）。 */
let shortcutCaptureActive = false;
let shortcutRecordingActive = false;

export function setShortcutCaptureActive(active: boolean) {
  shortcutCaptureActive = active;
}

export function setShortcutRecordingActive(active: boolean) {
  shortcutRecordingActive = active;
}

export function newSessionShortcutId(): string {
  return typeof globalThis.crypto?.randomUUID === "function"
    ? globalThis.crypto.randomUUID()
    : `sc-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export function withDefaultSessionShortcuts(
  shortcuts: SessionShortcut[],
): SessionShortcut[] {
  return [...shortcuts];
}

export function encodeModelTarget(agentKind: AgentKind, model: string): string {
  return `${agentKind}:${encodeURIComponent(model)}`;
}

export function parseModelTarget(
  target: string,
): { agentKind: AgentKind; model: string } | null {
  const i = target.indexOf(":");
  if (i <= 0) return null;
  const agentKind = target.slice(0, i) as AgentKind;
  if (!ALL_AGENT_KINDS.includes(agentKind)) return null;
  const raw = target.slice(i + 1);
  if (!raw) return null;
  try {
    return { agentKind, model: decodeURIComponent(raw) };
  } catch {
    return { agentKind, model: raw };
  }
}

/** 将 KeyboardEvent 规范为 Ctrl+Alt+Shift+Meta+Key；仅修饰键时返回 null。 */
export function formatShortcutKeys(event: KeyboardEvent): string | null {
  if (event.isComposing) return null;
  if (MODIFIER_KEYS.has(event.key)) return null;
  const parts: string[] = [];
  if (event.ctrlKey) parts.push("Ctrl");
  if (event.altKey) parts.push("Alt");
  if (event.shiftKey) parts.push("Shift");
  if (event.metaKey) parts.push("Meta");
  let label = event.key;
  if (label === " ") label = "Space";
  else if (label.length === 1) label = label.toUpperCase();
  parts.push(label);
  return parts.join("+");
}

export function shortcutHasModifier(keys: string): boolean {
  return /(?:^|\+)(Ctrl|Alt|Meta)(?:\+|$)/i.test(keys);
}

function normalizeShortcutKeys(keys: string): string {
  return keys.trim().toLowerCase();
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
}

export function findSessionShortcut(
  event: KeyboardEvent,
  shortcuts: SessionShortcut[],
): SessionShortcut | null {
  const formatted = formatShortcutKeys(event);
  if (!formatted) return null;
  const needle = normalizeShortcutKeys(formatted);
  return shortcuts.find((item) => normalizeShortcutKeys(item.keys) === needle) ?? null;
}

/** 在组件 setup 阶段调用：挂全局 capture keydown，按 allowedActions 执行回调。 */
export function mountSessionShortcuts(options: {
  allowedActions: readonly SessionShortcutAction[];
  onSelectProject?: (path: string) => void;
  onSelectModel?: (agentKind: AgentKind, model: string) => void;
  onNewSession?: () => void;
  /** 循环打开有未读轮次的会话。 */
  onOpenUnread?: () => void;
  /**
   * 返回 true 表示已插入到当前会话输入框。
   * mayFocus=true 表示允许先聚焦输入框再插入；
   * false 表示仅在输入框已聚焦时处理。
   */
  onInsertText?: (text: string, mayFocus: boolean) => boolean;
}): void {
  const allowed = new Set(options.allowedActions);
  const onKeyDown = (event: KeyboardEvent) => {
    if (shortcutCaptureActive || shortcutRecordingActive || event.defaultPrevented || event.isComposing || event.repeat) {
      return;
    }
    const shortcuts = state.settings?.sessionShortcuts ?? [];
    if (shortcuts.length === 0) return;
    const hit = findSessionShortcut(event, shortcuts);
    if (!hit?.keys) return;
    if (!allowed.has(hit.action)) return;
    if (
      hit.action !== "newSession" &&
      hit.action !== "openUnread" &&
      !hit.target
    ) {
      return;
    }
    if (
      hit.action !== "insertText" &&
      isEditableTarget(event.target) &&
      !shortcutHasModifier(hit.keys)
    ) {
      return;
    }

    if (hit.action === "insertText") {
      const mayFocus = !(isEditableTarget(event.target) && !shortcutHasModifier(hit.keys));
      const handled = options.onInsertText?.(hit.target, mayFocus) ?? false;
      if (!handled) return;
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (hit.action === "newSession") {
      event.preventDefault();
      event.stopPropagation();
      options.onNewSession?.();
      return;
    }
    if (hit.action === "openUnread") {
      event.preventDefault();
      event.stopPropagation();
      options.onOpenUnread?.();
      return;
    }
    if (hit.action === "selectProject") {
      event.preventDefault();
      event.stopPropagation();
      options.onSelectProject?.(hit.target);
      return;
    }
    if (hit.action === "selectModel") {
      const parsed = parseModelTarget(hit.target);
      if (!parsed) return;
      event.preventDefault();
      event.stopPropagation();
      options.onSelectModel?.(parsed.agentKind, parsed.model);
    }
  };

  onSettled(() => {
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  });
}
