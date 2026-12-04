import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { apiFetch, formatBytes, mediaUrl, type AppSettings, type CapsulePayload, type TraditionalPalette } from '../api'
import {
  dismissCapsule,
  getRuntimeInfo,
  isTauriDesktop,
  onTauriEvent,
  presentCapsule,
  showMainWindow,
  startNativeFileDrag,
} from '../desktop'
import { Icon, kindIconName } from '../icons'

function applyThemeImmediate(mode?: string, palette?: TraditionalPalette) {
  const mq = window.matchMedia('(prefers-color-scheme: dark)')
  const pal = palette || 'apple-blue'
  const resolved =
    pal === 'apple-space'
      ? 'dark'
      : !mode || mode === 'system'
        ? mq.matches
          ? 'dark'
          : 'light'
        : mode
  document.documentElement.setAttribute('data-palette', pal)
  document.documentElement.setAttribute('data-theme', resolved)
}

export function CapsuleApp() {
  const [payload, setPayload] = useState<CapsulePayload | null>(null)
  const [baseUrl, setBaseUrl] = useState('')
  const [hovered, setHovered] = useState(false)
  const dragStart = useRef<{ x: number; y: number } | null>(null)

  const closeNow = useCallback(async (noticeId?: number) => {
    setHovered(false)
    if (isTauriDesktop()) {
      // Hide Win32 HWND BEFORE clearing React DOM so zero blank frame is ever visible!
      await dismissCapsule(noticeId).catch(() => {})
    }
    setPayload(curr => (noticeId === undefined || curr?.notice_id === noticeId ? null : curr))
  }, [])

  useEffect(() => {
    document.body.className = 'capsule-mode'
    applyThemeImmediate()

    void getRuntimeInfo().then(info => setBaseUrl(info.backend_url))
    void apiFetch<AppSettings>('/api/settings')
      .then(cfg => applyThemeImmediate(cfg.theme_mode, cfg.palette))
      .catch(() => {})

    const params = new URLSearchParams(window.location.search)
    if (!isTauriDesktop() && params.get('preview') === '1') {
      void apiFetch<CapsulePayload[]>('/api/transfers?limit=1')
        .then(list => {
          if (list[0]) {
            setPayload({
              ...list[0],
              notice_id: 1,
              auto_clipboard: true,
              clipboard_copied: true,
            })
          }
        })
        .catch(() => {})
    }

    let disposed = false
    let unlisten: (() => void) | null = null
    void onTauriEvent<CapsulePayload>('capsule-show', incoming => {
      setHovered(false)
      applyThemeImmediate(incoming.theme_mode, incoming.palette)
      setPayload(incoming)
    }).then(fn => {
      if (disposed) fn()
      else unlisten = fn
    })

    return () => {
      disposed = true
      if (unlisten) unlisten()
    }
  }, [])

  // Present native DWM rounded HWND synchronously after React commits themed DOM
  useLayoutEffect(() => {
    if (payload && isTauriDesktop()) {
      void presentCapsule(payload.notice_id).catch(() => {})
    }
  }, [payload])

  useEffect(() => {
    if (!payload || hovered || !isTauriDesktop()) return
    const nid = payload.notice_id
    const timer = window.setTimeout(() => {
      void closeNow(nid)
    }, 4200)
    return () => window.clearTimeout(timer)
  }, [closeNow, hovered, payload])

  if (!payload) {
    return <div className="capsule-blank" />
  }

  const copied = payload.clipboard_copied === true
  const statusLabel = copied
    ? `${payload.device_name || 'iPhone'} · 已置入剪贴板`
    : payload.auto_clipboard === false
      ? `${payload.device_name || 'iPhone'} · 新来件`
      : `${payload.device_name || 'iPhone'} · 已收到`

  const subHint = copied
    ? payload.kind === 'text'
      ? '可直接 Ctrl+V 粘贴'
      : '可粘贴或按住图标拖出'
    : payload.kind === 'text'
      ? '点击查看并复制全文'
      : '按住图标可拖入桌面或聊天窗口'

  return (
    <div
      className="capsule-card"
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      <div
        className="capsule-thumb"
        title={payload.kind === 'text' ? payload.name : '按住可直接拖入微信或桌面'}
        onPointerDown={e => {
          if (e.button === 0 && payload.kind !== 'text' && isTauriDesktop()) {
            dragStart.current = { x: e.clientX, y: e.clientY }
          }
        }}
        onPointerMove={e => {
          if (e.buttons === 1 && dragStart.current && payload.kind !== 'text') {
            if (Math.hypot(e.clientX - dragStart.current.x, e.clientY - dragStart.current.y) >= 5) {
              dragStart.current = null
              void startNativeFileDrag(payload.id)
            }
          }
        }}
        onPointerUp={() => {
          dragStart.current = null
        }}
      >
        {payload.kind === 'image' && payload.has_preview && baseUrl ? (
          <img src={mediaUrl(baseUrl, payload.id, 'thumb')} alt="" />
        ) : (
          <Icon name={kindIconName(payload.kind)} size={20} />
        )}
      </div>

      <div className="capsule-body">
        <div className="capsule-eyebrow">
          <span>{statusLabel}</span>
        </div>
        <div className="capsule-name">{payload.name}</div>
        <div className="capsule-sub">
          {formatBytes(payload.size_bytes)} · {subHint}
        </div>
      </div>

      <div className="capsule-actions">
        <button
          type="button"
          className="btn btn-primary capsule-open-btn"
          onClick={() => {
            const tid = payload.id
            const nid = payload.notice_id
            setHovered(false)
            if (isTauriDesktop()) {
              void showMainWindow(tid, nid).finally(() =>
                setPayload(curr => (nid === undefined || curr?.notice_id === nid ? null : curr)),
              )
            }
          }}
        >
          查看
        </button>
        <button
          type="button"
          className="icon-btn capsule-close-btn"
          aria-label="关闭通知"
          onClick={() => void closeNow(payload.notice_id)}
        >
          <Icon name="close" size={14} />
        </button>
      </div>
    </div>
  )
}
