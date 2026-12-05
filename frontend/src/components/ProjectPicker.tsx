import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { api } from "../ipc";
import { refreshProjects, state } from "../store";
import type { ProjectEntry } from "../types";
import { isScratch } from "../utils";
import { IconChevron, IconFolder, IconPlus, IconX } from "./icons";

const PROJ_POP_WIDTH = 380;
const PROJ_POP_HEIGHT = 330;

function basename(p: string) {
  return p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
}

export function projectDisplayName(p: ProjectEntry): string {
  return basename(p.path);
}

/** 项目选择下拉：最近项目 + 搜索 + 浏览文件夹 */
export function ProjectPicker(props: {
  value: string;
  onChange: (cwd: string) => void;
  popDown?: boolean;
  ownOnly?: boolean;
  portal?: boolean;
}) {
  const [opened, setOpened] = createSignal(false);
  const [query, setQuery] = createSignal("");
  const [placeDown, setPlaceDown] = createSignal(false);
  const [coords, setCoords] = createSignal<{
    left: number;
    top?: number;
    bottom?: number;
    width: number;
  }>({ left: 0, width: PROJ_POP_WIDTH });
  let rootRef: HTMLDivElement | undefined;
  let popRef: HTMLDivElement | undefined;
  let searchRef: HTMLInputElement | undefined;
  let focusFrame: number | undefined;

  const usePortal = () => !!props.portal;

  const filtered = createMemo(() => {
    const q = query().toLowerCase();
    if (!q) return state.projects;
    return state.projects.filter((p) => p.path.toLowerCase().includes(q));
  });

  const pick = (cwd: string) => {
    props.onChange(cwd);
    setOpened(false);
    setQuery("");
  };

  const pillText = () => {
    if (!props.value) return "选择项目";
    if (isScratch(props.value)) return "临时会话";
    return basename(props.value);
  };

  const browse = async () => {
    const dir = await openDialog({ directory: true, title: "选择项目目录" });
    if (typeof dir === "string" && dir) pick(dir);
  };

  const useScratch = async () => {
    const dir = await api.scratchDir();
    pick(dir);
  };

  const cancelPendingFocus = () => {
    if (focusFrame === undefined) return;
    cancelAnimationFrame(focusFrame);
    focusFrame = undefined;
  };

  const computePlacement = () => {
    if (!rootRef) return;
    const r = rootRef.getBoundingClientRect();
    const width = Math.min(PROJ_POP_WIDTH, window.innerWidth - 16);
    const height = Math.min(PROJ_POP_HEIGHT, window.innerHeight - 16);
    const spaceBelow = window.innerHeight - r.bottom;
    const spaceAbove = r.top;
    const down =
      usePortal() || props.popDown
        ? spaceBelow >= height + 8 || (spaceAbove < height + 8 && spaceBelow > spaceAbove)
        : spaceAbove < height + 8 && spaceBelow > spaceAbove;
    setPlaceDown(down);
    if (!usePortal()) return;
    const left = Math.max(8, Math.min(r.left, window.innerWidth - width - 8));
    if (down) {
      const top = Math.max(8, Math.min(r.bottom + 8, window.innerHeight - height - 8));
      setCoords({ left, top, width });
    } else {
      const bottom = Math.max(8, Math.min(window.innerHeight - r.top + 8, window.innerHeight - height - 8));
      setCoords({ left, bottom, width });
    }
  };

  const toggle = () => {
    const willOpen = !opened();
    if (willOpen) computePlacement();
    setOpened(willOpen);
    cancelPendingFocus();
    if (willOpen) {
      focusFrame = requestAnimationFrame(() => {
        focusFrame = undefined;
        searchRef?.focus({ preventScroll: true });
      });
    }
  };

  createEffect(
    () => usePortal() && opened(),
    (active) => {
      if (!active) return;
      const onReflow = () => computePlacement();
      window.addEventListener("scroll", onReflow, true);
      window.addEventListener("resize", onReflow);
      return () => {
        window.removeEventListener("scroll", onReflow, true);
        window.removeEventListener("resize", onReflow);
      };
    },
  );

  const onDocClick = (e: MouseEvent) => {
    const target = e.target as Node;
    if (rootRef && !rootRef.contains(target) && (!popRef || !popRef.contains(target))) {
      setOpened(false);
      cancelPendingFocus();
    }
  };
  document.addEventListener("mousedown", onDocClick);
  onCleanup(() => {
    document.removeEventListener("mousedown", onDocClick);
    cancelPendingFocus();
  });

  const renderPop = () => (
    <div
      ref={popRef}
      class={`proj-pop ${!usePortal() && (props.popDown || placeDown()) ? "down" : ""} ${usePortal() ? "portal" : ""}`}
      style={
        usePortal()
          ? {
              position: "fixed",
              left: `${coords().left}px`,
              top: coords().top !== undefined ? `${coords().top}px` : "auto",
              bottom: coords().bottom !== undefined ? `${coords().bottom}px` : "auto",
              width: `${coords().width}px`,
            }
          : undefined
      }
    >
      <input
        ref={searchRef}
        class="proj-search"
        placeholder="搜索项目"
        value={query()}
        onInput={(e) => setQuery(e.currentTarget.value)}
      />
      <div class="proj-list">
        <Show when={!props.ownOnly}>
          <div
            class={`proj-item scratch ${props.value && isScratch(props.value) ? "active" : ""}`}
            onClick={() => void useScratch()}
            title="不关联项目，在系统临时目录新建一个空目录作为工作区"
          >
            <IconPlus size={13} />
            <span class="proj-name">临时会话（不使用项目）</span>
          </div>
        </Show>
        <For each={filtered()}>
          {(p) => (
            <div
              class={`proj-item ${p.path === props.value ? "active" : ""}`}
              onClick={() => pick(p.path)}
              title={p.path}
            >
              <IconFolder size={13} />
              <span class="proj-name">{projectDisplayName(p)}</span>
              <span class="proj-path">{p.path}</span>
              <Show when={!props.ownOnly}>
                <button
                  class="proj-remove"
                  title="从列表移除（不删除文件）"
                  onClick={(e) => {
                    e.stopPropagation();
                    void api.removeProject(p.path).then(refreshProjects);
                  }}
                >
                  <IconX size={12} />
                </button>
              </Show>
            </div>
          )}
        </For>
        <Show when={filtered().length === 0}>
          <div class="proj-empty">没有匹配的项目</div>
        </Show>
      </div>
      <Show when={!props.ownOnly}>
        <button class="proj-browse" onClick={() => void browse()}>
          <IconPlus size={13} />
          使用现有文件夹…
        </button>
      </Show>
    </div>
  );

  return (
    <div class="proj-picker" ref={rootRef}>
      <button class="pill" onClick={toggle} title={props.value || "选择项目"}>
        <IconFolder size={13} />
        <span class="pill-text">{pillText()}</span>
        <IconChevron size={12} open={opened()} />
      </button>
      <Show when={opened()}>
        {usePortal() ? <Portal mount={document.body}>{renderPop()}</Portal> : renderPop()}
      </Show>
    </div>
  );
}
