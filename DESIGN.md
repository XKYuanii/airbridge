---
version: "1.3.0"
name: "AirBridge (隔空快传) Native Desktop Design System"
analyzedBy: "AirBridge Core Team (First-Party Canonical Specification)"
license: "MIT License — https://github.com/XKYuanii/airbridge/blob/main/LICENSE"
description: "A compact, hardware-accelerated native desktop utility design language blending macOS Finder spatial clarity with Windows 11 DWM rounded surfaces — built on a five-tier opaque surface hierarchy, 13px tabular-numeral typography, six WCAG AA dual-mode palettes, inline zero-modal workflows, and 240Hz+ compositor-safe motion."

colors:
  accent: "#0066CC"
  accent-hover: "#0055AD"
  accent-soft: "rgba(0, 102, 204, 0.11)"
  on-accent: "#FFFFFF"
  accent-dark: "#4DA3FF"
  accent-btn-dark: "#0066CC"
  bg-shell: "#ECEEF2"
  bg-sidebar: "#E8EAEF"
  bg-canvas: "#F6F7F9"
  bg-toolbar: "#FBFCFD"
  bg-subtle: "#E8EBEF"
  bg-elevated: "#FFFFFF"
  bg-shell-dark: "#17181B"
  bg-sidebar-dark: "#1A1B1F"
  bg-canvas-dark: "#1F2126"
  bg-toolbar-dark: "#23252B"
  bg-elevated-dark: "#282B32"
  ink-primary: "#16181C"
  ink-secondary: "#4E5561"
  ink-tertiary: "#636B78"
  ink-primary-dark: "#F3F5F8"
  ink-secondary-dark: "#B2B8C4"
  ink-tertiary-dark: "#969DAA"
  hairline: "rgba(15, 23, 42, 0.085)"
  hairline-strong: "rgba(15, 23, 42, 0.15)"
  success: "#188038"
  warning: "#C26401"
  danger: "#C5221F"

typography:
  workspace-title:
    fontFamily: "-apple-system, BlinkMacSystemFont, 'Segoe UI Variable Text', 'PingFang SC', 'Microsoft YaHei UI', sans-serif"
    fontSize: "14px"
    fontWeight: 650
    lineHeight: "18px"
    letterSpacing: "-0.01em"
  brand-and-modal-title:
    fontFamily: "-apple-system, BlinkMacSystemFont, 'Segoe UI Variable Text', 'PingFang SC', 'Microsoft YaHei UI', sans-serif"
    fontSize: "13.5px"
    fontWeight: 620
    lineHeight: "18px"
    letterSpacing: "-0.01em"
  desktop-body:
    fontFamily: "-apple-system, BlinkMacSystemFont, 'Segoe UI Variable Text', 'PingFang SC', 'Microsoft YaHei UI', sans-serif"
    fontSize: "13px"
    fontWeight: 400
    lineHeight: "18.85px"
    letterSpacing: "0"
  mobile-body:
    fontFamily: "-apple-system, BlinkMacSystemFont, 'PingFang SC', system-ui, sans-serif"
    fontSize: "14px"
    fontWeight: 400
    lineHeight: "20px"
    letterSpacing: "0"
  compact-control:
    fontFamily: "-apple-system, BlinkMacSystemFont, 'Segoe UI Variable Text', 'PingFang SC', sans-serif"
    fontSize: "12.5px"
    fontWeight: 560
    lineHeight: "16px"
    letterSpacing: "0"
  caption-and-meta:
    fontFamily: "-apple-system, BlinkMacSystemFont, 'Segoe UI Variable Text', 'PingFang SC', sans-serif"
    fontSize: "11.5px"
    fontWeight: 500
    lineHeight: "16px"
    letterSpacing: "0"
  mono-endpoint:
    fontFamily: "'SF Mono', 'Cascadia Mono', Consolas, ui-monospace, monospace"
    fontSize: "12px"
    fontWeight: 500
    lineHeight: "17px"
    letterSpacing: "0"

radii:
  window: "8px"
  modal: "10px"
  card-and-input: "7px"
  control: "6px"
  compact-icon: "5px"
  pill: "99px"
---

# AirBridge (隔空快传) — `DESIGN.md`

