# Nova Lite (Windows 7 SP1 x64 Edition)

**Nova Lite** 是面向 **Windows 7 SP1 x64** 打造的精简独立版本：零 Tauri、零 WebView2、零 `combase.dll` / WinRT 依赖，采用 **纯 Rust 进程内核心 + 本地 HTTP/WS 服务 + 便携 Supermium `--app` 独立应用窗** 架构。

## 核心能力（开箱即用）
- **自带简易模式 + 服务端 Token 登录**：默认启用简易模式，登录后通过服务端自动下发模型与配置，免去繁琐的本地 Provider 手动配置；
- **Nova 核心会话（Lyra 纯 Rust 引擎）**：支持流式对话、工具调用、上下文检索、附件/图片、工作区文件预览与 Git Diff、技能管理与用量统计；
- **远控能力**：完整保留服务端 Token 通道（`relay` / `relay_socket`）与手机/网页远控（`remote`）及配对二维码；
- **Chrome 操控**：优先对接便携/系统 **Supermium**（独立 Profile 隔离，附带 `extensions/nova-chrome` 扩展及无头浏览器实时预览）；
- **Jianlai（剑来）桌面操控**：纯 `windows-sys 0.60` GDI `BitBlt` + Win7 原生 UIA 3.0 (`CUIAutomation`) + `SendInput` + 低级键鼠安全钩子（8ms 人类介入退让与 `Esc` 急停）。

---

## 目标机运行前提（Windows 7 SP1 x64）

1. **系统版本**：Windows 7 **SP1 64 位（x64）**（CPU 需支持 SSE3，建议 8 GB 内存，最低 4 GB）。
2. **必装系统补丁**（用于 Supermium / Chromium 沙箱、现代代码签名校验与内置 Node/Python 运行时）：
   - **KB4474419**（SHA-2 代码签名支持）
   - **KB2533623** 或 **KB3063858**（安全 DLL 加载 API）
   - **KB2999226**（Universal CRT：完整包内置的官方 Node.js 12.22.12 / Python 3.8.10 与 Supermium 建议具备；`nova-lite.exe` 本体经 **VC-LTL5** 静态/系统 CRT 链接不依赖 UCRT）
3. **无需额外安装**：
   - 无需安装 WebView2 Runtime；
   - 无需手动安装 Node.js、Python 或 VC++ 运行库（完整便携包已内置 Win7 SP1 x64 官方终版运行环境）；
   - 无需折腾 Win7 Schannel TLS 1.2 注册表或更新系统根证书（全部 HTTPS/WSS 走内置 `rustls` + `ring` + `webpki-roots`）。

---

## 目录结构

```text
nova-lite/
├── backend/                 # 纯 Rust 核心与本地 HTTP/WS 运行时壳（nova-lite.exe）
│   ├── .cargo/config.toml   # getrandom windows_legacy + windows_slim_errors
│   ├── app.manifest         # Win7-Win11 supportedOS + Common Controls v6 + DPI
│   ├── build.rs             # MSVC YY-Thunks / VC-LTL5 / Subsystem 6.01 与 GNU manifest 嵌入
│   └── src/
├── frontend/                # 剥离非核心模块后的 SolidJS 前端 + src/platform-web 适配层
├── extensions/nova-chrome/  # Chrome / Supermium 操控扩展
├── scripts/
│   ├── check_win7_pe.py     # Win7 PE 导入表与 Subsystem 6.01 硬门禁脚本
│   └── package_win7.py      # 组装 lite（含 rg 14.1.0）与 full（再含便携 Supermium + Node 12.22.12 + Python 3.8.10）便携 ZIP
└── .github/workflows/
    └── build-win7.yml       # GitHub Actions Win7 SP1 x64 自动构建、测试、门禁与打包
```

---

## 快速使用（便携包）

