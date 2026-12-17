import type { LocalCleanup, TransferItem } from './api'

export type UiLang = 'zh' | 'en'

const UI_LANG_STORAGE_KEY = 'airbridge_ui_lang'
const MOBILE_LANG_STORAGE_KEY = 'airbridge_mobile_lang'

export function normalizeLang(raw?: string | null): UiLang {
  if (raw === 'en') return 'en'
  if (raw === 'zh') return 'zh'
  const nav = typeof navigator !== 'undefined' ? (navigator.language || '').toLowerCase() : 'zh'
  return nav.startsWith('zh') ? 'zh' : 'en'
}

let activeUiLang: UiLang = (() => {
  try {
    const saved = localStorage.getItem(UI_LANG_STORAGE_KEY)
    if (saved === 'zh' || saved === 'en') return saved
  } catch {
    // ignore storage errors
  }
  return normalizeLang(null)
})()

export function getActiveUiLang(): UiLang {
  return activeUiLang
}

function applyDocumentLang(lang: UiLang): void {
  if (typeof document !== 'undefined') {
    document.documentElement.lang = lang === 'en' ? 'en' : 'zh-CN'
    document.title = lang === 'en' ? 'AirBridge' : '隔空快传'
  }
}

export function setActiveUiLang(lang: UiLang): void {
  activeUiLang = lang
  applyDocumentLang(lang)
  try {
    localStorage.setItem(UI_LANG_STORAGE_KEY, lang)
  } catch {
    // ignore
  }
}

export function getInitialMobileLang(): UiLang {
  try {
    const saved = localStorage.getItem(MOBILE_LANG_STORAGE_KEY)
    if (saved === 'zh' || saved === 'en') {
      activeUiLang = saved
      applyDocumentLang(saved)
      return saved
    }
    const detected = normalizeLang(null)
    localStorage.setItem(MOBILE_LANG_STORAGE_KEY, detected)
    activeUiLang = detected
    applyDocumentLang(detected)
    return detected
  } catch {
    const fallback = normalizeLang(null)
    activeUiLang = fallback
    applyDocumentLang(fallback)
    return fallback
  }
}

export function setMobileUiLang(lang: UiLang): void {
  activeUiLang = lang
  applyDocumentLang(lang)
  try {
    localStorage.setItem(MOBILE_LANG_STORAGE_KEY, lang)
  } catch {
    // ignore
  }
}

export const PALETTE_LABELS: Record<UiLang, Record<string, string>> = {
  zh: {
    'apple-blue': '海蓝',
    'apple-space': '深空',
    'warm-paper': '宣纸',
    'classic-cobalt': '群青',
    'celadon-slate': '青灰',
    'ink-graphite': '水墨',
  },
  en: {
    'apple-blue': 'Ocean',
    'apple-space': 'Space',
    'warm-paper': 'Paper',
    'classic-cobalt': 'Cobalt',
    'celadon-slate': 'Celadon',
    'ink-graphite': 'Graphite',
  },
}

export const CHANNEL_LABELS: Record<UiLang, Record<string, string>> = {
  zh: {
    shortcut: '快捷指令',
    webdav: '共享挂载',
    pwa: '网页投送',
    desktop: '本机投送',
  },
  en: {
    shortcut: 'Shortcuts',
    webdav: 'WebDAV',
    pwa: 'Web Drop',
    desktop: 'This PC',
  },
}

export const KIND_LABELS: Record<UiLang, Record<string, string>> = {
  zh: {
    image: '图像',
    video: '视频',
    audio: '音频',
    pdf: 'PDF 文档',
    text: '文本',
    code: '代码与数据',
    archive: '压缩归档',
    other: '文件',
  },
  en: {
    image: 'Image',
    video: 'Video',
    audio: 'Audio',
    pdf: 'PDF Document',
    text: 'Text',
    code: 'Code & Data',
    archive: 'Archive',
    other: 'File',
  },
}

