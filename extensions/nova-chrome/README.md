# Nova Chrome 独立扩展（v0.2.13 · Nova Lite / Win7 + Supermium）

扩展独立安装和发布。Nova Lite 的 `browser_*` 工具通过持久化本地 WebSocket（支持二进制截图帧与即时取消）与本扩展通信，复用用户 Supermium / Chrome 的登录态与标签页；并在被操作页面内渲染 Top-Layer 虚拟鼠标指针完成所有点击、聚焦输入、悬停、拖拽与滚动操作。

## 安装与自动连接

1. **推荐（Supermium / Chrome 109 免点击加载）**：通过 Nova Lite 提供的「启动受控浏览器」入口，或以 `--load-extension=<扩展目录> --user-data-dir=<独立配置目录>` 启动 Supermium，即可免手动点击直接加载扩展，且与 Nova UI 外壳（`ui-profile`）完全隔离。
2. **手动加载**：打开 `chrome://extensions`，开启开发者模式，点击「加载已解压的扩展程序」，选择含 `manifest.json` 的目录。
3. 启动 Nova Lite 后，扩展通过 `ws://127.0.0.1:47653–47662/ws` 自动连接，无需手工配置地址或密钥；主机通过 `hello.ignoreOrigins` 下发 Nova 自身 UI 来源，防止误控 Nova 界面标签页。
4. 点击扩展图标可查看当前连接数并一键复制当前激活标签的 tag。

## 验证

- `node --test extensions/nova-chrome/worker.test.mjs`
- `cargo test --manifest-path backend/Cargo.toml --lib -- browser::`
