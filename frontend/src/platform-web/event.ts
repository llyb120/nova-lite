import { ensureAuthSession, getAuthToken } from "./auth";

export type UnlistenFn = () => void;

export interface Event<T> {
  event: string;
  id: number;
  payload: T;
}

export type EventCallback<T> = (event: Event<T>) => void;

const listeners = new Map<string, Set<EventCallback<unknown>>>();

let ws: WebSocket | null = null;
let connecting = false;
let reconnectTimer: number | undefined;
let heartbeatTimer: number | undefined;
let reconnectAttempt = 0;
let eventSeq = 0;
let unloadHookInstalled = false;
let unloading = false;

const HEARTBEAT_INTERVAL_MS = 20_000;
const BASE_RECONNECT_MS = 300;
const MAX_RECONNECT_MS = 5_000;

function stopHeartbeat() {
  if (heartbeatTimer !== undefined) {
    window.clearInterval(heartbeatTimer);
    heartbeatTimer = undefined;
  }
}

function startHeartbeat(socket: WebSocket) {
  stopHeartbeat();
  heartbeatTimer = window.setInterval(() => {
    if (socket.readyState === WebSocket.OPEN) {
      try {
        socket.send(JSON.stringify({ type: "ping" }));
      } catch {
        // 忽略发送失败，onclose 会接管重连
      }
    }
  }, HEARTBEAT_INTERVAL_MS);
}

function dispatchLocal(eventName: string, payload: unknown) {
  const event: Event<unknown> = {
    event: eventName,
    id: ++eventSeq,
    payload,
  };
  const specific = listeners.get(eventName);
  if (specific) {
    for (const cb of [...specific]) {
      try {
        cb(event);
      } catch (err) {
        console.error(`[platform-web] event listener "${eventName}" error:`, err);
      }
    }
  }
  const wildcard = listeners.get("*");
  if (wildcard) {
    for (const cb of [...wildcard]) {
      try {
        cb(event);
      } catch (err) {
        console.error(`[platform-web] wildcard listener error:`, err);
      }
    }
  }
}

function installBeforeUnloadHook() {
  if (unloadHookInstalled || typeof window === "undefined") return;
  unloadHookInstalled = true;
  window.addEventListener("beforeunload", () => {
    unloading = true;
    stopHeartbeat();
    if (reconnectTimer !== undefined) {
      window.clearTimeout(reconnectTimer);
      reconnectTimer = undefined;
    }
    try {
      const token = getAuthToken();
      const url = token ? `/api/shutdown?token=${encodeURIComponent(token)}` : "/api/shutdown";
      const body = new Blob(["{}"], { type: "application/json" });
      navigator.sendBeacon?.(url, body);
    } catch {
      // 忽略卸载阶段异常
    }
  });
}

function scheduleReconnect() {
  if (unloading || reconnectTimer !== undefined) return;
  const delay = Math.min(MAX_RECONNECT_MS, BASE_RECONNECT_MS * 2 ** Math.min(reconnectAttempt, 5));
  reconnectAttempt += 1;
  reconnectTimer = window.setTimeout(() => {
    reconnectTimer = undefined;
    connectWebSocket();
  }, delay);
}

function connectWebSocket() {
  if (typeof window === "undefined" || unloading) return;
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
  if (connecting) return;

  installBeforeUnloadHook();
  connecting = true;

  void ensureAuthSession().finally(() => {
    if (unloading) {
      connecting = false;
      return;
    }
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const token = getAuthToken();
    const qs = token ? `?token=${encodeURIComponent(token)}` : "";
    const url = `${protocol}//${window.location.host}/api/events${qs}`;

    try {
      const socket = new WebSocket(url);
      ws = socket;

      socket.onopen = () => {
        connecting = false;
        reconnectAttempt = 0;
        startHeartbeat(socket);
      };

      socket.onmessage = (msg) => {
        if (typeof msg.data !== "string") return;
        let parsed: { event?: unknown; payload?: unknown; type?: unknown };
        try {
          parsed = JSON.parse(msg.data) as { event?: unknown; payload?: unknown; type?: unknown };
        } catch {
          return;
        }
        if (parsed?.type === "pong" || parsed?.type === "ping") return;
        if (typeof parsed?.event === "string" && parsed.event) {
          dispatchLocal(parsed.event, parsed.payload);
        }
      };

      socket.onerror = () => {
        // onclose 会统一处理重连
      };

      socket.onclose = () => {
        connecting = false;
        if (ws === socket) ws = null;
        stopHeartbeat();
        scheduleReconnect();
      };
    } catch {
      connecting = false;
      scheduleReconnect();
    }
  });
}

export async function listen<T>(
  event: string,
  handler: EventCallback<T>,
): Promise<UnlistenFn> {
  let set = listeners.get(event);
  if (!set) {
    set = new Set();
    listeners.set(event, set);
  }
  const cb = handler as EventCallback<unknown>;
  set.add(cb);
  connectWebSocket();
  return () => {
    const bucket = listeners.get(event);
    if (!bucket) return;
    bucket.delete(cb);
    if (bucket.size === 0) listeners.delete(event);
  };
}

export async function once<T>(
  event: string,
  handler: EventCallback<T>,
): Promise<UnlistenFn> {
  let unlisten: UnlistenFn | null = null;
  let fired = false;
  unlisten = await listen<T>(event, (ev) => {
    if (fired) return;
    fired = true;
    unlisten?.();
    handler(ev);
  });
  return () => {
    fired = true;
    unlisten?.();
  };
}

export async function emit(event: string, payload?: unknown): Promise<void> {
  dispatchLocal(event, payload);
}