const ZH_DICT = {
  appName: '隔空快传',
  navMainAria: '主导航',
  navAll: '全部',
  navRecentTitle: '最近记录',
  navInbound: '手机来件',
  navOutbound: '发往手机',
  navArchived: '已归档',
  navSettings: '设置',

  filterAll: '全部',
  filterAllTypes: '全部类型',
  filterImage: '图片',
  filterVideo: '视频',
  filterPdf: 'PDF',
  filterText: '文本',
  filterOther: '其他',
  filterAria: '类型筛选',

  statusPaired: '手机已配对',
  statusWaitingPair: '等待手机配对',
  statusLocalOnly: '仅本机模式',
  tipLanPrefix: '局域网直连：',
  tipTailscalePrefix: '远程安全隧道：',
  tipLocalOnly: '当前仅本机模式，点击前往设置开启局域网直连',
  openSyncFolder: '打开同步文件夹',

  searchPlaceholder: '搜索…',
  searchAria: '搜索记录',
  searchClearAria: '清空搜索',
  viewModeAria: '视图模式',
  viewList: '列表视图',
  viewGrid: '网格视图',
  cleanProcessedBtn: '归档已处理',
  selectBtn: '多选',
  doneBtn: '完成',

  winMinimize: '最小化',
  winMaximize: '最大化',
  winRestore: '还原',
  winCloseToTray: '隐藏到托盘（后台保持接收）',

  quickSendPlaceholder: '发文字或链接到手机…',
  quickSendAria: '发文字或链接到手机',
  quickSendBtn: '发送',
  quickSendingBtn: '发送中',
  quickSendHint: 'Enter 发送 · Shift+Enter 换行',
  quickSendFileBtn: '添加文件',
  removeAttachment: '移除附件',
  stageError: '文件不存在或无法添加',
  sendFailed: '未发送的内容已保留',
  quickSentToast: '已发往手机队列',

  loadingRecords: '正在读取本地记录…',
  emptyNoMatchTitle: '没有匹配的记录',
  emptyNoArchiveTitle: '暂无归档记录',
  emptyNoOutboundTitle: '暂无待接收文件',
  emptyUnpairedTitle: '尚未连接手机',
  emptyNoTransfersTitle: '暂无传输记录',
  emptySwitchAllHint: '可切换回全部类型查看其他文件与文本。',
  emptyArchiveHint: '归档后的文件与文本会整齐保存在此处。',
  emptySendHint: '在上方输入文字、添加或拖入文件，确认后点击「发送」。',
  emptyFirstPairHint: '首次使用请前往设置扫码连接你的 iPhone。',
  clearSearchBtn: '清空搜索词',
  viewAllTypesBtn: '查看全部类型',
  goPairPhoneBtn: '前往连接手机',

  colName: '名称',
  colStatus: '状态',
  colSize: '大小',
  colTime: '时间',
  selectAllTitle: '全选 / 取消全选',
  statusInbound: '来件',
  statusReceived: '已接收',
  statusPendingOut: '待手机收',
  dirShortIn: '来件',
  dirShortAck: '已收',
  dirShortOut: '发往手机',
  badgePending: '待收',
  badgePinned: '置顶',
  localSendSource: '本机投送',
  localPrefix: '本机',
  loadMoreBtn: '加载更早记录',
  loadingMoreBtn: '正在加载…',

  ctxQuickLook: '快速查看',
  ctxCopy: '复制到剪贴板',
  ctxReveal: '在文件夹中显示',
  ctxOpenDefault: '使用默认应用打开',
  ctxPin: '置顶',
  ctxUnpin: '取消置顶',
  ctxArchive: '归档',
  ctxUnarchive: '移出归档',
  ctxDelete: '删除记录',
  ctxRemoveOnly: '仅移除记录',
  ctxRecycle: '删除并移入回收站',
  ctxWithdraw: '撤回发送并删除记录',
  ctxDeleteSent: '删除发送记录',
  deleteOptions: '删除选项',
  toastPaused: '已暂停投送，移出归档后可继续领取',
  toastWithdrawn: '已停止投送，电脑原文件已保留',
  toastTextWithdrawn: '已停止投送并删除记录',
  toastSentDeleted: '已删除记录，手机已保存的文件不受影响',
  toastRemovedOnly: '已移除记录，本地文件已保留',
  toastDeleted: '已删除记录',
  toastRecycled: '已删除记录，本地文件已移入回收站',
  toastModified: '已删除记录，本地文件已被修改，已保留',
  toastInUse: '已删除记录，本地文件正被占用，已保留',
  toastMissing: '已删除记录（本地文件已不存在）',
  toastShared: '已删除记录，本地文件仍被其他记录引用，已保留',
  toastSkipped: '已删除记录，本地文件未通过回收检查，已保留',

  dockAria: '批量操作栏',
  dockEmptyHint: '点击或按空格勾选项目',
  dockSelectAll: '全选',
  dockDeselectAll: '取消全选',
  dockDelete: '删除',
  dockCancel: '取消',

  dropTitle: '松手添加到待发送',

  toastCopied: '已复制到剪贴板',
  toastCopyFailed: '复制失败',
  toastPinned: '已置顶',
  toastUnpinned: '已取消置顶',
  toastArchived: '已归档',
  toastUnarchived: '已移出归档',
  toastNoProcessed: '当前视图暂无可归档的已处理项',
  toastClipTextSent: '已将剪贴板文本发往手机',

  qlRotateLeft: '向左旋转 90°',
  qlRotateRight: '向右旋转 90°',
  qlCopyText: '复制全文',
  qlCopyImage: '复制图片',
  qlCopyGeneric: '复制',
  qlReveal: '定位',
  qlOpen: '打开',
  qlCloseAria: '关闭快速查看',
  qlPrevTitle: '上一个 (←)',
  qlNextTitle: '下一个 (→)',
  qlParsingPdf: '正在解析文档页面…',
  qlLoadingText: '正在加载完整正文…',
  qlOpenLinkInBrowser: '在浏览器中打开此链接',
  qlHeifFallbackHint: '原件已完整保留。当前系统未安装 HEIF 图像解码扩展，可在默认看图应用中打开。',
  qlOpenDefaultBtn: '使用默认程序打开',
  qlSourcePrefix: '来源：',
  qlDefaultIphone: 'iPhone 来件',
  qlPanZoomFooter: '按住画面拖动 · 滚轮缩放 · 双击放大 · Space 关闭',
  qlZoomOut: '缩小',
  qlZoomIn: '放大',
  qlZoomReset: '复位自适应大小',

  capClipboardDone: '已置入剪贴板',
  capNewInbound: '新来件',
  capReceived: '已收到',
  capPasteTextHint: '可直接 Ctrl+V 粘贴',
  capPasteOrDragHint: '可粘贴或拖出',
  capClickReadHint: '点击查看全文',
  capHoldDragHint: '按住图标可拖出',
  capDragTip: '按住可直接拖入微信或桌面',
  capViewBtn: '查看',
  capCloseAria: '关闭通知',
}

