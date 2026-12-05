/* @refresh reload */
import { render } from "@solidjs/web";
import { Errored } from "solid-js";
import { ensureAuthSession } from "./platform-web/auth";

// 在挂载界面与加载图片资源前先完成启动 Token 抹除与 Session Cookie 建链。
await ensureAuthSession();

const [{ default: App }, { initTheme, migrateLocalModelSelections }, { SolidErrorDialog }] = await Promise.all([
  import("./App"),
  import("./store"),
  import("./components/SolidErrorDialog"),
  import("./app.css"),
  import("@fontsource-variable/inter"),
  import("@fontsource-variable/jetbrains-mono"),
]);

initTheme();
await migrateLocalModelSelections();

render(
  () => (
    <Errored fallback={(error) => <SolidErrorDialog error={error} />}>
      <App />
    </Errored>
  ),
  document.getElementById("root")!,
);
