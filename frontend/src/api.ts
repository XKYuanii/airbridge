import { getRuntimeInfo, isTauriDesktop, refreshRuntimeInfo } from './desktop'
import { getActiveUiLang, type UiLang } from './i18n'

export interface TransferItem {
  id: string
  direction: 'inbound' | 'outbound'
  kind: 'image' | 'video' | 'audio' | 'pdf' | 'text' | 'code' | 'archive' | 'other'
  name: string
  mime_type: string
  size_bytes: number
  sha256: string
  exported_path: string | null
  has_preview: boolean
  text_content: string | null
  text_preview: string | null
  image_width: number | null
  image_height: number | null
  device_id: string | null
  device_name: string | null
  channel: 'shortcut' | 'webdav' | 'pwa' | 'desktop' | string
  archived_at: string | null
  acknowledged_at: string | null
  pinned: boolean
  rotation_deg: number
  created_at: string
}

export interface CapsulePayload extends TransferItem {
  notice_id?: number
  theme_mode?: 'system' | 'light' | 'dark'
  palette?: TraditionalPalette
  language?: UiLang
  auto_clipboard?: boolean
  clipboard_copied?: boolean
}

export type TraditionalPalette =
  | 'apple-blue'
  | 'apple-space'
  | 'warm-paper'
  | 'classic-cobalt'
  | 'celadon-slate'
  | 'ink-graphite'

export const TRADITIONAL_PALETTES: Array<{
  id: TraditionalPalette
  label: string
  swatch: string
}> = [
  { id: 'apple-blue', label: '海蓝', swatch: '#0071E3' },
  { id: 'apple-space', label: '深空', swatch: '#1C1C1E' },
  { id: 'warm-paper', label: '宣纸', swatch: '#175C4A' },
  { id: 'classic-cobalt', label: '群青', swatch: '#2156B8' },
  { id: 'celadon-slate', label: '青灰', swatch: '#3A5870' },
  { id: 'ink-graphite', label: '水墨', swatch: '#35393E' },
]

export interface AppSettings {
  listen_lan: boolean
  port: number
  capsule_position: 'bottom-right' | 'top-right'
  capsule_banner: boolean
  auto_clipboard: boolean
  auto_save_files: boolean
  save_dir: string
  theme_mode: 'system' | 'light' | 'dark'
  palette: TraditionalPalette
  language?: UiLang
  bark_url: string
  tailscale_domain: string
  webdav_enabled: boolean
}

export interface DeviceRecord {
  device_id: string
  name: string
  token_hint: string
  created_at: string
  last_seen_at: string | null
  revoked_at: string | null
}

export interface ServerStatus {
  listening_lan: boolean
  port: number
  lan_ips: string[]
  mdns_host: string
  mdns_active: boolean
  webdav_enabled: boolean
  webdav_url: string
  drop_url: string
  quick_send_url: string
  quick_pull_url: string
  active_devices: number
  paired_devices: number
  active_total_count: number
  archived_count: number
  inbound_count: number
  outbound_pending_count: number
}

export interface ShortcutsGuide {
  instructions: string
  mdns_base: string
  lan_base: string
  tailscale_domain: string
  quick_send_endpoint: string
  quick_send_lan_endpoint: string
  quick_send_mdns_endpoint?: string
  quick_pull_endpoint: string
  quick_pull_lan_endpoint: string
  quick_pull_mdns_endpoint?: string
  smb_endpoint?: string
  webdav_endpoint: string
  webdav_mdns_endpoint: string
  webdav_username: string
}

export type RealtimeMessage =
  | { event: 'transfer_added'; data: TransferItem }
  | { event: 'transfer_updated'; data: TransferItem }
  | { event: 'transfer_deleted'; data: { id: string } }
  | { event: 'transfers_batch_changed' }
  | { event: 'device_changed' }
  | { event: 'settings_changed' }

const MOBILE_TOKEN_KEY = 'airbridge_device_token'

export function getMobileToken(): string {
  try {
    return localStorage.getItem(MOBILE_TOKEN_KEY) || ''
  } catch {
    return ''
  }
}

