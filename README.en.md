<div align="center">
  <img src="src-tauri/icons/128x128.png" width="84" height="84" alt="AirBridge Logo" />
  <h1>AirBridge</h1>
  <p><strong>Zero-App iPhone ↔ Windows 11 File Transfer, Clipboard Sync &amp; 240Hz Native Quick Look Engine</strong></p>
  <p><sub>A fast, privacy-first, single-binary AirDrop alternative for iOS &amp; Windows built with Rust, Tauri 2, and native Win32/WinRT APIs.</sub></p>

  <p>
    <strong>English</strong> · <a href="README.md"><strong>Chinese Documentation</strong></a>
  </p>

  <p>
    <a href="https://github.com/XKYuanii/airbridge/releases/latest"><img src="https://img.shields.io/badge/Release-v1.4.0-0066CC?style=flat-square" alt="Release v1.4.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20(x64)-16181C?style=flat-square" alt="Windows 10/11" />
    <img src="https://img.shields.io/badge/UI-English%20%7C%20Chinese-0A7D5A?style=flat-square" alt="Bilingual UI" />
    <img src="https://img.shields.io/badge/Core-Tauri%202%20%2B%20Rust-DEA584?style=flat-square" alt="Rust & Tauri 2" />
    <img src="https://img.shields.io/badge/Binary-11.4%20MB%20Portable%20EXE-188038?style=flat-square" alt="11.4 MB Single Binary" />
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="MIT License" /></a>
  </p>

  <p>
    <a href="#-key-features">Key Features</a> ·
    <a href="#-screenshots">Screenshots</a> ·
    <a href="#-benchmarks">Benchmarks</a> ·
    <a href="#-quick-start">Quick Start</a> ·
    <a href="#-architecture">Architecture</a> ·
    <a href="DESIGN.md">Design System (DESIGN.md)</a> ·
    <a href="#-build-from-source">Build from Source</a>
  </p>
</div>

<br />

<p align="center">
  <img src="assets/screenshots/desktop-light-en.png" width="900" alt="AirBridge Native Windows 11 Desktop Interface" />
</p>

---

## Why AirBridge?

Moving original `.HEIC` photos, PDF invoices, videos, or clipboard snippets between an **iPhone and a Windows 11 PC** usually forces an unpleasant trade-off: either compress files through cloud chat apps that clutter message history, or install battery-draining background apps on iOS paired with bloated `150 MB+` Electron wrappers on Windows.

**AirBridge** packs a high-concurrency Rust backend (Tauri 2 + Axum + SQLite WAL + Win32/WinRT) into a **`11.4 MB` standalone portable executable** built around three non-negotiable engineering rules:

- **Zero Companion App on iPhone**: Connects directly through built-in **iOS Shortcuts** (Share Sheet / Back Tap / Action Button), **Safari Web Drop (`/drop`)**, and the native **iOS Files app (`SMB` / `WebDAV`)**—zero background battery drain on your phone.
- **100% Local LAN Direct Transfer**: Every photo, document, and clipboard payload stays strictly on your local Wi-Fi/LAN. Zero cloud relays, zero sign-ups, zero telemetry.
- **240Hz+ Native Desktop Ergonomics**: Compact `960×620` two-pane desktop frame engineered for `144Hz / 165Hz / 240Hz / 360Hz` high-refresh-rate monitors—featuring instant inline text dispatch, dual-format Windows clipboard injection, and grab-to-pan high-DPI PDF & image Quick Look.

---

## ✨ Key Features

### 1. Three-Channel Frictionless iOS ↔ Windows Sync
- **Zero-Header iOS Shortcuts (`/api/s/<token>/send` & `/pull`)**: Device credentials live safely inside dedicated URL paths—**zero custom HTTP headers required** in iOS Shortcuts. Send multi-photo `.HEIC` bursts, PDFs, or clipboard text straight from the iOS Share Sheet, Back Tap, or Action Button with original filenames preserved.
- **QR-Paired Safari Web Drop (`/drop`)**: Scan once to pair persistently. Upload original-quality batches with live progress, copy text across devices in one tap, and stream large videos/audio instantly via `HTTP 206 Partial Content`.
- **Two-Way LAN Folder Access (`SMB` + Built-In `WebDAV`)**: Outbound PC files are atomically mirrored into a dedicated local outbound subfolder with single-handle safety (preserving user-edited files and cleaning up automatically on archive/delete). Mount via native Windows `smb://` in the **iOS Files app** for zero-download browsing, or connect via the built-in RFC 4918 `/dav` WebDAV server.

### 2. Dual-Format Windows Clipboard & Non-Intrusive Corner Capsule
- **Smart `Ctrl+V` Dual-Format Clipboard (`CF_DIB` + `CF_HDROP`)**: Incoming screenshots and `.HEIC` photos are hardware-decoded via Windows Imaging Component (WIC) and placed onto the Windows clipboard as **both** an uncompressed bitmap (`CF_DIB`) and a file handle (`CF_HDROP`)—press `Ctrl+V` inside chat/docs to paste the crisp image, or `Ctrl+V` in File Explorer to paste the original file.
- **Non-Focus-Stealing Notification Capsule**: A `336×72` DWM hardware-rounded corner toast (`WS_EX_NOACTIVATE`) announces incoming transfers without interrupting fullscreen games or active typing, and supports native Win32 OLE drag-and-drop straight out of the thumbnail.

