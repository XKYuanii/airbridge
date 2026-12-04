# 隔空快传 · AirBridge — Version 4 (`v4`)

> **迭代轮次**：第 3 轮 Codex (`gpt-6.2-astra`) 深度审查反馈 → Antigravity 操刀实现（`v3 -> v4`）  
> **核心主题**：深滚过滤视口零空白、SQLite 服务端权威搜索与复合游标分页、Win32 单句柄无竞争镜像校验删除、主题与强调色解耦、仅本机模式扫码防误导及像素级排版减法

## 本版相对 `v3` 的核心进化

1. **视口虚拟化深滚过滤零空白与无障碍焦点保障 (`TransferViews.tsx` + `DesktopApp.tsx`)**
   - 修复了从 350 项深滚位置（如 `scrollTop = 12000`）切换到较少结果集（如 60 项）时窗口切片返回空数组导致空白的边界问题：对 `scrollTop`、`[listStart, listEnd]` 与 `[startRow, endRow]` 执行双重边界夹紧，并按真实 DOM 行高/网格行距动态更新步距。
   - 保证任何非空列表/网格在任意滚动位置始终存在唯一可见的 `tabIndex={0}` 键盘入口（`effectiveTabStopId`），彻底区分鼠标点击选择与键盘焦点自动抢占，使 `Space` 在多选模式下切换勾选、`Shift+Space` 打开快速查看、方向键严格限定在记录区与 `body` 响应。
2. **SQLite 服务端权威过滤、搜索与 `(pinned, created_at, id)` 复合游标分页 (`db.rs` + `server.rs`)**
   - 搜索词、类型筛选（含 `text` 合并 `text/code` 及 `other` 排除项）与导航分区全部由后端 SQLite 权威执行，即使第 355 条及更早历史记录也能秒级搜出。
   - 新增 `(after_pinned, after_created, after_id)` 复合游标与前端 `queryGenRef` 请求代次门禁，浏览中途有新来件插入也不会出现漏项、重项或旧请求覆盖新视图。
3. **Win32 单句柄镜像删除证明与零覆盖原子落盘 (`win_shell.rs` + `transfer.rs` + `lib.rs`)**
   - `delete_verified_mirror_single_handle` 通过单次打开 `GENERIC_READ | DELETE`（仅共享读 `FILE_SHARE_READ`）在同一句柄上核验文件大小、Win32 File ID 与 SHA-256 后直接置位 `FileDispositionInfo`，彻底消除路径级 TOCTOU 竞争；同时对缺少指纹的旧版升级记录采取保守保留策略，绝不误删用户文件。
   - `export_to_explicit_root` 改用不带覆盖标志的 `MoveFileExW` 原子发布，跨 NTFS / SMB / exFAT / FAT32 均不暴露半截临时文件；目录快速连续切换引入 `migration_gen` 代次中断，且 `settings_lock` 在耗时镜像同步前即刻释放。
   - 单实例接力兼容无 `old_pid` 的早期 `v1/v2` 实例，先释放本地探测句柄再轮询全局互斥体完成平滑交接。
4. **视觉克制减法与状态真实性 (`SettingsPane.tsx` + `styles.css` + `MobileDropApp.tsx`)**
   - **明暗模式与强调色解耦**：`浅色 + 深空` 保持清爽浅色冷灰界面与深空强调色，不再强制跳入暗色模式。
   - **仅本机模式防误导**：「仅本机模式」下设备徽标诚实显示「已配对」而非「在线」，展开扫码配对时提示开启局域网直连而非渲染手机无法访问的 `127.0.0.1` 二维码。
   - **Quick Look 零残影**：模态窗主体首帧即保持 100% 不透明，仅背景遮罩淡入，彻底消除打开瞬间的底层文字透出。
   - **列表/网格/胶囊通知/手机网页端减法**：移除单选网格勾选圆圈与深色悬浮底块、收敛常规「来件」与重复状态词、精简悬停按钮为「复制 + 快速查看」2 个高频动作、强化角落胶囊文件名主次层级，并将手机端长文本预览限制在 3 行且折叠快捷指令长步骤。

## 目录结构

- `隔空快传.exe` — 本版独立单文件可执行程序（双击即可自动接管当前运行实例并体验 `v4`）
- `screenshots/` — 本版 9 张高分屏实测截图（含 `9-minwidth-760x480.png` 极限窄窗验证）
- `ui-src/` — 本版完整前端源码快照
- `rust-src/` — 本版完整 Rust 后端与集成测试快照
