import { message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";

import { api } from "../ipc";
import { latestFireStage } from "../threadDisplay";
import { rememberPromptDraft, takePromptDraft, saveSessionDraft, takeSessionDraft } from "../promptDraft";
import { promptHistory, rememberPromptHistory, type PromptHistoryItem } from "../promptHistory";
import {
  createThreadOptimistic,
  sceneModel,
  enabledAgentKinds,
  ensureModelOptions,
  lastUsed,
  modelChoices,
  openThread,
  refreshSlashCommands,
  resolveAvailableModel,
  setHeadlessBrowserEnabled,
  state,
  takePendingNewSessionSeed,
} from "../store";
import { mountSessionShortcuts } from "../sessionShortcuts";
import { isPasteFilePathsShortcut, resolveClipboardFilePaths } from "../pasteFilePaths";
import { isSupportedAgentKind, type AgentKind } from "../types";
import { resolveSimpleModeTarget } from "../simpleMode";
import { agentLabel, isScratch } from "../utils";
import { ModelPicker, stepModelEffort } from "./ConfigSelects";
import { IconClue, IconFile, IconFolder, IconLogo, IconSend, IconX } from "./icons";
import { createImageAttachments, ImageAttachmentStrip } from "./ImageAttachmentStrip";
import { watchAltWheel } from "../modelEfforts";
import { createNoteFlow } from "./NoteFlow";
import { ProjectPicker } from "./ProjectPicker";
import { fitSlashMenuHeight } from "./slashMenuLayout";
import { getSlashSuggestions, type SlashSuggestion } from "./slashSuggestions";
import { TypewriterText } from "./TypewriterText";

const LAST_NEW_THREAD_PROJECT_KEY = "fd:lastNewThreadProject";
const AUTO_MODE_KEY = "fd:newThreadAutoMode";

function SwitchGlyph(props: { mark: "auto" | "browser" }) {
  return (
    <>
      <svg class="switch-glyph" width="22" height="13" viewBox="0 0 22 13" aria-hidden="true">
        <g transform="skewX(-13)">
          <rect class="switch-track" x="3.4" y="1" width="17.5" height="11" rx="1.2" />
          <rect class="switch-thumb" x="4.4" y="2.6" width="5" height="7.8" rx="0.8" />
        </g>
      </svg>
      <Show
        when={props.mark === "auto"}
        fallback={
          <svg
            class="switch-mark"
            width="12"
            height="12"
            viewBox="0 0 12 12"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            aria-hidden="true"
          >
            <rect x="1.6" y="2.4" width="8.8" height="7.2" rx="1" />
            <path d="M1.6 5.2h8.8" />
          </svg>
        }
      >
        <svg class="switch-mark" width="12" height="12" viewBox="0 0 12 12" fill="currentColor" aria-hidden="true">
          <path d="M7.4 1.2 2.4 7h3.3l-1.4 3.8L9.6 4.6H6.3z" />
        </svg>
      </Show>
    </>
  );
}

/** 新会话首页：默认简易模式直接输入即开干 */
export function HomeView() {
  const sessionSeed = untrack(takePendingNewSessionSeed);
  const initialDraft = takeSessionDraft(null);
  const [text, setText] = createSignal(initialDraft?.text ?? "");
  const [quote, setQuote] = createSignal(sessionSeed?.quote ?? "");
  const [cursor, setCursor] = createSignal(0);
  const [slashStart, setSlashStart] = createSignal<number | null>(null);
  const [activeSlashIndex, setActiveSlashIndex] = createSignal(0);
  const attach = createImageAttachments({ enableFileDrop: true });
  onSettled(() => {
    attach.set(initialDraft?.images ?? []);
  });
  const noteFlow = createNoteFlow();
  const [cwd, setCwd] = createSignal(sessionSeed ? sessionSeed.cwd : "");
  const [agentKind, setAgentKind] = createSignal<AgentKind>(sessionSeed?.agentKind ?? lastUsed.agentKind());
  const [model, setModel] = createSignal(sessionSeed?.model ?? lastUsed.model(untrack(agentKind)));
  const [mode, setMode] = createSignal("build");
  const [busy, setBusy] = createSignal(false);
  const simpleMode = () => state.settings?.simpleMode !== false;
  const [auto, setAuto] = createSignal(localStorage.getItem(AUTO_MODE_KEY) === "1");
  const toggleAuto = (on: boolean) => {
    setAuto(on);
    localStorage.setItem(AUTO_MODE_KEY, on ? "1" : "0");
  };
  let scratchLoading = false;
  let submittingPrompt = false;
  let textareaRef: HTMLTextAreaElement | undefined;
  let slashMenuRef: HTMLDivElement | undefined;
  let historyMenuRef: HTMLDivElement | undefined;

  const resizeInput = () => {
    if (!textareaRef) return;
    textareaRef.style.height = "auto";
    textareaRef.style.height = Math.min(textareaRef.scrollHeight, 220) + "px";
  };

  createEffect(text, () => queueMicrotask(resizeInput));

  const updateSlashState = (el = textareaRef, allowOpen = false) => {
    if (!el) return;
    const value = el.value;
    const pos = el.selectionStart ?? value.length;
    setCursor(pos);
    if (slashStart() === null && !allowOpen) {
      setSlashStart(null);
      return;
    }
    const prefix = value.slice(0, pos);
    const start = Math.max(prefix.lastIndexOf(" "), prefix.lastIndexOf("\n"), prefix.lastIndexOf("\t")) + 1;
    const token = prefix.slice(start);
    setSlashStart(token.startsWith("/") ? start : null);
  };

  const slashQuery = createMemo(() => {
    const start = slashStart();
    if (start === null) return null;
    return text().slice(start + 1, cursor()).toLowerCase();
  });

  const slashSuggestions = createMemo(() => {
    const query = slashQuery();
    if (query === null) return [];
    return getSlashSuggestions(agentKind(), state.slashCommands[agentKind()] ?? [], query);
  });
  const [historyOpen, setHistoryOpen] = createSignal(false);
  const [activeHistoryIndex, setActiveHistoryIndex] = createSignal(0);

  createEffect(
    () => [promptHistory().length, activeHistoryIndex(), historyOpen()] as const,
    ([count, index, open]) => {
      if (index >= count) setActiveHistoryIndex(Math.max(0, count - 1));
      if (count === 0 && open) setHistoryOpen(false);
    },
  );

  createEffect(activeHistoryIndex, () => {
    historyMenuRef?.querySelector(".prompt-history-item.active")?.scrollIntoView({ block: "nearest" });
  });

  createEffect(
    () => {
      if (!historyOpen()) return false;
      void promptHistory().length;
      return true;
    },
    (open) => {
      if (!open) return;
      const sync = () => fitSlashMenuHeight(historyMenuRef, { maxHeight: 300 });
      const frame = requestAnimationFrame(sync);
      const host = textareaRef?.closest(".composer, .home-composer");
      const ro = host instanceof HTMLElement ? new ResizeObserver(sync) : undefined;
      if (host instanceof HTMLElement) ro?.observe(host);
      window.addEventListener("resize", sync);
      return () => {
        cancelAnimationFrame(frame);
        ro?.disconnect();
        window.removeEventListener("resize", sync);
      };
    },
  );

  createEffect(
    () => [slashSuggestions().length, activeSlashIndex()] as const,
    ([count, index]) => {
      if (index >= count) setActiveSlashIndex(Math.max(0, count - 1));
    },
  );

  createEffect(activeSlashIndex, () => {
    slashMenuRef?.querySelector(".slash-item.active")?.scrollIntoView({ block: "nearest" });
  });

  createEffect(
    () => {
      if (slashQuery() === null) return false;
      void slashSuggestions().length;
      return true;
    },
    (open) => {
      if (!open) return;
      const sync = () => fitSlashMenuHeight(slashMenuRef);
      const frame = requestAnimationFrame(sync);
      const host = textareaRef?.closest(".composer, .home-composer");
      const ro = host instanceof HTMLElement ? new ResizeObserver(sync) : undefined;
      if (host instanceof HTMLElement) ro?.observe(host);
      window.addEventListener("resize", sync);
      return () => {
        cancelAnimationFrame(frame);
        ro?.disconnect();
        window.removeEventListener("resize", sync);
      };
    },
  );

  const pickModel = (v: string) => {
    setModel(v);
    lastUsed.setModel(agentKind(), v);
  };
  const pickModelCombined = (next: AgentKind, m: string) => {
    if (next === agentKind()) {
      pickModel(m);
      return;
    }
    setAgentKind(next);
    setMode("build");
    void ensureModelOptions(next);
    void refreshSlashCommands(next);
    setModel(m);
  };

  onSettled(() =>
    watchAltWheel((delta) => {
      if (simpleMode()) return;
      const current = model() || resolveAvailableModel(agentKind(), "");
      const next = stepModelEffort(agentKind(), current, delta);
      if (next) pickModel(next);
    }),
  );

  createEffect(
    () => {
      const choices = modelChoices(agentKind());
      if (choices.length === 0) return;
      const current = model();
      const resolved = resolveAvailableModel(agentKind(), current);
      return resolved !== current ? resolved : undefined;
    },
    (resolved) => {
      if (resolved !== undefined) setModel(resolved);
    },
  );

  createEffect(
    () => agentKind(),
    (kind) => {
      if (kind) void ensureModelOptions(kind);
    },
  );

  const selectProject = (p: string) => {
    setCwd(p);
    if (isScratch(p)) localStorage.removeItem(LAST_NEW_THREAD_PROJECT_KEY);
    else localStorage.setItem(LAST_NEW_THREAD_PROJECT_KEY, p);
  };

  const insertShortcutText = (snippet: string, mayFocus: boolean): boolean => {
    if (!textareaRef) return false;
    const focused = document.activeElement === textareaRef;
    if (!focused && !mayFocus) return false;
    const start = focused ? (textareaRef.selectionStart ?? text().length) : text().length;
    const end = focused ? (textareaRef.selectionEnd ?? start) : text().length;
    const next = `${text().slice(0, start)}${snippet}${text().slice(end)}`;
    const nextCursor = start + snippet.length;
    setText(next);
    setCursor(nextCursor);
    queueMicrotask(() => {
      if (!textareaRef) return;
      textareaRef.focus();
      textareaRef.setSelectionRange(nextCursor, nextCursor);
      updateSlashState(textareaRef, true);
      resizeInput();
    });
    return true;
  };

  mountSessionShortcuts({
    allowedActions: ["selectProject", "selectModel", "insertText"],
    onInsertText: insertShortcutText,
    onSelectProject: (path) => {
      if (simpleMode()) return;
      void (async () => {
        try {
          if (!(await api.directoryExists(path))) {
            void message(`项目目录不存在：${path}`, { kind: "error" });
            return;
          }
        } catch {
          // ignore
        }
        selectProject(path);
      })();
    },
    onSelectModel: (next, m) => {
      if (simpleMode()) return;
      pickModelCombined(next, m);
    },
  });

  const ensureScratchProject = () => {
    if (cwd() || scratchLoading) return;
    scratchLoading = true;
    void api
      .scratchDir()
      .then((dir) => {
        if (!cwd()) selectProject(dir);
      })
      .finally(() => {
        scratchLoading = false;
      });
  };

  const restoreLastProject = async () => {
    const remembered = localStorage.getItem(LAST_NEW_THREAD_PROJECT_KEY)?.trim();
    if (remembered) {
      try {
        if (await api.directoryExists(remembered)) {
          selectProject(remembered);
          return;
        }
      } catch {
        // ignore
      }
      localStorage.removeItem(LAST_NEW_THREAD_PROJECT_KEY);
    }
    ensureScratchProject();
  };

  onSettled(() => {
    if (simpleMode()) return;
    if (!sessionSeed) {
      void restoreLastProject();
      return;
    }
    if (sessionSeed.freshScratch) {
      ensureScratchProject();
      return;
    }
    if (sessionSeed.cwd) selectProject(sessionSeed.cwd);
    else void restoreLastProject();
  });

  createEffect(
    () => state.homeComposerFocusAt,
    (at) => {
      if (at <= 0) return;
      const draft = takeSessionDraft(null);
      if (draft) {
        untrack(() => {
          const merged = [text(), draft.text].filter(Boolean).join("\n\n");
          setText(merged);
          setCursor(merged.length);
          attach.set([...attach.images(), ...draft.images]);
        });
      }
      queueMicrotask(() => textareaRef?.focus());
    },
  );
  onCleanup(() => {
    if (!submittingPrompt) {
      saveSessionDraft(null, text(), attach.images());
      rememberPromptDraft(text(), attach.images());
    }
  });

  const onInput = (e: InputEvent) => {
    const el = e.currentTarget as HTMLTextAreaElement;
    const typedSlash = e.inputType === "insertText" && e.data === "/";
    const trackingSlash = slashStart() !== null;
    setText(el.value);
    if (historyOpen()) setHistoryOpen(false);
    noteFlow.bump();
    if (typedSlash) void refreshSlashCommands(agentKind());
    updateSlashState(el, typedSlash || trackingSlash);
  };

  const composerPlaceholder = () => {
    if (simpleMode()) return "描述任务，Enter 发送 · Shift+Enter 换行";
    if (auto()) return "描述任务，自动选择项目与模型（Enter 发送 · Ctrl+Enter 临时会话）";
    if (cwd()) return "描述任务，Enter 发送 · Ctrl+Enter 临时会话";
    return "先选择一个项目目录…";
  };

  const submit = async (opts: { ephemeral?: boolean } = {}) => {
    const rawText = text();
    const t = rawText.trim();
    const quoted = quote().trim();
    const prompt = quoted ? `<nova_quote>\n${quoted}\n</nova_quote>\n\n${t}` : t;
    const images = attach.images();
    const simple = simpleMode();
    const autoMode = !simple && auto();
    if ((!t && images.length === 0) || busy() || (!cwd() && !autoMode && !simple)) return;
    submittingPrompt = true;
    rememberPromptHistory(t, images);
    setBusy(true);
    try {
      if (simple) {
        const targetModel =
          state.modelOptions.lyra?.serverSceneModels?.lightweight?.trim()
            ? resolveSimpleModeTarget(state.modelOptions.lyra.serverSceneModels)
            : sceneModel("lightweight");
        const scratch = await api.scratchDir();
        createThreadOptimistic(
          scratch,
          targetModel.agentKind,
          targetModel.model,
          "build",
          "",
          prompt,
          images,
          opts.ephemeral ?? false,
        );
      } else if (!autoMode && !isSupportedAgentKind(agentKind())) {
        throw new Error("此后端已移除，请先选择 Lyra 模型后再发送");
      } else if (autoMode) {
        const { agentKind: autoKind, model: autoModel } = sceneModel("lightweight");
        createThreadOptimistic(
          await api.scratchDir(),
          autoKind,
          autoModel,
          mode(),
          "",
          prompt,
          images,
          opts.ephemeral ?? false,
          "lightweight",
        );
      } else {
        const ephemeral = opts.ephemeral ?? false;
        if (!ephemeral) lastUsed.setModel(agentKind(), model());
        createThreadOptimistic(cwd(), agentKind(), model(), mode(), "", prompt, images, ephemeral);
      }
      setText("");
      setQuote("");
      setSlashStart(null);
      attach.clear();
      if (textareaRef) textareaRef.style.height = "auto";
      submittingPrompt = false;
    } catch (error) {
      submittingPrompt = false;
      await message(String(error), { kind: "error" });
    } finally {
      setBusy(false);
    }
  };

  const insertSlashSuggestion = (item: SlashSuggestion) => {
    const start = slashStart();
    if (start === null) return;
    const pos = cursor();
    const insert = item.insertText.endsWith(" ") ? item.insertText : `${item.insertText} `;
    const next = `${text().slice(0, start)}${insert}${text().slice(pos)}`;
    const nextCursor = start + insert.length;
    setText(next);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const insertHistoryItem = (item: PromptHistoryItem) => {
    const nextCursor = item.text.length;
    setText(item.text);
    attach.set(item.images ?? []);
    setHistoryOpen(false);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const restoreDraft = () => {
    const draft = takePromptDraft();
    if (!draft) return false;
    const nextCursor = draft.text.length;
    setText(draft.text);
    attach.set(draft.images);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
    return true;
  };

  let pasteAsPaths = false;
  let pastePathsSeq = 0;
  const insertClipboardFilePaths = (data?: DataTransfer | null) => {
    const seq = ++pastePathsSeq;
    void resolveClipboardFilePaths(data).then((paths) => {
      if (seq !== pastePathsSeq || paths.length === 0) return;
      insertShortcutText(paths.join("\n"), true);
    });
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (isPasteFilePathsShortcut(e)) {
      e.preventDefault();
      e.stopPropagation();
      pasteAsPaths = true;
      insertClipboardFilePaths();
      queueMicrotask(() => {
        pasteAsPaths = false;
      });
      return;
    }
    const suggestions = slashSuggestions();
    const history = promptHistory();
    if (historyOpen() && history.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveHistoryIndex((i) => (i + 1) % history.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveHistoryIndex((i) => (i - 1 + history.length) % history.length);
        return;
      }
      if (
        e.key === "Tab" ||
        (e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.isComposing)
      ) {
        e.preventDefault();
        insertHistoryItem(history[activeHistoryIndex()] ?? history[0]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setHistoryOpen(false);
        return;
      }
    }
    if (slashQuery() !== null && suggestions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i + 1) % suggestions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i - 1 + suggestions.length) % suggestions.length);
        return;
      }
      if (
        e.key === "Tab" ||
        (e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.isComposing)
      ) {
        e.preventDefault();
        insertSlashSuggestion(suggestions[activeSlashIndex()] ?? suggestions[0]);
        return;
      }
    }
    if (e.key === "Escape" && slashQuery() !== null) {
      e.preventDefault();
      setSlashStart(null);
      return;
    }

    if (e.key === "ArrowUp" && !text().trim() && attach.images().length === 0 && history.length > 0) {
      e.preventDefault();
      setSlashStart(null);
      setActiveHistoryIndex(0);
      setHistoryOpen(true);
      return;
    }
    if (e.key === "ArrowDown" && !text().trim() && attach.images().length === 0 && restoreDraft()) {
      e.preventDefault();
      return;
    }
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      void submit({ ephemeral: e.ctrlKey || e.metaKey });
    }
  };

  const recent = createMemo(() =>
    state.threads.filter((t) => !t.experienceThread && !t.employeeThread).slice(0, 6),
  );

  return (
    <main class="home">
      <div class="home-center">
        <header class="home-intro">
          <div class="home-eyebrow">
            <IconLogo size={24} class="home-logo" />
            <span>NOVA LITE</span>
            <span class="home-eyebrow-sep" aria-hidden="true" />
            <span class="home-eyebrow-mode">
              {state.theme === "ink-light" ? "BLUEPRINT · 工程图纸" : "CELESTIAL · 星座观测"}
            </span>
          </div>
          <h1 class="home-title">让想法，从这里开始。</h1>
          <p class="home-description">
            {simpleMode()
              ? "描述任务，和 Nova 一起把想法变成现实。"
              : "选择项目，描述任务，和 Nova 一起把想法变成现实。"}
          </p>
        </header>

        <div class={["home-composer", { "is-dragging": attach.dragging() }]}>
          <noteFlow.Notes />
          <ImageAttachmentStrip images={attach.images()} onRemove={attach.remove} />
          <Show when={quote()}>
            <div class="clue-context-chip" title={quote()}>
              <IconClue size={13} />
              <span class="clue-context-label">会话引用</span>
              <span class="clue-context-separator" aria-hidden="true" />
              <span class="clue-context-title">{quote()}</span>
              <button
                type="button"
                aria-label="移除会话引用"
                title="移除会话引用"
                onClick={() => setQuote("")}
              >
                <IconX size={12} />
              </button>
            </div>
          </Show>
          <Show when={slashQuery() !== null}>
            <div ref={slashMenuRef} class="slash-menu">
              <div class="slash-menu-head">{agentLabel(agentKind())} commands</div>
              <Show
                when={slashSuggestions().length > 0}
                fallback={<div class="slash-empty">暂无可用项</div>}
              >
                <For each={slashSuggestions()}>
                  {(item, index) => (
                    <button
                      type="button"
                      class={{ "slash-item": true, active: index() === activeSlashIndex() }}
                      onMouseEnter={() => setActiveSlashIndex(index())}
                      onMouseDown={(e) => {
                        e.preventDefault();
                        insertSlashSuggestion(item);
                      }}
                    >
                      <span class="slash-title">{item.title}</span>
                      <span class="slash-detail">{item.detail}</span>
                      <span class="slash-kind">{item.kind}</span>
                    </button>
                  )}
                </For>
              </Show>
            </div>
          </Show>
          <Show when={historyOpen()}>
            <div ref={historyMenuRef} class="slash-menu prompt-history-menu">
              <div class="slash-menu-head">历史输入</div>
              <For each={promptHistory()}>
                {(item, index) => (
                  <button
                    type="button"
                    class={{ "prompt-history-item": true, active: index() === activeHistoryIndex() }}
                    onMouseEnter={() => setActiveHistoryIndex(index())}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      insertHistoryItem(item);
                    }}
                  >
                    <span class="prompt-history-text">{item.text}</span>
                    <Show when={item.images.length > 0}>
                      <span class="prompt-history-attach" title={`${item.images.length} 个附件`}>
                        <IconFile size={12} />
                        {item.images.length}
                      </span>
                    </Show>
                  </button>
                )}
              </For>
            </div>
          </Show>
          <div class="composer-input-wrap">
            <textarea
              ref={textareaRef}
              class="composer-input"
              placeholder={composerPlaceholder()}
              rows={3}
              value={text()}
              onInput={onInput}
              onKeyDown={onKeyDown}
              onClick={(e) => updateSlashState(e.currentTarget)}
              onKeyUp={(e) => updateSlashState(e.currentTarget)}
              onPaste={(event) => {
                const asPaths = pasteAsPaths;
                pasteAsPaths = false;
                if (asPaths) {
                  event.preventDefault();
                  insertClipboardFilePaths(event.clipboardData);
                  return;
                }
                attach.onPaste(event);
              }}
            />
          </div>
          <div class="composer-bar">
            <Show when={!simpleMode()}>
              <label
                class="pill composer-auto"
                title="以轻量化模型开局，按需把编码或剑来工作交给对应场景模型"
              >
                <input
                  type="checkbox"
                  role="switch"
                  aria-label="自动模式"
                  checked={auto()}
                  onChange={(e) => toggleAuto(e.currentTarget.checked)}
                />
                <SwitchGlyph mark="auto" />
              </label>
            </Show>
            <label
              class="pill composer-auto"
              title="chrome 工具改用带本机登录态和 Nova 扩展的无头浏览器，第一次打开页面时在侧栏同步画面"
            >
              <input
                type="checkbox"
                role="switch"
                aria-label="无头浏览器"
                checked={!!state.settings?.headlessBrowserEnabled}
                onChange={(e) => setHeadlessBrowserEnabled(e.currentTarget.checked)}
              />
              <SwitchGlyph mark="browser" />
            </label>
            <Show when={!auto() && !simpleMode()}>
              <ProjectPicker value={cwd()} onChange={selectProject} portal />
              <ModelPicker
                agentKind={agentKind()}
                agentKinds={enabledAgentKinds()}
                model={model()}
                onPickModel={pickModelCombined}
                anchorTo=".home-composer"
                disabled={busy()}
                favorites
              />
            </Show>
            <div class="composer-actions">
              <button
                class="composer-btn send"
                disabled={
                  (!text().trim() && attach.images().length === 0) ||
                  (!cwd() && !auto() && !simpleMode()) ||
                  busy()
                }
                onClick={(e) => void submit({ ephemeral: e.ctrlKey || e.metaKey })}
                title="发送（Enter）· Ctrl+Enter 临时会话"
              >
                <IconSend size={16} />
              </button>
            </div>
          </div>
        </div>

        <Show when={recent().length > 0}>
          <div class="recent">
            <div class="recent-label">
              <span>最近会话</span>
              <span class="recent-count">{recent().length}</span>
            </div>
            <div class="recent-grid">
              <For each={recent()}>
                {(t) => (
                  <button
                    class="recent-item"
                    onClick={() =>
                      void openThread(
                        latestFireStage(
                          state.threads,
                          t,
                          (id) => !!state.running[id],
                          (id) => state.unreadTurns[id] ?? 0,
                          "running",
                        )?.id ?? t.id,
                      )
                    }
                  >
                    <div class="recent-item-top">
                      <TypewriterText
                        class="recent-title"
                        text={t.title}
                        title={t.title}
                        animate={state.titleTyping[t.id]}
                      />
                      <Show when={!simpleMode()}>
                        <Show when={t.autoScene && !t.employeeThread}>
                          <span class="agent-badge auto-mode-badge" title="自动模式会话">
                            自动
                          </span>
                        </Show>
                        <span class={`agent-badge ${t.agentKind}`}>{agentLabel(t.agentKind)}</span>
                      </Show>
                    </div>
                    <Show when={!simpleMode()}>
                      <div class="recent-item-sub">
                        <IconFolder size={12} />
                        <span class="recent-cwd">{t.cwd}</span>
                      </div>
                    </Show>
                  </button>
                )}
              </For>
            </div>
          </div>
        </Show>
      </div>
    </main>
  );
}
