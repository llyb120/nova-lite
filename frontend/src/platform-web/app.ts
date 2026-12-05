import pkg from "../../package.json";

let cachedVersionPromise: Promise<string> | null = null;

export function getVersion(): Promise<string> {
  if (cachedVersionPromise) return cachedVersionPromise;
  cachedVersionPromise = fetch("/api/health", {
    method: "GET",
    credentials: "same-origin",
  })
    .then(async (resp) => {
      if (!resp.ok) return pkg.version;
      const data = (await resp.json()) as { version?: unknown };
      return typeof data?.version === "string" && data.version.trim()
        ? data.version.trim()
        : pkg.version;
    })
    .catch(() => pkg.version);
  return cachedVersionPromise;
}

export async function getName(): Promise<string> {
  return "Nova Lite";
}
