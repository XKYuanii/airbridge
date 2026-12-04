import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { apiFetch, formatBytes, mediaUrl, type AppSettings, type TransferItem } from '../api'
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

export function CapsuleApp() {
  const [item, setItem] = useState<TransferItem | null>(null)
  const [baseUrl, setBaseUrl] = useState('')
  const [hovered, setHovered] = useState(false)
  const dragStart = useRef<{ x: number; y: number } | null>(null)

  const syncAppearance = useCallback(() => {
    void apiFetch<AppSettings>('/api/settings')
      .then(cfg => {
        const mq = window.matchMedia('(prefers-color-scheme: dark)')
        const palette = cfg.palette || 'apple-blue'
        const resolved =
          palette === 'apple-space'
            ? 'dark'
            : cfg.theme_mode === 'system'
              ? mq.matches
                ? 'dark'
                : 'light'
              : cfg.theme_mode
        document.documentElement.setAttribute('data-palette', palette)
        document.documentElement.setAttribute('data-theme', resolved)
      })
      .catch(() => {})
  }, [])

  const closeNow = useCallback(() => {
    setItem(null)
    setHovered(false)
    if (isTauriDesktop()) {
      void dismissCapsule()
    }
  }, [])

  useEffect(() => {
    document.body.className = 'capsule-mode'
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    const apply = () => document.documentElement.setAttribute('data-theme', mq.matches ? 'dark' : 'light')
    apply()
    mq.addEventListener('change', apply)

    void getRuntimeInfo().then(info => setBaseUrl(info.backend_url))
    syncAppearance()

    // Support previewing capsule layout in QA browser via ?window=capsule&preview=1
    const params = new URLSearchParams(window.location.search)
    if (!isTauriDesktop() && params.get('preview') === '1') {
      void apiFetch<TransferItem[]>('/api/transfers?limit=1')
        .then(list => {
          if (list[0]) setItem(list[0])
        })
        .catch(() => {})
    }

    let disposed = false
    let unlisten: (() => void) | null = null
    void onTauriEvent<TransferItem>('capsule-show', payload => {
      setHovered(false)
      syncAppearance()
      setItem(payload)
    }).then(fn => {
      if (disposed) fn()
      else unlisten = fn
    })

    return () => {
      disposed = true
      mq.removeEventListener('change', apply)
      if (unlisten) unlisten()
    }
  }, [syncAppearance])

  // Present native DWM rounded HWND synchronously after React commits DOM (never blocked by hidden-window rAF throttling!)
  useLayoutEffect(() => {
    if (item && isTauriDesktop()) {
      void presentCapsule()
    }
  }, [item])

  useEffect(() => {
    if (!item || hovered || !isTauriDesktop()) return
    const timer = window.setTimeout(() => {
      closeNow()
    }, 4200)
    return () => window.clearTimeout(timer)
  }, [closeNow, hovered, item])

  if (!item) {
    return <div className="capsule-blank" />
  }

  return (
    <div
      className="capsule-card"
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      <div
        className="capsule-thumb"
        title={item.kind === 'text' ? '已复制文本' : '按住可直接拖入微信或桌面'}
        onPointerDown={e => {
          if (e.button === 0 && item.kind !== 'text' && isTauriDesktop()) {
            dragStart.current = { x: e.clientX, y: e.clientY }
          }
        }}
        onPointerMove={e => {
          if (e.buttons === 1 && dragStart.current && item.kind !== 'text') {
            if (Math.hypot(e.clientX - dragStart.current.x, e.clientY - dragStart.current.y) >= 5) {
              dragStart.current = null
              void startNativeFileDrag(item.id)
            }
          }
        }}
        onPointerUp={() => {
          dragStart.current = null
        }}
      >
        {item.kind === 'image' && item.has_preview && baseUrl ? (
          <img src={mediaUrl(baseUrl, item.id, 'preview')} alt="" />
        ) : (
          <Icon name={kindIconName(item.kind)} size={20} />
        )}
      </div>

      <div className="capsule-body">
        <div className="capsule-eyebrow">
          <span>{item.device_name || 'iPhone'} · 已置入剪贴板</span>
        </div>
        <div className="capsule-name">{item.name}</div>
        <div className="capsule-sub">
          {formatBytes(item.size_bytes)} · {item.kind === 'text' ? '可直接 Ctrl+V 粘贴' : '按住图标可拖出'}
        </div>
      </div>

      <div className="capsule-actions">
        <button
          type="button"
          className="btn btn-primary capsule-open-btn"
          onClick={() => {
            const tid = item.id
            setItem(null)
            setHovered(false)
            if (isTauriDesktop()) {
              void showMainWindow(tid)
            }
          }}
        >
          查看
        </button>
        <button
          type="button"
          className="icon-btn capsule-close-btn"
          aria-label="关闭通知"
          onClick={closeNow}
        >
          <Icon name="close" size={14} />
        </button>
      </div>
    </div>
  )
}
