import { confirm, message } from "@tauri-apps/plugin-dialog";
import {
  createEffect,
  createMemo,
  createSignal,
  Errored,
  flush,
  For,
  lazy,
  onCleanup,
  onSettled,
  Show,
  Loading,
  untrack,
} from "solid-js";
import { Portal } from "@solidjs/web";
import { TitleBarPortal } from "./TitleBar";
import { api } from "../ipc";
import { workspaceLayout, setWorkspaceLayout } from "../workspaceLayout";
import {
  chatScrollToBottomSignal,
  deleteThread,
  ensureHistoryItems,
  isSubagentThread,
  markThreadSwitchPointerDown,
  openThread,
  pickThreadModel,
  refreshThreads,
  searchReveal,
  sendPrompt,
  setSearchReveal,
  setState,
  state,
} from "../store";
import { mountSessionShortcuts, setShortcutCaptureActive } from "../sessionShortcuts";
import { resolveUserScrollStick } from "../scrollStick";
import type { Item, ThreadMeta } from "../types";
import { agentLabel } from "../utils";
import { HtmlTranscript, type HtmlTranscriptHandle } from "./HtmlTranscript";
import { Composer } from "./Composer";
import { IconChevron, IconCopy, IconPanelRight, IconStar } from "./icons";
import { PermissionCard } from "./PermissionCard";
import { PlanActionCard } from "./PlanActionCard";
import { TypewriterText } from "./TypewriterText";
import { fmtTokens, groupItems } from "./TurnGroup";
import { interruptedTurn } from "../turnResume";

function fmtSessionCost(n: number, incomplete = false): string {
  const prefix = incomplete ? "≥$" : "$";
  if (!(n > 0)) return `${prefix}0.00`;
  return `${prefix}${n.toFixed(n < 0.0001 ? 6 : n < 1 ? 4 : 2)}`;
}

const WorkspacePanel = lazy(() => import("./WorkspacePanel"));

