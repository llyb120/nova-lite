import { authHeaders, ensureAuthSession, extractHttpError } from "./auth";

export interface DialogFilter {
  name: string;
  extensions: string[];
}

export interface OpenDialogOptions {
  directory?: boolean;
  multiple?: boolean;
  title?: string;
  defaultPath?: string;
  filters?: DialogFilter[];
}

export interface SaveDialogOptions {
  title?: string;
  defaultPath?: string;
  filters?: DialogFilter[];
}

export type DialogKind = "info" | "warning" | "error";

export interface MessageDialogOptions {
  title?: string;
  kind?: DialogKind;
  okLabel?: string;
  cancelLabel?: string;
}

function normalizeOptions(
  options?: string | MessageDialogOptions,
): MessageDialogOptions {
  if (typeof options === "string") return { title: options };
  return options ?? {};
}

function showWebDialog(
  text: string,
  mode: "message" | "confirm",
  rawOptions?: string | MessageDialogOptions,
): Promise<boolean> {
  const opts = normalizeOptions(rawOptions);
  if (typeof document === "undefined" || !document.body) {
    if (mode === "confirm") return Promise.resolve(window.confirm(text));
    window.alert(text);
    return Promise.resolve(true);
  }

  return new Promise<boolean>((resolve) => {
    const backdrop = document.createElement("div");
    backdrop.className = "modal-backdrop";
    backdrop.style.zIndex = "9999";

    const modal = document.createElement("div");
    modal.className = "modal";
    modal.setAttribute("role", mode === "confirm" ? "alertdialog" : "dialog");
    modal.setAttribute("aria-modal", "true");
    modal.style.width = "420px";
    modal.style.maxWidth = "calc(100vw - 32px)";

    const head = document.createElement("div");
    head.className = "modal-head";
    const titleSpan = document.createElement("span");
    const defaultTitle =
      opts.kind === "error"
        ? "错误"
        : opts.kind === "warning"
          ? "确认"
          : mode === "confirm"
            ? "确认"
            : "提示";
    titleSpan.textContent = opts.title || defaultTitle;
    head.appendChild(titleSpan);

    const body = document.createElement("div");
    body.className = "modal-body";
    const p = document.createElement("p");
    p.style.margin = "0";
    p.style.whiteSpace = "pre-wrap";
    p.style.wordBreak = "break-word";
    p.style.lineHeight = "1.6";
    if (opts.kind === "error") {
      p.style.color = "var(--red, #e06c75)";
    }
    p.textContent = text;
    body.appendChild(p);

    const foot = document.createElement("div");
    foot.className = "modal-foot";

    let settled = false;
    const finish = (result: boolean) => {
      if (settled) return;
      settled = true;
      window.removeEventListener("keydown", onKeyDown, true);
      backdrop.remove();
      resolve(result);
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        finish(false);
      } else if (e.key === "Enter" && !e.isComposing) {
        e.preventDefault();
        e.stopPropagation();
        finish(true);
      }
    };

    if (mode === "confirm") {
      const cancelBtn = document.createElement("button");
      cancelBtn.type = "button";
      cancelBtn.className = "btn secondary";
      cancelBtn.textContent = opts.cancelLabel || "取消";
      cancelBtn.addEventListener("click", () => finish(false));
      foot.appendChild(cancelBtn);
    }

    const okBtn = document.createElement("button");
    okBtn.type = "button";
    okBtn.className = opts.kind === "warning" && mode === "confirm" ? "btn danger" : "btn primary";
    okBtn.textContent = opts.okLabel || "确定";
    okBtn.addEventListener("click", () => finish(true));
    foot.appendChild(okBtn);

    backdrop.addEventListener("mousedown", (e) => {
      if (e.target === backdrop) finish(false);
    });

    modal.appendChild(head);
    modal.appendChild(body);
    modal.appendChild(foot);
    backdrop.appendChild(modal);
    document.body.appendChild(backdrop);

    window.addEventListener("keydown", onKeyDown, true);
    queueMicrotask(() => okBtn.focus());
  });
}

export async function open(
  options?: OpenDialogOptions,
): Promise<string | string[] | null> {
  await ensureAuthSession();
  const resp = await fetch("/api/dialog/open", {
    method: "POST",
    credentials: "same-origin",
    headers: {
      "Content-Type": "application/json",
      ...authHeaders(),
    },
    body: JSON.stringify({
      directory: !!options?.directory,
      multiple: !!options?.multiple,
      title: options?.title ?? null,
      defaultPath: options?.defaultPath ?? null,
      filters: options?.filters ?? [],
    }),
  });
  if (!resp.ok) {
    throw await extractHttpError(resp, `打开文件对话框失败 (${resp.status})`);
  }
  const data = (await resp.json()) as unknown;
  if (data === null || typeof data === "string" || Array.isArray(data)) {
    return data as string | string[] | null;
  }
  if (data && typeof data === "object") {
    const obj = data as { paths?: unknown; path?: unknown };
    if (Array.isArray(obj.paths)) return obj.paths as string[];
    if (typeof obj.path === "string" || obj.path === null) return obj.path;
  }
  return null;
}

export async function save(options?: SaveDialogOptions): Promise<string | null> {
  await ensureAuthSession();
  const resp = await fetch("/api/dialog/save", {
    method: "POST",
    credentials: "same-origin",
    headers: {
      "Content-Type": "application/json",
      ...authHeaders(),
    },
    body: JSON.stringify({
      title: options?.title ?? null,
      defaultPath: options?.defaultPath ?? null,
      filters: options?.filters ?? [],
    }),
  });
  if (!resp.ok) {
    throw await extractHttpError(resp, `保存文件对话框失败 (${resp.status})`);
  }
  const data = (await resp.json()) as unknown;
  if (data === null || typeof data === "string") return data;
  if (data && typeof data === "object" && "path" in data) {
    const p = (data as { path?: unknown }).path;
    return typeof p === "string" ? p : null;
  }
  return null;
}

export async function confirm(
  msg: string,
  options?: string | MessageDialogOptions,
): Promise<boolean> {
  return showWebDialog(msg, "confirm", options);
}

export async function message(
  msg: string,
  options?: string | MessageDialogOptions,
): Promise<void> {
  await showWebDialog(msg, "message", options);
}