export function setMobileToken(token: string) {
  try {
    if (token) localStorage.setItem(MOBILE_TOKEN_KEY, token)
    else localStorage.removeItem(MOBILE_TOKEN_KEY)
  } catch {
    // ignore storage errors in private mode
  }
}

export class ApiError extends Error {
  status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

export function formatError(err: unknown): string {
  if (err instanceof Error) return err.message
  if (typeof err === 'string') return err
  return getActiveUiLang() === 'en' ? 'Action failed, please try again' : '操作失败，请稍后重试'
}

let cachedDesktopApiBase: { base: string; headers: Record<string, string> } | null = null

export function invalidateApiBaseCache() {
  cachedDesktopApiBase = null
}

export async function apiBase(): Promise<{ base: string; headers: Record<string, string> }> {
  if (isTauriDesktop() && cachedDesktopApiBase) {
    return cachedDesktopApiBase
  }
  const info = await getRuntimeInfo()
  const headers: Record<string, string> = {}
  if (info.instance_token) {
    headers['X-AirBridge-Instance'] = info.instance_token
  }
  const mobTok = !isTauriDesktop() ? getMobileToken() : ''
  if (mobTok) {
    headers['X-Device-Token'] = mobTok
  }
  const resolved = { base: info.backend_url, headers }
  if (isTauriDesktop()) {
    cachedDesktopApiBase = resolved
  }
  return resolved
}

function localizeServerDetail(detail: string): string {
  if (getActiveUiLang() !== 'en') return detail
  if (detail.includes('配对码无效或已过期')) return 'Invalid or expired pairing code'
  if (detail.includes('配对尝试过于频繁') || detail.includes('请求过于频繁')) {
    return 'Too many attempts — please wait a moment and try again'
  }
  if (detail.includes('未授权访问') || detail.includes('设备凭据无效') || detail.includes('已吊销')) {
    return 'Unauthorized or revoked device — please pair again'
  }
  if (detail.includes('记录不存在')) return 'Transfer item not found'
  if (detail.includes('未选择任何上传文件')) return 'No files selected for upload'
  if (detail.includes('设备名称需在')) return 'Device name must be between 1 and 80 characters'
  return detail
}

export async function apiFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
  const { base, headers } = await apiBase()
  const mergedHeaders: Record<string, string> = {
    ...headers,
    ...(init.headers as Record<string, string> | undefined),
  }
  if (init.body && typeof init.body === 'string' && !mergedHeaders['Content-Type']) {
    mergedHeaders['Content-Type'] = 'application/json'
  }
  const res = await fetch(`${base}${path}`, {
    ...init,
    headers: mergedHeaders,
    credentials: isTauriDesktop() ? 'omit' : 'same-origin',
  })
  if (!res.ok) {
    let detail = getActiveUiLang() === 'en' ? `Request failed (${res.status})` : `请求失败 (${res.status})`
    try {
      const json = await res.json()
      if (json && typeof json.detail === 'string') detail = localizeServerDetail(json.detail)
    } catch {
      // ignore non-JSON
    }
    throw new ApiError(res.status, detail)
  }
  if (res.status === 204) return undefined as T
  return (await res.json()) as T
}

export async function fetchTransferFullText(id: string): Promise<string> {
  const { base, headers } = await apiBase()
  const res = await fetch(`${base}/api/transfers/${encodeURIComponent(id)}/raw`, {
    headers,
    credentials: isTauriDesktop() ? 'omit' : 'same-origin',
  })
  if (!res.ok) {
    throw new ApiError(
      res.status,
      getActiveUiLang() === 'en' ? `Failed to load full text (${res.status})` : `加载完整文本失败 (${res.status})`,
    )
  }
  return res.text()
}

export async function logoutMobileSession(): Promise<void> {
  try {
    await apiFetch('/api/logout', { method: 'POST' })
  } catch {
    // clear local state regardless
  } finally {
    setMobileToken('')
  }
}

export interface ShortcutUrls {
  send_url: string
  pull_url: string
}

export interface IssuedShortcutToken extends ShortcutUrls {
  token: string
  send_mdns_url: string
  pull_mdns_url: string
}

