import './styles.css'
import {
  apiFetch,
  formatBytes,
  mediaUrl,
  previewVersionTag,
  type AppSettings,
  type CapsulePayload,
  type TraditionalPalette,
} from './api'
import {
  cancelPendingNativeDrag,
  dismissCapsule,
  getRuntimeInfo,
  isTauriDesktop,
  onTauriEvent,
  presentCapsule,
  showMainWindow,
  startNativeFileDrag,
} from './desktop'
import { getDict, normalizeLang, setActiveUiLang, type UiLang } from './i18n'

function applyThemeImmediate(mode?: string, palette?: TraditionalPalette) {
  const mq = window.matchMedia('(prefers-color-scheme: dark)')
  const pal = palette || 'apple-blue'
  const resolved = !mode || mode === 'system' ? (mq.matches ? 'dark' : 'light') : mode
  document.documentElement.setAttribute('data-palette', pal)
  document.documentElement.setAttribute('data-theme', resolved)
}

function capsuleKindSvg(kind: string, size = 20): string {
  const attrs = `width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"`
  switch (kind) {
    case 'image':
      return `<svg ${attrs}><rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><circle cx="8.8" cy="9.2" r="1.5"/><path d="m4.5 16.8 5-4.6 3.5 3.2 2.8-2.4 4.2 3.8"/></svg>`
    case 'video':
      return `<svg ${attrs}><rect x="3.5" y="5" width="17" height="14" rx="2.5"/><path d="m10.2 9.2 5.3 2.8-5.3 2.8V9.2Z" fill="currentColor" stroke="none"/></svg>`
    case 'audio':
      return `<svg ${attrs}><path d="M9 18V6.5l10-2V16"/><circle cx="6.5" cy="18" r="2.5"/><circle cx="16.5" cy="16" r="2.5"/></svg>`
    case 'pdf':
      return `<svg ${attrs}><path d="M6.5 3.5h7.5l4.5 4.5v11.5a1.5 1.5 0 0 1-1.5 1.5h-10.5A1.5 1.5 0 0 1 5 19.5v-14.5A1.5 1.5 0 0 1 6.5 3.5Z"/><path d="M14 3.5V8h4.5M8.5 13h7M8.5 16.5h4.5"/></svg>`
    case 'text':
      return `<svg ${attrs}><path d="M5 7h14M5 12h14M5 17h9"/></svg>`
    case 'code':
      return `<svg ${attrs}><path d="m8.5 8-4 4 4 4m7-8 4 4-4 4m-2-10-3 12"/></svg>`
    case 'archive':
      return `<svg ${attrs}><rect x="3.5" y="4.5" width="17" height="4" rx="1"/><path d="M5 8.5v10a1.5 1.5 0 0 0 1.5 1.5h11a1.5 1.5 0 0 0 1.5-1.5v-10M10 12.5h4"/></svg>`
    case 'close':
      return `<svg ${attrs}><path d="M6.5 6.5 17.5 17.5M17.5 6.5 6.5 17.5"/></svg>`
    default:
      return `<svg ${attrs}><path d="M6.5 3.5h7.5l4.5 4.5v11.5a1.5 1.5 0 0 1-1.5 1.5h-10.5A1.5 1.5 0 0 1 5 19.5v-14.5A1.5 1.5 0 0 1 6.5 3.5Z"/><path d="M14 3.5V8h4.5"/></svg>`
  }
}

