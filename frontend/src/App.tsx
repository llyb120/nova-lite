import { createEffect, createSignal, onSettled, Show } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { ChatView } from "./components/ChatView";
import { SkyBackdrop } from "./components/SkyBackdrop";
import { HomeView } from "./components/HomeView";
import { OnboardingWizard, type OnboardingStep } from "./components/OnboardingWizard";
import { SettingsModal } from "./components/SettingsModal";
import { Sidebar } from "./components/Sidebar";
import { TitleBar } from "./components/TitleBar";
import { UpdateModal } from "./components/UpdateModal";
import "./promptQueue";
import { scenesReady } from "./types";
import { selectedChatText } from "./chatSelection";
import { initStore, openNewSession, openNextUnreadThread, state, toastMessageSignal } from "./store";
import { mountSessionShortcuts, setShortcutRecordingActive } from "./sessionShortcuts";
import { syncWorkspaceOpen } from "./workspaceLayout";

function SettingsLoadingModal(props: { onClose: () => void }) {
  return (
    <div class="modal-backdrop">
      <div class="modal settings-modal">
        <div class="modal-head">
          <span>设置</span>
          <button class="icon-btn" onClick={props.onClose}>
            ×
          </button>
        </div>
        <div class="modal-body">
          <div class="field-hint">正在读取已保存配置…</div>
        </div>
      </div>
    </div>
  );
}

/** 全局轻提示：优先贴着提示词输入框显示，找不到输入框退回底部居中。 */
function AppToast() {
  return (
    <Show when={toastMessageSignal()} keyed>
      {(msg) => <AppToastChip text={msg} />}
    </Show>
  );
}

function AppToastChip(props: { text: string }) {
  let el: HTMLDivElement | undefined;
  onSettled(() => {
    if (!el) return;
    el.style.visibility = "hidden";
    requestAnimationFrame(() => {
      const composer = document.querySelector(".home-composer") ?? document.querySelector(".composer");
      if (!el) return;
      if (composer) {
        const rect = composer.getBoundingClientRect();
        const gap = 10;
        el.style.bottom = "auto";
        el.classList.add("bubble");
        el.style.left = `${rect.left}px`;
        el.style.transform = "none";
        const above = rect.top - el.offsetHeight - gap;
        if (above >= 8) {
          el.style.top = `${above}px`;
        } else {
          el.classList.add("below");
          el.style.top = `${rect.bottom + gap}px`;
        }
      }
      el.style.visibility = "";
    });
  });
  return (
    <div ref={el} class="app-toast">
      {props.text}
    </div>
  );
}

export default function App() {
  const [showSettings, setShowSettings] = createSignal(false);
  const [showUpdate, setShowUpdate] = createSignal(false);
  // Nova Lite 默认自带简易模式：未登录服务端 Token 或服务端模型未就绪时，直接进入 Token 登录引导。
  const needsLogin = () => {
    const s = state.settings;
    if (!s) return false;
    if (s.simpleMode) {
      return !s.relayServer?.trim() || !s.relayToken?.trim() || !scenesReady(s.sceneModels);
    }
    return !scenesReady(s.sceneModels);
  };
  const [onboardingFlow, setOnboardingFlow] = createSignal<OnboardingStep | null>(null);
  createEffect(
    () => needsLogin(),
    (missing) => {
      if (missing && onboardingFlow() === null) {
        setOnboardingFlow("simple");
      }
    },
  );

  // 侧栏开合跟着会话走：切走时记下、切回来恢复，不在会话之间串。
  createEffect(() => state.currentId, (id) => syncWorkspaceOpen(id));

  // 空闲时后端请求更新（update:prompt）→ 自动弹出更新对话框，由用户选择是否现在更新（首次登录引导期间不叠加打断）。
  createEffect(() => state.updatePromptAt, (at) => {
    if (at > 0 && onboardingFlow() === null) setShowUpdate(true);
  });

  onSettled(() => {
    setShortcutRecordingActive(false);
    void initStore();

    let disposed = false;
    const unlistens: Array<() => void> = [];
    const onGlobalShortcut = (event: string, handler: () => void) =>
      void listen(event, handler).then((remove) => {
        if (disposed) remove();
        else unlistens.push(remove);
      });
    onGlobalShortcut("session-shortcut:new-session", () => openNewSession(selectedChatText()));
    onGlobalShortcut("session-shortcut:open-unread", () => void openNextUnreadThread());
    return () => {
      disposed = true;
      for (const unlisten of unlistens) unlisten();
    };
  });

  mountSessionShortcuts({
    allowedActions: ["openUnread", "newSession"],
    onNewSession: () => openNewSession(selectedChatText()),
    onOpenUnread: () => void openNextUnreadThread(),
  });

  return (
    <div class="app">
      <SkyBackdrop />
      <TitleBar />
      <div class="app-body">
        <Sidebar onOpenSettings={() => setShowSettings(true)} onOpenUpdate={() => setShowUpdate(true)} />
        <Show when={state.currentId} fallback={<HomeView />}>
          <ChatView />
        </Show>
      </div>
      <Show when={onboardingFlow() === "simple" || onboardingFlow() === "chrome"}>
        <OnboardingWizard
          step={onboardingFlow() as OnboardingStep}
          onStepChange={(step) => setOnboardingFlow(step)}
          onFinish={() => setOnboardingFlow(null)}
        />
      </Show>
      <Show when={onboardingFlow() === null && showSettings()}>
        <Show
          when={state.settings}
          fallback={<SettingsLoadingModal onClose={() => setShowSettings(false)} />}
        >
          <SettingsModal
            onClose={() => setShowSettings(false)}
            onOpenUpdate={() => setShowUpdate(true)}
            onEnterSimpleMode={() => {
              setShowSettings(false);
              setOnboardingFlow("simple");
            }}
          />
        </Show>
      </Show>
      <UpdateModal show={showUpdate()} onClose={() => setShowUpdate(false)} />
      <AppToast />
    </div>
  );
}
