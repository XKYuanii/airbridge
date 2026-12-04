import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import {
  apiFetch,
  channelLabels,
  copyTextCrossContext,
  fetchPdfInfo,
  fetchTransferFullText,
  formatBytes,
  formatError,
  kindLabels,
  mediaUrl,
  pdfPageUrl,
  type PdfDocInfo,
  type TransferItem,
} from '../api'
import {
  copyTransferToClipboard,
  isTauriDesktop,
  openTransferDefault,
  revealTransferInExplorer,
} from '../desktop'
import { Icon, kindIconName } from '../icons'
import type { PresenceStage } from '../motion'

interface PanZoomStageProps {
  mode: 'image' | 'pdf'
  imageSrc?: string
  imageAlt?: string
  naturalWidth?: number | null
  naturalHeight?: number | null
  rotationDeg: number
  pdfInfo?: PdfDocInfo
  baseUrl: string
  transferId: string
  onImageError?: () => void
}

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v))
}

/**
 * High-refresh-rate (240Hz / 360Hz) zero-React-render grab-to-pan & cursor-centered wheel-zoom canvas
 * shared by both Images and native-rendered PDF documents (e.g. electronic invoices).
 */
function PanZoomStage({
  mode,
  imageSrc,
  imageAlt = '',
  naturalWidth,
  naturalHeight,
  rotationDeg,
  pdfInfo,
  baseUrl,
  transferId,
  onImageError,
}: PanZoomStageProps) {
  const viewportRef = useRef<HTMLDivElement>(null)
  const canvasRef = useRef<HTMLDivElement>(null)
  const [boxSize, setBoxSize] = useState({ w: 820, h: 460 })
  const [loadedImgDim, setLoadedImgDim] = useState<{ w: number; h: number } | null>(null)
  const [zoomPct, setZoomPct] = useState(100)
  const [smoothStep, setSmoothStep] = useState(false)

  const tfRef = useRef({ tx: 0, ty: 0, scale: 1, initialTy: 0 })
  const dragSessionRef = useRef<{
    pointerId: number
    lastX: number
    lastY: number
    moved: number
  } | null>(null)
  const pctRafRef = useRef<number | null>(null)
  const smoothTimerRef = useRef<number | null>(null)

  const syncDomTransform = useCallback((withSmoothTransition = false) => {
    const el = canvasRef.current
    if (!el) return
    if (withSmoothTransition) {
      setSmoothStep(true)
      if (smoothTimerRef.current !== null) window.clearTimeout(smoothTimerRef.current)
      smoothTimerRef.current = window.setTimeout(() => setSmoothStep(false), 145)
    }
    const { tx, ty, scale } = tfRef.current
    el.style.transform = `translate3d(${tx}px, ${ty}px, 0) scale(${scale})`
    if (pctRafRef.current === null) {
      pctRafRef.current = window.requestAnimationFrame(() => {
        pctRafRef.current = null
        setZoomPct(Math.round(tfRef.current.scale * 100))
      })
    }
  }, [])

  // Measure viewport dimensions
  useLayoutEffect(() => {
    const vp = viewportRef.current
    if (!vp) return
    const update = () => {
      const w = vp.clientWidth || 820
      const h = vp.clientHeight || 460
      setBoxSize(prev => (prev.w === w && prev.h === h ? prev : { w, h }))
    }
    update()
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(update)
    ro.observe(vp)
    return () => ro.disconnect()
  }, [])

  // Compute fitted 1.0x page/image dimensions
  const availW = Math.max(160, boxSize.w - 40)
  const availH = Math.max(140, boxSize.h - 44)
  const quarterTurn = Math.abs(rotationDeg % 180) === 90

  let contentTotalW = availW
  let contentTotalH = availH
  let fittedImgW = 0
  let fittedImgH = 0
  let fittedPdfPages: Array<{ w: number; h: number }> = []

  if (mode === 'image') {
    const rawW = loadedImgDim?.w || naturalWidth || 960
    const rawH = loadedImgDim?.h || naturalHeight || 640
    const effW = quarterTurn ? rawH : rawW
    const effH = quarterTurn ? rawW : rawH
    const fit = Math.min(availW / Math.max(1, effW), availH / Math.max(1, effH))
    fittedImgW = Math.max(1, Math.round(rawW * fit))
    fittedImgH = Math.max(1, Math.round(rawH * fit))
    contentTotalW = quarterTurn ? fittedImgH : fittedImgW
    contentTotalH = quarterTurn ? fittedImgW : fittedImgH
  } else if (pdfInfo && pdfInfo.pages.length > 0) {
    const p0 = pdfInfo.pages[0]
    const p0EffW = quarterTurn ? p0.height : p0.width
    const p0EffH = quarterTurn ? p0.width : p0.height
    const fit0 = Math.min(availW / Math.max(1, p0EffW), availH / Math.max(1, p0EffH))
    fittedPdfPages = pdfInfo.pages.map(p => ({
      w: Math.max(1, Math.round(p.width * fit0)),
      h: Math.max(1, Math.round(p.height * fit0)),
    }))
    contentTotalW = Math.max(...fittedPdfPages.map(p => (quarterTurn ? p.h : p.w)))
    contentTotalH =
      fittedPdfPages.reduce((sum, p) => sum + (quarterTurn ? p.w : p.h), 0) +
      Math.max(0, fittedPdfPages.length - 1) * 14
  }

  const clampPan = useCallback(
    (tx: number, ty: number, scale: number) => {
      const scaledW = contentTotalW * scale
      const scaledH = contentTotalH * scale
      // Allow generous drag freedom (dragging any edge up to 65% across the viewport even at 1x!)
      const maxX = Math.max(boxSize.w * 0.36, (scaledW + boxSize.w * 0.5) / 2 - 40)
      const maxY = Math.max(boxSize.h * 0.36, (scaledH + boxSize.h * 0.5) / 2 - 40)
      return {
        tx: clamp(tx, -maxX, maxX),
        ty: clamp(ty, -maxY, maxY),
      }
    },
    [boxSize.h, boxSize.w, contentTotalH, contentTotalW],
  )

  const resetToFit = useCallback(
    (animate = false) => {
      const initTy =
        contentTotalH > availH + 4 ? Math.round((contentTotalH - availH) / 2) : 0
      tfRef.current = { tx: 0, ty: initTy, scale: 1, initialTy: initTy }
      syncDomTransform(animate)
    },
    [availH, contentTotalH, syncDomTransform],
  )

  // Reset position when switching item or when multi-page PDF height settles
  useLayoutEffect(() => {
    resetToFit(false)
  }, [transferId, mode, pdfInfo?.page_count, resetToFit])

  const zoomAtPoint = useCallback(
    (nextScaleRaw: number, clientX: number, clientY: number, animate = false) => {
      const vp = viewportRef.current
      if (!vp) return
      const rect = vp.getBoundingClientRect()
      const px = clientX - (rect.left + rect.width / 2)
      const py = clientY - (rect.top + rect.height / 2)
      const oldScale = tfRef.current.scale
      const nextScale = clamp(nextScaleRaw, 0.5, 5.5)
      if (Math.abs(nextScale - oldScale) < 0.001) return
      const ratio = nextScale / oldScale
      const rawTx = px - (px - tfRef.current.tx) * ratio
      const rawTy = py - (py - tfRef.current.ty) * ratio
      const clamped = clampPan(rawTx, rawTy, nextScale)
      tfRef.current = {
        ...tfRef.current,
        tx: clamped.tx,
        ty: clamped.ty,
        scale: nextScale,
      }
      syncDomTransform(animate)
    },
    [clampPan, syncDomTransform],
  )

  const zoomFromCenter = useCallback(
    (factor: number) => {
      const vp = viewportRef.current
      if (!vp) return
      const rect = vp.getBoundingClientRect()
      zoomAtPoint(
        tfRef.current.scale * factor,
        rect.left + rect.width / 2,
        rect.top + rect.height / 2,
        true,
      )
    },
    [zoomAtPoint],
  )

  // Non-passive wheel listener for smooth cursor-centered zoom
  useEffect(() => {
    const vp = viewportRef.current
    if (!vp) return
    const onWheel = (e: WheelEvent) => {
      e.preventDefault()
      e.stopPropagation()
      setSmoothStep(false)
      const delta = e.deltaMode === 1 ? e.deltaY * 24 : e.deltaY
      const factor = Math.exp(-delta * 0.0018)
      zoomAtPoint(tfRef.current.scale * factor, e.clientX, e.clientY, false)
    }
    vp.addEventListener('wheel', onWheel, { passive: false })
    return () => vp.removeEventListener('wheel', onWheel)
  }, [zoomAtPoint])

  useEffect(() => {
    return () => {
      if (pctRafRef.current !== null) window.cancelAnimationFrame(pctRafRef.current)
      if (smoothTimerRef.current !== null) window.clearTimeout(smoothTimerRef.current)
    }
  }, [])

  function handlePointerDown(e: React.PointerEvent<HTMLDivElement>) {
    if (e.button !== 0 && e.button !== 1) return
    if ((e.target as HTMLElement).closest('.ql-zoom-pill')) return
    e.preventDefault()
    setSmoothStep(false)
    dragSessionRef.current = {
      pointerId: e.pointerId,
      lastX: e.clientX,
      lastY: e.clientY,
      moved: 0,
    }
    e.currentTarget.dataset.dragging = 'true'
    try {
      e.currentTarget.setPointerCapture(e.pointerId)
    } catch {
      // ignore synthetic pointer events without active hardware pointerId
    }
  }

  function handlePointerMove(e: React.PointerEvent<HTMLDivElement>) {
    const sess = dragSessionRef.current
    if (!sess || sess.pointerId !== e.pointerId) return
    const dx = e.clientX - sess.lastX
    const dy = e.clientY - sess.lastY
    sess.lastX = e.clientX
    sess.lastY = e.clientY
    sess.moved += Math.hypot(dx, dy)
    const next = clampPan(tfRef.current.tx + dx, tfRef.current.ty + dy, tfRef.current.scale)
    tfRef.current.tx = next.tx
    tfRef.current.ty = next.ty
    const el = canvasRef.current
    if (el) {
      el.style.transform = `translate3d(${next.tx}px, ${next.ty}px, 0) scale(${tfRef.current.scale})`
    }
  }

  function endDrag(e: React.PointerEvent<HTMLDivElement>) {
    const sess = dragSessionRef.current
    if (!sess || sess.pointerId !== e.pointerId) return
    dragSessionRef.current = null
    delete e.currentTarget.dataset.dragging
    try {
      if (e.currentTarget.hasPointerCapture(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId)
      }
    } catch {
      // ignore
    }
  }

  function handleDoubleClick(e: React.MouseEvent<HTMLDivElement>) {
    if ((e.target as HTMLElement).closest('.ql-zoom-pill')) return
    if (tfRef.current.scale > 1.06 || Math.hypot(tfRef.current.tx, tfRef.current.ty - tfRef.current.initialTy) > 24) {
      resetToFit(true)
    } else {
      zoomAtPoint(2.2, e.clientX, e.clientY, true)
    }
  }

  return (
    <div
      ref={viewportRef}
      className="ql-pan-viewport"
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={handleDoubleClick}
    >
      <div
        ref={canvasRef}
        className={`ql-pan-canvas${smoothStep ? ' smooth-step' : ''}`}
      >
        {mode === 'image' && imageSrc ? (
          <img
            className="ql-img"
            src={imageSrc}
            alt={imageAlt}
            draggable={false}
            onLoad={e => {
              const img = e.currentTarget
              if (img.naturalWidth > 0 && img.naturalHeight > 0) {
                setLoadedImgDim({ w: img.naturalWidth, h: img.naturalHeight })
              }
            }}
            onError={onImageError}
            style={{
              width: fittedImgW,
              height: fittedImgH,
              transform: rotationDeg ? `rotate(${rotationDeg}deg)` : undefined,
            }}
          />
        ) : (
          fittedPdfPages.map((pg, idx) => (
            <div
              key={idx}
              className="ql-pdf-page-sheet"
              style={{
                width: pg.w,
                height: pg.h,
                transform: rotationDeg ? `rotate(${rotationDeg}deg)` : undefined,
              }}
            >
              <img
                src={pdfPageUrl(baseUrl, transferId, idx)}
                alt={`第 ${idx + 1} 页`}
                draggable={false}
                loading={idx < 2 ? 'eager' : 'lazy'}
                decoding="async"
              />
            </div>
          ))
        )}
      </div>

      <div
        className="ql-zoom-pill"
        onPointerDown={e => e.stopPropagation()}
        onDoubleClick={e => e.stopPropagation()}
      >
        {mode === 'pdf' && pdfInfo && pdfInfo.page_count > 1 && (
          <>
            <span className="ql-zoom-pages">共 {pdfInfo.page_count} 页</span>
            <span className="ql-zoom-sep" />
          </>
        )}
        <button
          type="button"
          title="缩小"
          aria-label="缩小"
          onClick={() => zoomFromCenter(1 / 1.25)}
        >
          −
        </button>
        <button
          type="button"
          title="复位自适应大小"
          aria-label="复位缩放比例"
          onClick={() => resetToFit(true)}
        >
          {zoomPct}%
        </button>
        <button
          type="button"
          title="放大"
          aria-label="放大"
          onClick={() => zoomFromCenter(1.25)}
        >
          +
        </button>
      </div>
    </div>
  )
}