function bootCapsule() {
  const root = document.getElementById('root')
  if (!root) return

  document.body.className = 'capsule-mode'
  applyThemeImmediate()

  let payload: CapsulePayload | null = null
  let baseUrl = ''
  let lang: UiLang = normalizeLang(null)
  let hovered = false
  let autoTimer: number | null = null
  let dragStart: { x: number; y: number } | null = null
  let mountedNoticeKey: string | null = null
  let mountedRefs: {
    thumb: HTMLDivElement
    eyeSpan: HTMLSpanElement
    nameEl: HTMLDivElement
    subEl: HTMLDivElement
    openBtn: HTMLButtonElement
    closeBtn: HTMLButtonElement
    thumbSrc: string
  } | null = null

  function clearAutoTimer() {
    if (autoTimer !== null) {
      window.clearTimeout(autoTimer)
      autoTimer = null
    }
  }

  function scheduleAutoDismiss() {
    clearAutoTimer()
    if (!payload || hovered || !isTauriDesktop()) return
    const nid = payload.notice_id
    autoTimer = window.setTimeout(() => {
      void closeNow(nid)
    }, 4200)
  }

  async function closeNow(noticeId?: number) {
    hovered = false
    dragStart = null
    cancelPendingNativeDrag()
    clearAutoTimer()
    if (isTauriDesktop()) {
      await dismissCapsule(noticeId).catch(() => {})
    }
    if (noticeId === undefined || payload?.notice_id === noticeId) {
      payload = null
      render(false)
    }
  }

  function render(isNewNotice: boolean) {
    if (!payload) {
      mountedNoticeKey = null
      mountedRefs = null
      root!.innerHTML = '<div class="capsule-blank"></div>'
      return
    }

    const cur = payload
    const noticeKey = `${cur.notice_id ?? ''}:${cur.id}`
    const resolvedLang = cur.language ? normalizeLang(cur.language) : lang
    const t = getDict(resolvedLang)
    const copied = cur.clipboard_copied === true
    const devLabel = cur.device_name || 'iPhone'
    const statusLabel = copied
      ? `${devLabel} · ${t.capClipboardDone}`
      : cur.auto_clipboard === false
        ? `${devLabel} · ${t.capNewInbound}`
        : `${devLabel} · ${t.capReceived}`

    const subHint = copied
      ? cur.kind === 'text'
        ? t.capPasteTextHint
        : t.capPasteOrDragHint
      : cur.kind === 'text'
        ? t.capClickReadHint
        : t.capHoldDragHint
    const subText = `${formatBytes(cur.size_bytes)} · ${subHint}`
    const thumbTitle = cur.kind === 'text' ? cur.name : t.capDragTip
    const thumbSrc =
      cur.kind === 'image' && cur.has_preview && baseUrl
        ? mediaUrl(baseUrl, cur.id, 'thumb', false, previewVersionTag(cur), cur)
        : ''

    // Same notification (e.g. late runtime/settings callback): patch changed nodes in-place without losing focus or resetting countdown!
    if (!isNewNotice && mountedNoticeKey === noticeKey && mountedRefs) {
      if (mountedRefs.eyeSpan.textContent !== statusLabel) {
        mountedRefs.eyeSpan.textContent = statusLabel
      }
      if (mountedRefs.nameEl.textContent !== cur.name) {
        mountedRefs.nameEl.textContent = cur.name
      }
      if (mountedRefs.subEl.textContent !== subText) {
        mountedRefs.subEl.textContent = subText
      }
      if (mountedRefs.openBtn.textContent !== t.capViewBtn) {
        mountedRefs.openBtn.textContent = t.capViewBtn
      }
      if (mountedRefs.closeBtn.getAttribute('aria-label') !== t.capCloseAria) {
        mountedRefs.closeBtn.setAttribute('aria-label', t.capCloseAria)
      }
      mountedRefs.thumb.title = thumbTitle
      if (thumbSrc && mountedRefs.thumbSrc !== thumbSrc) {
        const img = document.createElement('img')
        img.src = thumbSrc
        img.alt = ''
        mountedRefs.thumb.replaceChildren(img)
        mountedRefs.thumbSrc = thumbSrc
      } else if (!thumbSrc && mountedRefs.thumbSrc) {
        mountedRefs.thumb.innerHTML = capsuleKindSvg(cur.kind, 20)
        mountedRefs.thumbSrc = ''
      }
      return
    }

    const card = document.createElement('div')
    card.className = 'capsule-card'
    card.addEventListener('mouseenter', () => {
      hovered = true
      clearAutoTimer()
    })
    card.addEventListener('mouseleave', () => {
      hovered = false
      scheduleAutoDismiss()
    })

    const thumb = document.createElement('div')
    thumb.className = 'capsule-thumb'
    thumb.title = thumbTitle
    thumb.addEventListener('pointerdown', e => {
      if (e.button === 0 && cur.kind !== 'text' && isTauriDesktop()) {
        dragStart = { x: e.clientX, y: e.clientY }
      }
    })
    thumb.addEventListener('pointermove', e => {
      if (e.buttons === 1 && dragStart && cur.kind !== 'text') {
        if (Math.hypot(e.clientX - dragStart.x, e.clientY - dragStart.y) >= 5) {
          dragStart = null
          void startNativeFileDrag(cur.id, {
            sha256: cur.sha256,
            created_at: cur.created_at,
          })
        }
      }
    })
    thumb.addEventListener('pointerup', () => {
      dragStart = null
    })
    let renderedThumbSrc = ''
    if (thumbSrc) {
      const img = document.createElement('img')
      img.src = thumbSrc
      img.alt = ''
      thumb.appendChild(img)
      renderedThumbSrc = thumbSrc
    } else {
      thumb.innerHTML = capsuleKindSvg(cur.kind, 20)
    }

    const body = document.createElement('div')
    body.className = 'capsule-body'
    const eyebrow = document.createElement('div')
    eyebrow.className = 'capsule-eyebrow'
    const eyeSpan = document.createElement('span')
    eyeSpan.textContent = statusLabel
    eyebrow.appendChild(eyeSpan)

    const nameEl = document.createElement('div')
    nameEl.className = 'capsule-name'
    nameEl.textContent = cur.name

    const subEl = document.createElement('div')
    subEl.className = 'capsule-sub'
    subEl.textContent = subText

    body.append(eyebrow, nameEl, subEl)

    const actions = document.createElement('div')
    actions.className = 'capsule-actions'

    const openBtn = document.createElement('button')
    openBtn.type = 'button'
    openBtn.className = 'btn btn-primary capsule-open-btn'
    openBtn.textContent = t.capViewBtn
    openBtn.addEventListener('click', () => {
      const tid = cur.id
      const nid = cur.notice_id
      hovered = false
      dragStart = null
      cancelPendingNativeDrag()
      clearAutoTimer()
      if (isTauriDesktop()) {
        void showMainWindow(tid, nid, {
          sha256: cur.sha256,
          created_at: cur.created_at,
        }).finally(() => {
          if (nid === undefined || payload?.notice_id === nid) {
            payload = null
            render(false)
          }
        })
      }
    })

    const closeBtn = document.createElement('button')
    closeBtn.type = 'button'
    closeBtn.className = 'icon-btn capsule-close-btn'
    closeBtn.setAttribute('aria-label', t.capCloseAria)
    closeBtn.innerHTML = capsuleKindSvg('close', 14)
    closeBtn.addEventListener('click', () => {
      void closeNow(cur.notice_id)
    })

    actions.append(openBtn, closeBtn)
    card.append(thumb, body, actions)
    root!.replaceChildren(card)
    mountedNoticeKey = noticeKey
    mountedRefs = { thumb, eyeSpan, nameEl, subEl, openBtn, closeBtn, thumbSrc: renderedThumbSrc }

    if (isTauriDesktop()) {
      void presentCapsule(cur.notice_id).catch(() => {})
    }
    scheduleAutoDismiss()
  }

  render(false)

  void getRuntimeInfo().then(info => {
    baseUrl = info.backend_url
    if (info.language) {
      const l = normalizeLang(info.language)
      setActiveUiLang(l)
      lang = l
    }
    if (payload) render(false)
  })

  void apiFetch<AppSettings>('/api/settings')
    .then(cfg => {
      if (!payload) {
        applyThemeImmediate(cfg.theme_mode, cfg.palette)
      }
      if (cfg.language) {
        const l = normalizeLang(cfg.language)
        setActiveUiLang(l)
        lang = l
        if (payload && !payload.language) render(false)
      }
    })
    .catch(() => {})

  const params = new URLSearchParams(window.location.search)
  if (!isTauriDesktop() && params.get('preview') === '1') {
    void apiFetch<CapsulePayload[]>('/api/transfers?limit=1&summary=1')
      .then(list => {
        if (list[0]) {
          payload = {
            ...list[0],
            notice_id: 1,
            auto_clipboard: true,
            clipboard_copied: true,
          }
          render(true)
        }
      })
      .catch(() => {})

    const es = new EventSource('/api/events')
    es.onmessage = ev => {
      try {
        const msg = JSON.parse(ev.data) as {
          event?: string
          data?: CapsulePayload & { sha256?: string; created_at?: string }
        }
        if (
          msg.event === 'transfer_updated' &&
          msg.data &&
          payload &&
          payload.id === msg.data.id &&
          payload.sha256 === msg.data.sha256 &&
          payload.created_at === msg.data.created_at
        ) {
          if (msg.data.archived_at) {
            payload = null
            render(false)
          } else {
            payload = {
              ...payload,
              has_preview: msg.data.has_preview,
              image_width: msg.data.image_width,
              image_height: msg.data.image_height,
              name: msg.data.name,
              rotation_deg: msg.data.rotation_deg,
            }
            render(false)
          }
        } else if (
          msg.event === 'transfer_deleted' &&
          msg.data &&
          payload &&
          payload.id === msg.data.id &&
          (!msg.data.sha256 || payload.sha256 === msg.data.sha256) &&
          (!msg.data.created_at || payload.created_at === msg.data.created_at)
        ) {
          payload = null
          render(false)
        }
      } catch {
        // ignore heartbeat
      }
    }
  }

  void onTauriEvent<CapsulePayload>('capsule-show', incoming => {
    hovered = false
    dragStart = null
    cancelPendingNativeDrag()
    applyThemeImmediate(incoming.theme_mode, incoming.palette)
    if (incoming.language) {
      const l = normalizeLang(incoming.language)
      setActiveUiLang(l)
      lang = l
    }
    payload = incoming
    render(true)
  })

  void onTauriEvent<{ notice_id: number; item: CapsulePayload }>('capsule-item-updated', incoming => {
    if (
      !payload ||
      payload.notice_id !== incoming.notice_id ||
      payload.id !== incoming.item.id ||
      payload.sha256 !== incoming.item.sha256 ||
      payload.created_at !== incoming.item.created_at
    ) {
      return
    }
    payload = {
      ...payload,
      has_preview: incoming.item.has_preview,
      image_width: incoming.item.image_width,
      image_height: incoming.item.image_height,
      name: incoming.item.name,
      rotation_deg: incoming.item.rotation_deg,
    }
    render(false)
  })

  void onTauriEvent<number | null>('capsule-dismiss', noticeId => {
    if (!payload) return
    if (noticeId !== null && noticeId !== undefined && payload.notice_id !== noticeId) {
      return
    }
    hovered = false
    dragStart = null
    cancelPendingNativeDrag()
    clearAutoTimer()
    payload = null
    render(false)
  })
}

bootCapsule()