export function ChatView() {
  const isSubagent = () => isSubagentThread();
  const workspaceOpen = () => workspaceLayout.open;
  const setWorkspaceOpen = (open: boolean) => setWorkspaceLayout({ open });
  const [workspaceRequest, setWorkspaceRequest] = createSignal<{ path: string; line?: number } | null>(null);
  createEffect(() => state.currentId, () => {
    setWorkspaceRequest(null);
  });
  const previewFile = (event: Event) => {
    if (isSubagent()) return;
    const detail = (event as CustomEvent<string | { path: string; line?: number }>).detail;
    const target = typeof detail === "string" ? { path: detail } : detail;
    if (!target || typeof target.path !== "string" || !state.currentId) return;
    setWorkspaceRequest(target);
    setWorkspaceLayout({ open: true, mode: "files" });
  };
  onSettled(() => window.addEventListener("nova:preview-file", previewFile));
  onCleanup(() => window.removeEventListener("nova:preview-file", previewFile));

  let transcriptRef: HtmlTranscriptHandle | undefined;
  const [transcriptReady, setTranscriptReady] = createSignal(false);
  const [stickToBottom, setStickToBottom] = createSignal(true);

  mountSessionShortcuts({
    allowedActions: ["selectModel"],
    onSelectModel: (agentKind, model) => {
      if (state.settings?.simpleMode) return;
      void pickThreadModel(agentKind, model);
    },
  });
  let scrollQueued = false;
  let lastScrollTop = 0;

  const permissions = createMemo(() => state.permissions.filter((p) => p.threadId === state.currentId));

  const displayedItems = () => state.items as Item[];
  const groups = createMemo<ReturnType<typeof groupItems>>((prev = []) => groupItems(displayedItems(), prev));
  const isRunning = () => !!(state.currentId && state.running[state.currentId]);
  const interrupted = createMemo(
    () => !state.loadingThread && !isRunning() && interruptedTurn(displayedItems()),
  );

  const isAtBottom = () => transcriptRef?.isAtBottom() ?? true;
  const cancelBottomFollow = () => setStickToBottom(false);
  const pinBottom = () => {
    if (!stickToBottom()) return;
    transcriptRef?.scrollToBottom();
    lastScrollTop = transcriptRef?.scrollTop() ?? 0;
  };

  const scheduleBottomPin = () => {
    if (scrollQueued) return;
    scrollQueued = true;
    queueMicrotask(() => {
      scrollQueued = false;
      pinBottom();
    });
  };

  const enableBottomFollow = () => {
    setStickToBottom(true);
    scheduleBottomPin();
  };

  const tokenStats = createMemo(() => {
    let total = 0;
    let read = 0;
    let output = 0;
    let cacheRead = 0;
    let cacheWrite = 0;
    let costUsd: number | null = null;
    let incomplete = false;
    for (const it of displayedItems()) {
      if (it.type !== "turn") continue;
      total += it.totalTokens ?? 0;
      const cr = it.cacheReadTokens ?? 0;
      const cw = it.cacheWriteTokens ?? 0;
      read += Math.max(0, (it.inputTokens ?? 0) - cr - cw);
      output += it.outputTokens ?? 0;
      cacheRead += cr;
      cacheWrite += cw;
      if (typeof it.costUsd === "number" && Number.isFinite(it.costUsd)) costUsd = (costUsd ?? 0) + it.costUsd;
      incomplete ||= !!(it.unpricedTokens || it.unknownRequests);
    }
    return { total, read, output, cacheRead, cacheWrite, costUsd, incomplete };
  });

  const liveUsage = () => state.liveUsage;
  const totalTokens = createMemo(() => {
    const total = tokenStats().total + (liveUsage()?.totalTokens ?? 0);
    return Number.isFinite(total) ? Math.max(0, Math.round(total)) : 0;
  });
  const totalTokensTitle = () => {
    const s = tokenStats();
    const parts = [`读取 ${fmtTokens(s.read)}`, `写入 ${fmtTokens(s.output)}`];
    if (s.cacheRead > 0) parts.push(`缓存读取 ${fmtTokens(s.cacheRead)}`);
    if (s.cacheWrite > 0) parts.push(`缓存写入 ${fmtTokens(s.cacheWrite)}`);
    const live = liveUsage();
    if (live?.totalTokens) parts.push(`本轮进行中 ${fmtTokens(live.totalTokens)}`);
    return `本会话累计 token 用量\n${parts.join(" / ")} tokens`;
  };

  const legacyPartsKey = createMemo(() => {
    const parts = displayedItems().flatMap((it) => {
      if (it.type !== "turn" || it.costUsd != null) return [];
      const cacheRead = Math.max(0, Math.round(it.cacheReadTokens ?? 0));
      const cacheWrite = Math.max(0, Math.round(it.cacheWriteTokens ?? 0));
      const input = Math.max(0, Math.round(it.inputTokens ?? 0) - cacheRead - cacheWrite);
      const output = Math.max(0, Math.round(it.outputTokens ?? 0));
      return input + output + cacheRead + cacheWrite > 0 ? [{ input, output, cacheRead, cacheWrite }] : [];
    });
    return parts.length ? JSON.stringify({ threadId: state.currentId, model: state.model, parts }) : "";
  });
  const [legacyPrice, setLegacyPrice] = createSignal<{ key: string; cost: number }>();
  createEffect(legacyPartsKey, (key) => {
    if (!key) return;
    const { model, parts } = JSON.parse(key) as { model: string; parts: Parameters<typeof api.priceSession>[1] };
    if (!model) return;
    let cancelled = false;
    let attempts = 0;
    let timer: number | undefined;
    const run = () =>
      void api
        .priceSession(model, parts)
        .then((cost) => {
          if (cancelled) return;
          if (typeof cost === "number" && Number.isFinite(cost)) {
            setLegacyPrice({ key, cost });
            return;
          }
          if (++attempts < 5) timer = window.setTimeout(run, 5000);
        })
        .catch(() => {});
    run();
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  });

  const sessionEstimate = createMemo(() => {
    const history = tokenStats();
    const live = liveUsage();
    const key = legacyPartsKey();
    const legacy = legacyPrice();
    const oldCost = legacy?.key === key ? legacy.cost : null;
    if (!key && history.costUsd == null && live?.costUsd == null) return null;
    const incomplete =
      history.incomplete || !!(live?.unpricedTokens || live?.unknownRequests) || (!!key && oldCost == null);
    return { usd: (oldCost ?? 0) + (history.costUsd ?? 0) + (live?.costUsd ?? 0), incomplete, oldCost };
  });
  const sessionCost = createMemo(() => {
    const estimate = sessionEstimate();
    return estimate && fmtSessionCost(estimate.usd, estimate.incomplete);
  });

  const usageAmounts = () => ({ tokens: totalTokens(), usd: sessionEstimate()?.usd ?? null });
  const [usageRoll, setUsageRoll] = createSignal<ReturnType<typeof usageAmounts> | null>(null);
  const reduceUsageMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
  let usageBadge: HTMLSpanElement | undefined;
  let usageHop: Animation | undefined;
  let usageFrame: number | undefined;
  const stopUsageRoll = () => {
    if (usageFrame !== undefined) cancelAnimationFrame(usageFrame);
    usageFrame = undefined;
    usageHop?.cancel();
    usageHop = undefined;
  };
  createEffect(
    () => ({
      thread: state.loadingThread ? null : state.currentId,
      legacy: sessionEstimate()?.oldCost ?? null,
      amounts: usageAmounts(),
    }),
    (next, prev) => {
      const { tokens, usd } = next.amounts;
      const sameView = prev && next.thread !== null && prev.thread === next.thread && prev.legacy === next.legacy;
      const dollars = (usd ?? 0) - (prev?.amounts.usd ?? 0);
      const costChanged = Math.abs(dollars) >= 1e-9;
      if (
        sameView &&
        tokens === prev.amounts.tokens &&
        !costChanged &&
        (usd === null) === (prev.amounts.usd === null)
      ) {
        return;
      }
      stopUsageRoll();
      if (
        !sameView ||
        reduceUsageMotion.matches ||
        tokens < prev.amounts.tokens ||
        dollars <= -1e-9 ||
        (tokens === prev.amounts.tokens && !costChanged)
      ) {
        setUsageRoll(null);
        return;
      }
      const from = untrack(usageRoll) ?? prev.amounts;
      const fromUsd = from.usd ?? 0;
      setUsageRoll({ tokens: from.tokens, usd: usd === null ? null : fromUsd });
      const duration = 460;
      const start = performance.now();
      usageHop = usageBadge?.animate(
        [
          { transform: "none" },
          {
            transform: "translateY(-3px) scale(1.05)",
            offset: 0.24,
            color: "color-mix(in srgb, var(--amber) 75%, var(--text))",
            textShadow: "0 0 8px color-mix(in srgb, var(--amber) 50%, transparent)",
          },
          { transform: "translateY(1px)", offset: 0.59 },
          { transform: "none" },
        ],
        { duration, easing: "ease-out" },
      );
      const step = (now: number) => {
        const progress = Math.max(0, (now - start) / duration);
        if (progress >= 1 || reduceUsageMotion.matches) {
          if (reduceUsageMotion.matches) usageHop?.cancel();
          usageFrame = undefined;
          setUsageRoll(null);
          return;
        }
        const eased = 1 - (1 - progress) ** 3;
        setUsageRoll({
          tokens: Math.round(from.tokens + (tokens - from.tokens) * eased),
          usd: usd === null ? null : fromUsd + (usd - fromUsd) * eased,
        });
        usageFrame = requestAnimationFrame(step);
      };
      usageFrame = requestAnimationFrame(step);
    },
  );
  const shownSessionCost = () => {
    const estimate = sessionEstimate();
    return estimate ? ` · ${fmtSessionCost(usageRoll()?.usd ?? estimate.usd, estimate.incomplete)}` : "";
  };
  onCleanup(stopUsageRoll);

  createEffect(() => {
    const len = state.items.length;
    const last = state.items[len - 1];
    if (last && "text" in last) void (last as { text: string }).text.length;
    void permissions().length;
  }, scheduleBottomPin);

  onSettled(() => {
    const scrollUpKeys = new Set(["ArrowUp", "PageUp", "Home"]);
    const scrollDownKeys = new Set(["ArrowDown", "PageDown", "End"]);
    const handleScrollKey = (event: KeyboardEvent) => {
      const scrollsUp = scrollUpKeys.has(event.key) || (event.key === " " && event.shiftKey);
      const scrollsDown = scrollDownKeys.has(event.key) || (event.key === " " && !event.shiftKey);
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (!scrollsUp && !scrollsDown) return;
      if (event.target instanceof Element && event.target.closest(".chat-actions")) return;
      if (transcriptRef?.hasFocusedInput()) return;
      event.preventDefault();
      transcriptRef?.scrollBy(scrollsDown ? 100 : -100);
      if (scrollsDown && isAtBottom() && !stickToBottom()) enableBottomFollow();
      else if (!isAtBottom()) cancelBottomFollow();
    };
    window.addEventListener("keydown", handleScrollKey, true);
    return () => window.removeEventListener("keydown", handleScrollKey, true);
  });

  createEffect(
    () => state.currentId,
    (id, prevId) => {
      if (id !== prevId) {
        enableBottomFollow();
      }
    },
  );

  createEffect(
    () => {
      const hit = searchReveal();
      return hit && transcriptReady() && hit.threadId === state.currentId && !state.loadingThread ? hit : null;
    },
    (hit) => {
      if (!hit) return;
      setSearchReveal(null);
      cancelBottomFollow();
      const transcript = transcriptRef;
      queueMicrotask(() => {
        if (transcript === transcriptRef && state.currentId === hit.threadId && !state.loadingThread) {
          transcript?.revealMatch(hit.itemId, hit.query);
        }
      });
    },
  );

  createEffect(chatScrollToBottomSignal, (tick) => {
    if (tick === 0) return;
    enableBottomFollow();
  });

  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal("");

  const currentMeta = createMemo(() => state.threads.find((t) => t.id === state.currentId));

  const stageIndex = createMemo(() => {
    const byId = new Map(state.threads.map((thread) => [thread.id, thread]));
    const children = new Map<string, ThreadMeta[]>();
    for (const thread of state.threads) {
      if (!thread.parentThreadId) continue;
      const siblings = children.get(thread.parentThreadId) ?? [];
      siblings.push(thread);
      children.set(thread.parentThreadId, siblings);
    }
    return { byId, children };
  });
  const stageRootId = createMemo(() => {
    const { byId } = stageIndex();
    let root = byId.get(state.currentId ?? "");
    if (!root) return null;
    const seen = new Set<string>([root.id]);
    while (root.parentThreadId) {
      const parent = byId.get(root.parentThreadId);
      if (!parent || seen.has(parent.id)) break;
      root = parent;
      seen.add(root.id);
    }
    return root.id;
  });
  const stageThreads = createMemo(() => {
    const { byId, children } = stageIndex();
    const root = byId.get(stageRootId() ?? "");
    if (!root) return [];
    const chain = [root];
    const seen = new Set<string>([root.id]);
    for (let i = 0; i < chain.length; i++) {
      for (const child of children.get(chain[i].id) ?? []) {
        if (seen.has(child.id)) continue;
        seen.add(child.id);
        chain.push(child);
      }
    }
    return chain.sort((a, b) => a.createdAt - b.createdAt);
  });
  const isStageTitle = (title: string) => /^\[Fire\]/.test(title);
  const showStageRail = () => {
    const threads = stageThreads();
    return threads.length > 1 || threads.some((thread) => thread.subagent || isStageTitle(thread.title));
  };
  const stageName = (thread: (typeof state.threads)[number]) => {
    if (thread.subagent) return thread.title.replace(/^\[(?:Agent|分身)\]\s*/, "").trim() || "分身";
    const fireJudge = thread.title.match(/^\[Fire\]\s*判断\s+(\d+)/);
    if (fireJudge) return `判断 ${fireJudge[1]}`;
    const fireStage = thread.title.match(/^\[Fire\]\s*阶段\s+(\d+)/);
    if (fireStage) return `阶段 ${fireStage[1]}`;
    if (/^\[Fire\]/.test(thread.title)) return "目标";
    if (thread.stageSourceThreadId) return thread.title.replace(/^\[Stage\]\s*/, "").trim() || "Stage";
    if (!thread.parentThreadId && stageThreads().some((t) => isStageTitle(t.title))) return "目标";
    return thread.title || "会话";
  };
  const stageUnread = (thread: (typeof state.threads)[number]) =>
    thread.id === state.currentId ? 0 : (state.unreadTurns[thread.id] ?? 0);

  const [pendingStageId, setPendingStageId] = createSignal<string | null>(null);
  const jumpToStage = async (threadId: string) => {
    if (threadId === state.currentId) return;
    setPendingStageId(threadId);
    await new Promise<void>((resolve) => requestAnimationFrame(() => setTimeout(resolve, 0)));
    try {
      await openThread(threadId);
    } finally {
      setPendingStageId(null);
    }
  };
  const [stageContextMenu, setStageContextMenu] = createSignal<{ x: number; y: number; thread: ThreadMeta } | null>(
    null,
  );
  const deleteStageEvent = async (thread: ThreadMeta) => {
    setStageContextMenu(null);
    if (thread.subagent) return;
    const descendants = new Set([thread.id]);
    let changed = true;
    while (changed) {
      changed = false;
      for (const candidate of stageThreads()) {
        if (candidate.parentThreadId && descendants.has(candidate.parentThreadId) && !descendants.has(candidate.id)) {
          descendants.add(candidate.id);
          changed = true;
        }
      }
    }
    const followingCount = descendants.size - 1;
    const ok = await confirm(
      `删除事件「${stageName(thread)}」？聊天记录将一并删除。${followingCount > 0 ? `\n\n其后的 ${followingCount} 个事件也会一起删除。` : ""}`,
      { title: "删除事件", kind: "warning" },
    );
    if (!ok) return;
    try {
      await deleteThread(thread.id);
    } catch (error) {
      await message(String(error), { kind: "error" });
    }
  };

  const [starUpdating, setStarUpdating] = createSignal(false);
  const canStar = () => {
    const meta = currentMeta();
    return !!meta && !meta.subagent;
  };
  const toggleStar = async () => {
    const meta = currentMeta();
    if (!meta || starUpdating()) return;
    const starred = !meta.starred;
    setStarUpdating(true);
    setState((s) => {
      const thread = s.threads.find((thread) => thread.id === meta.id);
      if (thread) thread.starred = starred;
    });
    try {
      await api.setThreadStarred(meta.id, starred);
    } catch (error) {
      setState((s) => {
        const thread = s.threads.find((thread) => thread.id === meta.id);
        if (thread) thread.starred = !starred;
      });
      void message(String(error), { kind: "error" });
    } finally {
      setStarUpdating(false);
    }
  };

  const [forkSourceId, setForkSourceId] = createSignal<string | null>(null);
  const [forkTitle, setForkTitle] = createSignal("");
  const [forkBusy, setForkBusy] = createSignal(false);
  const [forkError, setForkError] = createSignal("");
  const [forkedId, setForkedId] = createSignal<string | null>(null);
  const startFork = () => {
    const meta = currentMeta();
    if (!meta || forkSourceId()) return;
    const root = stageIndex().byId.get(stageRootId() ?? "");
    setForkTitle(`${root?.title ?? meta.title} (fork)`);
    setForkError("");
    setForkedId(null);
    setForkSourceId(meta.id);
  };
  const closeFork = () => {
    if (!forkBusy()) setForkSourceId(null);
  };
  createEffect(forkSourceId, (id) => {
    if (!id) return;
    setShortcutCaptureActive(true);
    return () => setShortcutCaptureActive(false);
  });
  const submitFork = async () => {
    const sourceId = forkSourceId();
    const title = forkTitle().trim();
    if (!sourceId || !title || forkBusy()) return;
    flush(() => setForkBusy(true));
    setForkError("");
    try {
      let id = forkedId();
      if (!id) {
        const thread = await api.forkThread(sourceId, title);
        id = thread.id;
        setForkedId(id);
      }
      await refreshThreads();
      await openThread(id);
      setForkSourceId(null);
    } catch (error) {
      setForkError(`${forkedId() ? "副本已创建，刷新或打开失败：" : "Fork 失败："}${String(error)}`);
    } finally {
      setForkBusy(false);
    }
  };

  const mountForkDialog = () => {
    let dialog!: HTMLDialogElement;
    onSettled(() => {
      dialog.showModal();
      dialog.querySelector("input")?.select();
      return () => dialog.close();
    });
    return (element: HTMLDialogElement) => {
      dialog = element;
    };
  };

  const startRename = () => {
    if (isSubagent()) return;
    setDraft(state.title);
    setEditing(true);
  };

  const commitRename = async () => {
    setEditing(false);
    const id = state.currentId;
    const title = draft().trim();
    if (!id || isSubagent() || !title || title === state.title) return;
    await api.renameThread(id, title);
    setState((s) => {
      if (s.currentId === id) s.title = title;
    });
  };

  let actionMenu: HTMLDetailsElement | undefined;
  const closeActionMenu = (restoreFocus = false) => {
    if (!actionMenu?.open) return;
    actionMenu.open = false;
    if (restoreFocus) actionMenu.querySelector("summary")?.focus();
  };
  const chooseAction = (action: () => void) => {
    closeActionMenu(true);
    action();
  };
  createEffect(() => state.currentId, () => closeActionMenu());
  onSettled(() => {
    const closeOutside = (event: Event) => {
      if (actionMenu?.open && !event.composedPath().includes(actionMenu)) closeActionMenu();
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || !actionMenu?.open) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      closeActionMenu(true);
    };
    window.addEventListener("pointerdown", closeOutside, true);
    window.addEventListener("focusin", closeOutside);
    window.addEventListener("keydown", closeOnEscape, true);
    return () => {
      window.removeEventListener("pointerdown", closeOutside, true);
      window.removeEventListener("focusin", closeOutside);
      window.removeEventListener("keydown", closeOnEscape, true);
    };
  });

  return (
    <main class="chat">
      <TitleBarPortal>
        <header class="chat-head">
          <div class="chat-context">
            <Show
              when={editing()}
              fallback={
                <div
                  class="chat-title"
                  onDblClick={startRename}
                  title={isSubagent() ? "分身执行记录（只读）" : "双击重命名"}
                >
                  <TypewriterText
                    text={state.title}
                    title={state.title}
                    animate={!!state.currentId && state.titleTyping[state.currentId]}
                  />
                </div>
              }
            >
              <input
                class="chat-title-input"
                value={draft()}
                onInput={(e) => setDraft(e.currentTarget.value)}
                onBlur={() => void commitRename()}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void commitRename();
                  if (e.key === "Escape") setEditing(false);
                }}
                ref={(el) => queueMicrotask(() => el.focus())}
              />
            </Show>
            <Show when={canStar()}>
              <button
                type="button"
                class={["chat-star", { starred: !!currentMeta()?.starred }]}
                title={currentMeta()?.starred ? "取消星标" : "加星标并在项目内置顶"}
                aria-pressed={!!currentMeta()?.starred ? "true" : "false"}
                onClick={() => void toggleStar()}
              >
                <IconStar size={15} filled={!!currentMeta()?.starred} />
              </button>
            </Show>
            <Show when={!state.settings?.simpleMode && currentMeta()?.autoScene && !currentMeta()?.employeeThread}>
              <span class="agent-badge auto-mode-badge" title="自动模式会话">
                自动模式
              </span>
            </Show>
            <Show when={!state.settings?.simpleMode}>
              <div class="chat-cwd" title={state.cwd}>
                {state.cwd}
              </div>
            </Show>
          </div>
          <div class="chat-actions">
            <span
              ref={(el) => {
                usageBadge = el;
              }}
              class={["chat-tokens", { "chat-tokens-empty": totalTokens() === 0 }]}
              title={sessionCost() == null ? totalTokensTitle() : `${totalTokensTitle()}\n模型估价 ${sessionCost()}`}
            >
              {fmtTokens(usageRoll()?.tokens ?? totalTokens())} tokens{shownSessionCost()}
            </span>
            <Show when={state.currentId && currentMeta()}>
              <details class="chat-action-menu" ref={(el) => { actionMenu = el; }}>
                <summary class="chat-action-btn" title="会话操作">
                  操作
                  <span class="chat-action-chevron" aria-hidden="true">
                    <IconChevron size={13} open />
                  </span>
                </summary>
                <div class="chat-action-list">
                  <button
                    type="button"
                    title="Fork：复制整条会话及全部 Stage，不影响原会话；使用同一工作目录，不复制文件"
                    aria-label="Fork 整条会话"
                    aria-haspopup="dialog"
                    onClick={() => chooseAction(startFork)}
                  >
                    <IconCopy size={14} />
                    <span>Fork</span>
                  </button>
                </div>
              </details>
            </Show>
            <Show when={!!state.currentId && !isSubagent()}>
              <button
                type="button"
                class="chat-action-btn chat-files-btn"
                title={workspaceOpen() ? "收起右侧栏" : "打开右侧栏（文件与产物）"}
                aria-label={workspaceOpen() ? "收起右侧栏" : "打开右侧栏"}
                aria-expanded={workspaceOpen() ? "true" : "false"}
                onClick={() => setWorkspaceOpen(!workspaceOpen())}
              >
                <IconPanelRight size={15} />
              </button>
            </Show>
          </div>
        </header>
      </TitleBarPortal>

      <Show when={forkSourceId()}>
        <Portal>
          <dialog
            class="modal-backdrop"
            aria-labelledby="fork-dialog-title"
            aria-describedby="fork-dialog-description"
            aria-modal="true"
            style={{
              width: "100%",
              height: "100%",
              "max-width": "none",
              "max-height": "none",
              margin: "0",
              padding: "0",
              border: "0",
              color: "var(--text)",
            }}
            ref={mountForkDialog()}
            onCancel={(event) => {
              event.preventDefault();
              closeFork();
            }}
            onMouseDown={(event) => {
              if (event.target === event.currentTarget) closeFork();
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter" && event.isComposing) event.preventDefault();
            }}
          >
            <form
              class="modal"
              style={{ width: "460px", "max-width": "calc(100vw - 32px)" }}
              aria-busy={forkBusy() ? "true" : "false"}
              onSubmit={(event) => {
                event.preventDefault();
                void submitFork();
              }}
            >
              <div class="modal-head">
                <span id="fork-dialog-title">Fork 会话 · 命名副本</span>
              </div>
              <div class="modal-body">
                <p id="fork-dialog-description" class="field-hint">
                  复制整条会话及全部 Stage，新名称用于副本根会话；原会话和正在运行的任务不受影响。副本沿用同一工作目录，不复制文件，也不会自动启动任务。
                </p>
                <label class="field">
                  <span class="field-label">副本根会话名称</span>
                  <input
                    class="field-input"
                    autofocus
                    required
                    value={forkTitle()}
                    readonly={forkBusy() || !!forkedId()}
                    onInput={(event) => setForkTitle(event.currentTarget.value)}
                  />
                </label>
                <Show when={forkError()}>
                  <p role="alert" class="field-hint" style={{ color: "var(--red)" }}>
                    {forkError()}
                  </p>
                </Show>
              </div>
              <div class="modal-foot">
                <button type="button" class="btn" disabled={forkBusy()} onClick={closeFork}>
                  取消
                </button>
                <button type="submit" class="btn primary" disabled={forkBusy() || !forkTitle().trim()}>
                  {forkBusy() ? "处理中…" : forkedId() ? "重试打开副本" : "创建副本"}
                </button>
              </div>
            </form>
          </dialog>
        </Portal>
      </Show>

      <div class="chat-shell">
        <div class="chat-primary">
          <div class="chat-body">
            <HtmlTranscript
              ref={(handle) => {
                transcriptRef = handle;
                setTranscriptReady(true);
                scheduleBottomPin();
              }}
              threadId={state.currentId}
              groups={groups()}
              loadItems={ensureHistoryItems}
              permissions={permissions()}
              running={isRunning()}
              readOnly={isSubagent()}
              loading={state.loadingThread}
              preview={false}
              onReturnToCurrent={enableBottomFollow}
              onScroll={(top, max, user) => {
                if (user) {
                  setStickToBottom(resolveUserScrollStick(lastScrollTop, top, max));
                }
                lastScrollTop = top;
              }}
              onBrowseDetail={cancelBottomFollow}
              emptyHint={
                isSubagent()
                  ? "分身执行记录 · 由主会话调度"
                  : `在下方输入任务，${agentLabel(state.agentKind)} 将开始工作。`
              }
            />
          </div>

          <footer class="chat-foot">
            <Show
              when={!isSubagent()}
              fallback={
                <div class="checkpoint-preview-banner">
                  <span role="status">分身执行记录 · 由主会话调度{isRunning() ? " · 执行中" : ""}</span>
                  <Show when={currentMeta()?.parentThreadId}>
                    {(parentId) => (
                      <button type="button" class="btn secondary small" onClick={() => void openThread(parentId())}>
                        回主会话
                      </button>
                    )}
                  </Show>
                </div>
              }
            >
              <Show when={interrupted()}>
                <div style={{ display: "flex", "justify-content": "center", "margin-bottom": "8px" }}>
                  <button
                    type="button"
                    class="checkpoint-preview-banner"
                    title="接着上一轮继续（等同发送一条「继续」）"
                    onClick={() => void sendPrompt("继续")}
                  >
                    继续上一次任务
                  </button>
                </div>
              </Show>
              <Show when={permissions().length}>
                <div style={{ "max-height": "35vh", overflow: "auto" }}>
                  <For each={permissions()}>{(req) => <PermissionCard req={req} />}</For>
                </div>
              </Show>
              <PlanActionCard />
              <Composer />
            </Show>
          </footer>
        </div>

        <Show when={showStageRail()}>
          <aside class="stage-rail" aria-label="会话阶段导航">
            <div class="stage-rail-count">
              {stageThreads().length} {stageThreads().some((t) => isStageTitle(t.title)) ? "个节点" : "个事件"}
            </div>
            <For each={stageThreads()}>
              {(thread, index) => (
                <button
                  type="button"
                  class={[
                    "stage-rail-item",
                    {
                      active: thread.id === (pendingStageId() ?? state.currentId),
                      unread: stageUnread(thread) > 0,
                      subagent: thread.subagent,
                    },
                  ]}
                  title={thread.title}
                  onPointerDown={() => markThreadSwitchPointerDown()}
                  onClick={() => {
                    setStageContextMenu(null);
                    void jumpToStage(thread.id);
                  }}
                  onContextMenu={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    if (!isSubagent() && !thread.subagent) {
                      setStageContextMenu({ x: event.clientX, y: event.clientY, thread });
                    }
                  }}
                >
                  <span>{stageName(thread)}</span>
                  <small>
                    {thread.subagent ? `分身 · 并行${state.running[thread.id] ? " · 执行中" : ""}` : index() + 1}
                  </small>
                  <Show when={stageUnread(thread) > 0}>
                    <span class="thread-unread-badge">{stageUnread(thread) > 9 ? "9+" : stageUnread(thread)}</span>
                  </Show>
                </button>
              )}
            </For>
          </aside>
        </Show>

        <Show when={!isSubagent() && workspaceOpen()}>
          <Show keyed when={state.currentId}>
            {(id) => (
              <Errored
                fallback={(error) => (
                  <aside class="workspace-panel" aria-label="文件面板">
                    <p role="alert">文件面板加载失败：{String(error())}</p>
                    <button onClick={() => setWorkspaceOpen(false)}>收起文件面板</button>
                  </aside>
                )}
              >
                <Loading fallback={<aside role="status">正在加载文件面板…</aside>}>
                  <WorkspacePanel
                    threadId={id}
                    request={workspaceRequest()}
                    onClose={() => setWorkspaceOpen(false)}
                  />
                </Loading>
              </Errored>
            )}
          </Show>
        </Show>

        <Portal>
          <Show when={!isSubagent() && stageContextMenu()} keyed>
            {(menu) => (
              <div class="repo-time-context-backdrop" onMouseDown={() => setStageContextMenu(null)}>
                <div
                  class="repo-time-context-menu"
                  style={{
                    left: `${Math.max(8, Math.min(menu.x, window.innerWidth - 210))}px`,
                    top: `${Math.max(8, Math.min(menu.y, window.innerHeight - 80))}px`,
                  }}
                  onMouseDown={(event) => event.stopPropagation()}
                >
                  <button onClick={() => void deleteStageEvent(menu.thread)}>删除事件</button>
                </div>
              </div>
            )}
          </Show>
        </Portal>
      </div>
    </main>
  );
}
