import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'

export interface RuntimeInfo {
  backend_url: string
  instance_token: string
  app_version: string
  data_dir: string
  save_dir: string
  language?: string
  mdns_host: string
  is_tauri: boolean
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown
  }
}

export function isTauriDesktop(): boolean {
  return typeof window !== 'undefined' && Boolean(window.__TAURI_INTERNALS__)
}

let cachedRuntime: Promise<RuntimeInfo> | null = null

async function invokeRuntimeInfoWithRetry(): Promise<RuntimeInfo> {
  let lastErr: unknown = null
  for (let attempt = 0; attempt < 10; attempt++) {
    try {
      return await invoke<RuntimeInfo>('get_runtime_info')
    } catch (err) {
      lastErr = err
      await new Promise(r => setTimeout(r, 25))
    }
  }
  throw lastErr
}

export function getRuntimeInfo(): Promise<RuntimeInfo> {
  if (!isTauriDesktop()) {
    return Promise.resolve({
      backend_url: window.location.origin,
      instance_token: '',
      app_version: '1.5.1',
      data_dir: '',
      save_dir: '',
      mdns_host: window.location.hostname,
      is_tauri: false,
    })
  }
  if (!cachedRuntime) {
    cachedRuntime = invokeRuntimeInfoWithRetry().catch(err => {
      cachedRuntime = null
      throw err
    })
  }
  return cachedRuntime
}

export function refreshRuntimeInfo(): Promise<RuntimeInfo> {
  cachedRuntime = null
  return getRuntimeInfo()
}

export function updateCachedRuntimeLanguage(lang: 'zh' | 'en'): void {
  if (cachedRuntime) {
    cachedRuntime = cachedRuntime.then(rt => ({ ...rt, language: lang }))
  }
}

export const minimizeWindow = () => invoke<void>('minimize_window')
export const toggleMaximize = () => invoke<void>('toggle_maximize')
export const isMaximized = () => invoke<boolean>('is_maximized')
export const hideToTray = () => invoke<void>('hide_to_tray')
export const showMainWindow = (
  transferId?: string,
  noticeId?: number,
  snapshot?: { sha256: string; created_at: string },
) =>
  invoke<void>('show_main_window', {
    transferId: transferId ?? null,
    noticeId: noticeId ?? null,
    expectedSha256: snapshot?.sha256 ?? null,
    expectedCreatedAt: snapshot?.created_at ?? null,
  })
export const presentCapsule = (noticeId?: number) =>
  invoke<void>('present_capsule', { noticeId: noticeId ?? null })
export const dismissCapsule = (noticeId?: number) =>
  invoke<void>('dismiss_capsule', { noticeId: noticeId ?? null })
export const quitApp = () => invoke<void>('quit_app')
export const startWindowDrag = () => invoke<void>('start_window_drag')

let dragGestureSeq = 0
let dragDocGenPromise: Promise<number> | null = null
let dragCancelBindingCleanup: (() => void) | null = null

function ensureDragDocGen(): Promise<number> {
  if (!dragDocGenPromise) {
    dragDocGenPromise = invoke<number>('register_drag_session').catch(err => {
      dragDocGenPromise = null
      throw err
    })
  }
  return dragDocGenPromise
}

if (typeof window !== 'undefined' && isTauriDesktop()) {
  window.setTimeout(() => {
    void ensureDragDocGen().catch(() => {})
  }, 0)
}

export function cancelPendingNativeDrag(seq?: number, docGen?: number): void {
  if (!isTauriDesktop()) return
  if (docGen !== undefined && docGen > 0) {
    void invoke<void>('cancel_native_file_drag', {
      docGen,
      dragSeq: seq ?? null,
    }).catch(() => {})
    return
  }
  void ensureDragDocGen()
    .then(dg => {
      if (dg > 0) {
        return invoke<void>('cancel_native_file_drag', {
          docGen: dg,
          dragSeq: seq ?? null,
        })
      }
    })
    .catch(() => {})
}