export type Dict = typeof ZH_DICT

const EN_DICT: Dict = {
  appName: 'AirBridge',
  navMainAria: 'Main navigation',
  navAll: 'Recent',
  navRecentTitle: 'Recent',
  navInbound: 'Inbound',
  navOutbound: 'Outbound',
  navArchived: 'Archived',
  navSettings: 'Settings',

  filterAll: 'All',
  filterAllTypes: 'All Types',
  filterImage: 'Photos',
  filterVideo: 'Video',
  filterPdf: 'PDF',
  filterText: 'Text',
  filterOther: 'Other',
  filterAria: 'Filter by type',

  statusPaired: 'iPhone Paired',
  statusWaitingPair: 'Awaiting Pair',
  statusLocalOnly: 'Local Only',
  tipLanPrefix: 'LAN Direct: ',
  tipTailscalePrefix: 'Secure Tunnel: ',
  tipLocalOnly: 'Local-only mode. Click to enable LAN access in Settings',
  openSyncFolder: 'Open Sync Folder',

  searchPlaceholder: 'Search…',
  searchAria: 'Search transfers',
  searchClearAria: 'Clear search',
  viewModeAria: 'View mode',
  viewList: 'List View',
  viewGrid: 'Grid View',
  cleanProcessedBtn: 'Clean Up',
  selectBtn: 'Select',
  doneBtn: 'Done',

  winMinimize: 'Minimize',
  winMaximize: 'Maximize',
  winRestore: 'Restore',
  winCloseToTray: 'Hide to System Tray (keep receiving)',

  quickSendPlaceholder: 'Send text or link to iPhone…',
  quickSendAria: 'Send text or link to iPhone',
  quickSendBtn: 'Send',
  quickSendingBtn: 'Sending',
  quickSendHint: 'Enter to send · Shift+Enter newline',
  quickSendFileBtn: 'Add Files',
  removeAttachment: 'Remove attachment',
  stageError: 'File missing or unavailable',
  sendFailed: 'Unsent items are still in your draft',
  quickSentToast: 'Queued for iPhone',

  loadingRecords: 'Loading local transfers…',
  emptyNoMatchTitle: 'No Matching Transfers',
  emptyNoArchiveTitle: 'No Archived Items',
  emptyNoOutboundTitle: 'No Pending Outbound Files',
  emptyUnpairedTitle: 'No iPhone Paired Yet',
  emptyNoTransfersTitle: 'No Transfers Yet',
  emptySwitchAllHint: 'Switch back to All Types to view other files and notes.',
  emptyArchiveHint: 'Archived files and text snippets are kept neatly here.',
  emptySendHint: 'Type or add files above, or drop them here. Choose Send when ready.',
  emptyFirstPairHint: 'Open Settings and scan the QR code with your iPhone to pair.',
  clearSearchBtn: 'Clear Search',
  viewAllTypesBtn: 'Show All Types',
  goPairPhoneBtn: 'Pair iPhone',

  colName: 'Name',
  colStatus: 'Status',
  colSize: 'Size',
  colTime: 'Time',
  selectAllTitle: 'Select all / Deselect all',
  statusInbound: 'Inbound',
  statusReceived: 'Received',
  statusPendingOut: 'Pending',
  dirShortIn: 'Inbound',
  dirShortAck: 'Done',
  dirShortOut: 'Outbound',
  badgePending: 'Pending',
  badgePinned: 'Pinned',
  localSendSource: 'This PC',
  localPrefix: 'PC',
  loadMoreBtn: 'Load Older Transfers',
  loadingMoreBtn: 'Loading…',

  ctxQuickLook: 'Quick Look',
  ctxCopy: 'Copy to Clipboard',
  ctxReveal: 'Reveal in Explorer',
  ctxOpenDefault: 'Open with Default App',
  ctxPin: 'Pin to Top',
  ctxUnpin: 'Unpin',
  ctxArchive: 'Archive',
  ctxUnarchive: 'Unarchive',
  ctxDelete: 'Delete Record',
  ctxRemoveOnly: 'Remove Record Only',
  ctxRecycle: 'Delete & Move to Recycle Bin',
  ctxWithdraw: 'Withdraw & Delete',
  ctxDeleteSent: 'Delete Sent Record',
  deleteOptions: 'Delete options',
  toastPaused: 'Delivery paused. Unarchive to resume.',
  toastWithdrawn: 'Delivery stopped. Original file on PC kept.',
  toastTextWithdrawn: 'Delivery stopped and record deleted.',
  toastSentDeleted: 'Record deleted. Files saved on your phone are unaffected.',
  toastRemovedOnly: 'Record removed. Local file kept.',
  toastDeleted: 'Record deleted.',
  toastRecycled: 'Record deleted. Local file moved to the Recycle Bin.',
  toastModified: 'Record deleted. Modified local file kept.',
  toastInUse: 'Record deleted. Local file kept because it is in use.',
  toastMissing: 'Record deleted. Local file was already missing.',
  toastShared: 'Record deleted. Local file kept for other records.',
  toastSkipped: 'Record deleted. Local file kept because recycling was unavailable.',

  dockAria: 'Batch actions',
  dockEmptyHint: 'Click or press Space to select items',
  dockSelectAll: 'Select All',
  dockDeselectAll: 'Deselect',
  dockDelete: 'Delete',
  dockCancel: 'Cancel',

  dropTitle: 'Drop to stage for sending',

  toastCopied: 'Copied to clipboard',
  toastCopyFailed: 'Copy failed',
  toastPinned: 'Pinned to top',
  toastUnpinned: 'Unpinned',
  toastArchived: 'Archived',
  toastUnarchived: 'Moved out of archive',
  toastNoProcessed: 'No processed items to archive in this view',
  toastClipTextSent: 'Sent clipboard text to iPhone',

  qlRotateLeft: 'Rotate 90° Left',
  qlRotateRight: 'Rotate 90° Right',
  qlCopyText: 'Copy Text',
  qlCopyImage: 'Copy Image',
  qlCopyGeneric: 'Copy',
  qlReveal: 'Reveal',
  qlOpen: 'Open',
  qlCloseAria: 'Close Quick Look',
  qlPrevTitle: 'Previous (←)',
  qlNextTitle: 'Next (→)',
  qlParsingPdf: 'Loading PDF pages…',
  qlLoadingText: 'Loading full text…',
  qlOpenLinkInBrowser: 'Open Link in Browser',
  qlHeifFallbackHint: 'Original file preserved. HEIF Image Extensions are not installed—open in your default viewer.',
  qlOpenDefaultBtn: 'Open with Default App',
  qlSourcePrefix: 'From: ',
  qlDefaultIphone: 'iPhone',
  qlPanZoomFooter: 'Drag to pan · Wheel to zoom · Double-click zoom · Space close',
  qlZoomOut: 'Zoom out',
  qlZoomIn: 'Zoom in',
  qlZoomReset: 'Reset zoom to fit',

  capClipboardDone: 'Copied',
  capNewInbound: 'New Inbound',
  capReceived: 'Received',
  capPasteTextHint: 'Press Ctrl+V to paste',
  capPasteOrDragHint: 'Ctrl+V or drag out',
  capClickReadHint: 'Click to view full text',
  capHoldDragHint: 'Hold icon to drag out',
  capDragTip: 'Drag directly into chat or desktop',
  capViewBtn: 'View',
  capCloseAria: 'Dismiss notification',
}