export const issueShortcutToken = (deviceId: string) =>
  apiFetch<IssuedShortcutToken>(`/api/devices/${encodeURIComponent(deviceId)}/shortcut-token`, { method: 'POST' })

export const fetchMyShortcutUrls = () => apiFetch<ShortcutUrls>('/api/shortcuts/my-urls')

export type ArchiveFilter = boolean | 0 | 1 | 'all'
export interface TransferQuery {
  direction?: TransferItem['direction'] | 'all'
  kind?: TransferItem['kind'] | 'all'
  q?: string
  limit?: number
  offset?: number
  after_pinned?: 0 | 1
  after_created?: string
  after_id?: string
  summary?: 0 | 1
  archived?: ArchiveFilter
}

export function fetchTransfers(query: TransferQuery = {}) {
  const params = new URLSearchParams()
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined) params.set(key, String(value))
  }
  return apiFetch<TransferItem[]>(`/api/transfers?${params}`)
}

export const fetchTransferById = (id: string) =>
  apiFetch<TransferItem>(`/api/transfers/${encodeURIComponent(id)}`)

export type TransferPatch = Partial<Pick<TransferItem, 'pinned' | 'name'>> & { archived?: boolean }
export const updateTransfer = (id: string, patch: TransferPatch) =>
  apiFetch<TransferItem>(`/api/transfers/${encodeURIComponent(id)}`, {
    method: 'PATCH', body: JSON.stringify(patch),
  })

export type BatchAction = 'archive' | 'unarchive' | 'delete' | 'ack' | 'archive_completed'
export function batchTransfers(action: 'archive_completed'): Promise<{ changed: number }>
export function batchTransfers(action: Exclude<BatchAction, 'archive_completed'>, ids: string[]): Promise<{ changed: number }>
export function batchTransfers(action: BatchAction, ids?: string[]) {
  return apiFetch<{ changed: number }>('/api/transfers/batch', {
    method: 'POST', body: JSON.stringify({ action, ids }),
  })
}

export async function copyTextCrossContext(text: string): Promise<boolean> {
  if (window.isSecureContext && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      // fallback below
    }
  }

  const previous = document.activeElement
  const input = document.createElement('textarea')
  input.value = text
  input.readOnly = true
  input.style.cssText = 'position:fixed;top:0;left:0;opacity:0;font-size:16px'
  document.body.appendChild(input)
  try {
    input.focus()
    input.select()
    input.setSelectionRange(0, text.length)
    return document.execCommand('copy')
  } catch {
    return false
  } finally {
    input.remove()
    if (previous instanceof HTMLElement) previous.focus({ preventScroll: true })
  }
}

export function mediaUrl(
  base: string,
  id: string,
  type: 'thumb' | 'preview' | 'raw',
  download = false,
): string {
  if (type === 'thumb') {
    return `${base}/api/transfers/${encodeURIComponent(id)}/preview?size=thumb`
  }
  const q = download ? '?download=1' : ''
  return `${base}/api/transfers/${encodeURIComponent(id)}/${type}${q}`
}

export interface PdfPageSize {
  width: number
  height: number
}

export interface PdfDocInfo {
  page_count: number
  target_phys_long_edge?: number
  pages: PdfPageSize[]
}

export const fetchPdfInfo = (id: string) =>
  apiFetch<PdfDocInfo>(`/api/transfers/${encodeURIComponent(id)}/pdf-info`)

export function pdfPageUrl(base: string, id: string, pageIndex: number): string {
  return `${base}/api/transfers/${encodeURIComponent(id)}/pdf-page/${pageIndex}?v=2`
}

