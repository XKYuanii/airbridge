<div align="center">
  <img src="src-tauri/icons/128x128.png" width="84" height="84" alt="AirBridge Logo" />
  <h1>隔空快传 · AirBridge</h1>
  <p><strong>面向 iPhone 与 Windows 11 的零常驻 App、高刷原生双向文件与剪贴板互通引擎</strong></p>
  <p><sub>Zero-App iPhone ↔ Windows 11 File Transfer, Clipboard Sync &amp; 240Hz Quick Look Engine (Lightweight AirDrop Alternative in Rust &amp; Tauri 2)</sub></p>

  <p>
    <strong>简体中文</strong> · <a href="README.en.md"><strong>English (README.en.md)</strong></a>
  </p>

  <p>
    <a href="https://github.com/XKYuanii/airbridge/releases/latest"><img src="https://img.shields.io/badge/Release-v1.4.0-0066CC?style=flat-square" alt="Release v1.4.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20(x64)-16181C?style=flat-square" alt="Windows 10/11" />
    <img src="https://img.shields.io/badge/UI-简体中文%20%7C%20English-0A7D5A?style=flat-square" alt="Bilingual UI" />
    <img src="https://img.shields.io/badge/Core-Tauri%202%20%2B%20Rust-DEA584?style=flat-square" alt="Rust & Tauri 2" />
    <img src="https://img.shields.io/badge/Binary-11.4%20MB%20Single%20EXE-188038?style=flat-square" alt="11.4 MB Single Binary" />
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="MIT License" /></a>
  </p>

  <p>
    <a href="#-核心特性">核心特性</a> ·
    <a href="#-界面预览">界面预览</a> ·
    <a href="#-性能基准">性能基准</a> ·
    <a href="#-快速上手">快速上手</a> ·
    <a href="#-系统架构">系统架构</a> ·
    <a href="DESIGN.md">设计规范 (DESIGN.md)</a> ·
    <a href="#-源码构建">源码构建</a>
  </p>
</div>

<br />

<p align="center">
  <img src="assets/screenshots/desktop-light.png" width="900" alt="隔空快传 Windows 原生桌面主界面" />
</p>

---

## 为什么做「隔空快传」？

在 **iPhone + Windows PC** 的日常跨设备工作流中，传输几张原画 `.HEIC` 照片、一张电子发票 PDF 或一段验证码链接，往往面临两难：要么忍受社交软件的文件压缩、登录限制与历史消息污染；要么在手机上额外安装常驻后台的第三方传输 App，并在电脑端挂着动辄数百 MB 的臃肿套壳客户端。

**隔空快传（AirBridge）** 采用纯 Rust 单体内核（Tauri 2 + Axum + SQLite WAL + Windows 原生 Win32/WinRT API）构建，体积仅 **`11.4 MB`**，坚持三条工程底线：

- **手机端零安装常驻 App**：直接复用 iOS 系统自带的「快捷指令」、Safari 网页投送台与系统「文件」App，即用即走、零后台耗电。
- **纯局域网点对点直连**：全部文件、照片与剪贴板数据 100% 在本地局域网内闭环流转，零云端中转、零账号体系、零遥测上报。
- **原生高刷桌面手感**：紧凑 `960×620` 双栏原生布局，深度适配 `144Hz / 165Hz / 240Hz / 360Hz` 高刷显示器，从顶栏内联发字到电子发票高清抓手拖拽预览全程零卡顿。

---

## ✨ 核心特性

### 1. 三通道无感互通，覆盖全部跨端场景
- **免请求头 iOS 快捷指令（`/api/s/<凭据>/send` & `/pull`）**：设备凭据直接内嵌于专属安全路径，配置 iOS 快捷指令时**无需手填任何 HTTP Header**；无缝绑定系统分享菜单、轻点背面或 Action Button，连选多张相册原片也能完整保留原始文件名极速传回电脑。
- **扫码即连网页收发台（`/drop`）**：Safari 扫码一次持久配对，支持多文件并发流式上传、剪贴板双向一键复制，以及基于 `HTTP 206 Partial Content` 的大体积音视频免下载拖动流播。
- **局域网文件夹双向直读（`SMB` + 内置 `WebDAV`）**：电脑端投送队列通过单句柄原子守护自动镜像至本地 `发往手机/` 目录（归档或删除时自动清理，且严格保护用户自建文件），配合 Windows 原生 `smb://` 共享即可在 iPhone 自带「文件」App 中免下载直读；同时内置符合 RFC 4918 标准的 `/dav` 端点，兼容 macOS 访达与第三方文档应用。

