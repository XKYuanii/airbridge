import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  copyTextCrossContext,
  fetchPdfInfo,
  fetchTransferFullText,
  formatBytes,
  formatError,
  mediaUrl,
  pdfPageUrl,
  previewVersionTag,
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
  transferSnapshot: Pick<TransferItem, 'sha256' | 'created_at'>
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
  transferSnapshot,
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

  useEffect(() => {
    if (
      fallbackImageSrc &&
      activeImgSrc &&
      activeImgSrc !== imageSrc &&
      activeImgSrc !== fallbackImageSrc
    ) {
      setActiveImgSrc(fallbackImageSrc)
    }
  }, [activeImgSrc, fallbackImageSrc, imageSrc])

  const bakedScaleRef = useRef(1)
  bakedScaleRef.current = bakedScale
  const visWindowRef = useRef(visWindow)
  visWindowRef.current = visWindow
  const lastRenderedPctRef = useRef(-1)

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

  // Compute fitted 1.0x unrounded floating-point page/image geometry (memoized so PDF window updates do 0 page-map allocations)
  const availW = Math.max(160, boxSize.w - 40)
  const availH = Math.max(140, boxSize.h - 44)
  const quarterTurn = Math.abs(rotationDeg % 180) === 90

  const {
    contentTotalW,
    contentTotalH,
    fittedImgW,
    fittedImgH,
    fittedImgSlotW,
    fittedImgSlotH,
    fittedPdfPages,
  } = useMemo(() => {
    let totalW = availW
    let totalH = availH
    let imgW = 0
    let imgH = 0
    let imgSlotW = 0
    let imgSlotH = 0
    let pages: Array<{ w: number; h: number; slotW: number; slotH: number; top1x: number }> = []

    if (mode === 'image') {
      const rawW = loadedImgDim?.w || naturalWidth || 960
      const rawH = loadedImgDim?.h || naturalHeight || 640
      const effW = quarterTurn ? rawH : rawW
      const effH = quarterTurn ? rawW : rawH
      const fit = Math.min(availW / Math.max(1, effW), availH / Math.max(1, effH))
      imgW = Math.max(1, rawW * fit)
      imgH = Math.max(1, rawH * fit)
      imgSlotW = quarterTurn ? imgH : imgW
      imgSlotH = quarterTurn ? imgW : imgH
      totalW = imgSlotW
      totalH = imgSlotH
    } else if (pdfInfo && pdfInfo.pages.length > 0) {
      const p0 = pdfInfo.pages[0]
      const p0EffW = quarterTurn ? p0.height : p0.width
      const p0EffH = quarterTurn ? p0.width : p0.height
      const fit0 = Math.min(availW / Math.max(1, p0EffW), availH / Math.max(1, p0EffH))
      let runningTop = 0
      let maxSlotW = 1
      pages = pdfInfo.pages.map((p, idx) => {
        const w = Math.max(1, p.width * fit0)
        const h = Math.max(1, p.height * fit0)
        const slotW = quarterTurn ? h : w
        const slotH = quarterTurn ? w : h
        const top1x = runningTop
        runningTop += slotH + (idx < pdfInfo.pages.length - 1 ? PAGE_GAP_1X : 0)
        if (slotW > maxSlotW) maxSlotW = slotW
        return { w, h, slotW, slotH, top1x }
      })
      totalW = maxSlotW
      totalH = Math.max(1, runningTop)
    }

    return {
      contentTotalW: totalW,
      contentTotalH: totalH,
      fittedImgW: imgW,
      fittedImgH: imgH,
      fittedImgSlotW: imgSlotW,
      fittedImgSlotH: imgSlotH,
      fittedPdfPages: pages,
    }
  }, [availH, availW, loadedImgDim, mode, naturalHeight, naturalWidth, pdfInfo, quarterTurn])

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
      const s = Math.max(0.05, scale)
      const halfCanvas = contentTotalH / 2
      const halfVp = boxSize.h * 0.5
      // Transform true viewport bounds [-halfVp, halfVp] into 1x page coordinates:
      // scr = ty + s * (y - halfCanvas)  ==>  y = (scr - ty) / s + halfCanvas
      const minDocY = (-halfVp - ty) / s + halfCanvas
      const maxDocY = (halfVp - ty) / s + halfCanvas

      // Binary search first page whose bottom (top1x + slotH) >= minDocY
      let lo = 0
      let hi = count - 1
      let first = count
      while (lo <= hi) {
        const mid = (lo + hi) >>> 1
        const pg = fittedPdfPages[mid]
        if (pg.top1x + pg.slotH >= minDocY) {
          first = mid
          hi = mid - 1
        } else {
          lo = mid + 1
        }
      }

      if (first >= count || fittedPdfPages[first].top1x > maxDocY) {
        const centerDocY = -ty / s + halfCanvas
        let cLo = 0
        let cHi = count - 1
        while (cLo < cHi) {
          const mid = (cLo + cHi) >>> 1
          if (fittedPdfPages[mid].top1x + fittedPdfPages[mid].slotH < centerDocY) {
            cLo = mid + 1
          } else {
            cHi = mid
          }
        }
        first = cLo
      }

      let lLo = first
      let lHi = count - 1
      let last = first
      while (lLo <= lHi) {
        const mid = (lLo + lHi) >>> 1
        if (fittedPdfPages[mid].top1x <= maxDocY) {
          last = mid
          lLo = mid + 1
        } else {
          lHi = mid - 1
        }
      }

      return {
        start: Math.max(0, first - 1),
        end: Math.min(count - 1, Math.max(first + 1, last + 1)),
      }
    },
    [boxSize.h, contentTotalH, fittedPdfPages],
  )

  const pageCount = fittedPdfPages.length
  const latestBakeMetaRef = useRef({ maxBakeScale, computeVisibleRange, pageCount })
  latestBakeMetaRef.current = { maxBakeScale, computeVisibleRange, pageCount }

  const applyCanvasTransformImmediate = useCallback(() => {
    const el = canvasRef.current
    const { tx, ty, scale } = tfRef.current
    const b = bakedScaleRef.current
    if (el) {
      el.style.transform = `translate3d(${tx}px, ${ty}px, 0) scale(${scale / b})`
    }
    if (zoomBtnRef.current) {
      const pct = Math.round(scale * 100)
      if (pct !== lastRenderedPctRef.current) {
        lastRenderedPctRef.current = pct
        zoomBtnRef.current.textContent = `${pct}%`
      }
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
        if (mode === 'pdf' && latestBakeMetaRef.current.pageCount > 3) {
          const { ty, scale } = tfRef.current
          const nextVis = latestBakeMetaRef.current.computeVisibleRange(ty, scale)
          const curVis = visWindowRef.current
          if (nextVis.start !== curVis.start || nextVis.end !== curVis.end) {
            visWindowRef.current = nextVis
            setVisWindow(nextVis)
          }
        }
      })
    }
  }, [applyCanvasTransformImmediate, mode])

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

  // Reset position ONLY when item/snapshot/document/viewport/rotation changes (NEVER on bakedScale commit!)
  const fitResetKey = `${transferId}|${transferSnapshot.sha256}|${transferSnapshot.created_at}|${mode}|${pdfInfo?.page_count ?? 0}|${rotationDeg}|${boxSize.w}x${boxSize.h}`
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
        ) : (() => {
          const totalPages = fittedPdfPages.length
          if (totalPages === 0) return null
          const slotStart = totalPages > 6 ? Math.max(0, visWindow.start - 1) : 0
          const slotEnd = totalPages > 6 ? Math.min(totalPages - 1, visWindow.end + 1) : totalPages - 1
          const topSpacerH =
            slotStart > 0
              ? Math.max(0, (fittedPdfPages[slotStart].top1x - PAGE_GAP_1X) * bakedScale)
              : 0
          const endPg = fittedPdfPages[slotEnd]
          const bottomSpacerH =
            slotEnd < totalPages - 1
              ? Math.max(0, (contentTotalH - (endPg.top1x + endPg.slotH) - PAGE_GAP_1X) * bakedScale)
              : 0
          return (
            <>
              {slotStart > 0 && (
                <div
                  aria-hidden="true"
                  style={{ width: `${contentTotalW * bakedScale}px`, height: `${topSpacerH}px`, flexShrink: 0 }}
                />
              )}
              {fittedPdfPages.slice(slotStart, slotEnd + 1).map((pg, relIdx) => {
                const idx = slotStart + relIdx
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
                          src={pdfPageUrl(baseUrl, transferId, idx, transferSnapshot)}
                          alt={lang === 'en' ? `Page ${idx + 1}` : `第 ${idx + 1} 页`}
                          draggable={false}
                          decoding="async"
                        />
                      ) : null}
                    </div>
                  </div>
                )
              })}
              {slotEnd < totalPages - 1 && (
                <div
                  aria-hidden="true"
                  style={{ width: `${contentTotalW * bakedScale}px`, height: `${bottomSpacerH}px`, flexShrink: 0 }}
                />
              )}
            </>
          )
        })()}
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
  openSeq: number
  lang: UiLang
  stage: PresenceStage
  baseUrl: string
  hasPrev: boolean
  hasNext: boolean
  isSessionActive: (
    openSeq: number,
    snap: Pick<TransferItem, 'id' | 'sha256' | 'created_at'>,
  ) => boolean
  ensureSessionValid: (
    openSeq: number,
    snap: Pick<TransferItem, 'id' | 'sha256' | 'created_at'>,
  ) => Promise<boolean>
  onPrev: () => void
  onNext: () => void
  onClose: (
    expected?: Pick<TransferItem, 'id' | 'sha256' | 'created_at'> | { openSeq: number },
  ) => void
  onRotate: (item: TransferItem, delta: number) => Promise<void>
  onToggleArchive: (item: TransferItem) => Promise<boolean>
  notify: (msg: string) => void
}

