import { getVersion } from "@tauri-apps/api/app";
import { confirm } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { titlebarSide } from "./TitleBar";
import { api } from "../ipc";
import { chainGroupAnchor, latestFireStage } from "../threadDisplay";
import type { ThreadMeta } from "../types";
import {
  chainUnreadTurns,
  checkAndStageUpdate,
  deleteProjectThreads,
  deleteThread,
  markThreadSwitchPointerDown,
  openNewSession,
  openThread,
  runningTaskChains,
  setTheme,
  setUnreadTurns,
  setView,
  state,
} from "../store";
import {
  isSidebarCollapsed as collapsed,
  setSidebarCollapsed as setCollapsed,
  sidebarLayout,
  setSidebarLayout,
} from "../sidebarLayout";
import { SessionSearchModal } from "./SessionSearchModal";
import { isScratch, scratchParent } from "../utils";
import {
  IconBlueprint,
  IconBroadcast,
  IconChevron,
  IconChevronLeft,
  IconDownload,
  IconFolder,
  IconGear,
  IconLyra,
  IconNovaMark,
  IconPlus,
  IconSearch,
  IconStarlight,
  IconTerminal,
  IconTrash,
} from "./icons";
import { TypewriterText } from "./TypewriterText";

const COLLAPSED_THREAD_LIMIT = 5;

function basename(p: string) {
  return p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
}

function groupName(cwd: string): string {
  return isScratch(cwd) ? "临时会话" : basename(cwd);
}