export async function uploadFilesWithProgress(
  files: File[],
  direction: 'inbound' | 'outbound',
  onProgress?: (loaded: number, total: number) => void,
): Promise<TransferItem[]> {
  const { base, headers } = await apiBase()
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest()
    xhr.open('POST', `${base}/api/transfers/upload?direction=${direction}`)
    Object.entries(headers).forEach(([k, v]) => xhr.setRequestHeader(k, v))
    if (!isTauriDesktop()) xhr.withCredentials = true

    xhr.upload.onprogress = e => {
      if (e.lengthComputable && onProgress) onProgress(e.loaded, e.total)
    }
    xhr.onload = () => {
      const isEn = getActiveUiLang() === 'en'
      try {
        const body = JSON.parse(xhr.responseText || '{}')
        if (xhr.status >= 200 && xhr.status < 300) {
          resolve((body.items as TransferItem[]) || [])
        } else {
          reject(
            new ApiError(
              xhr.status,
              body.detail
                ? localizeServerDetail(String(body.detail))
                : isEn
                  ? `Upload failed (${xhr.status})`
                  : `上传失败 (${xhr.status})`,
            ),
          )
        }
      } catch {
        reject(new Error(isEn ? `Invalid server response (${xhr.status})` : `解析服务器响应失败 (${xhr.status})`))
      }
    }
    xhr.onerror = () =>
      reject(
        new Error(
          getActiveUiLang() === 'en'
            ? 'Network interrupted — please check your LAN connection'
            : '网络连接中断，请检查局域网连接',
        ),
      )

    const form = new FormData()
    form.append('channel', isTauriDesktop() ? 'desktop' : 'pwa')
    for (const f of files) {
      form.append('files', f, f.name)
    }
    xhr.send(form)
  })
}

export interface VersionedSettings {
  epoch: bigint
  rev: bigint
  reqSeq: number
  settings: AppSettings
}

let settingsHttpSeq = 0

export function bumpSettingsHttpSeq(): number {
  return ++settingsHttpSeq
}

export function parseSettingsRevHeader(raw: string | null): { epoch: bigint; rev: bigint } {
  if (!raw) return { epoch: 0n, rev: 0n }
  const trimmed = raw.trim()
  const m = /^([1-9]\d*):([1-9]\d*)$/.exec(trimmed)
  if (!m) return { epoch: 0n, rev: 0n }
  try {
    return { epoch: BigInt(m[1]), rev: BigInt(m[2]) }
  } catch {
    return { epoch: 0n, rev: 0n }
  }
}

async function requestSettingsWithRev(init: RequestInit = {}): Promise<VersionedSettings> {
  const { base, headers } = await apiBase()
  const mergedHeaders: Record<string, string> = {
    ...headers,
    ...(init.headers as Record<string, string> | undefined),
  }
  if (init.body && typeof init.body === 'string' && !mergedHeaders['Content-Type']) {
    mergedHeaders['Content-Type'] = 'application/json'
  }
  const reqSeq = bumpSettingsHttpSeq()
  const res = await fetch(`${base}/api/settings`, {
    ...init,
    headers: mergedHeaders,
    credentials: isTauriDesktop() ? 'omit' : 'same-origin',
  })
  if (!res.ok) {
    let detail = getActiveUiLang() === 'en' ? `Request failed (${res.status})` : `请求失败 (${res.status})`
    try {
      const json = await res.json()
      if (json && typeof json.detail === 'string') detail = localizeServerDetail(json.detail)
    } catch {
      // ignore non-JSON
    }
    throw new ApiError(res.status, detail)
  }
  const { epoch, rev } = parseSettingsRevHeader(res.headers.get('X-Settings-Rev'))
  const settings = (await res.json()) as AppSettings
  return { epoch, rev, reqSeq, settings }
}

export function fetchSettingsWithRev(): Promise<VersionedSettings> {
  return requestSettingsWithRev()
}

let settingsSaveChain: Promise<unknown> = Promise.resolve()

/**
 * Serialized partial settings PATCH so rapid consecutive toggle clicks never clobber each other!
 */
export function patchSettingsQueuedWithRev(patch: Partial<AppSettings>): Promise<VersionedSettings> {
  const nextOp = settingsSaveChain.then(async () => {
    const out = await requestSettingsWithRev({
      method: 'PATCH',
      body: JSON.stringify(patch),
    })
    if (patch.listen_lan !== undefined || patch.port !== undefined || patch.save_dir !== undefined) {
      await refreshRuntimeInfo()
    }
    return out
  })
  settingsSaveChain = nextOp.catch(() => {})
  return nextOp
}