### 3. `Space` Quick Look with 240Hz Grab-to-Pan & Crisp Resampling
- **Zero-Dependency OS Decoding**: Hardware `.HEIC / .HEIF` decoding via **WIC** and vector PDF rasterization via **Direct2D / DirectWrite `Windows.Data.Pdf`**—zero bundled PDF.js bloat or GPL codecs.
- **Grab-to-Pan & Cursor-Anchored Wheel Zoom (`PanZoomStage`)**: Landscape electronic invoices, multi-page PDFs, and high-res photos open framed cleanly at `100%` with zero scrollbars or cropped edges. Active drag/wheel gestures coalesce to a single GPU `translate3d + scale` write per VSync frame (`0` React re-renders), then fold zoom into exact floating-point layout dimensions `180ms` after idle (`< 0.01px` drift) so `6pt` tax IDs and fine text resample razor-sharp at `300%+` zoom.

### 4. Restrained Native Desktop UI, Auto-Detected Bilingual Support & Palettes
- **Zero-Overhead English / Chinese Localization (`en / zh`)**: Detects your Windows display language once on first launch via Win32 `GetUserDefaultUILanguage` and persists the choice to SQLite (`0` runtime i18n framework overhead). Switch languages anytime in *Settings → Appearance & General* or on the mobile `/drop` page—synchronizing native Win32 system tray menus and window titles on the fly.
- **Inline Text Composer & Centered Native Dialogs**: Type or paste text in the top inline bar and press `Enter` to send immediately (zero modal popups); file picking invokes Win32 `IFileOpenDialog` centered accurately on the root `HWND`.
- **Six WCAG AA Dual-Mode Palettes**: Ships with six light/dark themes (*Ocean Blue, Warm Paper, Classic Cobalt, Celadon Slate, Ink Graphite, Space Grey*) calibrated for `>= 5.0:1` secondary/tertiary text contrast.

---

## 📸 Screenshots

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/desktop-light-en.png" alt="Light Mode Desktop Interface with Inline Quick-Send" />
      <br /><sub><strong>Compact 2-Pane Workspace (Light · Ocean Blue)</strong> — Inline text send &amp; pooled virtual table</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/desktop-dark-en.png" alt="Calibrated Dark Mode Interface" />
      <br /><sub><strong>Calibrated Dark Mode (WCAG AA)</strong> — Five-tier opaque surfaces &amp; crisp hairlines</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/quicklook-pdf.png" alt="Grab-to-Pan High-DPI PDF Quick Look" />
      <br /><sub><strong>240Hz Grab-to-Pan Quick Look</strong> — Uncropped PDF invoice fit, cursor wheel-zoom &amp; crisp idle resampling</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/settings-clean-en.png" alt="Progressive Disclosure Settings & QR Pairing" />
      <br /><sub><strong>Progressive Disclosure Settings</strong> — QR pairing, language switcher &amp; six dual-mode palettes</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/mobile-drop-en.png" width="320" alt="iPhone Safari Web Drop Station" />
      <br /><sub><strong>iPhone Web Drop Station (<code>/drop</code>)</strong> — Zero-app original-quality batch transfer</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/capsule-toast-en.png" width="320" alt="Non-Focus-Stealing Corner Capsule" />
      <br /><sub><strong>Non-Activating Corner Capsule</strong> — DWM rounded toast with direct OLE file drag-out</sub>
    </td>
  </tr>
</table>

---

## ⚡ Benchmarks

Measured on Windows 11 Build `26200` (Intel Core i7-13700HX, `165Hz` HiDPI display):

| Metric | Baseline | `v1.3.0` Engine | Improvement / Behavior |
| :--- | :---: | :---: | :--- |
| **`/api/status` Poll Latency** | `3.952 ms` | **`0.331 ms`** | **`11.9×` faster** (`RwLock` hot settings cache + NIC TTL cache) |
| **1,200-Row Cursor Pagination** | `22.388 ms` | **`2.354 ms`** | **`9.5×` faster** (SQLite partial covering indexes + `prepare_cached`) |
| **High-Speed Virtual Scroll CPU** | `100%` | **Style `-42.4%` / Script `-28.0%`** | Fixed-slot DOM node pooling (`0` node allocations during scroll) |
| **Quick Look Pan & Wheel Zoom** | Cropped `<iframe>` | **1 write/VSync + `< 0.01px` idle bake** | `0` React re-renders during gesture; crisp native glyphs on settle |
| **Standalone `.exe` Binary Size** | `18.21 MB` | **`11.41 MB`** | **`-37.3%` smaller** (`Thin-LTO`, `codegen-units = 1`, stripped symbols) |

---

## 🏗 Architecture