export function startNativeFileDrag(
  transferId: string,
  snapshot?: { sha256: string; created_at: string },
): Promise<void> {
  if (!isTauriDesktop()) return Promise.resolve()
  const mySeq = ++dragGestureSeq
  let releasedBeforeStart = false
  dragCancelBindingCleanup?.()
  const abortIfReleased = () => {
    releasedBeforeStart = true
    cleanup()
    cancelPendingNativeDrag(mySeq)
  }
  const cleanup = () => {
    if (dragCancelBindingCleanup === cleanup) {
      dragCancelBindingCleanup = null
    }
    window.removeEventListener('pointerup', abortIfReleased, true)
    window.removeEventListener('pointercancel', abortIfReleased, true)
    window.removeEventListener('pointerdown', abortIfReleased, true)
    window.removeEventListener('pagehide', abortIfReleased, true)
  }
  dragCancelBindingCleanup = cleanup
  window.addEventListener('pointerup', abortIfReleased, true)
  window.addEventListener('pointercancel', abortIfReleased, true)
  window.addEventListener('pointerdown', abortIfReleased, true)
  window.addEventListener('pagehide', abortIfReleased, true)
  return ensureDragDocGen()
    .then(dg => {
      if (releasedBeforeStart || !(dg > 0)) return
      return invoke<void>('start_native_file_drag', {
        transferId,
        docGen: dg,
        dragSeq: mySeq,
        expectedSha256: snapshot?.sha256 ?? null,
        expectedCreatedAt: snapshot?.created_at ?? null,
      })
    })
    .catch(() => {})
    .finally(() => {
      cleanup()
    })
}
export const copyTransferToClipboard = (
  transferId: string,
  mode?: 'auto' | 'file' | 'text',
  snapshot?: { sha256: string; created_at: string },
) =>
  invoke<string>('copy_transfer_to_clipboard', {
    transferId,
    mode: mode ?? 'auto',
    expectedSha256: snapshot?.sha256 ?? null,
    expectedCreatedAt: snapshot?.created_at ?? null,
  })
export const revealTransferInExplorer = (
  transferId: string,
  snapshot?: { sha256: string; created_at: string },
) =>
  invoke<void>('reveal_transfer_in_explorer', {
    transferId,
    expectedSha256: snapshot?.sha256 ?? null,
    expectedCreatedAt: snapshot?.created_at ?? null,
  })
export const openTransferDefault = (
  transferId: string,
  snapshot?: { sha256: string; created_at: string },
) =>
  invoke<void>('open_transfer_default', {
    transferId,
    expectedSha256: snapshot?.sha256 ?? null,
    expectedCreatedAt: snapshot?.created_at ?? null,
  })
export const openSaveDir = () => invoke<void>('open_save_dir')
export const pickSaveDir = () => invoke<string | null>('pick_save_dir')
export interface StagedLocalFile {
  path: string
  name: string
  size_bytes: number
}
export const pickStagingFiles = () => invoke<StagedLocalFile[]>('pick_staging_files')
export const inspectDroppedPaths = (paths: string[]) =>
  invoke<StagedLocalFile[]>('inspect_dropped_paths', { paths })
export const importDroppedPaths = <T = unknown>(paths: string[]) =>
  invoke<T[]>('import_dropped_paths', { paths })
export const getAutostart = () => invoke<boolean>('get_autostart')
export const setAutostart = (enabled: boolean) => invoke<void>('set_autostart', { enabled })
export const syncNativeLanguage = (lang: 'zh' | 'en') =>
  invoke<void>('sync_native_language', { lang })

export function onTauriEvent<T>(event: string, handler: (payload: T) => void): Promise<UnlistenFn> {
  if (!isTauriDesktop()) return Promise.resolve(() => {})
  return listen<T>(event, e => handler(e.payload))
}