### 2. 双格式系统剪贴板与无打扰角落胶囊

- **控制中心「复制到电脑」**：在手机收发页的「快捷指令」中复制剪贴板专属链接，按[两步配置](shortcuts/README.md)创建指令。复制文字或链接后，从控制中心触发即可在 Windows 按 `Ctrl+V`。AirBridge 不保存该次剪贴板正文或收件记录。
- **`Ctrl+V` 智能双栖粘贴**：手机发来截图或 `.HEIC` 照片后，自动调用系统 WIC 硬件解码并同时向 Windows 剪贴板写入 **`CF_DIB` 位图** 与 **`CF_HDROP` 文件句柄**——在聊天输入框按 `Ctrl+V` 直接粘贴高清图像，在桌面或资源管理器按 `Ctrl+V` 直接粘贴原文件。
- **不抢焦点的原生角落胶囊**：右下角 `336×72` 独立 DWM 硬件圆角通知卡片（`WS_EX_NOACTIVATE`），来件弹出绝不打断全屏游戏或代码输入焦点；支持直接按住胶囊缩略图拖入目标窗口。

### 3. `Space` 空格秒开高刷抓手级 Quick Look
- **系统级零依赖解码**：内置 Windows Imaging Component（`.HEIC / .HEIF` 原片直解）与 Direct2D / DirectWrite `Windows.Data.Pdf` 矢量光栅化引擎，无需安装第三方解码插件。
- **按住拖拽平移 + 指针中心无级缩放**：针对横向电子发票、多页 PDF 与高分辨率图片定制 `PanZoomStage` 画布——打开即 `100%` 完整铺入窗口不裁边、无滚动条；拖拽与滚轮中途按 VSync 帧合并纯 GPU 变换（零 React 重渲染），停手 `180ms` 原地零跳变折算高清采样（坐标误差 `< 0.01px`），放大至 `300%+` 税号与印章依然锐利清晰。

### 4. 纯正克制的原生桌面交互、双语自适应与双模主题
- **零开销中英双语自适应（`zh / en`）**：首次安装启动时通过 Win32 `GetUserDefaultUILanguage` 一次性检测系统界面语言并持久化落库，后续启动与运行期零额外检测开销；桌面「设置 → 外观与通用」与手机 `/drop` 页面均支持随时一键切换中英文（同步更新原生系统托盘菜单与窗口标题）。
- **顶栏内联直发 & 居中系统对话框**：告别繁琐的二级发字遮罩弹窗，主界面顶栏粘贴文字按 `Enter` 即刻入队；点击「发文件」精确绑定顶层 `HWND` 居中唤起原生 `IFileOpenDialog`。
- **6 套 WCAG AA 校准双模主题**：内置「海蓝、宣纸、群青、青灰、水墨、深空」六组浅/深双色板（支持跟随系统自动切换），全部次级与三级文本对比度严格校准至 `≥ 5.0:1`。

---

## 📸 界面预览

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/desktop-light.png" alt="浅色模式与顶栏内联发文本" />
      <br /><sub><strong>紧凑双栏主视图（浅色 · 海蓝）</strong> — 顶栏内联文本直发与虚拟化列表</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/desktop-dark.png" alt="深色模式界面" />
      <br /><sub><strong>深色模式（WCAG AA 对比度校准）</strong> — 纯实色分层与零光晕硬件边框</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/quicklook-pdf.png" alt="电子发票按住拖拽与滚轮缩放预览" />
      <br /><sub><strong>Quick Look 电子发票预览</strong> — 完整版面自适应、按住抓手拖动与停手超清重采样</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/settings-clean.png" alt="渐进披露设置与扫码配对" />
      <br /><sub><strong>渐进披露设置页</strong> — 扫码配对、自动化规则与六色主题一屏直达</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/mobile-drop.png" width="320" alt="iPhone 网页投送台" />
      <br /><sub><strong>iPhone 网页收发台（<code>/drop</code>）</strong> — 免装 App 原画并发收发</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/capsule-toast.png" width="320" alt="无焦点打扰角落通知胶囊" />
      <br /><sub><strong>无焦点角落通知胶囊</strong> — DWM 原生圆角，支持缩略图直接拖出</sub>
    </td>
  </tr>
