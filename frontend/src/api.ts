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
  | { event: 'transfer_deleted'; data: { id: string; sha256?: string; created_at?: string } }
  | { event: 'transfers_batch_changed' }
  | { event: 'device_changed' }
  | { event: 'settings_changed' }

export function compareBinaryDesc(a: string, b: string): number {
  return a === b ? 0 : a < b ? 1 : -1
}

export function compareTransferOrder(
  a: Pick<TransferItem, 'pinned' | 'created_at' | 'id'>,
  b: Pick<TransferItem, 'pinned' | 'created_at' | 'id'>,
): number {
  if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
  if (a.created_at !== b.created_at) return compareBinaryDesc(a.created_at, b.created_at)
  return compareBinaryDesc(a.id, b.id)
}

export function isSameTransferSnapshot(
  a: Pick<TransferItem, 'id' | 'sha256' | 'created_at'> | null | undefined,
  b: Pick<TransferItem, 'id' | 'sha256' | 'created_at'> | null | undefined,
): boolean {
  return Boolean(a && b && a.id === b.id && a.sha256 === b.sha256 && a.created_at === b.created_at)
}

export function matchesDeletedEvent(
  item: Pick<TransferItem, 'id' | 'sha256' | 'created_at'>,
  del: { id: string; sha256?: string; created_at?: string },
): boolean {
  if (item.id !== del.id) return false
  if (del.sha256 && item.sha256 !== del.sha256) return false
  if (del.created_at && item.created_at !== del.created_at) return false
  return true
}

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

export async function fetchTransferFullText(
  id: string,
  snapshot?: Pick<TransferItem, 'sha256' | 'created_at'>,
): Promise<string> {
  const { base, headers } = await apiBase()
  const qs = snapshot
    ? `?sha256=${encodeURIComponent(snapshot.sha256)}&created_at=${encodeURIComponent(snapshot.created_at)}`
    : ''
  const res = await fetch(`${base}/api/transfers/${encodeURIComponent(id)}/raw${qs}`, {
    headers,
    credentials: isTauriDesktop() ? 'omit' : 'same-origin',
  })
  if (!res.ok) {
    throw new ApiError(
      res.status,
      getActiveUiLang() === 'en' ? `Failed to load full text (${res.status})` : `加载完整文本失败 (${res.status})`,
    )
  }
  if (snapshot) {
    const respSha = res.headers.get('x-airbridge-sha256')
    const respCreated = res.headers.get('x-airbridge-created-at')
    if (
      !respSha ||
      !respCreated ||
      respSha.toLowerCase() !== snapshot.sha256.toLowerCase() ||
      respCreated !== snapshot.created_at
    ) {
      throw new ApiError(
        409,
        getActiveUiLang() === 'en' ? 'Transfer content changed — please tap Copy again' : '记录内容已更新，请重新点击复制',
      )
    }
  }
  return res.text()
}

