import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import {
  apiFetch,
  copyTextCrossContext,
  fetchPdfInfo,
  fetchTransferFullText,
  formatBytes,
  formatError,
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
import { CHANNEL_LABELS, getDict, KIND_LABELS, type UiLang } from '../i18n'
import { Icon, kindIconName } from '../icons'
import type { PresenceStage } from '../motion'

const PAGE_GAP_1X = 14
const IDLE_BAKE_MS = 180

interface PanZoomStageProps {
  mode: 'image' | 'pdf'
  lang: UiLang
  imageSrc?: string
  fallbackImageSrc?: string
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

function isBrowserNativeImage(name: string, mime: string, sizeBytes: number): boolean {
  if (sizeBytes > 25 * 1024 * 1024) return false
  const m = (mime || '').toLowerCase()
  if (
    m === 'image/jpeg' ||
    m === 'image/jpg' ||
    m === 'image/png' ||
    m === 'image/webp' ||
    m === 'image/gif' ||
    m === 'image/bmp' ||
    m === 'image/svg+xml'
  ) {
    return true
  }
  return /\.(jpe?g|png|webp|gif|bmp|svg)$/i.test(name)
}

/**
 * High-refresh-rate (165Hz / 240Hz / 360Hz) zero-React-render grab-to-pan & cursor-centered wheel-zoom canvas.
 * - During active drag / wheel: coalesces to <= 1 GPU `translate3d + scale(z/b)` write per VSync frame,
 *   updates zoom badge via direct DOM textContent, and promotes `data-interacting` compositor layer.
 * - 180ms after gesture settles: folds zoom multiplier `b` into exact floating-point layout dimensions
 *   while adjusting outer residual scale to `z/b` in the same layout commit (zero pixel shift), releasing
 *   compositor raster-scale lock so Blink resamples crisp glyphs directly from the calibrated high-res source.
 */
function PanZoomStage({
  mode,
  lang,
  imageSrc,
  fallbackImageSrc,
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
  const zoomBtnRef = useRef<HTMLButtonElement>(null)

  const [boxSize, setBoxSize] = useState({ w: 820, h: 460 })
  const [loadedImgDim, setLoadedImgDim] = useState<{ w: number; h: number } | null>(null)
  const [activeImgSrc, setActiveImgSrc] = useState<string | undefined>(imageSrc)
  const [bakedScale, setBakedScale] = useState(1)
  const [zoomPct, setZoomPct] = useState(100)
  const [smoothStep, setSmoothStep] = useState(false)
  const [visWindow, setVisWindow] = useState<{ start: number; end: number }>({ start: 0, end: 2 })

  useEffect(() => {
    setActiveImgSrc(imageSrc)
    setLoadedImgDim(null)
  }, [imageSrc, transferId])

  const bakedScaleRef = useRef(1)
  bakedScaleRef.current = bakedScale

  const vpRectRef = useRef<{ left: number; top: number; width: number; height: number } | null>(null)
  const lastWheelRectTsRef = useRef(0)

  const tfRef = useRef({ tx: 0, ty: 0, scale: 1, initialTy: 0 })
  const dragSessionRef = useRef<{
    pointerId: number
    lastX: number
    lastY: number
    moved: number
  } | null>(null)
  const rafTransformRef = useRef<number | null>(null)
  const idleTimerRef = useRef<number | null>(null)
  const smoothTimerRef = useRef<number | null>(null)

  const refreshViewportRect = useCallback(() => {
    const vp = viewportRef.current
    if (!vp) return null
    const r = vp.getBoundingClientRect()
    const cached = { left: r.left, top: r.top, width: r.width || 820, height: r.height || 460 }
    vpRectRef.current = cached
    return cached
  }, [])

  // Measure viewport dimensions without per-event forced layout
  useLayoutEffect(() => {
    const vp = viewportRef.current
    if (!vp) return
    const update = () => {
      const w = vp.clientWidth || 820
      const h = vp.clientHeight || 460
      const r = vp.getBoundingClientRect()
      vpRectRef.current = { left: r.left, top: r.top, width: w, height: h }
      setBoxSize(prev => (prev.w === w && prev.h === h ? prev : { w, h }))
    }
    update()
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(update)
    ro.observe(vp)
    return () => ro.disconnect()
  }, [])

  // Compute fitted 1.0x unrounded floating-point page/image geometry (eliminates bake rounding drift)
  const availW = Math.max(160, boxSize.w - 40)
  const availH = Math.max(140, boxSize.h - 44)
  const quarterTurn = Math.abs(rotationDeg % 180) === 90

  let contentTotalW = availW
  let contentTotalH = availH
  let fittedImgW = 0
  let fittedImgH = 0
  let fittedImgSlotW = 0
  let fittedImgSlotH = 0
  let fittedPdfPages: Array<{ w: number; h: number; slotW: number; slotH: number; top1x: number }> = []

  if (mode === 'image') {
    const rawW = loadedImgDim?.w || naturalWidth || 960
    const rawH = loadedImgDim?.h || naturalHeight || 640
    const effW = quarterTurn ? rawH : rawW
    const effH = quarterTurn ? rawW : rawH
    const fit = Math.min(availW / Math.max(1, effW), availH / Math.max(1, effH))
    fittedImgW = Math.max(1, rawW * fit)
    fittedImgH = Math.max(1, rawH * fit)
    fittedImgSlotW = quarterTurn ? fittedImgH : fittedImgW
    fittedImgSlotH = quarterTurn ? fittedImgW : fittedImgH
    contentTotalW = fittedImgSlotW
    contentTotalH = fittedImgSlotH
  } else if (pdfInfo && pdfInfo.pages.length > 0) {
    const p0 = pdfInfo.pages[0]
    const p0EffW = quarterTurn ? p0.height : p0.width
    const p0EffH = quarterTurn ? p0.width : p0.height
    const fit0 = Math.min(availW / Math.max(1, p0EffW), availH / Math.max(1, p0EffH))
    let runningTop = 0
    let maxSlotW = 1
    fittedPdfPages = pdfInfo.pages.map((p, idx) => {
      const w = Math.max(1, p.width * fit0)
      const h = Math.max(1, p.height * fit0)
      const slotW = quarterTurn ? h : w
      const slotH = quarterTurn ? w : h
      const top1x = runningTop
      runningTop += slotH + (idx < pdfInfo.pages.length - 1 ? PAGE_GAP_1X : 0)
      if (slotW > maxSlotW) maxSlotW = slotW
      return { w, h, slotW, slotH, top1x }
    })
    contentTotalW = maxSlotW
    contentTotalH = Math.max(1, runningTop)
  }

  // Native pixel density cap for bakedScale (stops increasing layout size once source pixels are 1:1 exhausted)
  const dpr = typeof window !== 'undefined' ? Math.max(1, window.devicePixelRatio || 1) : 1
  let maxBakeScale = 3.2
  if (mode === 'image') {
    const srcLong = Math.max(loadedImgDim?.w || naturalWidth || 1920, loadedImgDim?.h || naturalHeight || 1080)
    const fitLong = Math.max(1, fittedImgW, fittedImgH)
    maxBakeScale = clamp((srcLong / (fitLong * dpr)) * 1.15, 1.4, 4.0)
  } else if (pdfInfo && fittedPdfPages.length > 0) {
    const srcPhysLong = pdfInfo.target_phys_long_edge || (pdfInfo.page_count <= 2 ? 2880 : 2048)
    const fitLong = Math.max(1, fittedPdfPages[0].w, fittedPdfPages[0].h)
    const cap = pdfInfo.page_count <= 2 ? 3.8 : 2.6
    maxBakeScale = clamp((srcPhysLong / (fitLong * dpr)) * 1.15, 1.4, cap)
  }

  const computeVisibleRange = useCallback(
    (ty: number, scale: number): { start: number; end: number } => {
      const count = fittedPdfPages.length
      if (count <= 3) {
        return { start: 0, end: Math.max(0, count - 1) }
      }
      const halfCanvas = contentTotalH / 2
      const halfVp = boxSize.h * 0.65
      let first = -1
      let last = -1
      for (let i = 0; i < count; i++) {
        const pg = fittedPdfPages[i]
        const uTop = pg.top1x - halfCanvas
        const uBot = uTop + pg.slotH
        const scrTop = ty + scale * uTop
        const scrBot = ty + scale * uBot
        if (scrBot >= -halfVp && scrTop <= halfVp) {
          if (first === -1) first = i
          last = i
        }
      }
      if (first === -1) {
        // Fallback: find page closest to viewport center
        let bestIdx = 0
        let bestDist = Infinity
        for (let i = 0; i < count; i++) {
          const pg = fittedPdfPages[i]
          const uMid = pg.top1x + pg.slotH / 2 - halfCanvas
          const dist = Math.abs(ty + scale * uMid)
          if (dist < bestDist) {
            bestDist = dist
            bestIdx = i
          }
        }
        first = bestIdx
        last = bestIdx
      }
      // Retain visible page(s) plus at most 1 neighbor page within memory budget
      return {
        start: Math.max(0, first - 1),
        end: Math.min(count - 1, Math.min(first + 2, last + 1)),
      }
    },
    [boxSize.h, contentTotalH, fittedPdfPages],
  )

  const latestBakeMetaRef = useRef({ maxBakeScale, computeVisibleRange })
  latestBakeMetaRef.current = { maxBakeScale, computeVisibleRange }

  const applyCanvasTransformImmediate = useCallback(() => {
    const el = canvasRef.current
    const { tx, ty, scale } = tfRef.current
    const b = bakedScaleRef.current
    if (el) {
      el.style.transform = `translate3d(${tx}px, ${ty}px, 0) scale(${scale / b})`
    }
    if (zoomBtnRef.current) {
      zoomBtnRef.current.textContent = `${Math.round(scale * 100)}%`
    }
  }, [])

  const scheduleFrameTransform = useCallback(() => {
    if (canvasRef.current && canvasRef.current.dataset.interacting !== 'true') {
      canvasRef.current.dataset.interacting = 'true'
    }
    if (rafTransformRef.current === null) {
      rafTransformRef.current = window.requestAnimationFrame(() => {
        rafTransformRef.current = null
        applyCanvasTransformImmediate()
      })
    }
  }, [applyCanvasTransformImmediate])

  const scheduleIdleCommit = useCallback(
    (delayMs = IDLE_BAKE_MS) => {
      if (idleTimerRef.current !== null) {
        window.clearTimeout(idleTimerRef.current)
      }
      idleTimerRef.current = window.setTimeout(() => {
        idleTimerRef.current = null
        // Never commit layout changes while pointer is still held down
        if (dragSessionRef.current !== null) {
          scheduleIdleCommit(IDLE_BAKE_MS)
          return
        }
        if (rafTransformRef.current !== null) {
          window.cancelAnimationFrame(rafTransformRef.current)
          rafTransformRef.current = null
          applyCanvasTransformImmediate()
        }
        if (canvasRef.current) {
          delete canvasRef.current.dataset.interacting
        }

        const { ty, scale } = tfRef.current
        const { maxBakeScale: maxB, computeVisibleRange: calcVis } = latestBakeMetaRef.current
        const targetB = clamp(scale, 1, maxB)
        const curB = bakedScaleRef.current
        const nextPct = Math.round(scale * 100)

        setSmoothStep(false)
        setZoomPct(prev => (prev === nextPct ? prev : nextPct))

        if (mode === 'pdf') {
          const nextVis = calcVis(ty, scale)
          setVisWindow(prev =>
            prev.start === nextVis.start && prev.end === nextVis.end ? prev : nextVis,
          )
        }

        // Skip layout re-bake on pure pan or negligible zoom delta (<4%)
        if (Math.abs(targetB - curB) / curB > 0.04) {
          bakedScaleRef.current = targetB
          setBakedScale(targetB)
        }
      }, delayMs)
    },
    [applyCanvasTransformImmediate, mode],
  )

  // Keep DOM transform strictly synchronized whenever bakedScale commits
  useLayoutEffect(() => {
    applyCanvasTransformImmediate()
  }, [bakedScale, applyCanvasTransformImmediate])

  const clampPan = useCallback(
    (tx: number, ty: number, scale: number) => {
      const scaledW = contentTotalW * scale
      const scaledH = contentTotalH * scale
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
      if (idleTimerRef.current !== null) {
        window.clearTimeout(idleTimerRef.current)
        idleTimerRef.current = null
      }
      if (rafTransformRef.current !== null) {
        window.cancelAnimationFrame(rafTransformRef.current)
        rafTransformRef.current = null
      }
      const initTy =
        contentTotalH > availH + 4 ? Math.round((contentTotalH - availH) / 2) : 0
      tfRef.current = { tx: 0, ty: initTy, scale: 1, initialTy: initTy }

      if (animate) {
        if (canvasRef.current) canvasRef.current.dataset.interacting = 'true'
        setSmoothStep(true)
        if (smoothTimerRef.current !== null) window.clearTimeout(smoothTimerRef.current)
        smoothTimerRef.current = window.setTimeout(() => {
          setSmoothStep(false)
          if (canvasRef.current) delete canvasRef.current.dataset.interacting
        }, 145)
        applyCanvasTransformImmediate()
        scheduleIdleCommit(195)
      } else {
        if (canvasRef.current) delete canvasRef.current.dataset.interacting
        setSmoothStep(false)
        bakedScaleRef.current = 1
        setBakedScale(1)
        setZoomPct(100)
        if (mode === 'pdf') {
          const initVis = latestBakeMetaRef.current.computeVisibleRange(initTy, 1)
          setVisWindow(prev =>
            prev.start === initVis.start && prev.end === initVis.end ? prev : initVis,
          )
        }
        applyCanvasTransformImmediate()
      }
    },
    [applyCanvasTransformImmediate, availH, contentTotalH, mode, scheduleIdleCommit],
  )

  // Reset position ONLY when item/document/viewport/rotation changes (NEVER on bakedScale commit!)
  const fitResetKey = `${transferId}|${mode}|${pdfInfo?.page_count ?? 0}|${rotationDeg}|${boxSize.w}x${boxSize.h}`
  const prevFitKeyRef = useRef('')
  useLayoutEffect(() => {
    if (prevFitKeyRef.current === fitResetKey) return
    prevFitKeyRef.current = fitResetKey
    resetToFit(false)
  }, [fitResetKey, resetToFit])

  const zoomAtPoint = useCallback(
    (nextScaleRaw: number, clientX: number, clientY: number, animate = false) => {
      const rect = vpRectRef.current || refreshViewportRect()
      if (!rect) return
      const px = clientX - (rect.left + rect.width / 2)
      const py = clientY - (rect.top + rect.height / 2)
      const oldScale = tfRef.current.scale
      const nextScale = clamp(nextScaleRaw, 0.5, 5.5)
      if (Math.abs(nextScale - oldScale) < 0.0008) return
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

      if (animate) {
        if (canvasRef.current) canvasRef.current.dataset.interacting = 'true'
        setSmoothStep(true)
        if (smoothTimerRef.current !== null) window.clearTimeout(smoothTimerRef.current)
        smoothTimerRef.current = window.setTimeout(() => setSmoothStep(false), 145)
        applyCanvasTransformImmediate()
        scheduleIdleCommit(195)
      } else {
        scheduleFrameTransform()
        scheduleIdleCommit(IDLE_BAKE_MS)
      }
    },
    [applyCanvasTransformImmediate, clampPan, refreshViewportRect, scheduleFrameTransform, scheduleIdleCommit],
  )

  const zoomFromCenter = useCallback(
    (factor: number) => {
      const rect = refreshViewportRect()
      if (!rect) return
      zoomAtPoint(
        tfRef.current.scale * factor,
        rect.left + rect.width / 2,
        rect.top + rect.height / 2,
        true,
      )
    },
    [refreshViewportRect, zoomAtPoint],
  )

  // Non-passive wheel listener with cached viewport rect & rAF coalescing
  useEffect(() => {
    const vp = viewportRef.current
    if (!vp) return
    const onWheel = (e: WheelEvent) => {
      e.preventDefault()
      e.stopPropagation()
      const now = performance.now()
      if (now - lastWheelRectTsRef.current > 250 || !vpRectRef.current) {
        refreshViewportRect()
        lastWheelRectTsRef.current = now
      }
      const delta = e.deltaMode === 1 ? e.deltaY * 24 : e.deltaY
      const factor = Math.exp(-delta * 0.0018)
      zoomAtPoint(tfRef.current.scale * factor, e.clientX, e.clientY, false)
    }
    vp.addEventListener('wheel', onWheel, { passive: false })
    return () => vp.removeEventListener('wheel', onWheel)
  }, [refreshViewportRect, zoomAtPoint])

  useEffect(() => {
    return () => {
      if (rafTransformRef.current !== null) window.cancelAnimationFrame(rafTransformRef.current)
      if (idleTimerRef.current !== null) window.clearTimeout(idleTimerRef.current)
      if (smoothTimerRef.current !== null) window.clearTimeout(smoothTimerRef.current)
    }
  }, [])

  function handlePointerDown(e: React.PointerEvent<HTMLDivElement>) {
    if (e.button !== 0 && e.button !== 1) return
    if ((e.target as HTMLElement).closest('.ql-zoom-pill')) return
    e.preventDefault()
    setSmoothStep(false)
    refreshViewportRect()
    if (canvasRef.current) {
      canvasRef.current.dataset.interacting = 'true'
    }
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
    scheduleFrameTransform()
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
    scheduleIdleCommit(IDLE_BAKE_MS)
  }

  function handleDoubleClick(e: React.MouseEvent<HTMLDivElement>) {
    if ((e.target as HTMLElement).closest('.ql-zoom-pill')) return
    refreshViewportRect()
    if (tfRef.current.scale > 1.06 || Math.hypot(tfRef.current.tx, tfRef.current.ty - tfRef.current.initialTy) > 24) {
      resetToFit(true)
    } else {
      zoomAtPoint(2.2, e.clientX, e.clientY, true)
    }
  }

  const curResidualScale = tfRef.current.scale / bakedScale
  const curTransform = `translate3d(${tfRef.current.tx}px, ${tfRef.current.ty}px, 0) scale(${curResidualScale})`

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
        style={{
          gap: `${PAGE_GAP_1X * bakedScale}px`,
          transform: curTransform,
        }}
      >
        {mode === 'image' && activeImgSrc ? (
          <div
            className="ql-img-slot"
            style={{
              width: `${fittedImgSlotW * bakedScale}px`,
              height: `${fittedImgSlotH * bakedScale}px`,
            }}
          >
            <img
              className="ql-img"
              src={activeImgSrc}
              alt={imageAlt}
              draggable={false}
              decoding="async"
              onLoad={e => {
                const img = e.currentTarget
                if (img.naturalWidth > 0 && img.naturalHeight > 0) {
                  setLoadedImgDim({ w: img.naturalWidth, h: img.naturalHeight })
                }
              }}
              onError={() => {
                if (fallbackImageSrc && activeImgSrc !== fallbackImageSrc) {
                  setActiveImgSrc(fallbackImageSrc)
                } else {
                  onImageError?.()
                }
              }}
              style={{
                width: `${fittedImgW * bakedScale}px`,
                height: `${fittedImgH * bakedScale}px`,
                transform: rotationDeg ? `rotate(${rotationDeg}deg)` : undefined,
              }}
            />
          </div>
        ) : (
          fittedPdfPages.map((pg, idx) => {
            const shouldMountImg = idx >= visWindow.start && idx <= visWindow.end
            return (
              <div
                key={idx}
                className="ql-pdf-page-slot"
                style={{
                  width: `${pg.slotW * bakedScale}px`,
                  height: `${pg.slotH * bakedScale}px`,
                }}
              >
                <div
                  className="ql-pdf-page-sheet"
                  style={{
                    width: `${pg.w * bakedScale}px`,
                    height: `${pg.h * bakedScale}px`,
                    transform: rotationDeg ? `rotate(${rotationDeg}deg)` : undefined,
                  }}
                >
                  {shouldMountImg ? (
                    <img
                      src={pdfPageUrl(baseUrl, transferId, idx)}
                      alt={lang === 'en' ? `Page ${idx + 1}` : `第 ${idx + 1} 页`}
                      draggable={false}
                      decoding="async"
                    />
                  ) : null}
                </div>
              </div>
            )
          })
        )}
      </div>

      <div
        className="ql-zoom-pill"
        onPointerDown={e => e.stopPropagation()}
        onDoubleClick={e => e.stopPropagation()}
      >
        {mode === 'pdf' && pdfInfo && pdfInfo.page_count > 1 && (
          <>
            <span className="ql-zoom-pages">
              {lang === 'en' ? `${pdfInfo.page_count} pages` : `共 ${pdfInfo.page_count} 页`}
            </span>
            <span className="ql-zoom-sep" />
          </>
        )}
        <button
          type="button"
          title={getDict(lang).qlZoomOut}
          aria-label={getDict(lang).qlZoomOut}
          onClick={() => zoomFromCenter(1 / 1.25)}
        >
          −
        </button>
        <button
          ref={zoomBtnRef}
          type="button"
          title={getDict(lang).qlZoomReset}
          aria-label={getDict(lang).qlZoomReset}
          onClick={() => resetToFit(true)}
        >
          {zoomPct}%
        </button>
        <button
          type="button"
          title={getDict(lang).qlZoomIn}
          aria-label={getDict(lang).qlZoomIn}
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
  lang: UiLang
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
  lang,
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
  const t = getDict(lang)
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
        notify(ok ? t.toastCopied : t.toastCopyFailed)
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
      aria-label={`${t.ctxQuickLook}: ${item.name}`}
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
              {KIND_LABELS[lang][item.kind] || KIND_LABELS[lang].other} · {formatBytes(item.size_bytes)}
              {item.image_width && item.image_height ? ` · ${item.image_width}×${item.image_height}` : ''}
            </small>
          </div>

          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            {(item.kind === 'image' || (item.kind === 'pdf' && pdfInfo && !pdfFallbackIframe)) && (
              <>
                <button type="button" className="icon-btn compact" title={t.qlRotateLeft} onClick={() => void rotate(-90)}>
                  <Icon name="rotateCcw" size={14} />
                </button>
                <button type="button" className="icon-btn compact" title={t.qlRotateRight} onClick={() => void rotate(90)}>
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
              {isTextLike ? t.qlCopyText : item.kind === 'image' ? t.qlCopyImage : t.qlCopyGeneric}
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
              {item.archived_at ? t.ctxUnarchive : t.ctxArchive}
            </button>

            {isTauriDesktop() && (
              <>
                <button
                  type="button"
                  className="btn btn-secondary"
                  title={t.ctxReveal}
                  onClick={() => void revealTransferInExplorer(item.id).catch(e => notify(formatError(e)))}
                >
                  <Icon name="folder" size={13} />
                  {t.qlReveal}
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  title={t.ctxOpenDefault}
                  onClick={() => void openTransferDefault(item.id).catch(e => notify(formatError(e)))}
                >
                  <Icon name="external" size={13} />
                  {t.qlOpen}
                </button>
              </>
            )}

            <button type="button" className="icon-btn compact" aria-label={t.qlCloseAria} onClick={onClose}>
              <Icon name="close" size={15} />
            </button>
          </div>
        </header>

        <div className="ql-stage">
          {hasPrev && (
            <button type="button" className="ql-nav-arrow prev" title={t.qlPrevTitle} onClick={onPrev}>
              <Icon name="chevronLeft" size={18} />
            </button>
          )}
          {hasNext && (
            <button type="button" className="ql-nav-arrow next" title={t.qlNextTitle} onClick={onNext}>
              <Icon name="chevronRight" size={18} />
            </button>
          )}

          <div key={item.id} className="ql-media-swap">
            {item.kind === 'image' && !imgFailed ? (
              <PanZoomStage
                mode="image"
                lang={lang}
                imageSrc={
                  isBrowserNativeImage(item.name, item.mime_type, item.size_bytes)
                    ? rawSrc
                    : previewSrc
                }
                fallbackImageSrc={previewSrc}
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
                <span style={{ color: 'var(--ink-secondary)', fontSize: 12.5 }}>{t.qlParsingPdf}</span>
              ) : pdfInfo ? (
                <PanZoomStage
                  mode="pdf"
                  lang={lang}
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
                  <span style={{ color: 'var(--ink-secondary)' }}>{t.qlLoadingText}</span>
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
                          {t.qlOpenLinkInBrowser}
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
                    ? t.qlHeifFallbackHint
                    : `${formatBytes(item.size_bytes)}`}
                </p>
                {isTauriDesktop() && (
                  <div style={{ display: 'flex', gap: 8, marginTop: 14 }}>
                    <button
                      type="button"
                      className="btn btn-primary"
                      onClick={() => void openTransferDefault(item.id).catch(e => notify(formatError(e)))}
                    >
                      <Icon name="external" size={14} />
                      {t.qlOpenDefaultBtn}
                    </button>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>

        <footer className="ql-footer">
          <span>
            {t.qlSourcePrefix}
            {item.direction === 'inbound' ? item.device_name || t.qlDefaultIphone : t.localSendSource} ·{' '}
            {CHANNEL_LABELS[lang][item.channel] || item.channel}
          </span>
          <span>
            {isPanZoomMedia
              ? t.qlPanZoomFooter
              : lang === 'en'
                ? `Space / Esc close · ← → switch · E ${item.archived_at ? 'unarchive' : 'archive'}`
                : `Space / Esc 关闭 · ← → 切换 · E ${item.archived_at ? '移出归档' : '归档'}`}
          </span>
        </footer>
      </div>
    </div>
  )
}
