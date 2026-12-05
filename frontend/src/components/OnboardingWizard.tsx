import { createEffect, createSignal, Show, snapshot, untrack } from "solid-js";
import { api } from "../ipc";
import { ensureServerSupportProvider, selectServerSceneModels } from "../simpleMode";
import {
  chromeExtStatus,
  installChromeExtensionWithJianlai,
  openChromeExtensionQuickGuide,
  lastUsed,
  refreshRelayStatus,
  setState,
  state,
} from "../store";
import type { Settings } from "../types";

export type OnboardingStep = "simple" | "chrome";

export function OnboardingWizard(props: {
  step: OnboardingStep;
  onStepChange: (step: OnboardingStep) => void;
  onFinish: () => void;
}) {
  const initialSettings = untrack(() => snapshot(state.settings));
  const [relayServer, setRelayServer] = createSignal(initialSettings?.relayServer ?? "");
  const [relayToken, setRelayToken] = createSignal(initialSettings?.relayToken ?? "");
  const [busy, setBusy] = createSignal(false);
  const [statusText, setStatusText] = createSignal("");
  const [errorText, setErrorText] = createSignal("");
  const [configuredModelName, setConfiguredModelName] = createSignal("");

  const [chromeDep, setChromeDep] = createSignal<Awaited<ReturnType<typeof api.chromeDependencyStatus>> | null>(null);
  const [chromeChecking, setChromeChecking] = createSignal(false);
  const [chromeInstalling, setChromeInstalling] = createSignal(false);
  const [chromeError, setChromeError] = createSignal("");

  createEffect(
    () => props.step === "chrome",
    (isChrome) => {
      if (!isChrome) return;
      let cancelled = false;
      setChromeChecking(true);
      setChromeError("");
      void api
        .chromeDependencyStatus()
        .then((dep) => {
          if (!cancelled) setChromeDep(dep);
        })
        .catch((error) => {
          if (!cancelled) setChromeError(String(error));
        })
        .finally(() => {
          if (!cancelled) setChromeChecking(false);
        });
      return () => {
        cancelled = true;
      };
    },
  );

  const chromeReady = () => {
    const dep = chromeDep();
    return !!dep && dep.connected && !dep.outdated;
  };

  const configureSimpleMode = async () => {
    const server = relayServer().trim();
    const token = relayToken().trim();
    if (!server) {
      setErrorText("请填写服务端地址（URL）");
      return;
    }
    if (!token) {
      setErrorText("请填写登录 Token");
      return;
    }
    const base = state.settings;
    if (!base) {
      setErrorText("配置尚未加载完成，请稍后重试");
      return;
    }

    setBusy(true);
    setErrorText("");
    setStatusText("正在校验服务端地址与 Token…");
    try {
      await api.verifyRelay(server, token, base.relayGroups ?? "");

      setStatusText("校验通过，正在拉取服务端模型…");
      const preSettings: Settings = {
        ...snapshot(base),
        relayServer: server,
        relayToken: token,
        lyraEnabled: true,
      };
      await api.setSettings(preSettings);

      const rawLyra = await api.getLyraConfig();
      const { config: nextLyra, providerId, provider } = ensureServerSupportProvider(rawLyra);
      if (!rawLyra.provider?.[providerId]) await api.saveLyraConfig(nextLyra);

      const fetchedModels = await api.fetchLyraModels(providerId, provider);
      const lyraOpts = await api.getModelOptions("lyra", true).catch(() => null);
      const selected = selectServerSceneModels(providerId, fetchedModels);

      setStatusText("正在自动配置服务端模型并开启远程控制…");
      const finalSettings: Settings = {
        ...preSettings,
        simpleMode: true,
        remoteControlEnabled: true,
        sceneModels: {
          lightweight: [selected.lightweight],
          coding: [selected.coding],
          computer: [selected.computer],
        },
      };
      await api.setSettings(finalSettings);

      setState((s) => {
        s.settings = finalSettings;
        s.connected = true;
        s.agentKind = "lyra";
        if (lyraOpts && !(lyraOpts as { pending?: boolean }).pending) {
          s.modelOptions.lyra = { pending: false, ...lyraOpts };
        }
      });
      lastUsed.setAgentKind("lyra");
      lastUsed.setModel("lyra", selected.lightweight.model);
      setTimeout(() => void refreshRelayStatus(), 500);

      setConfiguredModelName(selected.displayName);
      setStatusText("");
      props.onStepChange("chrome");
    } catch (error) {
      setStatusText("");
      setErrorText(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  const startChromeInstall = async () => {
    setChromeInstalling(true);
    setChromeError("");
    try {
      const status = await api.chromeDependencyStatus(true);
      await installChromeExtensionWithJianlai(status);
      props.onFinish();
    } catch (error) {
      setChromeError(error instanceof Error ? error.message : String(error));
    } finally {
      setChromeInstalling(false);
    }
  };

  const startChromeQuickGuide = async () => {
    setChromeInstalling(true);
    setChromeError("");
    try {
      const status = await api.chromeDependencyStatus(true);
      setChromeDep((prev) => ({
        ...status,
        connected: status.connected ?? prev?.connected ?? false,
        incognitoAllowed: status.incognitoAllowed ?? prev?.incognitoAllowed ?? null,
        installedVersion: status.installedVersion ?? prev?.installedVersion ?? null,
        outdated: status.outdated ?? prev?.outdated ?? false,
        upgraded: status.upgraded ?? prev?.upgraded ?? [],
        extensions: status.extensions ?? prev?.extensions ?? [],
      }));
      await openChromeExtensionQuickGuide(status);
    } catch (error) {
      setChromeError(error instanceof Error ? error.message : String(error));
    } finally {
      setChromeInstalling(false);
    }
  };

  const launchControlledBrowser = async () => {
    setChromeInstalling(true);
    setChromeError("");
    try {
      await api.chromeBrowserUi("launch", {});
      setTimeout(() => {
        void api.chromeDependencyStatus().then(setChromeDep).catch(() => {});
      }, 1500);
    } catch (error) {
      setChromeError(error instanceof Error ? error.message : String(error));
    } finally {
      setChromeInstalling(false);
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

  return (
    <div class="modal-backdrop">
      <div class="modal onboarding-modal" role="dialog" aria-modal="true" aria-labelledby="onboarding-title">
        <div class="modal-head">
          <span id="onboarding-title">
            {props.step === "simple"
              ? "欢迎使用 Nova Lite · 服务端 Token 登录"
              : "登录已就绪 · 安装浏览器扩展"}
          </span>
        </div>

        <div class="modal-body">
          <Show when={props.step === "simple"}>
            <p class="settings-group-desc">
              填写管理员提供的服务端地址和个人 Token，登录即可自动拉取模型、开启远程控制，开箱即用核心对话、Chrome 操控与剑来桌面操作，无需手动配置模型。
            </p>
            <label class="field">
              <span class="field-label">服务端地址（URL）</span>
              <input
                class="field-input"
                type="url"
                placeholder="http://127.0.0.1:8320"
                value={relayServer()}
                disabled={busy()}
                onInput={(e) => setRelayServer(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.isComposing && !busy()) {
                    e.preventDefault();
                    void configureSimpleMode();
                  }
                }}
              />
            </label>
            <label class="field">
              <span class="field-label">身份 Token</span>
              <input
                class="field-input"
                type="text"
                autocomplete="off"
                placeholder="填写服务端配置的 token"
                value={relayToken()}
                disabled={busy()}
                onInput={(e) => setRelayToken(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.isComposing && !busy()) {
                    e.preventDefault();
                    void configureSimpleMode();
                  }
                }}
              />
            </label>
            <Show when={statusText()}>
              <div class="onboarding-status" role="status">
                {statusText()}
              </div>
            </Show>
            <Show when={errorText()}>
              <div class="onboarding-error" role="alert">
                {errorText()}
              </div>
            </Show>
          </Show>

          <Show when={props.step === "chrome"}>
            <div class="onboarding-summary">
              <div>✓ 已登录服务端并启用简易模式（开箱即用，无需手动配置模型）</div>
              <div>✓ 已自动开启远程控制（可在「设置 → 登录与远控」扫码远控）</div>
              <div>✓ 已自动配置服务端模型：{configuredModelName() || "服务端默认模型"}</div>
            </div>
            <div class="onboarding-chrome-box">
              <h3 class="settings-group-title">安装 Nova Chrome 扩展（支持 Supermium / Chrome）</h3>
              <p class="settings-group-desc">
                安装扩展后，Nova 可直接在你的 Supermium 或 Chrome 浏览器中浏览网页、填写表单或完成线上操作。支持一键由剑来自动安装，或复制路径手动加载 / 使用 <code>--load-extension</code> 参数直启。
              </p>
              <div class="field-hint">
                <Show when={!chromeChecking()} fallback={<span>正在检测浏览器与扩展状态…</span>}>
                  <Show when={chromeDep()}>
                    {(dep) => (
                      <>
                        {dep().chromePath
                          ? chromeReady()
                            ? "检测到 Nova Chrome 扩展已安装且已连接 ✓"
                            : dep().connected && dep().outdated
                              ? `检测到旧版扩展（当前 ${dep().installedVersion ?? "旧版"}，最新 ${dep().bundledVersion}），建议一键更新。`
                              : `已检测到浏览器（${dep().chromePath}），尚未连接 Nova 扩展。`
                          : "未检测到 Supermium 或 Chrome，请先安装浏览器，之后可在「设置 → 剑来」中随时安装扩展。"}
                      </>
                    )}
                  </Show>
                </Show>
              </div>
              <Show when={chromeError()}>
                <div class="onboarding-error" role="alert">
                  {chromeError()}
                </div>
              </Show>
            </div>
          </Show>
        </div>

        <div class="modal-foot">
          <Show when={props.step === "simple"}>
            <button
              type="button"
              class="btn primary"
              disabled={busy() || !relayServer().trim() || !relayToken().trim()}
              onClick={() => void configureSimpleMode()}
            >
              {busy() ? "登录配置中…" : "登录并开始使用"}
            </button>
          </Show>
          <Show when={props.step === "chrome"}>
            <button
              type="button"
              class="btn secondary"
              disabled={chromeInstalling()}
              onClick={props.onFinish}
            >
              {chromeReady() ? "完成，开始使用" : "暂不安装，直接开始"}
            </button>
            <Show when={!chromeReady()}>
              <button
                type="button"
                class="btn secondary"
                disabled={chromeInstalling() || chromeDep()?.chromePath === null}
                onClick={() => void launchControlledBrowser()}
              >
                一键直启受控浏览器
              </button>
              <button
                type="button"
                class="btn secondary"
                disabled={chromeInstalling()}
                onClick={() => void startChromeQuickGuide()}
              >
                复制路径并手动加载
              </button>
              <button
                type="button"
                class="btn primary"
                disabled={chromeInstalling() || chromeDep()?.chromePath === null}
                onClick={() => void startChromeInstall()}
              >
                {chromeInstalling() ? "正在启动安装会话…" : "一键自动安装扩展"}
              </button>
            </Show>
          </Show>
        </div>
      </div>
    </div>
  );
}