- **完整便携包**（`nova-lite-win7-x64-full-*.zip`）：开箱即用，解压后直接双击 `nova-lite.exe` 即可运行：
  - `supermium\chrome.exe`：便携版 Supermium x64（自动以独立 Profile 拉起 Nova Lite UI 窗口并供 Chrome 操控使用）；
  - `runtimes\bin\rg.exe`：官方 Win7 原生 **ripgrep `14.1.0`** MSVC x64（静态 CRT、零 UCRT/零 Win8+ 依赖，供 `nova_tools_native` 代码检索与 `bash` 工具 `rg` / `rg --files` 开箱调用）；
  - `runtimes\node\`：官方 Win7 SP1 x64 终版 LTS **Node.js `v12.22.12`**（含 `npm` / `npx`）；
  - `runtimes\python\`：官方 Win7 SP1 x64 终版 **Python `3.8.10`**（含 `python3.exe`、`Lib/`、`vcruntime140.dll` 与 `Scripts\pip.cmd` / `pip3.cmd` / `pip3.8.cmd`）；
  - 启动时 `nova-lite.exe` 自动将 `runtimes\bin`、`runtimes\node`、`runtimes\python\Scripts`、`runtimes\python` 前置注入进程 `PATH`，Lyra 代码检索、`bash` 工具与外部 MCP 可直接调用。
- **精简包**（`nova-lite-win7-x64-lite-*.zip`）：含 `nova-lite.exe` + `ui\` + `extensions\nova-chrome\` + `runtimes\bin\rg.exe`（ripgrep `14.1.0`），适合已装 Supermium / Node / Python 的环境。
- **GitHub 自动增量更新**：默认跟踪 GitHub Releases `update-manifest.json`（组件分层 `exe`/`ui`/`ext` + 纯 Rust 二进制差分补丁 `nova-lite-delta-*.patch`）；仅前端更新免重启热替换秒更，核心更新自动优先下载几 MB 差分补丁并保留本地 `supermium/` 与 `runtimes/` 不重复下载。
- **数据目录**：默认位于 `%USERPROFILE%\.nova-lite`，可通过环境变量 `NOVA_DATA_DIR` 覆盖。

### 常用启动参数与环境变量
- `--no-launch` / `NOVA_NO_LAUNCH=1`：仅启动本地后端服务并打印访问地址（不自动拉起浏览器窗口，适合调试与自动化测试）；
- `--port <端口>` / `NOVA_PORT=<端口>`：指定监听端口（默认 `0` 随机端口）；
- `--browser <路径>` / `NOVA_UI_BROWSER=<路径>`：指定 UI 壳浏览器可执行文件；
- `NOVA_UI_DIR=<路径>`：覆盖前端静态资源目录（默认按 `<exe_dir>\ui` → `..\frontend\dist` 查找）。

---

## 本地开发与构建

### 1. 前端构建
```bash
cd frontend
npm ci
npx tsc --noEmit
npm run build
```

### 2. 后端检查与本地测试
```bash
cd backend
cargo check
cargo test --lib
```

### 3. 本地或 GitHub Actions 构建 Win7 SP1 x64 正式产物
正式 Win7 产物要求使用 **MSVC (`x86_64-pc-windows-msvc`) + YY-Thunks + VC-LTL5**：
```powershell
$env:YY_THUNKS_OBJ  = "C:\path\to\YY-Thunks\objs\x64\YY_Thunks_for_Win7.obj"
$env:VC_LTL_LIB_DIR = "C:\path\to\VC-LTL5\TargetPlatform\6.0.6000.0\lib\x64"
cargo build --manifest-path backend/Cargo.toml --release --target x86_64-pc-windows-msvc
python scripts/check_win7_pe.py backend/target/x86_64-pc-windows-msvc/release/nova-lite.exe
python scripts/package_win7.py --download-rg --download-supermium --download-runtimes
```

推送到 `master` / `main` 分支或在 GitHub Actions 手动触发 **`Build Nova Lite (Win7 SP1 x64)`** 工作流，将自动完成：
1. 下载并挂载 Chuyu-Team **YY-Thunks** 与 **VC-LTL5**；
2. 校验 `cargo tree` 禁用依赖门禁（零 Tauri / `windows-core` / `windows-registry` / `windows-result` / `combase.dll` / `aws-lc-sys` / `native-tls`）；
3. 编译 `nova-lite.exe` 与前端、运行 Rust 单元测试；
4. 运行 `scripts/check_win7_pe.py` 强制校验 PE `Subsystem <= 6.01` 且零 Win8/10+ 导入；
5. 下载并验证 SHA-256 + 冒烟测试 Win7 x64 **ripgrep `14.1.0`**（严格零 UCRT 门禁）、Node.js `12.22.12` & Python `3.8.10`，打包产出 `nova-lite-win7-x64-lite-*.zip`（含 `runtimes/bin/rg.exe`）、`nova-lite-win7-x64-full-*.zip`（含便携 Supermium x64 + `rg` + Node + Python）、增量组件包 `nova-lite-{exe,ui,ext}.zip`、二进制差分补丁 `nova-lite-delta-*.patch`（基于上一版 `latest` 自动生成）、`update-manifest.json` 及 `pe-audit.txt`，并在 `master`/`main` 推送时自动更新滚动 `latest` Release（同时清理过期旧补丁）。