export function acknowledgeTransferSnapshot(
  item: Pick<TransferItem, 'id' | 'sha256' | 'created_at'>,
): Promise<TransferItem> {
  const qs = new URLSearchParams({
    sha256: item.sha256,
    created_at: item.created_at,
  })
  return apiFetch<TransferItem>(`/api/transfers/${encodeURIComponent(item.id)}/ack?${qs.toString()}`, {
    method: 'POST',
  })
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
  clipboard_url: string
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
export const updateTransfer = (
  id: string,
  patch: TransferPatch,
  snapshot?: Pick<TransferItem, 'sha256' | 'created_at'>,
) =>
  apiFetch<TransferItem>(`/api/transfers/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: JSON.stringify(
      snapshot
        ? {
            ...patch,
            expected_sha256: snapshot.sha256,
            expected_created_at: snapshot.created_at,
          }
        : patch,
    ),
  })

export const rotateTransfer = (
  id: string,
  delta: number,
  snapshot?: Pick<TransferItem, 'sha256' | 'created_at'>,
) =>
  apiFetch<TransferItem>(`/api/transfers/${encodeURIComponent(id)}/rotate`, {
    method: 'POST',
    body: JSON.stringify(
      snapshot
        ? {
            delta,
            expected_sha256: snapshot.sha256,
            expected_created_at: snapshot.created_at,
          }
        : { delta },
    ),
  })

export interface LocalCleanup {
  recycled: number
  modified: number
  in_use: number
  missing: number
  shared: number
  skipped: number
}

export const deleteTransferSnapshot = (
  item: Pick<TransferItem, 'id' | 'sha256' | 'created_at'>,
  recycleInbound = true,
) => {
  const qs = new URLSearchParams({
    sha256: item.sha256,
    created_at: item.created_at,
    recycle_inbound: String(recycleInbound),
  })
  return apiFetch<{ ok: boolean; local: LocalCleanup }>(
    `/api/transfers/${encodeURIComponent(item.id)}?${qs.toString()}`,
    { method: 'DELETE' },
  )
}

export interface TransferSnapshotRef {
  id: string
  sha256: string
  created_at: string
}

export type BatchAction = 'archive' | 'unarchive' | 'delete' | 'ack' | 'archive_completed'
export function batchTransfers(action: 'archive_completed'): Promise<{ changed: number }>
export function batchTransfers(
  action: 'delete',
  targets: TransferSnapshotRef[],
  recycleInbound: boolean,
): Promise<{ changed: number; local: LocalCleanup }>
export function batchTransfers(
  action: Exclude<BatchAction, 'archive_completed'>,
  targets: string[] | TransferSnapshotRef[],
): Promise<{ changed: number }>
export function batchTransfers(
  action: BatchAction,
  targets?: string[] | TransferSnapshotRef[],
  recycleInbound = false,
) {
  if (targets && targets.length > 0 && typeof targets[0] === 'object') {
    const items = (targets as TransferSnapshotRef[]).map(t => ({
      id: t.id,
      sha256: t.sha256,
      created_at: t.created_at,
    }))
    return apiFetch<{ changed: number; local?: LocalCleanup }>('/api/transfers/batch', {
      method: 'POST',
      body: JSON.stringify({ action, items, recycle_inbound: recycleInbound }),
    })
  }
  return apiFetch<{ changed: number }>('/api/transfers/batch', {
    method: 'POST',
    body: JSON.stringify({ action, ids: targets as string[] | undefined }),
  })
}

export async function copyTextCrossContext(
  text: string,
  shouldProceed?: () => boolean,
): Promise<boolean> {
  if (shouldProceed && !shouldProceed()) return false
  if (window.isSecureContext && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      // Re-check caller validity after async `writeText` rejection before attempting `execCommand` fallback!
      if (shouldProceed && !shouldProceed()) return false
    }
  }
  if (shouldProceed && !shouldProceed()) return false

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

export function previewVersionTag(item: Pick<TransferItem, 'sha256' | 'has_preview'>): string {
  return `${item.sha256.slice(0, 16)}-${item.has_preview ? 1 : 0}`
}

export function mergeTransferPreservingText(
  prev: TransferItem | null | undefined,
  incoming: TransferItem,
): TransferItem {
  if (
    prev &&
    incoming.text_content === null &&
    prev.text_content !== null &&
    prev.id === incoming.id &&
    prev.sha256 === incoming.sha256 &&
    prev.created_at === incoming.created_at
  ) {
    return { ...incoming, text_content: prev.text_content }
  }
  return incoming
}

export function mediaUrl(
  base: string,
  id: string,
  type: 'thumb' | 'preview' | 'raw',
  download = false,
  versionTag?: string,
  snapshot?: Pick<TransferItem, 'sha256' | 'created_at'>,
): string {
  const params = new URLSearchParams()
  if (type === 'thumb') {
    params.set('size', 'thumb')
    if (versionTag) params.set('v', versionTag)
    if (snapshot) {
      params.set('sha256', snapshot.sha256)
      params.set('created_at', snapshot.created_at)
    }
    return `${base}/api/transfers/${encodeURIComponent(id)}/preview?${params.toString()}`
  }
  if (type === 'preview') {
    if (versionTag) params.set('v', versionTag)
    if (snapshot) {
      params.set('sha256', snapshot.sha256)
      params.set('created_at', snapshot.created_at)
    }
    const qs = params.toString()
    return `${base}/api/transfers/${encodeURIComponent(id)}/preview${qs ? `?${qs}` : ''}`
  }
  if (download) params.set('download', '1')
  if (snapshot) {
    params.set('sha256', snapshot.sha256)
    params.set('created_at', snapshot.created_at)
  }
  const qs = params.toString()
  return `${base}/api/transfers/${encodeURIComponent(id)}/${type}${qs ? `?${qs}` : ''}`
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

export const fetchPdfInfo = (
  id: string,
  snapshot?: Pick<TransferItem, 'sha256' | 'created_at'>,
) => {
  const qs = snapshot
    ? `?${new URLSearchParams({ sha256: snapshot.sha256, created_at: snapshot.created_at }).toString()}`
    : ''
  return apiFetch<PdfDocInfo>(`/api/transfers/${encodeURIComponent(id)}/pdf-info${qs}`)
}

export function pdfPageUrl(
  base: string,
  id: string,
  pageIndex: number,
  snapshot?: Pick<TransferItem, 'sha256' | 'created_at'>,
): string {
  const params = new URLSearchParams({ v: '2' })
  if (snapshot) {
    params.set('sha256', snapshot.sha256)
    params.set('created_at', snapshot.created_at)
  }
  return `${base}/api/transfers/${encodeURIComponent(id)}/pdf-page/${pageIndex}?${params.toString()}`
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

export interface DesktopBootstrapPrefetch {
  runtime: Promise<import('./desktop').RuntimeInfo>
  status: Promise<ServerStatus>
  settings: Promise<VersionedSettings>
  initialTransfers: Promise<TransferItem[]>
}

let pendingBootstrap: DesktopBootstrapPrefetch | null = null

export function prefetchDesktopBootstrap(): void {
  if (pendingBootstrap) return
  const runtime = getRuntimeInfo()
  pendingBootstrap = {
    runtime,
    status: apiFetch<ServerStatus>('/api/status'),
    settings: fetchSettingsWithRev(),
    initialTransfers: fetchTransfers({
      archived: 0,
      direction: 'all',
      kind: 'all',
      limit: 350,
      summary: 1,
    }),
  }
}

export function consumeDesktopBootstrap(): DesktopBootstrapPrefetch | null {
  const b = pendingBootstrap
  pendingBootstrap = null
  return b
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
