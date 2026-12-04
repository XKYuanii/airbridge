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

export function getRuntimeInfo(): Promise<RuntimeInfo> {
  if (!isTauriDesktop()) {
    return Promise.resolve({
      backend_url: window.location.origin,
      instance_token: '',
      app_version: '1.2.0',
      data_dir: '',
      save_dir: '',
      mdns_host: window.location.hostname,
      is_tauri: false,
    })
  }
  if (!cachedRuntime) {
    cachedRuntime = invoke<RuntimeInfo>('get_runtime_info').catch(err => {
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
export const showMainWindow = (transferId?: string, noticeId?: number) =>
  invoke<void>('show_main_window', { transferId: transferId ?? null, noticeId: noticeId ?? null })
export const presentCapsule = (noticeId?: number) =>
  invoke<void>('present_capsule', { noticeId: noticeId ?? null })
export const dismissCapsule = (noticeId?: number) =>
  invoke<void>('dismiss_capsule', { noticeId: noticeId ?? null })
export const quitApp = () => invoke<void>('quit_app')
export const startWindowDrag = () => invoke<void>('start_window_drag')
export const startNativeFileDrag = (transferId: string) =>
  invoke<void>('start_native_file_drag', { transferId })
export const copyTransferToClipboard = (transferId: string, mode?: 'auto' | 'file' | 'text') =>
  invoke<string>('copy_transfer_to_clipboard', { transferId, mode: mode ?? 'auto' })
export const revealTransferInExplorer = (transferId: string) =>
  invoke<void>('reveal_transfer_in_explorer', { transferId })
export const openTransferDefault = (transferId: string) =>
  invoke<void>('open_transfer_default', { transferId })
export const openSaveDir = () => invoke<void>('open_save_dir')
export const pickSaveDir = () => invoke<string | null>('pick_save_dir')
export const pickOutboxFiles = <T = unknown>() => invoke<T[]>('pick_outbox_files')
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