export function QuickLook({
  item,
  openSeq,
  lang,
  stage,
  baseUrl,
  hasPrev,
  hasNext,
  isSessionActive,
  ensureSessionValid,
  onPrev,
  onNext,
  onClose,
  onRotate,
  onToggleArchive,
  notify,
}: QuickLookProps) {
  const t = getDict(lang)
  const currentMediaKey = `${item.id}:${previewVersionTag(item)}`
  const currentSnapKey = `${item.id}:${item.sha256}:${item.created_at}`
  const [failedMediaKey, setFailedMediaKey] = useState<string | null>(null)
  const imgFailed = failedMediaKey === currentMediaKey
  const [remoteTextEntry, setRemoteTextEntry] = useState<{ snapKey: string; text: string } | null>(null)
  const [loadingText, setLoadingText] = useState(false)
  const [pdfInfo, setPdfInfo] = useState<PdfDocInfo | null>(null)
  const [pdfLoading, setPdfLoading] = useState(false)
  const [pdfFallbackIframe, setPdfFallbackIframe] = useState(false)

  const windowRef = useRef<HTMLDivElement>(null)
  const prevFocusRef = useRef<HTMLElement | null>(null)
  const mountedRef = useRef(true)
  const currentItemIdRef = useRef(item.id)
  currentItemIdRef.current = item.id
  const currentSnapKeyRef = useRef(currentSnapKey)
  currentSnapKeyRef.current = currentSnapKey
  const currentOpenSeqRef = useRef(openSeq)
  currentOpenSeqRef.current = openSeq

  const isTextLike = item.kind === 'text' || item.kind === 'code'
  const isPanZoomMedia =
    (item.kind === 'image' && !imgFailed) || (item.kind === 'pdf' && !pdfFallbackIframe)

  // Focus modal on mount and restore focus to current item (or previous element) on unmount
  useEffect(() => {
    mountedRef.current = true
    prevFocusRef.current = document.activeElement as HTMLElement | null
    windowRef.current?.focus({ preventScroll: true })
    return () => {
      mountedRef.current = false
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
    if (!isTextLike || item.text_content !== null) {
      setLoadingText(false)
      return
    }
    const targetSnapKey = `${item.id}:${item.sha256}:${item.created_at}`
    if (remoteTextEntry?.snapKey === targetSnapKey) {
      setLoadingText(false)
      return
    }
    let cancelled = false
    setLoadingText(true)
    void fetchTransferFullText(item.id, { sha256: item.sha256, created_at: item.created_at })
      .then(txt => {
        if (!cancelled) setRemoteTextEntry({ snapKey: targetSnapKey, text: txt })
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
  }, [isTextLike, item.created_at, item.id, item.sha256, item.text_content, remoteTextEntry?.snapKey])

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
    void fetchPdfInfo(item.id, { sha256: item.sha256, created_at: item.created_at })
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
  }, [item.created_at, item.id, item.kind, item.sha256])

  async function rotate(delta: number) {
    const snap = {
      id: item.id,
      sha256: item.sha256,
      created_at: item.created_at,
    }
    const snapKey = `${snap.id}:${snap.sha256}:${snap.created_at}`
    const startOpenSeq = openSeq
    try {
      await onRotate(item, delta)
    } catch (e) {
      if (
        mountedRef.current &&
        currentOpenSeqRef.current === startOpenSeq &&
        currentSnapKeyRef.current === snapKey &&
        isSessionActive(startOpenSeq, snap)
      ) {
        notify(formatError(e))
      }
    }
  }

  const exactFullText =
    item.text_content ??
    (remoteTextEntry?.snapKey === currentSnapKey ? remoteTextEntry.text : null)

  async function handleCopy() {
    const snap = {
      id: item.id,
      sha256: item.sha256,
      created_at: item.created_at,
    }
    const expectedSnapKey = `${snap.id}:${snap.sha256}:${snap.created_at}`
    const startOpenSeq = openSeq
    const isSameMountedSnap = () =>
      mountedRef.current &&
      currentOpenSeqRef.current === startOpenSeq &&
      currentSnapKeyRef.current === expectedSnapKey &&
      isSessionActive(startOpenSeq, snap)
    try {
      if (!(await ensureSessionValid(startOpenSeq, snap)) || !isSameMountedSnap()) return
      if (isTauriDesktop()) {
        const mode = isTextLike ? 'text' : 'auto'
        const msg = await copyTransferToClipboard(snap.id, mode, {
          sha256: snap.sha256,
          created_at: snap.created_at,
        })
        if (isSameMountedSnap()) notify(msg)
      } else if (isTextLike) {
        let textToCopy = exactFullText
        if (textToCopy === null) {
          const fetched = await fetchTransferFullText(snap.id, {
            sha256: snap.sha256,
            created_at: snap.created_at,
          })
          if (!(await ensureSessionValid(startOpenSeq, snap)) || !isSameMountedSnap()) return
          setRemoteTextEntry({ snapKey: expectedSnapKey, text: fetched })
          textToCopy = fetched
        }
        if (!isSameMountedSnap()) return
        const ok = await copyTextCrossContext(textToCopy, isSameMountedSnap)
        if (!(await ensureSessionValid(startOpenSeq, snap)) || !isSameMountedSnap()) return
        notify(ok ? t.toastCopied : t.toastCopyFailed)
      }
    } catch (e) {
      if (isSameMountedSnap()) notify(formatError(e))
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
      const startOpenSeq = openSeq
      const snap = { id: item.id, sha256: item.sha256, created_at: item.created_at }
      const archiveSnapKey = `${snap.id}:${snap.sha256}:${snap.created_at}`
      void onToggleArchive(item).then(ok => {
        if (
          ok &&
          mountedRef.current &&
          currentOpenSeqRef.current === startOpenSeq &&
          currentSnapKeyRef.current === archiveSnapKey &&
          isSessionActive(startOpenSeq, snap)
        ) {
          onClose({ openSeq: startOpenSeq })
        }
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

  const mediaReady = Boolean(baseUrl) || !isTauriDesktop()
  const rawSrc = mediaReady ? mediaUrl(baseUrl, item.id, 'raw', false, undefined, item) : ''
  const previewSrc = mediaReady
    ? mediaUrl(baseUrl, item.id, 'preview', false, previewVersionTag(item), item)
    : ''
  const isHeifImage =
    /\.(heic|heif|avif)$/i.test(item.name) || /image\/(hei|avif)/i.test(item.mime_type || '')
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
        onMouseDown={() => onClose()}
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
                const startOpenSeq = openSeq
                const snap = { id: item.id, sha256: item.sha256, created_at: item.created_at }
                const archiveSnapKey = `${snap.id}:${snap.sha256}:${snap.created_at}`
                void onToggleArchive(item).then(ok => {
                  if (
                    ok &&
                    mountedRef.current &&
                    currentOpenSeqRef.current === startOpenSeq &&
                    currentSnapKeyRef.current === archiveSnapKey &&
                    isSessionActive(startOpenSeq, snap)
                  ) {
                    onClose({ openSeq: startOpenSeq })
                  }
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
                  onClick={() =>
                    void revealTransferInExplorer(item.id, {
                      sha256: item.sha256,
                      created_at: item.created_at,
                    }).catch(e => notify(formatError(e)))
                  }
                >
                  <Icon name="folder" size={13} />
                  {t.qlReveal}
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  title={t.ctxOpenDefault}
                  onClick={() =>
                    void openTransferDefault(item.id, {
                      sha256: item.sha256,
                      created_at: item.created_at,
                    }).catch(e => notify(formatError(e)))
                  }
                >
                  <Icon name="external" size={13} />
                  {t.qlOpen}
                </button>
              </>
            )}

            <button type="button" className="icon-btn compact" aria-label={t.qlCloseAria} onClick={() => onClose()}>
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

          <div key={currentSnapKey} className="ql-media-swap">
            {!mediaReady && (item.kind === 'image' || item.kind === 'video' || item.kind === 'audio' || item.kind === 'pdf') ? (
              <span style={{ color: 'var(--ink-secondary)', fontSize: 12.5 }}>
                {lang === 'en' ? 'Loading preview…' : '正在加载预览…'}
              </span>
            ) : item.kind === 'image' && !imgFailed ? (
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
                transferSnapshot={{ sha256: item.sha256, created_at: item.created_at }}
                onImageError={() => setFailedMediaKey(currentMediaKey)}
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
                  transferSnapshot={{ sha256: item.sha256, created_at: item.created_at }}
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
                    ? isHeifImage
                      ? t.qlHeifFallbackHint
                      : lang === 'en'
                        ? 'Preview failed to load. You can open the original file in your default viewer.'
                        : '图片预览加载失败，可在默认看图应用中打开。'
                    : `${formatBytes(item.size_bytes)}`}
                </p>
                {isTauriDesktop() && (
                  <div style={{ display: 'flex', gap: 8, marginTop: 14 }}>
                    <button
                      type="button"
                      className="btn btn-primary"
                      onClick={() =>
                        void openTransferDefault(item.id, {
                          sha256: item.sha256,
                          created_at: item.created_at,
                        }).catch(e => notify(formatError(e)))
                      }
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
