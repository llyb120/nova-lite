import { createSignal, onCleanup, onSettled, Show } from "solid-js";
import { Portal, type JSX } from "@solidjs/web";
import { isSidebarCollapsed } from "../sidebarLayout";

// Portal 挂载点用 ref 信号而非 getElementById：首次渲染时标题栏尚未接入文档，按 id 查询会落空。
const [titlebarSide, setTitlebarSide] = createSignal<HTMLElement>();
const [titlebarTabs, setTitlebarTabs] = createSignal<HTMLElement>();
const [titlebarView, setTitlebarView] = createSignal<HTMLElement>();
let titlebarHost: HTMLDivElement | undefined;
let titlebarRevision = 0;
export { titlebarSide, titlebarTabs, titlebarView };

/** 各页面迁移原有顶栏到主标题栏。 */
export function TitleBarPortal(props: { children: JSX.Element }) {
  const revision = ++titlebarRevision;
  let staging: HTMLDivElement | undefined;
  onSettled(() => {
    const host = titlebarHost;
    if (!host) return;
    const prepared = staging;
    if (!prepared?.firstElementChild) return;
    let moved: ChildNode[] = [];
    const commit = () => {
      if (revision !== titlebarRevision || !prepared.firstElementChild) return;
      moved = Array.from(prepared.childNodes);
      host.replaceChildren(...moved);
    };
    if (document.fonts.status === "loaded") commit();
    else void document.fonts.ready.then(commit);
    return () => {
      moved.forEach((node) => {
        if (node.parentNode === host) node.remove();
      });
    };
  });
  onCleanup(() => {
    staging = undefined;
  });
  return (
    <Show when={titlebarView()} fallback={props.children}>
      {(view) => (
        <Portal mount={view()}>
          <div ref={staging}>{props.children}</div>
        </Portal>
      )}
    </Show>
  );
}

/**
 * Web / Supermium `--app` 模式顶栏：
 * Supermium `--app` 窗口自带 Win32 原生标题栏与最小化/最大化/关闭按钮，
 * 因此隐藏自绘窗口控制按钮及原生拖拽逻辑，保留侧栏品牌行与会话页头 Portal 槽位。
 */
export function TitleBar() {
  return (
    <header class="window-titlebar web-mode">
      <div ref={setTitlebarSide} class={["titlebar-side", { collapsed: isSidebarCollapsed() }]} />
      <div class="titlebar-main">
        <div ref={setTitlebarTabs} class="titlebar-tabs" />
        <div ref={titlebarHost} class="titlebar-view" />
        <div ref={setTitlebarView} class="titlebar-staging" aria-hidden="true" inert />
      </div>
    </header>
  );
}