```mermaid
flowchart LR
  subgraph iOS["iPhone / iPad (Zero Installed App)"]
    SC["iOS Shortcuts<br/>Share Sheet · Back Tap"]
    PW["Safari Web Drop<br/>/drop Streaming UI"]
    FA["iOS Files App<br/>SMB / WebDAV Direct Read"]
  end

  subgraph Core["AirBridge Single-Binary Core (Rust + Tauri 2)"]
    AX["Axum HTTP Server<br/>TCP_NODELAY · 256KiB Stream Buffers"]
    DB[("SQLite WAL Engine<br/>Partial Covering Indexes · RwLock Cache")]
    MR["Atomic Mirror Guardian<br/>Inbound Storage & Outbound Sync"]
    OS["Windows Native Bridge<br/>WIC HEIC · Direct2D PDF · Dual Clipboard"]
  end

  subgraph UI["High-Refresh Native Desktop UI (React 19 + DWM)"]
    MW["960×620 Main Workspace<br/>DOM Slot Pool · Inline Send"]
    QL["Quick Look PanZoomStage<br/>GPU Transform + 180ms Crisp Bake"]
    CP["336×72 Corner Capsule<br/>WS_EX_NOACTIVATE Toast"]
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

## 🚀 Quick Start

### 1. Run the Portable Executable
Download the latest single-file `.exe` from [**GitHub Releases**](https://github.com/XKYuanii/airbridge/releases/latest) and launch it directly—no installer or external runtime required (allow **Private Networks** when Windows Defender Firewall prompts on first launch).

### 2. Pair Your iPhone in 10 Seconds
1. Open **Settings** in the bottom-left sidebar and ensure LAN access is enabled.
2. Scan the pairing QR code with your iPhone Camera to open `/drop` in Safari with a persistent device token (optionally tap *Share → Add to Home Screen*).

### 3. Optional: 1-Minute Zero-Header iOS Shortcuts Setup
In the `/drop` page's Shortcuts tab, copy your dedicated **Send URL** (`.../api/s/ab_sc_.../send`) and **Pull URL** (`.../api/s/ab_sc_.../pull`):
- **Send to PC Shortcut**: Enable *Show in Share Sheet* (fallback: *Get Clipboard*) → *Repeat with Each* item in Shortcut Input → *Get Contents of URL* (`POST`, **Headers left completely empty**, Form body field `file` = `Repeat Item`).
- **Pull from PC Shortcut**: *Get Contents of URL* (`GET`, **Headers empty**) → *If* File Size `> 0` → *Save File* to `On My iPhone / AirBridge`.
- Remember to enable **Settings → Apps → Shortcuts → Local Network** (and *Advanced → Allow Sharing Large Amounts of Data*) on iOS. Full step-by-step guide: [`shortcuts/README.md`](shortcuts/README.md).

---

## 🎨 Design System (`DESIGN.md`)

AirBridge ships with a complete first-party [`DESIGN.md`](DESIGN.md) and interactive visual specimens ([`preview.html`](assets/design-system/preview.html) · [`preview-dark.html`](assets/design-system/preview-dark.html)) conforming to the [VoltAgent/awesome-design-md](https://github.com/VoltAgent/awesome-design-md) 9-section + YAML frontmatter specification—documenting all 5-tier opaque surface tokens, 6 WCAG AA dual-mode palettes, `13px` tabular typography, component states, and 240Hz compositor guardrails.

<table>
  <tr>
    <td width="50%" align="center"><img src="assets/design-system/preview-light.png" alt="Design System Light Specimen" /></td>
    <td width="50%" align="center"><img src="assets/design-system/preview-dark.png" alt="Design System Dark Specimen" /></td>
  </tr>
</table>

---

## 🛠 Build from Source

### Prerequisites
- **OS**: Windows 10 (1809+) or Windows 11 (WebView2 Runtime included by default)
- **Toolchains**: Rust `1.78+` (`x86_64-pc-windows-msvc`), Node.js `20+`

```powershell
# 1. Install frontend dependencies, typecheck, and build production bundle
cd frontend
npm install
npm run typecheck
npm run build

# 2. Run end-to-end Rust integration tests (pairing, multipart quirks, WebDAV, cursor search, mirror safety)
cd ../src-tauri
cargo test --test e2e_transfer

# 3. Compile Thin-LTO stripped single-file release executable
cargo build --release --features custom-protocol
# Output: src-tauri/target/release/airbridge.exe
```

---

## 📜 License & Open-Source Compliance

- Source code is licensed under the [**MIT License**](LICENSE).
- Every runtime and transitive dependency is strictly audited and restricted to permissive licenses (**MIT / Apache-2.0 / BSD / Zlib / Unicode-3.0**)—**zero GPL / LGPL / AGPL dependencies** and zero proprietary bundled fonts.

---

<sub><strong>Search Keywords / Topics</strong>: AirDrop for Windows 11, iPhone to Windows file transfer, iOS to PC wireless transfer, clipboard sync iPhone Windows, iOS Shortcuts HTTP file upload, local network LAN file sharing, WebDAV server Windows, HEIC viewer Windows, spacebar Quick Look Windows, Tauri v2 Rust desktop app.</sub>
