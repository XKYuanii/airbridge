import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { apiFetch, formatBytes, mediaUrl, previewVersionTag, type AppSettings, type CapsulePayload, type TraditionalPalette } from '../api'
import {
  cancelPendingNativeDrag,
  dismissCapsule,
  getRuntimeInfo,
  isTauriDesktop,
  onTauriEvent,
  presentCapsule,
  showMainWindow,
  startNativeFileDrag,
} from '../desktop'
import { Icon, kindIconName } from '../icons'
import { getDict, normalizeLang, setActiveUiLang, type UiLang } from '../i18n'

function applyThemeImmediate(mode?: string, palette?: TraditionalPalette) {
  const mq = window.matchMedia('(prefers-color-scheme: dark)')
  const pal = palette || 'apple-blue'
  const resolved =
    !mode || mode === 'system'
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
  const [lang, setLang] = useState<UiLang>(() => normalizeLang(null))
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

    void getRuntimeInfo().then(info => {
      setBaseUrl(info.backend_url)
      if (info.language) {
        const l = normalizeLang(info.language)
        setActiveUiLang(l)
        setLang(l)
      }
    })
    void apiFetch<AppSettings>('/api/settings')
      .then(cfg => {
        applyThemeImmediate(cfg.theme_mode, cfg.palette)
        if (cfg.language) {
          const l = normalizeLang(cfg.language)
          setActiveUiLang(l)
          setLang(l)
        }
      })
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
    let unlistenShow: (() => void) | null = null
    let unlistenUpdate: (() => void) | null = null
    let unlistenDismiss: (() => void) | null = null
    void onTauriEvent<CapsulePayload>('capsule-show', incoming => {
      setHovered(false)
      applyThemeImmediate(incoming.theme_mode, incoming.palette)
      if (incoming.language) {
        const l = normalizeLang(incoming.language)
        setActiveUiLang(l)
        setLang(l)
      }
      setPayload(incoming)
    }).then(fn => {
      if (disposed) fn()
      else unlistenShow = fn
    })

    void onTauriEvent<{ notice_id: number; item: CapsulePayload }>('capsule-item-updated', incoming => {
      setPayload(curr => {
        if (
          !curr ||
          curr.notice_id !== incoming.notice_id ||
          curr.id !== incoming.item.id ||
          curr.sha256 !== incoming.item.sha256 ||
          curr.created_at !== incoming.item.created_at
        ) {
          return curr
        }
        return {
          ...curr,
          has_preview: incoming.item.has_preview,
          image_width: incoming.item.image_width,
          image_height: incoming.item.image_height,
          name: incoming.item.name,
          rotation_deg: incoming.item.rotation_deg,
        }
      })
    }).then(fn => {
      if (disposed) fn()
      else unlistenUpdate = fn
    })

    void onTauriEvent<number | null>('capsule-dismiss', noticeId => {
      setHovered(false)
      dragStart.current = null
      cancelPendingNativeDrag()
      setPayload(curr => {
        if (!curr) return null
        if (noticeId !== null && noticeId !== undefined && curr.notice_id !== noticeId) {
          return curr
        }
        return null
      })
    }).then(fn => {
      if (disposed) fn()
      else unlistenDismiss = fn
    })

    return () => {
      disposed = true
      if (unlistenShow) unlistenShow()
      if (unlistenUpdate) unlistenUpdate()
      if (unlistenDismiss) unlistenDismiss()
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

  const resolvedLang = payload.language ? normalizeLang(payload.language) : lang
  const t = getDict(resolvedLang)
  const copied = payload.clipboard_copied === true
  const statusLabel = copied
    ? `${payload.device_name || 'iPhone'} · ${t.capClipboardDone}`
    : payload.auto_clipboard === false
      ? `${payload.device_name || 'iPhone'} · ${t.capNewInbound}`
      : `${payload.device_name || 'iPhone'} · ${t.capReceived}`

  const subHint = copied
    ? payload.kind === 'text'
      ? t.capPasteTextHint
      : t.capPasteOrDragHint
    : payload.kind === 'text'
      ? t.capClickReadHint
      : t.capHoldDragHint

  return (
    <div
      className="capsule-card"
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      <div
        className="capsule-thumb"
        title={payload.kind === 'text' ? payload.name : t.capDragTip}
        onPointerDown={e => {
          if (e.button === 0 && payload.kind !== 'text' && isTauriDesktop()) {
            dragStart.current = { x: e.clientX, y: e.clientY }
          }
        }}
        onPointerMove={e => {
          if (e.buttons === 1 && dragStart.current && payload.kind !== 'text') {
            if (Math.hypot(e.clientX - dragStart.current.x, e.clientY - dragStart.current.y) >= 5) {
              dragStart.current = null
              void startNativeFileDrag(payload.id, {
                sha256: payload.sha256,
                created_at: payload.created_at,
              })
            }
          }
        }}
        onPointerUp={() => {
          dragStart.current = null
        }}
      >
        {payload.kind === 'image' && payload.has_preview && baseUrl ? (
          <img src={mediaUrl(baseUrl, payload.id, 'thumb', false, previewVersionTag(payload), payload)} alt="" />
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
              void showMainWindow(tid, nid, {
                sha256: payload.sha256,
                created_at: payload.created_at,
              }).finally(() =>
                setPayload(curr => (nid === undefined || curr?.notice_id === nid ? null : curr)),
              )
            }
          }}
        >
          {t.capViewBtn}
        </button>
        <button
          type="button"
          className="icon-btn capsule-close-btn"
          aria-label={t.capCloseAria}
          onClick={() => void closeNow(payload.notice_id)}
        >
          <Icon name="close" size={14} />
        </button>
      </div>
    </div>
  )
}
