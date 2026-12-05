import { authHeaders, ensureAuthSession, extractHttpError } from "./auth";
import type { UnlistenFn } from "./event";

export interface PhysicalPosition {
  x: number;
  y: number;
}

export type DragDropEvent =
  | { type: "enter"; paths: string[]; position: PhysicalPosition }
  | { type: "over"; position: PhysicalPosition }
  | { type: "drop"; paths: string[]; position: PhysicalPosition }
  | { type: "leave" };

export type DragDropHandler = (event: { payload: DragDropEvent }) => void;

const handlers = new Set<DragDropHandler>();
let domBound = false;
let dragDepth = 0;

function hasFiles(e: DragEvent): boolean {
  const types = e.dataTransfer?.types;
  if (!types) return false;
  return Array.from(types).includes("Files");
}

function physicalPosition(e: DragEvent): PhysicalPosition {
  const dpr = typeof window !== "undefined" && window.devicePixelRatio ? window.devicePixelRatio : 1;
  return { x: e.clientX * dpr, y: e.clientY * dpr };
}

function emitDragDrop(payload: DragDropEvent) {
  for (const fn of [...handlers]) {
    try {
      fn({ payload });
    } catch (err) {
      console.error("[platform-web] onDragDropEvent handler error:", err);
    }
  }
}

async function uploadDroppedFile(file: File): Promise<string | null> {
  await ensureAuthSession();
  const safeName = file.name || "upload.bin";
  // 使用 multipart/form-data 传输，天然支持 UTF-8 中文文件名，且后端 axum multipart 路由直接解析。
  const form = new FormData();
  form.append("file", file, safeName);
  const resp = await fetch("/api/upload", {
    method: "POST",
    credentials: "same-origin",
    headers: {
      ...authHeaders(),
    },
    body: form,
  });
  if (!resp.ok) {
    const errMsg = await extractHttpError(resp, `上传失败 (${resp.status})`);
    console.error("[platform-web] upload failed:", errMsg);
    return null;
  }
  const data = (await resp.json()) as { path?: unknown };
  return typeof data?.path === "string" && data.path ? data.path : null;
}

function onDragEnter(e: DragEvent) {
  if (!hasFiles(e)) return;
  e.preventDefault();
  dragDepth += 1;
  if (dragDepth === 1) {
    emitDragDrop({ type: "enter", paths: [], position: physicalPosition(e) });
  }
}

function onDragOver(e: DragEvent) {
  if (!hasFiles(e)) return;
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
  emitDragDrop({ type: "over", position: physicalPosition(e) });
}

function onDragLeave(e: DragEvent) {
  if (!hasFiles(e)) return;
  dragDepth = Math.max(0, dragDepth - 1);
  if (dragDepth === 0) {
    emitDragDrop({ type: "leave" });
  }
}

function onDrop(e: DragEvent) {
  if (!hasFiles(e)) return;
  e.preventDefault();
  dragDepth = 0;
  const position = physicalPosition(e);
  const files = Array.from(e.dataTransfer?.files ?? []);
  if (files.length === 0) {
    emitDragDrop({ type: "leave" });
    return;
  }
  void Promise.all(files.map(uploadDroppedFile)).then((results) => {
    const paths = results.filter((p): p is string => typeof p === "string" && p.length > 0);
    if (paths.length > 0) {
      emitDragDrop({ type: "drop", paths, position });
    } else {
      emitDragDrop({ type: "leave" });
    }
  });
}

function bindDomEvents() {
  if (domBound || typeof window === "undefined") return;
  domBound = true;
  window.addEventListener("dragenter", onDragEnter);
  window.addEventListener("dragover", onDragOver);
  window.addEventListener("dragleave", onDragLeave);
  window.addEventListener("drop", onDrop);
}

function unbindDomEventsIfIdle() {
  if (!domBound || handlers.size > 0 || typeof window === "undefined") return;
  domBound = false;
  dragDepth = 0;
  window.removeEventListener("dragenter", onDragEnter);
  window.removeEventListener("dragover", onDragOver);
  window.removeEventListener("dragleave", onDragLeave);
  window.removeEventListener("drop", onDrop);
}

export interface WebWebview {
  readonly label: string;
  onDragDropEvent(handler: DragDropHandler): Promise<UnlistenFn>;
}

const currentWebview: WebWebview = {
  label: "main",
  async onDragDropEvent(handler: DragDropHandler): Promise<UnlistenFn> {
    handlers.add(handler);
    bindDomEvents();
    return () => {
      handlers.delete(handler);
      unbindDomEventsIfIdle();
    };
  },
};

export function getCurrentWebview(): WebWebview {
  return currentWebview;
}