> First-party design system specification structured to the [VoltAgent/awesome-design-md](https://github.com/VoltAgent/awesome-design-md) 9-section standard so coding and UI agents (Claude Code, Codex, Cursor, Google Stitch, v0) can generate visually indistinguishable, 240Hz-safe native UI.
>
> **Interactive Visual Specimens**: [`assets/design-system/preview.html`](assets/design-system/preview.html) (Light + Live 6-Palette Switcher) · [`assets/design-system/preview-dark.html`](assets/design-system/preview-dark.html) (Dark Mode)

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/design-system/preview-light.png" alt="AirBridge Design System Light Specimen" />
      <br /><sub><strong>Light Mode Specimen</strong> (<code>preview.html</code>)</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/design-system/preview-dark.png" alt="AirBridge Design System Dark Specimen" />
      <br /><sub><strong>Dark Mode Specimen</strong> (<code>preview-dark.html</code>)</sub>
    </td>
  </tr>
</table>

---

## 1. Visual Theme & Atmosphere (`Overview`)

AirBridge is a resident system-level bridge between **iPhone and Windows 11**, not a marketing website or bloated SaaS dashboard. Its visual personality is **quiet, tactile, instrument-grade desktop utility**:

- **Mood & Aesthetic**: Hybridizes **macOS Finder's calm silver-grey spatial hierarchy** with **Windows 11 DWM hardware-rounded surfaces (`DWMWCP_ROUND`)**. Surfaces are crisp, opaque, and physical—zero neon gradients, zero glassmorphic blur halos, zero decorative illustrations.
- **Information Density**: High-signal desktop density anchored at a **`960 × 620` golden window footprint** and **`13px` base type**. Controls sit at `26px–34px` heights so dozens of file transfers, inline quick-send actions, and status indicators fit effortlessly without scrolling chrome.
- **Core Philosophy — Frame Pacing IS Visual Quality**: Every visual decision obeys `144Hz / 165Hz / 240Hz / 360Hz` frame-time discipline. Opaque five-step surface luminance replaces expensive `backdrop-filter` blurs, enabling DirectComposition Independent Flip swapchains and sub-millisecond style recalculation.
- **Inline Over Modal**: Frequent actions happen in place. Text is dispatched directly from an inline auto-growing bar in the top workspace chrome (`Enter` to send); incoming files surface in a non-activating `336 × 72` corner capsule (`WS_EX_NOACTIVATE`) that never steals keyboard focus.

---

## 2. Color Palette & Roles (`Colors`)

### 2.1 Five-Tier Opaque Surface Hierarchy (Default Palette: `apple-blue` · 海蓝)

Instead of translucent blur layers, depth is communicated by stepping luminance monotonically from the outer window shell up to elevated white cards:

| Token | Light Hex | Dark Hex | Functional Role |
| :--- | :---: | :---: | :--- |
| `--bg-shell` | `#ECEEF2` | `#17181B` | Root window frame & base chrome backing |
| `--bg-sidebar` | `#E8EAEF` | `#1A1B1F` | Left navigation rail (`180px` width) |
| `--bg-canvas` | `#F6F7F9` | `#1F2126` | Primary scrollable transfer list / grid / Quick Look stage backdrop |
| `--bg-toolbar` | `#FBFCFD` | `#23252B` | `44px` top workspace header & inline quick-send bar |
| `--bg-subtle` | `#E8EBEF` | `#2A2D34` | Active filter pills, subtle wells, disabled primary button fill |
| `--bg-elevated` | `#FFFFFF` | `#282B32` | Cards, text inputs, secondary buttons, modals, and notification capsule |

### 2.2 Ink & Text Hierarchy (WCAG AA `>= 5.0:1` Calibrated)

All secondary and tertiary text tokens are contrast-calibrated to maintain **`>= 5.0:1` WCAG AA readability** against both `--bg-elevated` and `--bg-canvas` in light and dark modes:

| Token | Light Hex | Dark Hex | Functional Role |
| :--- | :---: | :---: | :--- |
| `--ink-primary` | `#16181C` | `#F3F5F8` | File names, section titles, active navigation labels, body input |
| `--ink-secondary` | `#4E5561` | `#B2B8C4` | Resting nav items, toolbar icon buttons, file size & device metadata |
| `--ink-tertiary` | `#636B78` | `#969DAA` | Timestamps, input placeholders, keyboard shortcut hints |

### 2.3 Brand Accent, Semantic States & Hairlines

Dark mode splits **text/icon accent (`--accent`)** from **filled button background (`--accent-btn`)** so illuminated labels stay legible on dark surfaces while white button labels (`#FFFFFF`) preserve `>= 4.6:1` contrast:

| Token | Light Value | Dark Value | Functional Role |
| :--- | :---: | :---: | :--- |
| `--accent` | `#0066CC` | `#4DA3FF` | Focus rings, active nav icon, selected badge text, links |
| `--accent-btn` | `#0066CC` | `#0066CC` | Primary CTA button fill & brand squircle background |
| `--accent-hover` | `#0055AD` | `#0077ED` | Primary CTA hover fill |
| `--accent-soft` | `rgba(0, 102, 204, 0.11)` | `rgba(77, 163, 255, 0.18)` | Selected row/card wash & active badge background |
| `--success` | `#188038` | `#34D058` | Paired phone online dot, verified status |
| `--warning` | `#C26401` | `#FFAB2E` | Waiting-for-pairing dot, transient caution |
| `--danger` | `#C5221F` | `#FF5A52` | Delete actions, revoke pairing, window close button hover (`#C5221F`) |
| `--hairline` | `rgba(15, 23, 42, 0.085)` | `rgba(255, 255, 255, 0.08)` | `1px` structural dividers, table row borders, card outlines |
| `--hairline-strong` | `rgba(15, 23, 42, 0.15)` | `rgba(255, 255, 255, 0.14)` | Window frame border, input borders, secondary button outlines |

### 2.4 Built-In Six Curated Cultural & Desktop Palettes (`data-palette`)

| Slug | Name | Atmosphere | Light `--bg-canvas` | Light `--accent` | Dark `--accent` | Dark `--accent-btn` |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: |
| `apple-blue` | **海蓝** | Native macOS silver & system blue | `#F6F7F9` | `#0066CC` | `#4DA3FF` | `#0066CC` |
| `warm-paper` | **宣纸** | Warm archival rice-paper & pine jade | `#F5F3EE` | `#175C4A` | `#58C7A3` | `#175C4A` |
| `classic-cobalt` | **群青** | Crisp mineral ice & deep cobalt | `#F3F6FB` | `#1D4EA8` | `#82B0FF` | `#2156B8` |
| `celadon-slate` | **青灰** | Song-porcelain celadon grey & mist slate | `#F2F5F7` | `#345066` | `#9EC0D8` | `#345066` |
| `ink-graphite` | **水墨** | Neutral monochrome ink & pure graphite | `#F4F4F2` | `#32363B` | `#C2C8D0` | `#3D4249` |
| `apple-space` | **深空** | Machined anodized aluminium & steel blue | `#F5F6F8` | `#2C313A` | `#8AB8FF` | `#2A4B7C` |

---

## 3. Typography Rules (`Typography`)

### 3.1 Font Families
- **UI Sans (`--font-sans`)**: `-apple-system, BlinkMacSystemFont, "Segoe UI Variable Text", "PingFang SC", "Microsoft YaHei UI", system-ui, sans-serif`
- **Code & Network Mono (`--font-mono`)**: `"SF Mono", "Cascadia Mono", Consolas, ui-monospace, monospace`
- **Note on Font Substitutes**: Zero webfont downloads or proprietary font files are bundled. Always rely on the native OS variable UI font (`Segoe UI Variable Text` on Windows 11, `SF Pro` / `PingFang SC` on Apple devices) for `0ms` FOIT and authentic OS rendering.

### 3.2 Full Type Hierarchy

| Role | Size | Weight | Line Height | Tracking | Usage |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **Workspace Header (`h1`)** | `14px` | `650` | `1.30` | `-0.01em` | Top toolbar view title (`手机来件`, `设置`) |
| **Brand & Modal Title** | `13.5px` | `620–650` | `1.35` | `-0.01em` | Sidebar app title, Quick Look filename |
| **Desktop Base (`body`)** | `13px` | `400–500` | `1.45` | `0` | File rows, sidebar nav items, inline quick-send textarea |
| **Mobile Base (`body.mobile-mode`)** | `14px` | `400–500` | `1.45` | `0` | iPhone `/drop` web station body & list rows |
| **Primary / Secondary Button** | `12.5px` | `560` | `1.25` | `0` | `.btn` standard action buttons |
| **Filter Pill & Subtle Action** | `12px` | `500–600` | `1.25` | `0` | `.filter-pill`, `.subtle-action-btn`, status footer |
| **Badge, Hint & Micro-Meta** | `11px–11.5px` | `500–600` | `1.35` | `0` | `.nav-badge`, file byte size, timestamps, `.ql-zoom-pill` |

### 3.3 Mandatory Tabular Numerals
`font-variant-numeric: tabular-nums` is enforced globally on `html, body, #root`. Byte sizes (`98.4 KB`), timestamps (`01:58`), item badges, upload progress percentages, and Quick Look zoom readouts (`100%` → `314%`) never jitter horizontally when digits change.

---

## 4. Layout Principles (`Layout`)

### 4.1 Spacing Scale
Tight desktop rhythm built on `2px / 4px` micro-steps inside controls and `8px / 12px / 14px` structural padding:
- **Micro gaps**: `2px` (nav stack, zoom pill buttons), `5px–6px` (icon-to-label inside buttons, toolbar cluster), `8px` (header groups, sidebar icon-to-text).
- **Container padding**: Sidebar `11px 8px 9px` · Toolbar `0 6px 0 14px` · Inline send bar `2px 14px 9px` · Main scroll canvas `12px 14px 64px` · Grid gap `10px`.

### 4.2 Grid & Window Geometry
- **Desktop Main Window**: `960 × 620` default (`760 × 480` minimum), `display: grid; grid-template-columns: 180px minmax(0, 1fr)`.
- **Notification Capsule**: `336 × 72` fixed frameless window anchored at bottom-right work-area inset.
- **Quick Look Stage**: `width: min(92vw, 880px); height: min(88vh, 560px)` centered over `--bg-modal-backdrop`.
- **Finder Tile Grid**: `grid-template-columns: repeat(auto-fill, minmax(154px, 1fr)); gap: 10px`.

### 4.3 Whitespace & Progressive Disclosure Philosophy
Whitespace is functional separation, never decorative padding. In **Settings (`SettingsPane`)**, the primary viewport shows only three clean cards: **Paired Devices & QR**, **Core Automation Toggles**, and **Theme & Palette Swatches**. Low-frequency items (custom port, SMB/WebDAV URLs, live HTTP request logs) live inside `<details>` disclosure drawers.

---

## 5. Depth, Elevation & Shapes (`Elevation & Shapes`)

### 5.1 Shadow System & Hardware Surfaces
- **Level 0 — Flat Structural Panes (`--bg-sidebar`, `--bg-canvas`, `--bg-toolbar`)**: Separated strictly by `1px solid var(--hairline)`, zero drop shadow.
- **Level 1 — Resting Controls & Grid Tiles (`--shadow-xs` / `--shadow-card`)**:
  - Light: `0 1px 2px rgba(15, 23, 42, 0.055), 0 0 0 0.5px rgba(15, 23, 42, 0.04)`
  - Dark: `0 1px 3px rgba(0, 0, 0, 0.32), 0 0 0 1px rgba(255, 255, 255, 0.045)`
- **Level 2 — PDF Page Sheet on Stage**: Zero-layout-offset shadow `0 0 0 1px rgba(0, 0, 0, 0.1), 0 2px 12px rgba(0, 0, 0, 0.09)` on `#FFFFFF` paper (never use `border: 1px` on scaled sheets so floating-point layout baking stays exact).
- **Level 3 — Floating Quick Look Modal (`--shadow-float`)**:
  - Light: `0 16px 40px rgba(10, 14, 24, 0.22), 0 2px 6px rgba(10, 14, 24, 0.08)`
  - Dark: `0 20px 48px rgba(0, 0, 0, 0.62), 0 0 0 1px rgba(255, 255, 255, 0.1)`
- **Window Outer Edge**: Hardware DWM `DWMWCP_ROUND` (`transparent: false`), crisp `1px solid var(--hairline-strong)`, zero WebView alpha-border bleed.

### 5.2 Border Radius Scale
- `10px` — Quick Look modal window (`.quicklook-window`)
- `8px` — Root desktop frame (`.window-frame`, `0px` when maximized), grid tile cards (`.tile-card`)
- `7px` — Inline quick-send input wrapper (`.quick-send-input-wrap`), `34px` file send CTA (`.quick-file-btn`)
- `6.5px` — `26 × 26` sidebar brand squircle (`.brand-squircle`)
- `6px` — Standard buttons (`.btn`), sidebar nav items (`.nav-btn`), search input
- `5px` — Filter pills, compact icon buttons (`26 × 26`), window caption buttons (`29 × 28`), inline send submit
- `99px` — Count badges (`.nav-badge`), status dots, floating zoom control pill (`.ql-zoom-pill`)

---

## 6. Component Stylings (`Components`)

### 6.1 Buttons (`.btn`, `.icon-btn`, `.subtle-action-btn`)
- **Primary (`.btn-primary`)**: Height `28px` (`34px` for `.quick-file-btn`), padding `0 11px`, radius `6px`, fill `var(--accent-btn, var(--accent))`, text `#FFFFFF`.
  - *Hover*: `var(--accent-hover)` · *Active*: `transform: scale(0.98)` (`80ms`) · *Disabled*: opaque `var(--bg-subtle)` fill, `var(--ink-tertiary)` text, `1px solid var(--hairline)` · *Focus*: `2px solid var(--accent)` (`outline-offset: 1px`).
- **Secondary (`.btn-secondary`)**: Fill `var(--bg-elevated)`, border `1px solid var(--hairline-strong)`, text `var(--ink-primary)`. Hover washes to `var(--bg-hover)`; toggled state `.active-btn` uses `var(--accent)` border/text on `var(--accent-soft)`.
- **Window Caption Controls (`.win-controls button`)**: `29 × 28`, radius `5px`, `var(--ink-secondary)`; `.win-close:hover` turns solid `#C5221F` with `#FFFFFF` glyph.

### 6.2 Inline Quick-Send Bar (`.quick-send-bar`)
- Sits directly beneath `.toolbar` in `--bg-toolbar` (`border-bottom: 1px solid var(--hairline)`).
- `.quick-send-input-wrap`: `min-height: 34px`, `--bg-elevated`, `1px solid var(--hairline-strong)`, radius `7px`; border shifts to `var(--accent)` on `:focus-within`.
- Auto-sizing `<textarea>` (`field-sizing: content`, `min-height: 26px`, `max-height: 92px`): `Enter` submits immediately, `Shift+Enter` inserts newline.

### 6.3 Pooled Finder Table & Tile Cards (`TransferViews`)
- **DOM Slot Pool**: Renders a fixed pool of `<tr>` or `.tile-card` slots (`key={idx}`) translated on a GPU virtual stage (`contain: layout style`), zero DOM allocation during high-speed scrolling.
- **States**: Resting transparent row with `1px` `--hairline` bottom divider (`.last-row` omits border without `:last-child` selector invalidation); Hover `var(--bg-hover)`; Selected `var(--bg-selected)`. Supports native Win32 OLE `DoDragDrop` out to Explorer/WeChat.

### 6.4 Sidebar Navigation (`.sidebar`)
- `30px` row height, `6px` radius, `8px` icon-text gap, sliding `.nav-active-pill` (`var(--bg-nav-active)`, `transition: transform 0.13s cubic-bezier(0.2, 0.9, 0.3, 1)`).
- Active item promotes font-weight `500 → 600` and colors its `15px` SVG icon in `var(--accent)`.

### 6.5 Signature Components
- **240Hz Grab-to-Pan Stage (`PanZoomStage`)**: Unified canvas for electronic invoices, multi-page PDFs (rendered via native Direct2D `Windows.Data.Pdf`), and full-resolution images. Opens framed at `100%` with zero scrollbars; `cursor: grab` → `grabbing` press-to-pan; cursor-anchored wheel zoom (`50%–550%`); floating bottom-center `.ql-zoom-pill` (`height: 28px`, `− | 100% | +`).
- **Non-Activating Corner Capsule**: `336 × 72` elevated toast showing file thumbnail/icon, source badge (`我的 iPhone · 已置入剪贴板`), filename, `Ctrl+V` hint, primary `查看` button, and dismiss `×`. Draggable directly as a native file source.

---

## 7. Do's and Don'ts (`Guardrails`)

### Do
- **Do** keep desktop UI strictly anchored to the `13px` type scale, `28px–34px` control heights, and `tabular-nums` alignment.
- **Do** use the five-tier opaque surface tokens (`--bg-shell` through `--bg-elevated`) and `--ease-snappy: cubic-bezier(0.2, 0.9, 0.3, 1)` (`90ms–130ms`) for crisp, instant transitions.
- **Do** coalesce high-frequency pointer/wheel transforms to `<= 1` DOM write per `requestAnimationFrame`, and bake zoom scale into floating-point layout dimensions `180ms` after gesture idle while releasing `data-interacting` so Blink resamples crisp native glyphs with `< 0.01px` drift.
- **Do** cache `getBoundingClientRect()` at gesture start / `ResizeObserver`, and retain module-level singletons for `<colgroup>`, `<Icon>` SVGs, and `Intl.DateTimeFormat`.
- **Do** center native Win32 file dialogs on the root `GA_ROOT` `HWND` and keep background notification capsules non-focus-stealing (`focus: false`).

### Don't
- **Don't** use fullscreen or large-area `backdrop-filter: blur(...)` anywhere—it breaks Independent Flip and drops frames on `165Hz–360Hz` HiDPI displays.
- **Don't** leave permanent `will-change: transform` on `.quicklook-window.entered` (`transform: none` after entrance!) or idle `.ql-pan-canvas`—permanent promotion locks Chromium's `PictureLayerImpl` raster scale to a blurry `1.0x` thumbnail when zooming.
- **Don't** reintroduce modal popups for sending plain text, or render PDFs inside browser `<iframe src="...pdf">` (except as an automatic fallback for password-encrypted PDFs).
- **Don't** invent whimsical/cringe feature jargon or copy casual user phrasing verbatim into UI labels; use clean, standard desktop terminology.
- **Don't** mount all `<img>` pages of a long PDF at once—virtualize to visible pages `± 1` neighbor (`2880px` physical cap for 1–2 page invoices, `2048px` for 3+ pages, `24 MiB` in-memory LRU, zero disk cache clutter).

---

## 8. Responsive Behavior (`Responsive`)

### 8.1 Desktop Window Breakpoints (`760px` – `1920px+`)
- **`>= 840px` (Default `960 × 620`)**: Full `180px` sidebar + `44px` toolbar showing inline filter pills (`全部 / 图片 / 视频 / PDF / 文本 / 其他`), fluid search box (`clamp(106px, 15vw, 150px)`), view switcher, batch actions, and window controls with zero wrapping.
- **`760px – 839px` (Compact Narrow Window)**: Filter pill strip collapses automatically into `.filter-compact-select` (`height: 26px`), sidebar tightens gracefully, preserving zero horizontal overflow down to the hard `760 × 480` minimum window bound.
- **Maximized State (`.window-frame.maximized`)**: Outer `border-radius` and `1px` frame border drop to `0` for edge-to-edge screen flushness.

### 8.2 Mobile Web Drop Station (`/?mode=mobile` & `/drop`)
- Switches root to `body.mobile-mode` (`14px` type, `user-select: auto`), single-column stacked cards, `env(safe-area-inset-bottom)` padding, and **`>= 40px` minimum touch targets** for upload, copy, and streaming playback controls.

---

## 9. Agent Prompt Guide (`Prompting & Quick Reference`)

### 9.1 Quick Token Cheat Sheet
- **Canvas / Elevated / Sidebar (Light)**: `#F6F7F9` / `#FFFFFF` / `#E8EAEF`
- **Canvas / Elevated / Sidebar (Dark)**: `#1F2126` / `#282B32` / `#1A1B1F`
- **Ink Primary / Secondary / Tertiary (Light)**: `#16181C` / `#4E5561` / `#636B78`
- **Primary Accent (Light / Dark Text / Dark Button)**: `#0066CC` / `#4DA3FF` / `#0066CC`
- **Geometry**: Window `960×620`, Sidebar `180px`, Toolbar `44px`, Button `28px` (`radius: 6px`), Base Font `13px` (`tabular-nums`), Motion `90ms–130ms cubic-bezier(0.2, 0.9, 0.3, 1)`.

### 9.2 Ready-to-Use Prompts for AI Coding Agents

> **New Feature / Panel Prompt**
> *"Read `./DESIGN.md` before writing any UI or CSS. Match AirBridge's compact `13px` native desktop density (`28px` buttons, `6px–8px` radii, `tabular-nums`, 5-tier opaque surface tokens `--bg-shell` to `--bg-elevated` across light and dark modes). Do not add modal dialogs for inline tasks, do not use `backdrop-filter: blur()`, and ensure zero layout reflow or React state churn on high-refresh-rate scroll/drag paths."*

> **UI Audit / Refactor Prompt**
> *"Audit this component against `./DESIGN.md` Sections 2, 6, and 7. Verify `>= 5.0:1` WCAG AA contrast in both light and dark palettes, confirm `--accent` vs `--accent-btn` dark-mode separation, verify zero clipping at `760×480` min-window size, and check that `will-change: transform` is never left permanently active on idle containers."*