export function patchSettingsQueued(patch: Partial<AppSettings>): Promise<AppSettings> {
  return patchSettingsQueuedWithRev(patch).then(r => r.settings)
}

export async function saveSettingsAndRefresh(next: AppSettings): Promise<AppSettings> {
  return patchSettingsQueued(next)
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
  const gb = bytes / (1024 * 1024 * 1024)
  return gb >= 100 ? `${gb.toFixed(0)} GB` : `${gb.toFixed(2)} GB`
}

// Reusable singleton ICU formatters + parsed ISO cache (lazy per-language slots, 0 bulk re-format on switch!)
const TIME_FMT_ZH = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })
const DATE_TIME_FMT_ZH = new Intl.DateTimeFormat('zh-CN', {
  month: 'numeric',
  day: 'numeric',
  hour: '2-digit',
  minute: '2-digit',
  hour12: false,
})
const TIME_FMT_EN = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false })

interface ParsedIsoCacheEntry {
  ms: number
  valid: boolean
  dayKey: number
  month: number
  day: number
  timeZh?: string
  dateZh?: string
  timeEn?: string
  dateEn?: string
}

const isoParseCache = new Map<string, ParsedIsoCacheEntry>()
let cachedTodaySec = -1
let cachedTodayKey = 0

function getTodayKey(nowMs: number): number {
  const sec = Math.floor(nowMs / 1000)
  if (sec !== cachedTodaySec) {
    cachedTodaySec = sec
    const d = new Date(nowMs)
    cachedTodayKey = d.getFullYear() * 10000 + d.getMonth() * 100 + d.getDate()
  }
  return cachedTodayKey
}

export function formatRelativeTime(iso: string, lang: UiLang = getActiveUiLang()): string {
  let entry = isoParseCache.get(iso)
  if (!entry) {
    const date = new Date(iso)
    const ms = date.getTime()
    const valid = !Number.isNaN(ms)
    const dayKey = valid ? date.getFullYear() * 10000 + date.getMonth() * 100 + date.getDate() : -1
    entry = {
      ms: valid ? ms : 0,
      valid,
      dayKey,
      month: valid ? date.getMonth() + 1 : 1,
      day: valid ? date.getDate() : 1,
    }
    if (isoParseCache.size >= 4096) {
      isoParseCache.clear()
    }
    isoParseCache.set(iso, entry)
  }

  const isEn = lang === 'en'
  const nowMs = Date.now()
  const diffSec = Math.floor((nowMs - entry.ms) / 1000)
  if (diffSec < 10) return isEn ? 'Just now' : '刚刚'
  if (diffSec < 60) return isEn ? `${diffSec}s ago` : `${diffSec} 秒前`
  if (diffSec < 3600) {
    const mins = Math.floor(diffSec / 60)
    return isEn ? `${mins}m ago` : `${mins} 分钟前`
  }

  if (!entry.valid) return iso

  if (entry.dayKey === getTodayKey(nowMs)) {
    if (isEn) {
      if (!entry.timeEn) entry.timeEn = TIME_FMT_EN.format(new Date(entry.ms))
      return entry.timeEn
    }
    if (!entry.timeZh) entry.timeZh = TIME_FMT_ZH.format(new Date(entry.ms))
    return entry.timeZh
  }

  if (isEn) {
    if (!entry.dateEn) {
      const t = entry.timeEn || (entry.timeEn = TIME_FMT_EN.format(new Date(entry.ms)))
      entry.dateEn = `${entry.month}/${entry.day} ${t}`
    }
    return entry.dateEn
  }
  if (!entry.dateZh) entry.dateZh = DATE_TIME_FMT_ZH.format(new Date(entry.ms))
  return entry.dateZh
}

export const channelLabels: Record<string, string> = {
  shortcut: '快捷指令',
  webdav: '共享挂载',
  pwa: '网页投送',
  desktop: '本机投送',
}

export const kindLabels: Record<string, string> = {
  image: '图像',
  video: '视频',
  audio: '音频',
  pdf: 'PDF 文档',
  text: '文本',
  code: '代码与数据',
  archive: '压缩归档',
  other: '文件',
}