function fmtTime(ts: number): string {
  const d = new Date(ts);
  const now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  if (sameDay) {
    return d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
  }
  return d.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

export function Sidebar(props: { onOpenSettings: () => void; onOpenUpdate: () => void }) {
  const [hovered, setHovered] = createSignal(false);
  let hoverTimer: number | undefined;
  const cancelHover = () => {
    window.clearTimeout(hoverTimer);
    hoverTimer = undefined;
  };
  const scheduleHover = () => {
    if (!collapsed() || hovered() || hoverTimer !== undefined) return;
    hoverTimer = window.setTimeout(() => {
      hoverTimer = undefined;
      setHovered(true);
    }, 180);
  };
  onCleanup(cancelHover);
  const [keyboardFocus, setKeyboardFocus] = createSignal(false);
  const sidebarOpen = () => !collapsed() || hovered() || keyboardFocus() || !!menu();
  const [version, setVersion] = createSignal("");
  const [versionButton, setVersionButton] = createSignal<HTMLButtonElement>();
  createEffect(versionButton, (button) => {
    const spacer = button?.closest(".brand")?.querySelector(".brand-spacer");
    if (!button || !spacer) return;
    const sync = () =>
      button.classList.toggle("is-inline", button.getBoundingClientRect().right <= spacer.getBoundingClientRect().right);
    const observer = new ResizeObserver(sync);
    observer.observe(spacer);
    observer.observe(button);
    sync();
    return () => observer.disconnect();
  });
  let updateCheckTimer: number | undefined;
  let updateCheckClick = 0;

  onSettled(() => {
    void getVersion().then(setVersion);
  });
  onCleanup(() => {
    updateCheckClick += 1;
    if (updateCheckTimer !== undefined) window.clearTimeout(updateCheckTimer);
  });

  const checkUpdateSilently = () => {
    const click = ++updateCheckClick;
    if (updateCheckTimer !== undefined) window.clearTimeout(updateCheckTimer);
    updateCheckTimer = window.setTimeout(() => {
      updateCheckTimer = undefined;
      if (click !== updateCheckClick) return;
      void checkAndStageUpdate().catch(() => {
        // 静默检查失败不打断当前操作
      });
    }, 300);
  };

  const openHome = () => openNewSession();

  const chainInfo = createMemo(() => runningTaskChains());
  const completedUnreadCount = createMemo(() => {
    const { active } = chainInfo();
    return state.threads.reduce(
      (sum, thread) =>
        sum +
        (!thread.experienceThread && !thread.employeeThread && !active.has(thread.id) && thread.id !== state.currentId
          ? (state.unreadTurns[thread.id] ?? 0)
          : 0),
      0,
    );
  });
  const railCount = () => chainInfo().rootCount + completedUnreadCount();

  const childrenById = createMemo(() => {
    const children = new Map<string, ThreadMeta[]>();
    for (const thread of state.threads) {
      if (!thread.parentThreadId) continue;
      const siblings = children.get(thread.parentThreadId) ?? [];
      siblings.push(thread);
      children.set(thread.parentThreadId, siblings);
    }
    return children;
  });
  const threadOf = (id: string) => state.threads.find((item) => item.id === id);

  const [searchOpen, setSearchOpen] = createSignal(false);
  const openHistoryThread = async (id: string) => {
    setView("home");
    if (state.unreadTurns[id] && chainUnreadTurns(threadOf(id)) > 1) {
      setUnreadTurns(id, Math.max((state.unreadTurns[id] ?? 1) - 1, 0));
    }
    await openThread(id);
  };

  const groupByCwd = (threads: typeof state.threads) => {
    const map = new Map<string, typeof state.threads>();
    const rawKey = (t: ThreadMeta) => (isScratch(t.cwd) ? scratchParent(t.cwd) : t.cwd);
    for (const t of threads) {
      const key = rawKey(chainGroupAnchor(threads, t))
        .replace(/^\\\\\?\\UNC\\/i, "\\\\")
        .replace(/^\\\\\?\\/, "");
      const list = map.get(key) ?? [];
      if (list.length === 0) map.set(key, list);
      list.push(t);
    }
    return [...map.entries()];
  };

  const currentGroups = createMemo(() => {
    return groupByCwd(state.threads.filter((t) => !t.experienceThread && !t.employeeThread));
  });

  type ThreadTreeRow = {
    thread: ThreadMeta;
    child: boolean;
    childCount: number;
    mergedChild?: ThreadMeta;
    chainUpdatedAt?: number;
  };

  const threadTreeRows = (threads: ThreadMeta[]): ThreadTreeRow[] => {
    const byId = new Map(threads.map((t) => [t.id, t]));
    const children = new Map<string, ThreadMeta[]>();
    for (const thread of threads) {
      if (!thread.parentThreadId || !byId.has(thread.parentThreadId)) continue;
      const list = children.get(thread.parentThreadId) ?? [];
      list.push(thread);
      children.set(thread.parentThreadId, list);
    }
    const descendants = (rootId: string) => {
      const result: ThreadMeta[] = [];
      const pending = [...(children.get(rootId) ?? [])];
      while (pending.length > 0) {
        const thread = pending.shift()!;
        result.push(thread);
        pending.push(...(children.get(thread.id) ?? []));
      }
      return result;
    };
    const rows = threads
      .filter((thread) => !thread.parentThreadId || !byId.has(thread.parentThreadId))
      .map((thread) => ({
        thread,
        child: false,
        childCount: 0,
        chainUpdatedAt: Math.max(thread.updatedAt, ...descendants(thread.id).map((item) => item.updatedAt)),
      }));
    rows.sort((a, b) => b.chainUpdatedAt - a.chainUpdatedAt);
    return rows;
  };

  const showHistoryByTime = () => !!state.settings?.simpleMode || state.settings?.historyDisplayMode === "time";
  const timeRows = createMemo(() => {
    const effectiveUpdatedAt = (row: ThreadTreeRow) =>
      row.chainUpdatedAt ?? Math.max(row.thread.updatedAt, row.mergedChild?.updatedAt ?? 0);
    return currentGroups()
      .flatMap(([cwd, threads]) => threadTreeRows(threads).map((row) => ({ ...row, cwd })))
      .sort((a, b) => effectiveUpdatedAt(b) - effectiveUpdatedAt(a));
  });

  const descendantCount = (id: string) => {
    let count = 0;
    const seen = new Set<string>([id]);
    let changed = true;
    while (changed) {
      changed = false;
      for (const t of state.threads) {
        if (t.parentThreadId && seen.has(t.parentThreadId) && !seen.has(t.id)) {
          seen.add(t.id);
          count += 1;
          changed = true;
        }
      }
    }
    return count;
  };

  const remove = async (id: string, title: string) => {
    const childCount = descendantCount(id);
    const ok = await confirm(
      `删除会话「${title}」？聊天记录将一并删除。${childCount > 0 ? `\n\n该任务下的 ${childCount} 个阶段会话也会一起删除。` : ""}`,
      { title: "删除会话", kind: "warning" },
    );
    if (ok) await deleteThread(id);
  };

  const [deletingGroup, setDeletingGroup] = createSignal<string | null>(null);
  const toggleProject = (cwd: string) => {
    const paths = sidebarLayout.collapsedProjects;
    setSidebarLayout({
      collapsedProjects: paths.includes(cwd) ? paths.filter((path) => path !== cwd) : [...paths, cwd],
    });
  };
  const [expandedGroups, setExpandedGroups] = createSignal<Set<string>>(new Set());
  const toggleGroup = (cwd: string) => {
    setExpandedGroups((current) => {
      const next = new Set(current);
      if (next.has(cwd)) next.delete(cwd);
      else next.add(cwd);
      return next;
    });
  };

  const removeGroup = async (cwd: string, threads: typeof state.threads) => {
    const deletable = threads.filter((t) => !state.running[t.id] && !t.starred);
    const ids = deletable.map((t) => t.id);
    if (ids.length === 0 || deletingGroup()) return;
    const starredCount = threads.filter((t) => t.starred).length;
    const runningCount = threads.filter((t) => !t.starred && state.running[t.id]).length;
    const name = groupName(cwd);
    const ok = await confirm(
      `删除「${name}」里的非星标会话？聊天记录将一并删除。${starredCount > 0 ? `${starredCount} 个星标会话会保留。` : ""}${runningCount > 0 ? "运行中的会话会保留。" : ""}`,
      { title: "批量删除会话", kind: "warning" },
    );
    if (!ok) return;
    setDeletingGroup(cwd);
    try {
      await deleteProjectThreads(ids);
    } finally {
      setDeletingGroup(null);
    }
  };

  const [menu, setMenu] = createSignal<{ x: number; y: number; path: string } | null>(null);
  const closeMenu = () => setMenu(null);
  const onDocDown = (e: MouseEvent) => {
    if (!(e.target as HTMLElement).closest(".ctx-menu")) closeMenu();
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape") closeMenu();
  };
  document.addEventListener("mousedown", onDocDown);
  document.addEventListener("keydown", onKey);
  onCleanup(() => {
    document.removeEventListener("mousedown", onDocDown);
    document.removeEventListener("keydown", onKey);
  });

  const ThreadRow = (rowProps: {
    thread: (typeof state.threads)[number];
    child?: boolean;
    childCount?: number;
    mergedChild?: ThreadMeta;
    historyProject?: string;
  }) => {
    const t = rowProps.thread;
    const activeThread = () => rowProps.mergedChild ?? t;
    const chainThreads = createMemo(() => {
      const children = childrenById();
      const ids = new Set<string>([t.id]);
      const chain = [t];
      for (let i = 0; i < chain.length; i++) {
        for (const child of children.get(chain[i].id) ?? []) {
          if (ids.has(child.id)) continue;
          ids.add(child.id);
          chain.push(child);
        }
      }
      return chain;
    });
    const running = () => chainThreads().some((thread) => !!state.running[thread.id]);
    const dreaming = () => !running() && chainThreads().some((thread) => !!state.dreaming[thread.id]);
    const active = () => !!state.currentId && chainThreads().some((thread) => thread.id === state.currentId);
    const unreadCount = () =>
      active() ? 0 : chainThreads().reduce((sum, thread) => sum + (state.unreadTurns[thread.id] ?? 0), 0);
    const title = () => rowProps.mergedChild?.title ?? t.title;
    const updatedAt = () => Math.max(...chainThreads().map((thread) => thread.updatedAt));

    return (
      <div
        class={[
          "thread-item",
          {
            active: active(),
            "history-time": !!rowProps.historyProject,
            child: !!rowProps.child,
            parent: (rowProps.childCount ?? 0) > 0,
            starred: !!(t.starred || rowProps.mergedChild?.starred),
          },
        ]}
        onPointerDown={() => markThreadSwitchPointerDown()}
        onClick={() =>
          void openHistoryThread(
            latestFireStage(
              state.threads,
              t,
              (id) => !!state.running[id],
              (id) => state.unreadTurns[id] ?? 0,
              "running",
            )?.id ?? activeThread().id,
          )
        }
        onContextMenu={(e) => {
          e.preventDefault();
          const thread = activeThread();
          setMenu({
            x: Math.min(e.clientX, window.innerWidth - 180),
            y: Math.min(e.clientY, Math.max(8, window.innerHeight - 100)),
            path: thread.cwd,
          });
        }}
      >
        <Show when={rowProps.child}>
          <span class="thread-tree-mark" title="属于上方预检会话">
            └
          </span>
        </Show>
        <span class="thread-agent lyra thread-agent-logo" title="Lyra">
          <IconLyra size={15} />
          <Show when={unreadCount() > 0}>
            <span class="thread-unread-badge">{unreadCount() > 9 ? "9+" : unreadCount()}</span>
          </Show>
        </span>
        <span class="thread-content">
          <TypewriterText
            class="thread-title"
            text={title()}
            title={title()}
            animate={state.titleTyping[t.id] || !!(rowProps.mergedChild && state.titleTyping[rowProps.mergedChild.id])}
          />
          <Show when={rowProps.historyProject}>
            <span
              class="thread-history-meta"
              title={`项目：${rowProps.historyProject}\n模型：${activeThread().model || "默认模型"}`}
            >
              {rowProps.historyProject} · {activeThread().model || "默认模型"}
            </span>
          </Show>
        </span>
        <Show when={!state.settings?.simpleMode && activeThread().autoScene && !activeThread().employeeThread}>
          <span class="agent-badge auto-mode-badge" title="自动模式会话">
            自动
          </span>
        </Show>
        <Show when={t.ephemeral}>
          <span class="thread-ephemeral" title="临时会话：程序关闭时自动删除">
            临时
          </span>
        </Show>
        <Show
          when={running()}
          fallback={
            <Show when={dreaming()} fallback={<span class="thread-time">{fmtTime(updatedAt())}</span>}>
              <span class="thread-dreaming thread-time-loading" title="正在整理记忆" aria-hidden="true">
                <span>z</span>
                <span>z</span>
                <span>z</span>
              </span>
            </Show>
          }
        >
          <span class="spinner thread-time-loading" title="运行中" />
        </Show>
        <button
          class="thread-delete"
          title="删除会话"
          onClick={(e) => {
            e.stopPropagation();
            void remove(t.id, title());
          }}
        >
          <IconTrash size={13} />
        </button>
      </div>
    );
  };

  return (
    <div
      class={["sidebar-shell", { collapsed: collapsed(), "is-open": sidebarOpen() }]}
      onPointerLeave={() => {
        cancelHover();
        setHovered(false);
      }}
    >
      <Show when={collapsed()}>
        <nav
          class="sidebar-rail"
          aria-label="快捷导航"
          onPointerMove={(e) => {
            const button = (e.target as Element).closest("button");
            if (!button || button.classList.contains("sidebar-rail-list")) scheduleHover();
            else cancelHover();
          }}
        >
          <button
            class="sidebar-rail-pin"
            title="固定展开侧边栏"
            aria-label="固定展开侧边栏"
            aria-controls="main-sidebar"
            aria-expanded={sidebarOpen() ? "true" : "false"}
            onClick={() => {
              cancelHover();
              setCollapsed(false);
              setHovered(false);
              setKeyboardFocus(false);
            }}
          >
            <IconChevron size={18} />
          </button>
          <button title="新对话" aria-label="新对话" onClick={openHome}>
            <IconPlus size={18} />
          </button>
          <button
            class="sidebar-rail-list"
            title={`会话列表（悬停展开）\n运行中：${chainInfo().rootCount}\n已完成未读：${completedUnreadCount()}`}
            aria-label="会话列表"
            aria-controls="main-sidebar"
            aria-expanded={sidebarOpen() ? "true" : "false"}
            onClick={() => {
              cancelHover();
              setHovered(true);
            }}
          >
            <IconFolder size={18} />
            <Show when={railCount() > 0}>
              <span
                class={["sidebar-rail-count", { running: chainInfo().rootCount > 0, unread: completedUnreadCount() > 0 }]}
                aria-label={`运行中：${chainInfo().rootCount}，已完成未读：${completedUnreadCount()}`}
              >
                <span class="sidebar-rail-count-number">{railCount() > 99 ? "99+" : railCount()}</span>
              </span>
            </Show>
          </button>
          <div class="sidebar-rail-spacer" />
          <Show when={state.update?.staged || state.updateStaging}>
            <button
              type="button"
              class={`sidebar-rail-update ${state.updateStaging ? "busy" : "ready"}`}
              title={
                state.updateStaging
                  ? "正在下载新版本…"
                  : state.update?.uiOnly
                    ? "新版本已就绪，点击刷新更新"
                    : "新版本已就绪，点击更新"
              }
              aria-label={state.updateStaging ? "正在下载新版本" : "新版本已就绪，点击更新"}
              onClick={props.onOpenUpdate}
            >
              <Show when={state.updateStaging} fallback={<IconDownload size={18} />}>
                <span class="spinner small" />
              </Show>
            </button>
          </Show>
          <button title="设置" aria-label="设置" onClick={props.onOpenSettings}>
            <IconGear size={18} />
          </button>
        </nav>
      </Show>
      <aside
        id="main-sidebar"
        class="sidebar"
        inert={!sidebarOpen()}
        onPointerEnter={() => setHovered(true)}
        onFocusIn={(e) => setKeyboardFocus(e.target.matches(":focus-visible"))}
        onFocusOut={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setKeyboardFocus(false);
        }}
      >
        <div class="sidebar-head">
          <Show when={titlebarSide()} keyed>
            {(mount) => (
              <Portal mount={mount}>
                <div class="brand">
                  <IconNovaMark size={20} class="brand-icon" />
                  <div class="brand-text">
                    <span class="brand-name">Nova Lite</span>
                    <Show when={version()}>
                      <button
                        type="button"
                        class="brand-version"
                        ref={setVersionButton}
                        title="点击静默检查更新"
                        onClick={checkUpdateSilently}
                      >
                        v{version()}
                      </button>
                    </Show>
                  </div>
                  <span class="brand-spacer" />
                  <Show when={state.relay.enabled}>
                    <button
                      type="button"
                      class={`head-badge relay ${state.relay.connected ? "on" : "off"}`}
                      title={
                        state.relay.connected
                          ? state.settings?.remoteControlEnabled
                            ? "服务端已连接 · 远控已开启（点击打开设置）"
                            : "服务端已连接（点击打开设置）"
                          : "服务端未连接（点击检查登录配置）"
                      }
                      aria-label="服务端连接状态"
                      onClick={props.onOpenSettings}
                    >
                      <IconBroadcast size={14} />
                    </button>
                  </Show>
                  <Show when={state.update?.staged || state.updateStaging}>
                    <button
                      type="button"
                      class={`head-badge update ${state.updateStaging ? "busy" : "ready"}`}
                      title={
                        state.updateStaging
                          ? "正在下载新版本…"
                          : state.update?.uiOnly
                            ? "新版本已就绪，点击刷新更新"
                            : "新版本已就绪，点击更新"
                      }
                      aria-label={state.updateStaging ? "正在下载新版本" : "新版本已就绪，点击更新"}
                      onClick={props.onOpenUpdate}
                    >
                      <Show when={state.updateStaging} fallback={<IconDownload size={14} />}>
                        <span class="spinner small" />
                      </Show>
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="sidebar-head-toggle sidebar-head-search"
                    title="搜索会话"
                    aria-label="搜索会话"
                    onClick={() => setSearchOpen(true)}
                  >
                    <IconSearch size={14} />
                  </button>
                  <button
                    type="button"
                    class="sidebar-head-toggle"
                    title={collapsed() ? "固定展开侧边栏" : "收起为图标栏"}
                    aria-label={collapsed() ? "固定展开侧边栏" : "收起侧边栏"}
                    aria-controls="main-sidebar"
                    aria-expanded={sidebarOpen() ? "true" : "false"}
                    onClick={() => {
                      cancelHover();
                      setCollapsed(!collapsed());
                      setHovered(false);
                      setKeyboardFocus(false);
                    }}
                  >
                    <IconChevronLeft size={14} />
                  </button>
                </div>
              </Portal>
            )}
          </Show>
          <button class="new-thread-btn" onClick={openHome}>
            <IconPlus size={15} />
            新对话
          </button>
        </div>

        <Show when={searchOpen()}>
          <SessionSearchModal onOpen={openHistoryThread} onClose={() => setSearchOpen(false)} />
        </Show>
        <div class="thread-list">
          <Show
            when={currentGroups().length > 0}
            fallback={<div class="thread-empty">还没有会话。在右侧输入任务开始。</div>}
          >
            <Show when={showHistoryByTime()}>
              <For each={timeRows()}>
                {(row) => (
                  <ThreadRow
                    thread={row.thread}
                    mergedChild={row.mergedChild}
                    historyProject={state.settings?.simpleMode ? undefined : groupName(row.cwd)}
                  />
                )}
              </For>
            </Show>
            <Show when={!showHistoryByTime()}>
              <For each={currentGroups()}>
                {([cwd, threads]) => {
                  const rows = () => threadTreeRows(threads);
                  const projectCollapsed = () => sidebarLayout.collapsedProjects.includes(cwd);
                  const expanded = () => expandedGroups().has(cwd);
                  const collapsible = () => rows().length > COLLAPSED_THREAD_LIMIT;
                  const visibleRows = () =>
                    collapsible() && !expanded() ? rows().slice(0, COLLAPSED_THREAD_LIMIT) : rows();
                  return (
                    <div class="thread-group">
                      <div
                        class="group-label"
                        title={`${cwd}\n右键：在终端中打开 / 在资源管理器中打开`}
                        onContextMenu={(e) => {
                          e.preventDefault();
                          setMenu({
                            x: Math.min(e.clientX, window.innerWidth - 180),
                            y: Math.min(e.clientY, Math.max(8, window.innerHeight - 100)),
                            path: cwd,
                          });
                        }}
                      >
                        <button
                          type="button"
                          class="group-project-toggle"
                          aria-expanded={!projectCollapsed() ? "true" : "false"}
                          aria-label={`${projectCollapsed() ? "展开" : "收起"}项目 ${groupName(cwd)}`}
                          onClick={() => toggleProject(cwd)}
                        >
                          <IconFolder size={12} />
                          <span class="group-name">{groupName(cwd)}</span>
                          <IconChevron size={12} open={!projectCollapsed()} />
                        </button>
                        <button
                          class="group-delete"
                          title="删除该文件夹里的会话"
                          disabled={
                            deletingGroup() === cwd || threads.every((t) => state.running[t.id] || t.starred)
                          }
                          onClick={(e) => {
                            e.stopPropagation();
                            void removeGroup(cwd, threads);
                          }}
                        >
                          <IconTrash size={12} />
                        </button>
                      </div>
                      <Show when={!projectCollapsed()}>
                        <For each={visibleRows()}>
                          {(row) => (
                            <ThreadRow
                              thread={row.thread}
                              child={row.child}
                              childCount={row.childCount}
                              mergedChild={row.mergedChild}
                            />
                          )}
                        </For>
                        <Show when={collapsible()}>
                          <button
                            type="button"
                            class={["thread-group-toggle", { expanded: expanded() }]}
                            aria-expanded={expanded() ? "true" : "false"}
                            aria-label={
                              expanded() ? "收起会话" : `展开其余 ${rows().length - COLLAPSED_THREAD_LIMIT} 个会话`
                            }
                            title={
                              expanded()
                                ? `收起到最近 ${COLLAPSED_THREAD_LIMIT} 个会话`
                                : `展开其余 ${rows().length - COLLAPSED_THREAD_LIMIT} 个会话`
                            }
                            onClick={() => toggleGroup(cwd)}
                          >
                            <IconChevron size={14} open />
                          </button>
                        </Show>
                      </Show>
                    </div>
                  );
                }}
              </For>
            </Show>
          </Show>
        </div>

        <div class="sidebar-foot">
          <div class="sidebar-foot-actions">
            <button class="settings-btn" onClick={props.onOpenSettings}>
              <IconGear size={15} />
              设置
            </button>
            <button
              type="button"
              class="settings-btn sidebar-theme-btn"
              title={
                state.theme === "ink-light"
                  ? "当前：亮色工程图纸 · 点击切到暗色星座图"
                  : "当前：暗色星座图 · 点击切到亮色工程图纸"
              }
              aria-label={state.theme === "ink-light" ? "切换到暗色星座图" : "切换到亮色工程图纸"}
              onClick={() => setTheme(state.theme === "ink-light" ? "ink-dark" : "ink-light")}
            >
              <Show when={state.theme === "ink-light"} fallback={<IconBlueprint size={15} />}>
                <IconStarlight size={15} />
              </Show>
            </button>
          </div>
        </div>

        <Show when={menu()}>
          <div class="ctx-menu" style={{ left: `${menu()!.x}px`, top: `${menu()!.y}px` }}>
            <button
              class="ctx-item"
              onClick={() => {
                void api.openInTerminal(menu()!.path);
                closeMenu();
              }}
            >
              <IconTerminal size={13} />
              在终端中打开
            </button>
            <button
              class="ctx-item"
              onClick={() => {
                void api.openInExplorer(menu()!.path);
                closeMenu();
              }}
            >
              <IconFolder size={13} />
              在资源管理器中打开
            </button>
          </div>
        </Show>
      </aside>
    </div>
  );
}