export function getDict(lang: UiLang): Dict {
  return lang === 'en' ? EN_DICT : ZH_DICT
}

export function hasLocalInbound(item: TransferItem): boolean {
  return item.direction === 'inbound' && Boolean(item.exported_path)
}

export function deleteLabel(item: TransferItem, t: Dict): string {
  if (item.direction === 'outbound') return item.acknowledged_at ? t.ctxDeleteSent : t.ctxWithdraw
  return hasLocalInbound(item) ? t.ctxRecycle : t.ctxDelete
}

export function deleteToast(item: TransferItem, recycle: boolean, local: LocalCleanup): string {
  const t = getDict(getActiveUiLang())
  if (item.direction === 'outbound') {
    if (item.acknowledged_at) return t.toastSentDeleted
    return item.kind === 'text' ? t.toastTextWithdrawn : t.toastWithdrawn
  }
  if (!recycle && hasLocalInbound(item)) return t.toastRemovedOnly
  if (local?.recycled) return t.toastRecycled
  if (local?.modified) return t.toastModified
  if (local?.in_use) return t.toastInUse
  if (local?.missing) return t.toastMissing
  if (local?.shared) return t.toastShared
  return local?.skipped || hasLocalInbound(item) ? t.toastSkipped : t.toastDeleted
}

export function batchDeleteToast(n: number, recycle: boolean, local: LocalCleanup, hasLocal = true): string {
  const en = getActiveUiLang() === 'en'
  if (!recycle && hasLocal) return en ? `Removed ${n} records. Local inbound files kept.` : `已移除 ${n} 条记录，本地来件已保留`
  const parts = [en ? `Deleted ${n} records` : `已删除 ${n} 条记录`]
  if (local?.recycled) parts.push(en ? `${local.recycled} moved to Recycle Bin` : `${local.recycled} 个本地来件已移入回收站`)
  if (local?.modified) parts.push(en ? `${local.modified} modified files kept` : `${local.modified} 个因已修改保留`)
  if (local?.in_use) parts.push(en ? `${local.in_use} in use and kept` : `${local.in_use} 个因占用保留`)
  if (local?.shared) parts.push(en ? `${local.shared} shared files kept` : `${local.shared} 个因其他记录引用保留`)
  if (local?.skipped) parts.push(en ? `${local.skipped} skipped` : `${local.skipped} 个未回收`)
  if (local?.missing) parts.push(en ? `${local.missing} already missing` : `${local.missing} 个已不存在`)
  return parts.join(en ? ', ' : '，')
}
