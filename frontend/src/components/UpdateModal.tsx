import { createEffect, createMemo, createSignal, onCleanup, Show } from "solid-js";
import { applyStagedUpdate, describeUpdateBadge, formatUpdateSize, state } from "../store";
import type { UpdateComponent } from "../types";

const PHASE_LABEL: Record<string, string> = {
  downloading: "下载中",
  patching: "合成增量补丁",
  extracting: "解压校验中",
  staged: "已就绪",
  applying: "应用更新",
  restarting: "即将重启",
};

const COMPONENT_LABEL: Record<UpdateComponent, string> = {
  exe: "主程序",
  ui: "界面",
  ext: "浏览器扩展",
};

function fmtVersion(v?: string): string {
  if (!v) return "";
  return v.startsWith("v") || v.startsWith("V") ? v : `v${v}`;
}

/** 更新弹窗（由左上角角标点击或空闲时 update:prompt 打开）：已静默下载好 → 一键增量应用 */
export function UpdateModal(props: { show: boolean; onClose: () => void }) {
  const [busy, setBusy] = createSignal(false);
  const [restarting, setRestarting] = createSignal(false);
  const [oldServerExited, setOldServerExited] = createSignal(false);
  const [error, setError] = createSignal("");
  let pollTimer: number | undefined;

  const stopPolling = () => {
    if (pollTimer !== undefined) {
      window.clearInterval(pollTimer);
      pollTimer = undefined;
    }
  };
  onCleanup(stopPolling);
  createEffect(
    () => props.show,
    (visible) => {
      if (visible && !restarting()) setError("");
    },
  );

  const info = () => state.update;
  const progress = () => state.updateProgress;
  const isUiOnly = () => !!info()?.uiOnly;
  const badgeText = () => describeUpdateBadge(info());
  const componentsText = createMemo(() => {
    const list = info()?.changedComponents;
    if (!list || list.length === 0) return "";
    return list.map((c) => COMPONENT_LABEL[c] ?? c).join(" + ");
  });

  const percent = createMemo(() => {
    const p = progress();
    if (!p || !p.total) return 0;
    return Math.min(100, Math.round((p.downloaded / p.total) * 100));
  });

  const startHealthRecoveryPoll = () => {
    stopPolling();
    let sawDrop = false;
    let dropTicks = 0;
    pollTimer = window.setInterval(() => {
      void fetch("/api/health", { cache: "no-store" })
        .then((resp) => {
          if (resp.ok && sawDrop) {
            // 同端口重启模式（如 --no-launch --port）：新版后端已就绪，自动刷新进入新版
            stopPolling();
            window.location.reload();
          }
        })
        .catch(() => {
          sawDrop = true;
          dropTicks += 1;
          if (dropTicks >= 3) {
            setOldServerExited(true);
          }
        });
    }, 1000);
  };

  const start = async () => {
    setBusy(true);
    setError("");
    try {
      const res = await applyStagedUpdate();
      if (res.uiOnly && !res.restarting) {
        // applyStagedUpdate 已触发 window.location.reload()
        return;
      }
      if (res.restarting) {
        setRestarting(true);
        startHealthRecoveryPoll();
        return;
      }
      if (!res.applied) {
        setError("更新尚未完成，请稍后重试");
        setBusy(false);
      }
    } catch (e) {
      setError(String(e));
      setBusy(false);
      setRestarting(false);
    }
  };

  const dismiss = () => {
    if (busy()) return;
    props.onClose();
  };

  const modalTitle = () => {
    if (state.updateStaging) return "正在下载新版本";
    if (restarting()) return "正在应用更新并重启";
    if (busy() && isUiOnly()) return "正在刷新前端更新";
    return "新版本已就绪";
  };

  return (
    <Show when={props.show}>
      <div class="modal-backdrop" onClick={(e) => e.target === e.currentTarget && dismiss()}>
        <div class="modal update-modal" role="dialog" aria-modal="true" aria-labelledby="update-modal-title">
          <div class="modal-head">
            <span id="update-modal-title">{modalTitle()}</span>
          </div>
          <div class="modal-body">
            <Show when={info()}>
              {(u) => {
                const currentText = () => fmtVersion(u().current || u().currentVersion);
                const latestRaw = () =>
                  u().latest && u().latest !== u().current ? u().latest : u().buildId || u().latest;
                return (
                  <>
                    <p class="update-line">
                      {currentText()} → <b>{fmtVersion(latestRaw())}</b>
                      <Show when={badgeText()}>
                        <span class="update-pill">{badgeText()}</span>
                      </Show>
                    </p>
                    <Show when={componentsText()}>
                      <p class="update-components">变更内容：{componentsText()}</p>
                    </Show>
                    <Show when={u().releaseNotes?.trim()}>
                      <div class="update-notes">{u().releaseNotes?.trim()}</div>
                    </Show>
                  </>
                );
              }}
            </Show>

            <Show when={state.updateStaging}>
              <div class="update-progress">
                <div class="update-bar">
                  <div class="update-bar-fill" style={{ width: `${percent()}%` }} />
                </div>
                <div class="update-progress-text">
                  {PHASE_LABEL[progress()?.phase ?? "downloading"]}
                  <Show when={progress()?.total}>
                    <span>{percent()}%</span>
                  </Show>
                  <Show when={progress()?.phase === "downloading" && progress()?.total}>
                    <span class="update-size">
                      {formatUpdateSize(progress()?.downloaded)} / {formatUpdateSize(progress()?.total)}
                    </span>
                  </Show>
                </div>
              </div>
            </Show>

            <Show when={!state.updateStaging && info()?.staged && !busy() && !error()}>
              <p class="field-hint">
                <Show
                  when={isUiOnly()}
                  fallback="已在后台下载完成。点「立即更新」将替换并重启应用，进行中的任务会被打断。"
                >
                  已在后台下载完成（仅更新界面资源，无需重启程序）。点「立即刷新更新」将无感秒更。
                </Show>
              </p>
            </Show>

            <Show when={busy()}>
              <div class="update-progress">
                <div class="update-progress-text">
                  <span class="spinner small" />
                  <span>
                    {restarting()
                      ? oldServerExited()
                        ? "正在启动新版 Nova Lite，新窗口即将自动打开；如旧窗口未自动关闭，可手动关闭。"
                        : "正在应用更新并重启，新版本窗口即将自动打开…"
                      : isUiOnly()
                        ? "正在应用前端更新并刷新页面…"
                        : `${PHASE_LABEL[progress()?.phase ?? "applying"]}…`}
                  </span>
                </div>
              </div>
            </Show>

            <Show when={error()}>
              <p class="update-error" role="alert">
                {error()}
              </p>
            </Show>
          </div>
          <div class="modal-foot">
            <Show
              when={!oldServerExited()}
              fallback={
                <button type="button" class="btn secondary" onClick={() => window.close()}>
                  关闭当前窗口
                </button>
              }
            >
              <button type="button" class="btn secondary" disabled={busy()} onClick={dismiss}>
                稍后
              </button>
              <button
                type="button"
                class="btn primary"
                disabled={busy() || state.updateStaging || !info()?.staged}
                onClick={() => void start()}
              >
                {restarting()
                  ? "正在重启…"
                  : busy()
                    ? "更新中…"
                    : error()
                      ? "重试"
                      : isUiOnly()
                        ? "立即刷新更新"
                        : "立即更新"}
              </button>
            </Show>
          </div>
        </div>
      </div>
    </Show>
  );
}
