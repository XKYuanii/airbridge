# AirBridge 开发交接 · 2026-12-22

下一轮从本地 `main` 接续。上次同步的提交是 `ff11a93`，包含拖入暂存、回收站保护和撤回文案。本轮保留这些行为，应用版本仍为 `1.4.0`。交接时尚未更新 `v7`、推送 GitHub 或发布安装包。

## iPhone 复制，Windows 粘贴

- 手机和桌面设置页都能复制 `clipboard_url`。配置见[快捷指令说明](shortcuts/README.md)。手机复制文字后手动运行「同步剪贴板」，请求体选 JSON，字段 `text` 绑定系统「剪贴板」变量。照片和文件继续走原来的 `/send`，领取仍用 `/pull`。
- [服务端](src-tauri/src/server.rs)为 `POST /api/s/{device_token}/clipboard` 复用设备鉴权和 `auto_clipboard` 开关。整个 JSON 请求体上限为 1 MiB。拒绝纯空白和含 NUL 的内容，保留有效文本的首尾空白。重复提交相同文本仍会写入。
- [桌面端](src-tauri/src/lib.rs)通过后台任务调用 [Windows 剪贴板](src-tauri/src/win_shell.rs)，写入成功才返回 HTTP 200 和 `{"copied":true}`。此操作不生成收件记录，不记录正文。Windows 剪贴板历史由系统管理。原有 `/send` 的 JSON 和纯文本日志也已去掉正文预览。
- 排查时先看状态码。401 表示设备凭据无效，403 表示电脑关闭了自动写入，413 表示请求过大或不完整，415 表示格式不符，422 表示内容无效，503 表示剪贴板暂不可用。无桌面写入器的示例服务会返回 503。排障时请隐去链接里的设备令牌。

## 托盘与内存

[窗口逻辑](src-tauri/src/lib.rs)在最小化启动、主窗口收入托盘或通知胶囊隐藏时，将对应 WebView2 的内存目标设为低，显示时恢复正常。旧运行时缺少 `ICoreWebView2_19` 时跳过。窗口不挂起，后台仍可接收传输和通知。

本机在启动约 46 秒时测得，含 WebView2 子进程的合计私有工作集从 147.3 MiB 降到 37.6 MiB。优化后的私有提交量约 224 MiB。这是一次对照观察，不能据此推算长期峰值或其他电脑的占用。

## 验证和部署

- **实机通过**。iPhone 运行「同步剪贴板」后接口返回 200，用户确认在 Windows 记事本按 Ctrl+V 粘贴出测试文字。控制中心入口尚未单独验证。
- **构建通过**。在 `frontend` 运行 `npm run typecheck` 和 `npm run build`。在 `src-tauri` 运行 `cargo build --release --features custom-protocol`。手机页面在 390 px 模拟宽度下通过布局和复制检查。
- **两项定向测试通过**。在 `src-tauri` 运行 `cargo test --offline --locked --test e2e_transfer -- e2e_clipboard_shortcut e2e_zero_header_shortcuts`。测试通过注入写入器避免覆盖真实剪贴板。托盘调整后已重新构建，验证了本机收发页、无效凭据拒绝和上述实机粘贴。
- **本机入口**。开始菜单「隔空快传」指向工程根目录的 `隔空快传.exe`。旧副本 `versions/i18n/AirBridge-Bilingual.exe` 仍是 12 月 17 日的构建。下次打包应从当前源码构建。可回退副本在 `versions/before-clipboard-20261222-182609` 和 `versions/before-tray-tuning-20261222-183022`。
- **本机构建环境**。本次使用 `src-tauri/target/build-kit` 中的 MSVC 14.44.35207 和 Windows SDK 10.0.22621.0。这些工具未纳入 Git，执行 `cargo clean` 前请先移出或备份该目录。