</table>

---

## ⚡ 性能基准

基于 Windows 11 Build `26200`（Intel Core i7-13700HX / `165Hz` HiDPI 显示器）实测数据：

| 评测维度 | 优化前基线 | `v1.3.0` 定版引擎 | 提升幅度 / 表现 |
| :--- | :---: | :---: | :--- |
| **`/api/status` 状态轮询延迟** | `3.952 ms` | **`0.331 ms`** | **提速 `11.9×`**（`RwLock` 热缓存 + 网卡 TTL 缓存） |
| **1,200 条记录游标分页查询** | `22.388 ms` | **`2.354 ms`** | **提速 `9.5×`**（SQLite 部分覆盖索引 + `prepare_cached`） |
| **千行高速滚动样式与脚本耗时** | 基准 `100%` | **样式 `-42.4%` / 脚本 `-28.0%`** | 固定槽位 DOM 节点池复用，滚动期 `0` 节点销毁重建 |
| **Quick Look 拖拽与滚轮缩放** | `<iframe>` 裁边卡顿 | **VSync 单次合成 + `< 0.01px` 无感重采样** | 交互期 `0` React 重渲染，停手 `180ms` 原生高清 |
| **独立单文件 `.exe` 体积** | `18.21 MB` | **`11.41 MB`** | **缩减 `-37.3%`**（`Thin-LTO` + 单编译单元 + 符号剥离） |

---

## 🏗 系统架构

```mermaid
flowchart LR
  subgraph iOS["iPhone / iPad（零安装常驻 App）"]
    SC["iOS 快捷指令<br/>共享菜单 · 轻点背面"]
    PW["Safari 投送台<br/>/drop 流式收发"]
    FA["系统「文件」App<br/>SMB / WebDAV 直读"]
  end

  subgraph Core["AirBridge 单体桌面内核（Rust + Tauri 2）"]
    AX["Axum 高并发 HTTP 服务<br/>TCP_NODELAY · 256KiB 流缓冲"]
    DB[("SQLite WAL 引擎<br/>复合部分覆盖索引 · 内存热缓存")]
    MR["单句柄原子镜像守护<br/>来件落盘 & 发往手机/ 同步"]
    OS["Windows 原生桥接层<br/>WIC 解码 · Direct2D PDF · 双格式剪贴板"]
  end

  subgraph UI["高刷原生桌面界面（React 19 + DWM）"]
    MW["960×620 主工作台<br/>DOM 节点池 · 内联直发"]
    QL["Quick Look 抓手画布<br/>GPU 变换 + 180ms 烘焙重采样"]
    CP["336×72 角落通知胶囊<br/>WS_EX_NOACTIVATE 免抢焦点"]
  end

  SC -- "POST/GET /api/s/:token/*" --> AX
  PW -- "REST + SSE + HTTP 206" --> AX
  FA -- "SMB / RFC 4918 /dav" --> MR
  AX <--> DB
  AX <--> MR
  AX <--> OS
  OS <--> MW
  OS <--> QL
  OS --> CP
```

---

## 🚀 快速上手