interface QuickLookProps {
  item: TransferItem
  stage: PresenceStage
  baseUrl: string
  hasPrev: boolean
  hasNext: boolean
  onPrev: () => void
  onNext: () => void
  onClose: () => void
  onUpdated: (updated: TransferItem) => void
  onToggleArchive: (item: TransferItem) => Promise<boolean>
  notify: (msg: string) => void
}

export function QuickLook({
  item,
  stage,
  baseUrl,
  hasPrev,
  hasNext,
  onPrev,
  onNext,
  onClose,
  onUpdated,
  onToggleArchive,
  notify,
}: QuickLookProps) {
  const [imgFailed, setImgFailed] = useState(false)
  const [remoteText, setRemoteText] = useState<string | null>(null)
  const [loadingText, setLoadingText] = useState(false)
  const [pdfInfo, setPdfInfo] = useState<PdfDocInfo | null>(null)
  const [pdfLoading, setPdfLoading] = useState(false)
  const [pdfFallbackIframe, setPdfFallbackIframe] = useState(false)

  const windowRef = useRef<HTMLDivElement>(null)
  const prevFocusRef = useRef<HTMLElement | null>(null)
  const currentItemIdRef = useRef(item.id)
  currentItemIdRef.current = item.id

  const isTextLike = item.kind === 'text' || item.kind === 'code'
  const isPanZoomMedia =
    (item.kind === 'image' && !imgFailed) || (item.kind === 'pdf' && !pdfFallbackIframe)

  // Focus modal on mount and restore focus to current item (or previous element) on unmount
  useEffect(() => {
    prevFocusRef.current = document.activeElement as HTMLElement | null
    windowRef.current?.focus({ preventScroll: true })
    return () => {
      const selector = `[data-transfer-id="${CSS.escape(currentItemIdRef.current)}"]`
      const itemEl =
        document.querySelector<HTMLElement>(selector) ||
        document.querySelector<HTMLElement>('.transfer-views-root [tabindex="0"]')
      if (itemEl) {
        itemEl.focus({ preventScroll: true })
      } else {
        prevFocusRef.current?.focus({ preventScroll: true })
      }
    }
  }, [])

  // Load full raw text on demand when item exceeds 64 KiB inline threshold
  useEffect(() => {
    setImgFailed(false)
    setRemoteText(null)
    if (!isTextLike || item.text_content !== null) {
      setLoadingText(false)
      return
    }
    let cancelled = false
    setLoadingText(true)
    void fetchTransferFullText(item.id)
      .then(txt => {
        if (!cancelled) setRemoteText(txt)
      })
      .catch(() => {
        // fallback to preview note
      })
      .finally(() => {
        if (!cancelled) setLoadingText(false)
      })
    return () => {
      cancelled = true
    }
  }, [isTextLike, item.id, item.text_content])

  // Load native PDF page dimensions for grab-to-pan high-DPI stage
  useEffect(() => {
    setPdfInfo(null)
    setPdfFallbackIframe(false)
    if (item.kind !== 'pdf') {
      setPdfLoading(false)
      return
    }
    let cancelled = false
    setPdfLoading(true)
    void fetchPdfInfo(item.id)
      .then(info => {
        if (!cancelled) {
          if (info.page_count > 0 && info.pages.length > 0) {
            setPdfInfo(info)
          } else {
            setPdfFallbackIframe(true)
          }
        }
      })
      .catch(() => {
        if (!cancelled) setPdfFallbackIframe(true)
      })
      .finally(() => {
        if (!cancelled) setPdfLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [item.id, item.kind])

  async function rotate(delta: number) {
    try {
      const updated = await apiFetch<TransferItem>(`/api/transfers/${encodeURIComponent(item.id)}/rotate`, {
        method: 'POST',
        body: JSON.stringify({ delta }),
      })
      onUpdated(updated)
    } catch (e) {
      notify(formatError(e))
    }
  }

  const exactFullText = item.text_content ?? remoteText

  async function handleCopy() {
    try {
      if (isTauriDesktop()) {
        const mode = isTextLike ? 'text' : 'auto'
        const msg = await copyTransferToClipboard(item.id, mode)
        notify(msg)
      } else if (isTextLike) {
        const textToCopy = exactFullText ?? (await fetchTransferFullText(item.id))
        const ok = await copyTextCrossContext(textToCopy)
        notify(ok ? '已复制完整文本' : '复制失败，请手动选中复制')
      }
    } catch (e) {
      notify(formatError(e))
    }
  }

  function handleModalKeyDown(e: React.KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault()
      e.stopPropagation()
      onClose()
      return
    }
    if (e.key.toLowerCase() === 'e' && !e.ctrlKey && !e.metaKey) {
      e.preventDefault()
      e.stopPropagation()
      void onToggleArchive(item).then(ok => {
        if (ok) onClose()
      })
      return
    }
    if (e.key === 'ArrowLeft' && hasPrev) {
      e.preventDefault()
      e.stopPropagation()
      onPrev()
      return
    }
    if (e.key === 'ArrowRight' && hasNext) {
      e.preventDefault()
      e.stopPropagation()
      onNext()
      return
    }
    if (e.key === 'Tab' && windowRef.current) {
      const focusables = windowRef.current.querySelectorAll<HTMLElement>(
        'button:not(:disabled), a[href], [tabindex]:not([tabindex="-1"])',
      )
      if (focusables.length > 0) {
        const first = focusables[0]
        const last = focusables[focusables.length - 1]
        if (
          e.shiftKey &&
          (document.activeElement === first || document.activeElement === windowRef.current)
        ) {
          e.preventDefault()
          last.focus()
        } else if (!e.shiftKey && document.activeElement === last) {
          e.preventDefault()
          first.focus()
        }
      }
    }
  }

  const rawSrc = mediaUrl(baseUrl, item.id, 'raw')
  const previewSrc = mediaUrl(baseUrl, item.id, 'preview')
  const isHttpUrl =
    item.kind === 'text' &&
    Boolean(exactFullText?.trim().match(/^https?:\/\/\S+$/i))

  return (
    <div
      className="quicklook-root"
      role="dialog"
      aria-modal="true"
      aria-label={`快速查看：${item.name}`}
    >
      <div
        className={`quicklook-backdrop ${stage}`}
        aria-hidden="true"
        onMouseDown={onClose}
      />
      <div
        ref={windowRef}
        tabIndex={-1}
        className={`quicklook-window ${stage}`}
        onKeyDown={e => {
          if (stage === 'exit') return
          handleModalKeyDown(e)
        }}
      >
        <header className="ql-header">
          <div className="ql-title-group">
            <strong>{item.name}</strong>
            <small>
              {kindLabels[item.kind] || '文件'} · {formatBytes(item.size_bytes)}
              {item.image_width && item.image_height ? ` · ${item.image_width}×${item.image_height}` : ''}
            </small>
          </div>

          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            {(item.kind === 'image' || (item.kind === 'pdf' && pdfInfo && !pdfFallbackIframe)) && (
              <>
                <button type="button" className="icon-btn compact" title="向左旋转 90°" onClick={() => void rotate(-90)}>
                  <Icon name="rotateCcw" size={14} />
                </button>
                <button type="button" className="icon-btn compact" title="向右旋转 90°" onClick={() => void rotate(90)}>
                  <Icon name="rotateCw" size={14} />
                </button>
              </>
            )}

            <button
              type="button"
              className="btn btn-secondary"
              disabled={isTextLike && loadingText}
              onClick={() => void handleCopy()}
            >
              <Icon name="copy" size={13} />
              {isTextLike ? '复制全文' : item.kind === 'image' ? '复制图片' : '复制'}
            </button>

            <button
              type="button"
              className="btn btn-secondary"
              disabled={stage === 'exit'}
              onClick={() => {
                if (stage === 'exit') return
                void onToggleArchive(item).then(ok => {
                  if (ok) onClose()
                })
              }}
            >
              <Icon name={item.archived_at ? 'unarchive' : 'archive'} size={13} />
              {item.archived_at ? '移出归档' : '归档'}
            </button>

            {isTauriDesktop() && (
              <>
                <button
                  type="button"
                  className="btn btn-secondary"
                  title="在资源管理器中显示"
                  onClick={() => void revealTransferInExplorer(item.id).catch(e => notify(formatError(e)))}
                >
                  <Icon name="folder" size={13} />
                  定位
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  title="用系统默认应用打开"
                  onClick={() => void openTransferDefault(item.id).catch(e => notify(formatError(e)))}
                >
                  <Icon name="external" size={13} />
                  打开
                </button>
              </>
            )}

            <button type="button" className="icon-btn compact" aria-label="关闭快速查看" onClick={onClose}>
              <Icon name="close" size={15} />
            </button>
          </div>
        </header>

        <div className="ql-stage">
          {hasPrev && (
            <button type="button" className="ql-nav-arrow prev" title="上一个 (←)" onClick={onPrev}>
              <Icon name="chevronLeft" size={18} />
            </button>
          )}
          {hasNext && (
            <button type="button" className="ql-nav-arrow next" title="下一个 (→)" onClick={onNext}>
              <Icon name="chevronRight" size={18} />
            </button>
          )}

          <div key={item.id} className="ql-media-swap">
            {item.kind === 'image' && !imgFailed ? (
              <PanZoomStage
                mode="image"
                imageSrc={previewSrc}
                imageAlt={item.name}
                naturalWidth={item.image_width}
                naturalHeight={item.image_height}
                rotationDeg={item.rotation_deg}
                baseUrl={baseUrl}
                transferId={item.id}
                onImageError={() => setImgFailed(true)}
              />
            ) : item.kind === 'pdf' && !pdfFallbackIframe ? (
              pdfLoading && !pdfInfo ? (
                <span style={{ color: 'var(--ink-secondary)', fontSize: 12.5 }}>正在解析文档页面…</span>
              ) : pdfInfo ? (
                <PanZoomStage
                  mode="pdf"
                  pdfInfo={pdfInfo}
                  rotationDeg={item.rotation_deg}
                  baseUrl={baseUrl}
                  transferId={item.id}
                />
              ) : null
            ) : item.kind === 'pdf' ? (
              <iframe className="ql-pdf-frame" src={rawSrc} title={item.name} />
            ) : item.kind === 'video' ? (
              <video src={rawSrc} controls autoPlay playsInline />
            ) : item.kind === 'audio' ? (
              <div style={{ textAlign: 'center', padding: 28, width: 'min(420px, 90%)' }}>
                <div className="empty-icon-ring" style={{ margin: '0 auto 14px' }}>
                  <Icon name="audio" size={24} />
                </div>
                <p style={{ fontWeight: 600, marginBottom: 14 }}>{item.name}</p>
                <audio src={rawSrc} controls autoPlay style={{ width: '100%' }} />
              </div>
            ) : isTextLike ? (
              <div className="ql-code-sheet">
                {loadingText ? (
                  <span style={{ color: 'var(--ink-secondary)' }}>正在加载完整正文…</span>
                ) : (
                  <>
                    {isHttpUrl && exactFullText && (
                      <div style={{ marginBottom: 12 }}>
                        <a
                          href={exactFullText.trim()}
                          target="_blank"
                          rel="noreferrer"
                          className="btn btn-primary"
                          style={{ textDecoration: 'none', display: 'inline-flex' }}
                        >
                          <Icon name="external" size={14} />
                          在浏览器中打开此链接
                        </a>
                      </div>
                    )}
                    {exactFullText ?? item.text_preview ?? ''}
                  </>
                )}
              </div>
            ) : (
              <div className="empty-state">
                <div className="empty-icon-ring">
                  <Icon name={kindIconName(item.kind)} size={24} />
                </div>
                <h3>{item.name}</h3>
                <p>
                  {item.kind === 'image' && imgFailed
                    ? '原件已完整保留。当前系统未安装 HEIF 图像解码扩展，可在默认看图应用中打开。'
                    : `文件大小 ${formatBytes(item.size_bytes)}`}
                </p>
                {isTauriDesktop() && (
                  <div style={{ display: 'flex', gap: 8, marginTop: 14 }}>
                    <button
                      type="button"
                      className="btn btn-primary"
                      onClick={() => void openTransferDefault(item.id).catch(e => notify(formatError(e)))}
                    >
                      <Icon name="external" size={14} />
                      使用默认程序打开
                    </button>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>

        <footer className="ql-footer">
          <span>
            来源：{item.direction === 'inbound' ? item.device_name || 'iPhone 来件' : '本机投送'} ·{' '}
            {channelLabels[item.channel] || item.channel}
          </span>
          <span>
            {isPanZoomMedia
              ? `按住画面拖动 · 滚轮缩放 · 双击放大 · Space 关闭`
              : `Space / Esc 关闭 · ← → 切换 · E ${item.archived_at ? '移出归档' : '归档'}`}
          </span>
        </footer>
      </div>
    </div>
  )
}
