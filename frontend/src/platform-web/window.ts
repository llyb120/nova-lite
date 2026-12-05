export type UnlistenFn = () => void;

export interface WebWindow {
  readonly label: string;
  isMaximized(): Promise<boolean>;
  maximize(): Promise<void>;
  unmaximize(): Promise<void>;
  toggleMaximize(): Promise<void>;
  minimize(): Promise<void>;
  close(): Promise<void>;
  show(): Promise<void>;
  hide(): Promise<void>;
  setFocus(): Promise<void>;
  startDragging(): Promise<void>;
  setTitle(title: string): Promise<void>;
  onResized(cb: () => void): Promise<UnlistenFn>;
  onFocusChanged(cb: (event: { payload: boolean }) => void): Promise<UnlistenFn>;
  onCloseRequested(cb: (event: { preventDefault: () => void }) => void): Promise<UnlistenFn>;
}

const currentWindow: WebWindow = {
  label: "main",
  async isMaximized() {
    if (typeof window === "undefined") return false;
    return (
      window.outerWidth >= window.screen.availWidth &&
      window.outerHeight >= window.screen.availHeight
    );
  },
  async maximize() {
    // Supermium --app 模式由 Win32 原生标题栏管理窗口状态
  },
  async unmaximize() {},
  async toggleMaximize() {},
  async minimize() {},
  async close() {
    if (typeof window !== "undefined") window.close();
  },
  async show() {},
  async hide() {},
  async setFocus() {
    if (typeof window !== "undefined") window.focus();
  },
  async startDragging() {},
  async setTitle(title: string) {
    if (typeof document !== "undefined") document.title = title;
  },
  async onResized(cb: () => void) {
    if (typeof window === "undefined") return () => {};
    window.addEventListener("resize", cb);
    return () => window.removeEventListener("resize", cb);
  },
  async onFocusChanged(cb: (event: { payload: boolean }) => void) {
    if (typeof window === "undefined") return () => {};
    const onFocus = () => cb({ payload: true });
    const onBlur = () => cb({ payload: false });
    window.addEventListener("focus", onFocus);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("blur", onBlur);
    };
  },
  async onCloseRequested(_cb) {
    return () => {};
  },
};

export function getCurrentWindow(): WebWindow {
  return currentWindow;
}
