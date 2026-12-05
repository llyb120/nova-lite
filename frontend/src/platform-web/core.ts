import { authHeaders, ensureAuthSession, extractHttpError } from "./auth";

export class Channel<T = unknown> {
  onmessage: (response: T) => void = () => {};
  toJSON(): string {
    return "__WEB_CHANNEL__";
  }
}

export async function invoke<T = unknown>(
  cmd: string,
  args?: Record<string, unknown>,
): Promise<T> {
  await ensureAuthSession();
  const resp = await fetch(`/api/invoke/${encodeURIComponent(cmd)}`, {
    method: "POST",
    credentials: "same-origin",
    headers: {
      "Content-Type": "application/json",
      ...authHeaders(),
    },
    body: JSON.stringify(args ?? {}),
  });

  if (!resp.ok) {
    const errMsg = await extractHttpError(resp, `RPC ${cmd} failed (${resp.status})`);
    throw errMsg;
  }

  if (resp.status === 204) {
    return undefined as T;
  }

  const text = await resp.text();
  if (!text) {
    return undefined as T;
  }
  return JSON.parse(text) as T;
}

/**
 * 将本地绝对路径映射为后端 `/api/asset` 受保护资源 URL。
 * 鉴权依靠 `/api/auth/session` 下发的 HttpOnly SameSite=Strict Cookie，不把 Bearer Token 塞进 URL。
 */
export function convertFileSrc(filePath: string, _protocol?: string): string {
  if (!filePath) return "";
  if (/^(?:https?:|data:|blob:|\/api\/asset\?)/i.test(filePath)) {
    return filePath;
  }
  return `/api/asset?path=${encodeURIComponent(filePath)}`;
}
