const TOKEN_STORAGE_KEY = "nova_lite_auth_token";

let cachedToken: string | null = null;
let sessionPromise: Promise<void> | null = null;

function extractTokenFromLocation(): string | null {
  if (typeof window === "undefined") return null;

  let extracted: string | null = null;
  const url = new URL(window.location.href);
  let urlChanged = false;

  // 1. 优先从 URL hash 读取 `#token=<auth_token>`（支持 #token=... 或 #k=v&token=...）
  const rawHash = url.hash.startsWith("#") ? url.hash.slice(1) : "";
  if (rawHash) {
    const hashParams = new URLSearchParams(rawHash);
    const hashToken = hashParams.get("token")?.trim();
    if (hashToken) {
      extracted = hashToken;
      hashParams.delete("token");
      const remaining = hashParams.toString();
      url.hash = remaining ? `#${remaining}` : "";
      urlChanged = true;
    }
  }

  // 2. 兼容 query 参数 `?token=<auth_token>`
  const queryToken = url.searchParams.get("token")?.trim();
  if (queryToken) {
    if (!extracted) extracted = queryToken;
    url.searchParams.delete("token");
    urlChanged = true;
  }

  if (urlChanged) {
    try {
      const cleaned = `${url.pathname}${url.search}${url.hash}`;
      window.history.replaceState(window.history.state, "", cleaned);
    } catch {
      // 忽略沙箱/非标准 history 环境下的 replaceState 失败
    }
  }

  return extracted;
}

function initToken(): string {
  if (cachedToken !== null) return cachedToken;
  const fromUrl = extractTokenFromLocation();
  if (fromUrl) {
    cachedToken = fromUrl;
    try {
      sessionStorage.setItem(TOKEN_STORAGE_KEY, fromUrl);
    } catch {
      // ignore storage quota / privacy mode errors
    }
    return fromUrl;
  }
  try {
    const stored = sessionStorage.getItem(TOKEN_STORAGE_KEY)?.trim() ?? "";
    cachedToken = stored;
    return stored;
  } catch {
    cachedToken = "";
    return "";
  }
}

export function getAuthToken(): string {
  return initToken();
}

export function authHeaders(): Record<string, string> {
  const token = getAuthToken();
  return token ? { Authorization: `Bearer ${token}` } : {};
}

/**
 * 将 URL 传入的启动 Token 换取 HttpOnly + SameSite=Strict Session Cookie，
 * 供 `<img>` 访问 `/api/asset` 与 `beforeunload` 的 `sendBeacon("/api/shutdown")` 鉴权使用。
 */
export function ensureAuthSession(): Promise<void> {
  if (sessionPromise) return sessionPromise;
  const token = getAuthToken();
  if (typeof window === "undefined" || !token) {
    sessionPromise = Promise.resolve();
    return sessionPromise;
  }
  sessionPromise = fetch("/api/auth/session", {
    method: "POST",
    credentials: "same-origin",
    headers: {
      Authorization: `Bearer ${token}`,
    },
  })
    .then((resp) => {
      if (!resp.ok) {
        sessionPromise = null;
      }
    })
    .catch((err) => {
      sessionPromise = null;
      console.warn("[platform-web] /api/auth/session failed", err);
    });
  return sessionPromise;
}

export async function extractHttpError(resp: Response, fallback: string): Promise<string> {
  const text = await resp.text().catch(() => "");
  if (text) {
    try {
      const parsed = JSON.parse(text) as { error?: unknown; message?: unknown };
      if (typeof parsed?.error === "string" && parsed.error.trim()) return parsed.error;
      if (typeof parsed?.message === "string" && parsed.message.trim()) return parsed.message;
    } catch {
      // 非 JSON 响应，直接返回纯文本
    }
    return text.trim();
  }
  return fallback;
}

// 模块加载时立即提取并抹除 URL 中的 token，同时尽早建立 Session Cookie。
initToken();
void ensureAuthSession();