### 1. 下载即用（免安装绿色单文件）
前往 [**GitHub Releases**](https://github.com/XKYuanii/airbridge/releases/latest) 下载最新版可执行文件，双击即可运行（首次启动请允许 Windows 防火墙「专用网络」放行，确保手机在同一 Wi-Fi 下可直连）。

### 2. 手机扫码配对（10 秒完成）
1. 打开电脑端左侧导航底部的 **「设置」**，确认已开启 **「允许局域网手机连接」**。
2. 使用 iPhone 相机扫描界面上的配对二维码，自动在 Safari 打开 `/drop` 网页收发台并持久保存设备凭据（可添加到主屏幕作为独立图标使用）。

### 3. 解锁系统分享菜单与轻点背面（强烈推荐）
在已配对手机的 `/drop` 页面切至「快捷指令」标签，一键复制你的两条**免请求头专属链接**（`/send` 与 `/pull`），按 [**《iPhone 快捷指令与局域网互通完整规范》**](shortcuts/README.md) 粘贴即可完成一次性配置——此后在相册、微信、Safari 任意界面点「分享 → 发往电脑」，电脑右下角即刻弹出胶囊并自动置入剪贴板。

---

## 🎨 设计系统与工程规范

本项目遵循严格的原生克制美学与高刷渲染红线，符合 `VoltAgent/awesome-design-md` 9 大标准章节规范的完整令牌体系、交互式色卡标本页（[`preview.html`](assets/design-system/preview.html) / [`preview-dark.html`](assets/design-system/preview-dark.html)）及 GPU 合成器防掉帧准则详见根目录规范文档：

👉 [**阅读《隔空快传 · AirBridge 设计系统规范》(DESIGN.md)**](DESIGN.md)

<table>
  <tr>
    <td width="50%" align="center"><img src="assets/design-system/preview-light.png" alt="Design System Light Preview" /></td>
    <td width="50%" align="center"><img src="assets/design-system/preview-dark.png" alt="Design System Dark Preview" /></td>
  </tr>
</table>

---

## 🛠 源码构建与目录结构

[开发交接](HANDOFF.md) 记录了剪贴板快捷指令、托盘内存优化和本机验证结果。

### 环境要求
- **操作系统**：Windows 10（1809+）或 Windows 11（内置 WebView2 Runtime）
- **工具链**：Rust `1.78+`（MSVC `x86_64-pc-windows-msvc`）、Node.js `20+`

### 本地验证与发布编译

```powershell
# 1. 安装前端依赖并执行严格类型检查与生产打包
cd frontend
npm install
npm run typecheck
npm run build

# 2. 运行全链路端到端协议回归测试（含配对、多文件流式上传、WebDAV、游标分页与镜像安全）
cd ../src-tauri
cargo test --test e2e_transfer

# 3. 构建 Thin-LTO 极致优化的单文件发布程序
cargo build --release --features custom-protocol
# 产物路径：src-tauri/target/release/airbridge.exe
```

### 仓库结构

```text
AirBridge/
├── assets/screenshots/       # README 产品实机渲染展示图
├── frontend/                 # React 19 + TypeScript 零第三方 UI 库原生前端
│   └── src/
│       ├── components/       # DesktopApp / TransferViews(节点池) / QuickLook(PanZoomStage) / MobileApp
│       ├── api.ts            # Typed REST/SSE 客户端与跨上下文剪贴板工具
│       └── styles.css        # 6 套双模主题色彩令牌与原生紧凑样式体系
├── shortcuts/                # iOS 免请求头快捷指令与 SMB/WebDAV 完整配置指南
├── src-tauri/                # Rust 单体后端与 Windows 原生系统集成内核
│   ├── src/
│   │   ├── server.rs         # Axum HTTP/SSE/Range/PDF 内存 LRU 服务
│   │   ├── db.rs             # SQLite WAL 存储、覆盖游标索引与 RwLock 设置热缓存
│   │   ├── transfer.rs       # 内容寻址入库、幂等去重与出站镜像同步守护
│   │   ├── webdav.rs         # 内置轻量 RFC 4918 WebDAV 协议栈
│   │   ├── mdns.rs           # 局域网 mDNS 广播与网卡地址 TTL 探测
│   │   └── win_shell.rs      # DWM 硬件圆角、WIC HEIC 解码、Direct2D PDF 光栅化、双格式剪贴板与原生拖放
│   └── tests/e2e_transfer.rs # 全链路自动化集成测试套件
├── DESIGN.md                 # 项目专属视觉设计系统与高刷交互工程规范
└── LICENSE                   # MIT 开源许可证
```

---

## 📜 开源合规与许可

- 本项目源码基于 [**MIT License**](LICENSE) 开源发布。
- 全栈运行时与构建分发依赖（直接依赖与全部传递依赖）严格审计并限定于 **MIT / Apache-2.0 / BSD / Zlib / Unicode-3.0** 等宽松开源许可证，**零 GPL / LGPL / AGPL 组件与受限商业字体嵌入**，可安心用于个人、科研及商业环境二次分发。
