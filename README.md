# 隔空快传 · AirBridge

面向 iPhone 与 Windows 11 的静默双向文件与剪贴板互通桌面小工具。基于 **Tauri 2（纯 Rust 单体内核）+ React 19 / TypeScript** 构建，单文件零外部运行时依赖，严格遵循宽松开源协议（MIT / Apache-2.0 / BSD，零 GPL/LGPL）。

## 核心特性

- **极简无感互通（手机免装常驻后台 App）**
  - **免请求头 iOS 快捷指令（`/api/s/<凭据>/send` & `/api/s/<凭据>/pull`）**：凭据内嵌于专属路径，无需手动配置 HTTP 请求头，一键接入系统分享菜单、轻点背面或操作按钮。
  - **网页收发台（`/drop`）**：扫码配对后持久保持会话，支持原画质多文件高速上传、剪贴板文本一键复制及 HTTP `206 Partial Content` 在线流媒体预览。
  - **局域网文件夹直读**：手机来件自动存入本地同步目录，电脑「发往手机」文件自动镜像至 `发往手机/` 子目录（归档或删除时自动清理），无缝配合 Windows 原生 `smb://` 供 iPhone 自带「文件」App 直读，并内置 `/dav` 服务兼容第三方 WebDAV 客户端与 macOS 访达。
- **纯正原生桌面体验与高刷丝滑交互**
  - **紧凑黄金比例（`960×620`）与 `13px` 原生排版**：克制双栏结构，去除冗余弹窗与繁杂参数堆砌。
  - **顶栏内联文本直发**：无需额外弹窗，主界面直接输入或粘贴文字按 `Enter` 即刻发往手机队列；点击「发文件」居中唤起原生系统文件选择框。
  - **无焦点打扰角落通知胶囊**：Windows 11 DWM 硬件圆角与原生阴影，不抢占当前输入焦点，无半透明外框残留，支持按住缩略图直接拖入微信或桌面。
  - **双格式系统剪贴板（`CF_DIB` + `CF_HDROP` / `CF_UNICODETEXT`）**：手机发来截图或照片后，在聊天窗口按 `Ctrl+V` 直接粘贴高清图像，在资源管理器按 `Ctrl+V` 直接粘贴原文件。
  - **`Space` 空格键快速查看（Quick Look）**：支持 `.HEIC`（WIC 硬件解码）、常见图片旋转缩放、PDF、音视频与代码文本瞬时预览，全流程纯 GPU 合成适配 120Hz / 144Hz / 240Hz 高刷显示器。

## 开发与构建

```powershell
# 1. 类型检查与前端构建
cd frontend
npm run typecheck
npm run build

# 2. 运行 Rust 单元与全链路集成测试
cd ../src-tauri
cargo test --test e2e_transfer

# 3. 构建原生发布版单文件程序
cargo build --release --features custom-protocol
```

详见 [iPhone 快捷指令与局域网互通规范](shortcuts/README.md)。
