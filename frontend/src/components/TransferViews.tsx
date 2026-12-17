import React, { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  formatBytes,
  formatRelativeTime,
  mediaUrl,
  previewVersionTag,
  type TransferItem,
} from '../api'
import { isTauriDesktop, startNativeFileDrag } from '../desktop'
import { CHANNEL_LABELS, deleteLabel, getDict, hasLocalInbound, type UiLang } from '../i18n'
import { Icon, kindIconName, type IconName } from '../icons'
import { useAnimatedPresence } from '../motion'

export const DEFAULT_LIST_PITCH = 48
export const DEFAULT_GRID_PITCH = 175

const COLGROUP_4 = (
  <colgroup>
    <col />
    <col style={{ width: 82 }} />
    <col style={{ width: 76 }} />
    <col style={{ width: 96 }} />
  </colgroup>
)

const COLGROUP_5 = (
  <colgroup>
    <col style={{ width: 34 }} />
    <col />
    <col style={{ width: 82 }} />
    <col style={{ width: 76 }} />
    <col style={{ width: 96 }} />
  </colgroup>
)

function formatSourceSubline(item: TransferItem, lang: UiLang): string {
  const t = getDict(lang)
  const ch = CHANNEL_LABELS[lang][item.channel] || item.channel
  if (item.direction === 'outbound') {
    return item.channel === 'desktop' ? t.localSendSource : `${t.localPrefix} · ${ch}`
  }
  const rawDev = (item.device_name || '').trim()
  if (!rawDev) {
    return item.channel === 'desktop' ? t.localSendSource : ch
  }
  return rawDev === ch ? rawDev : `${rawDev} · ${ch}`
}

interface CachedItemMeta {
  sizeLabel: string
  sourceSubline: string
  snippet120: string
  isPendingOut: boolean
  statusLabel: string
  subMetaAll: string
  iconName: IconName
}

// Language-isolated O(1) WeakMaps: switching language never mixes cached strings and never iterates 4,096 items!
const itemMetaCacheZh = new WeakMap<TransferItem, CachedItemMeta>()
const itemMetaCacheEn = new WeakMap<TransferItem, CachedItemMeta>()

function getItemMeta(item: TransferItem, lang: UiLang): CachedItemMeta {
  const cache = lang === 'en' ? itemMetaCacheEn : itemMetaCacheZh
  let meta = cache.get(item)
  if (!meta) {
    const t = getDict(lang)
    const sizeLabel = formatBytes(item.size_bytes)
    const isPendingOut = item.direction === 'outbound' && !item.acknowledged_at
    const statusLabel =
      item.direction === 'inbound'
        ? t.statusInbound
        : item.acknowledged_at
          ? t.statusReceived
          : t.statusPendingOut
    const dirShort =
      item.direction === 'inbound'
        ? t.dirShortIn
        : item.acknowledged_at
          ? t.dirShortAck
          : t.dirShortOut
    meta = {
      sizeLabel,
      sourceSubline: formatSourceSubline(item, lang),
      snippet120: (item.text_content ?? item.text_preview ?? '').slice(0, 120),
      isPendingOut,
      statusLabel,
      subMetaAll: `${sizeLabel} · ${dirShort}`,
      iconName: kindIconName(item.kind),
    }
    cache.set(item, meta)
  }
  return meta
}

interface ItemRowHandlers {
  onPointerDown: (e: React.PointerEvent<HTMLElement>, item: TransferItem) => void
  onDoubleClick: (item: TransferItem) => void
  onContextMenu: (e: React.MouseEvent, item: TransferItem) => void
  onItemFocus: (id: string) => void
  onItemBlur: (e: React.FocusEvent<HTMLElement>, id: string) => void
  onCheckToggle: (e: React.MouseEvent, id: string) => void
  onCopy: (item: TransferItem) => void
  onQuickLook: (item: TransferItem) => void
}

interface GridTileCardProps {
  item: TransferItem
  lang: UiLang
  selected: boolean
  isTabStop: boolean
  kbdFocused: boolean
  multiActive: boolean
  showDirInSub: boolean
  baseUrl: string
  handlers: ItemRowHandlers
}

const GridTileCard = memo(function GridTileCard({
  item,
  lang,
  selected,
  isTabStop,
  kbdFocused,
  multiActive,
  showDirInSub,
  baseUrl,
  handlers,
}: GridTileCardProps) {
  const t = getDict(lang)
  const [hoveredItemId, setHoveredItemId] = useState<string | null>(null)
  const hovered = hoveredItemId === item.id
  const meta = getItemMeta(item, lang)
  const actionVisible = !multiActive && (hovered || kbdFocused)
  const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)
  const subMetaLabel = showDirInSub ? meta.subMetaAll : meta.sizeLabel

  return (
    <div
      data-transfer-id={item.id}
      role="option"
      tabIndex={isTabStop ? 0 : -1}
      aria-selected={selected}
      className={`tile-card${selected ? ' selected' : ''}`}
      onPointerEnter={() => setHoveredItemId(item.id)}
      onPointerLeave={() => setHoveredItemId(curr => (curr === item.id ? null : curr))}
      onFocus={() => handlers.onItemFocus(item.id)}
      onBlur={e => handlers.onItemBlur(e, item.id)}
      onPointerDown={e => handlers.onPointerDown(e, item)}
      onDoubleClick={() => handlers.onDoubleClick(item)}
      onContextMenu={e => handlers.onContextMenu(e, item)}
    >
      <div className="tile-thumb">
        {multiActive && (
          <button
            type="button"
            tabIndex={-1}
            className={`select-check${selected ? ' checked' : ''}`}
            aria-label={`${selected ? t.dockDeselectAll : t.selectBtn} ${item.name}`}
            onClick={e => handlers.onCheckToggle(e, item.id)}
          >
            <Icon name="check" size={11} />
          </button>
        )}

        {showImg ? (
          <img
            src={mediaUrl(baseUrl, item.id, 'thumb', false, previewVersionTag(item), item)}
            alt={item.name}
            loading="lazy"
            decoding="async"
            style={item.rotation_deg ? { transform: `rotate(${item.rotation_deg}deg)` } : undefined}
          />
        ) : (item.kind === 'text' || item.kind === 'code') && meta.snippet120 ? (
          <div
            className={`tile-text-snippet${multiActive || meta.isPendingOut || item.pinned ? ' has-top-badge' : ''}`}
          >
            {meta.snippet120}
          </div>
        ) : (
          <div className="tile-kind-icon">
            <Icon name={meta.iconName} size={22} />
          </div>
        )}

        {(meta.isPendingOut || item.pinned) && (
          <div className="tile-badges">
            {meta.isPendingOut && <span className="dir-tag outbound">{t.badgePending}</span>}
            {item.pinned && <span className="dir-tag">{t.badgePinned}</span>}
          </div>
        )}

        {actionVisible && (
          <div className="tile-hover-actions">
            <button
              type="button"
              className="tile-action-btn"
              title={`${t.qlCopyGeneric} (Ctrl+C)`}
              aria-label={`${t.qlCopyGeneric} ${item.name}`}
              onClick={e => {
                e.stopPropagation()
                handlers.onCopy(item)
              }}
            >
              <Icon name="copy" size={13} />
            </button>
            <button
              type="button"
              className="tile-action-btn"
              title={`${t.ctxQuickLook} (Space)`}
              aria-label={`${t.ctxQuickLook} ${item.name}`}
              onClick={e => {
                e.stopPropagation()
                handlers.onQuickLook(item)
              }}
            >
              <Icon name="eye" size={13} />
            </button>
          </div>
        )}
      </div>

      <div className="tile-meta">
        <div className="tile-name" title={item.name}>
          {item.name}
        </div>
        <div className="tile-sub">
          <span>{subMetaLabel}</span>
          <span>{formatRelativeTime(item.created_at, lang)}</span>
        </div>
      </div>
    </div>
  )
})

interface ListRowItemProps {
  item: TransferItem
  lang: UiLang
  selected: boolean
  isTabStop: boolean
  isLastRow: boolean
  id?: string
  offsetY?: number
  ariaRowIndex?: number
  kbdFocused: boolean
  multiActive: boolean
  showListCheckColumn: boolean
  baseUrl: string
  handlers: ItemRowHandlers
}

const ListRowItem = memo(function ListRowItem({
  item,
  lang,
  selected,
  isTabStop,
  isLastRow,
  id,
  offsetY,
  ariaRowIndex,
  kbdFocused,
  multiActive,
  showListCheckColumn,
  baseUrl,
  handlers,
}: ListRowItemProps) {
  const t = getDict(lang)
  const [hoveredItemId, setHoveredItemId] = useState<string | null>(null)
  const hovered = hoveredItemId === item.id
  const meta = getItemMeta(item, lang)
  const actionVisible = !multiActive && (hovered || kbdFocused)
  const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)

  return (
    <tr
      id={id}
      data-transfer-id={item.id}
      tabIndex={isTabStop ? 0 : -1}
      aria-selected={selected}
      aria-rowindex={ariaRowIndex}
      className={`finder-row${selected ? ' selected' : ''}${isLastRow ? ' last-row' : ''}`}
      style={offsetY !== undefined ? { transform: `translate3d(0, ${offsetY}px, 0)` } : undefined}
      onPointerEnter={() => setHoveredItemId(item.id)}
      onPointerLeave={() => setHoveredItemId(curr => (curr === item.id ? null : curr))}
      onFocus={() => handlers.onItemFocus(item.id)}
      onBlur={e => handlers.onItemBlur(e, item.id)}
      onPointerDown={e => handlers.onPointerDown(e, item)}
      onDoubleClick={() => handlers.onDoubleClick(item)}
      onContextMenu={e => handlers.onContextMenu(e, item)}
    >
      {showListCheckColumn && (
        <td>
          <button
            type="button"
            tabIndex={-1}
            className={`row-check-btn${selected ? ' checked' : ''}`}
            aria-label={`${selected ? t.dockDeselectAll : t.selectBtn} ${item.name}`}
            onClick={e => handlers.onCheckToggle(e, item.id)}
          >
            <Icon name="check" size={11} />
          </button>
        </td>
      )}
      <td className="row-main-td">
        <div className="row-name-cell">
          <div className="row-mini-thumb">
            {showImg ? (
              <img
                src={mediaUrl(baseUrl, item.id, 'thumb', false, previewVersionTag(item), item)}
                alt=""
                width={30}
                height={30}
                loading="lazy"
                decoding="async"
              />
            ) : (
              <Icon name={meta.iconName} size={15} />
            )}
          </div>
          <div className="row-name-stack">
            <div className="row-title" title={item.name}>
              {item.pinned ? '📌 ' : ''}
              {item.name}
            </div>
            <small className="row-subtitle">{meta.sourceSubline}</small>
          </div>
        </div>
      </td>
      <td>
        <span className={`row-status-text${meta.isPendingOut ? ' pending-out' : ''}`}>
          {meta.statusLabel}
        </span>
      </td>
      <td className="row-muted-cell">{meta.sizeLabel}</td>
      <td className="row-tail-cell">
        {actionVisible ? (
          <div className="row-actions">
            <button
              type="button"
              className="icon-btn compact"
              title={`${t.qlCopyGeneric} (Ctrl+C)`}
              aria-label={`${t.qlCopyGeneric} ${item.name}`}
              onClick={e => {
                e.stopPropagation()
                handlers.onCopy(item)
              }}
            >
              <Icon name="copy" size={13} />
            </button>
            <button
              type="button"
              className="icon-btn compact"
              title={`${t.ctxQuickLook} (Space)`}
              aria-label={`${t.ctxQuickLook} ${item.name}`}
              onClick={e => {
                e.stopPropagation()
                handlers.onQuickLook(item)
              }}
            >
              <Icon name="eye" size={14} />
            </button>
          </div>
        ) : (
          <span className="row-time-label">{formatRelativeTime(item.created_at, lang)}</span>
        )}
      </td>
    </tr>
  )
})

interface TransferViewsProps {
  items: TransferItem[]
  lang: UiLang
  viewMode: 'grid' | 'list'
  navScope?: 'all' | 'inbound' | 'outbound' | 'archived'
  selectedIds: Set<string>
  primarySelectedId?: string | null
  selectionMode: boolean
  isArchiveView: boolean
  baseUrl: string
  scrollContainerRef?: React.RefObject<HTMLDivElement | null>
  gridRef?: React.RefObject<HTMLDivElement | null>
  onGridColumnsChange?: (cols: number) => void
  onPitchMeasured?: (listPitch: number, gridPitch: number) => void
  onContextOpenChange?: (open: boolean) => void
  hasMore?: boolean
  loadingMore?: boolean
  onLoadMore?: () => void
  onSelectClick: (id: string, opts: { toggle: boolean; range: boolean }) => void
  onSelectAll: () => void
  onQuickLook: (item: TransferItem) => void
  onCopy: (item: TransferItem) => void
  onReveal: (item: TransferItem) => void
  onOpenDefault: (item: TransferItem) => void
  onTogglePin: (item: TransferItem) => void
  onToggleArchive: (item: TransferItem) => void
  onDelete: (item: TransferItem, recycleInbound?: boolean) => void
  onBatchArchive: (archive: boolean) => void
  batchHasLocal: boolean
  onBatchDelete: (recycleInbound?: boolean) => void
}

export const TransferViews = memo(function TransferViews({
  items,
  lang,
  viewMode,
  navScope = 'all',
  selectedIds,
  primarySelectedId,
  selectionMode,
  isArchiveView,
  baseUrl,
  scrollContainerRef,
  gridRef,
  onGridColumnsChange,
  onPitchMeasured,
  onContextOpenChange,
  hasMore = false,
  loadingMore = false,
  onLoadMore,
  onSelectClick,
  onSelectAll,
  onQuickLook,
  onCopy,
  onReveal,
  onOpenDefault,
  onTogglePin,
  onToggleArchive,
  onDelete,
  onBatchArchive,
  batchHasLocal,
  onBatchDelete,
}: TransferViewsProps) {
  const t = getDict(lang)
  const [ctxOpen, setCtxOpen] = useState(false)
  const [ctxData, setCtxData] = useState<{ x: number; y: number; item: TransferItem } | null>(null)
  const [ctxPos, setCtxPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 })
  const [kbdFocusedId, setKbdFocusedId] = useState<string | null>(null)
  const [gridCols, setGridCols] = useState(4)
  const [listPitch, setListPitch] = useState(DEFAULT_LIST_PITCH)
  const [gridPitch, setGridPitch] = useState(DEFAULT_GRID_PITCH)
  const [viewport, setViewport] = useState({ scrollTop: 0, height: 600 })

  const localGridRef = useRef<HTMLDivElement | null>(null)
  const tbodyRef = useRef<HTMLTableSectionElement | null>(null)
  const ctxMenuRef = useRef<HTMLDivElement | null>(null)
  const ctxTriggerIdRef = useRef<string | null>(null)
  const pointerFocusGuardRef = useRef(false)
  const suppressBlurClearRef = useRef(false)
  const parkedOffscreenFocusRef = useRef(false)
  const logicalFocusedIdRef = useRef<string | null>(null)
  const measuredStateRef = useRef({ listDone: false, gridDone: false, lastWidth: 0 })
  const ctxPresence = useAnimatedPresence(ctxOpen, 95)
  const dragRef = useRef<{
    id: string
    sha256: string
    created_at: string
    kind: string
    x: number
    y: number
  } | null>(null)

  const latestPropsRef = useRef({
    selectionMode,
    selectedIds,
    onSelectClick,
    onQuickLook,
    onCopy,
  })
  latestPropsRef.current = {
    selectionMode,
    selectedIds,
    onSelectClick,
    onQuickLook,
    onCopy,
  }

  useEffect(() => {
    onContextOpenChange?.(ctxOpen)
  }, [ctxOpen, onContextOpenChange])

  const setMergedGridRef = useCallback(
    (el: HTMLDivElement | null) => {
      localGridRef.current = el
      if (gridRef && 'current' in gridRef) {
        ;(gridRef as React.MutableRefObject<HTMLDivElement | null>).current = el
      }
    },
    [gridRef],
  )

  // Quantized scroll tracking: commits React state ONLY every 4 list rows (192px) or 1 grid row,
  // eliminating 75% of virtualizer commits during 240Hz/360Hz high-speed scrolling while keeping generous overscan!
  useLayoutEffect(() => {
    const scroller = scrollContainerRef?.current
    if (!scroller) return

    let rafId: number | null = null
    let cachedHeight = scroller.clientHeight || 600
    const stride = viewMode === 'grid' ? Math.max(140, gridPitch * 2) : Math.max(192, listPitch * 6)

    const updateViewport = () => {
      rafId = null
      const nextTop = scroller.scrollTop
      const nextH = cachedHeight
      setViewport(prev => {
        if (prev.height !== nextH) return { scrollTop: nextTop, height: nextH }
        if ((nextTop <= 2) !== (prev.scrollTop <= 2)) return { scrollTop: nextTop, height: nextH }
        const prevBucket = Math.floor(prev.scrollTop / stride)
        const nextBucket = Math.floor(nextTop / stride)
        return prevBucket === nextBucket ? prev : { scrollTop: nextTop, height: nextH }
      })
    }

    updateViewport()
    const onScroll = () => {
      if (rafId === null) {
        rafId = window.requestAnimationFrame(updateViewport)
      }
    }
    scroller.addEventListener('scroll', onScroll, { passive: true })

    let ro: ResizeObserver | null = null
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(entries => {
        const cr = entries[0]?.contentRect
        cachedHeight = (cr && cr.height > 0 ? Math.round(cr.height) : scroller.clientHeight) || 600
        updateViewport()
      })
      ro.observe(scroller)
    }
    return () => {
      scroller.removeEventListener('scroll', onScroll)
      ro?.disconnect()
      if (rafId !== null) window.cancelAnimationFrame(rafId)
    }
  }, [gridPitch, listPitch, scrollContainerRef, viewMode])

  const hasEnoughSampleRows = items.length >= 2

  // Measure row/grid pitch ONLY on viewMode switch or container WIDTH change — NEVER observe `tbody`
  // (which previously caused ResizeObserver -> synchronous getBoundingClientRect reflow on every scroll bucket!)
  useLayoutEffect(() => {
    const scroller = scrollContainerRef?.current
    const measureGeometry = (forceByResize: boolean) => {
      const containerW = scroller?.clientWidth || localGridRef.current?.clientWidth || 0
      const widthChanged = containerW > 0 && containerW !== measuredStateRef.current.lastWidth
      if (widthChanged) {
        measuredStateRef.current.lastWidth = containerW
      }

      let nextList = listPitch
      let nextGrid = gridPitch

      if (
        viewMode === 'list' &&
        tbodyRef.current &&
        (!measuredStateRef.current.listDone || forceByResize || widthChanged)
      ) {
        const rows = tbodyRef.current.querySelectorAll<HTMLElement>('tr.finder-row')
        if (rows.length >= 1) {
          const h = rows[0].getBoundingClientRect().height
          if (h >= 32 && h <= 96) {
            nextList = Math.round(h)
            measuredStateRef.current.listDone = true
          }
        }
      }

      if (
        viewMode === 'grid' &&
        localGridRef.current &&
        (!measuredStateRef.current.gridDone || forceByResize || widthChanged)
      ) {
        const el = localGridRef.current
        const w = el.clientWidth
        if (w > 0) {
          const cols = Math.max(1, Math.floor((w + 10) / (154 + 10)))
          setGridCols(prev => (prev === cols ? prev : cols))
          onGridColumnsChange?.(cols)

          const cards = el.querySelectorAll<HTMLElement>('.tile-card')
          if (cards.length > cols) {
            const diff =
              cards[cols].getBoundingClientRect().top - cards[0].getBoundingClientRect().top
            if (diff >= 120 && diff <= 260) {
              nextGrid = Math.round(diff)
              measuredStateRef.current.gridDone = true
            }
          } else if (cards.length >= 1) {
            const h = cards[0].getBoundingClientRect().height
            if (h >= 110 && h <= 250) {
              nextGrid = Math.round(h + 10)
              measuredStateRef.current.gridDone = true
            }
          }
        }
      }

      if (nextList !== listPitch) setListPitch(nextList)
      if (nextGrid !== gridPitch) setGridPitch(nextGrid)
      onPitchMeasured?.(nextList, nextGrid)
    }

    measureGeometry(false)
    if (!scroller || typeof ResizeObserver === 'undefined') return
    let prevW = scroller.clientWidth
    const ro = new ResizeObserver(() => {
      const w = scroller.clientWidth
      if (w !== prevW) {
        prevW = w
        measureGeometry(true)
      }
    })
    ro.observe(scroller)
    return () => ro.disconnect()
  }, [
    gridPitch,
    hasEnoughSampleRows,
    listPitch,
    onGridColumnsChange,
    onPitchMeasured,
    scrollContainerRef,
    viewMode,
  ])

  // Clamp context menu by its real rendered size AFTER mount & focus first menu item for keyboard navigation
  useLayoutEffect(() => {
    if (!ctxOpen || !ctxData || !ctxPresence.mounted) return
    const menuEl = ctxMenuRef.current
    if (!menuEl) {
      setCtxPos({ left: ctxData.x, top: ctxData.y })
      return
    }
    const rect = menuEl.getBoundingClientRect()
    const left = Math.max(8, Math.min(ctxData.x, window.innerWidth - rect.width - 8))
    const top = Math.max(8, Math.min(ctxData.y, window.innerHeight - rect.height - 8))
    setCtxPos({ left, top })
    const firstBtn = menuEl.querySelector<HTMLButtonElement>('button.ctx-item:not(:disabled)')
    firstBtn?.focus({ preventScroll: true })
  }, [ctxData, ctxOpen, ctxPresence.mounted])

  useEffect(() => {
    if (!ctxOpen) return
    const closeOnPointerOrScroll = () => setCtxOpen(false)
    window.addEventListener('mousedown', closeOnPointerOrScroll)
    window.addEventListener('scroll', closeOnPointerOrScroll, true)
    return () => {
      window.removeEventListener('mousedown', closeOnPointerOrScroll)
      window.removeEventListener('scroll', closeOnPointerOrScroll, true)
    }
  }, [ctxOpen])

  const rowHandlers = useMemo<ItemRowHandlers>(
    () => ({
      onPointerDown: (e, item) => {
        if (e.button !== 0) return
        if ((e.target as HTMLElement).closest('button')) return

        const { selectionMode: selMode, onSelectClick: selectFn } = latestPropsRef.current
        const toggle = selMode || e.ctrlKey || e.metaKey
        const range = e.shiftKey
        selectFn(item.id, { toggle, range })

        pointerFocusGuardRef.current = true
        logicalFocusedIdRef.current = item.id
        setKbdFocusedId(prev => (prev === null ? null : null))
        e.currentTarget.focus({ preventScroll: true })
        pointerFocusGuardRef.current = false

        if (!selMode && !toggle && !range && isTauriDesktop()) {
          dragRef.current = {
            id: item.id,
            sha256: item.sha256,
            created_at: item.created_at,
            kind: item.kind,
            x: e.clientX,
            y: e.clientY,
          }
          const onWinMove = (ev: PointerEvent) => {
            if ((ev.buttons & 1) === 0 || !dragRef.current) {
              cleanupDrag()
              return
            }
            if (Math.hypot(ev.clientX - dragRef.current.x, ev.clientY - dragRef.current.y) >= 6) {
              const targetId = dragRef.current.id
              const targetSnap = {
                sha256: dragRef.current.sha256,
                created_at: dragRef.current.created_at,
              }
              cleanupDrag()
              void startNativeFileDrag(targetId, targetSnap)
            }
          }
          const cleanupDrag = () => {
            dragRef.current = null
            window.removeEventListener('pointermove', onWinMove)
            window.removeEventListener('pointerup', cleanupDrag)
            window.removeEventListener('pointercancel', cleanupDrag)
          }
          window.addEventListener('pointermove', onWinMove, { passive: true })
          window.addEventListener('pointerup', cleanupDrag, { once: true })
          window.addEventListener('pointercancel', cleanupDrag, { once: true })
        }
      },
      onDoubleClick: item => {
        if (!latestPropsRef.current.selectionMode) {
          latestPropsRef.current.onQuickLook(item)
        }
      },
      onContextMenu: (e, item) => {
        e.preventDefault()
        const { selectedIds: selSet, onSelectClick: selectFn } = latestPropsRef.current
        if (!selSet.has(item.id)) {
          selectFn(item.id, { toggle: false, range: false })
        }
        ctxTriggerIdRef.current = item.id
        setCtxPos({ left: e.clientX, top: e.clientY })
        setCtxData({ x: e.clientX, y: e.clientY, item })
        setCtxOpen(true)
      },
      onItemFocus: id => {
        logicalFocusedIdRef.current = id
        parkedOffscreenFocusRef.current = false
        if (!pointerFocusGuardRef.current) {
          setKbdFocusedId(id)
        }
      },
      onItemBlur: (e, id) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          setKbdFocusedId(curr => (curr === id ? null : curr))
          if (!suppressBlurClearRef.current) {
            const rel = e.relatedTarget as HTMLElement | null
            if (!rel || !rel.closest('[data-transfer-id]')) {
              // Moving focus to context menu, load-more button, outside views, or body clears row-focus ownership
              // so slot pooling NEVER steals focus back from menus or buttons!
              parkedOffscreenFocusRef.current = false
              if (!rel?.closest('.ctx-menu')) {
                logicalFocusedIdRef.current = null
              }
            }
          }
        }
      },
      onCheckToggle: (e, id) => {
        e.stopPropagation()
        latestPropsRef.current.onSelectClick(id, { toggle: true, range: e.shiftKey })
      },
      onCopy: item => {
        latestPropsRef.current.onCopy(item)
      },
      onQuickLook: item => {
        latestPropsRef.current.onQuickLook(item)
      },
    }),
    [],
  )

  function closeContextAndRestoreFocus() {
    setCtxOpen(false)
    const tid = ctxTriggerIdRef.current
    if (tid) {
      window.requestAnimationFrame(() => {
        document
          .querySelector<HTMLElement>(`[data-transfer-id="${CSS.escape(tid)}"]`)
          ?.focus({ preventScroll: true })
      })
    }
  }

  function handleContextKeyDown(e: React.KeyboardEvent<HTMLDivElement>) {
    e.stopPropagation()
    if (e.key === 'Escape') {
      e.preventDefault()
      closeContextAndRestoreFocus()
      return
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault()
      const menuEl = ctxMenuRef.current
      if (!menuEl) return
      const btns = Array.from(
        menuEl.querySelectorAll<HTMLButtonElement>('button.ctx-item:not(:disabled)'),
      )
      if (!btns.length) return
      const idx = btns.indexOf(document.activeElement as HTMLButtonElement)
      const next =
        e.key === 'ArrowDown'
          ? (idx + 1) % btns.length
          : (idx - 1 + btns.length) % btns.length
      btns[next]?.focus({ preventScroll: true })
    }
  }

  // O(1) fast-path when selectedIds is empty (99% of normal browsing/scrolling!)
  const visibleSelectedCount = useMemo(() => {
    if (selectedIds.size === 0) return 0
    return items.reduce((acc, i) => acc + (selectedIds.has(i.id) ? 1 : 0), 0)
  }, [items, selectedIds])

  const allSelected = items.length > 0 && visibleSelectedCount === items.length
  const multiActive = selectionMode || visibleSelectedCount > 1
  const showListCheckColumn = multiActive
  const preferredTabStopId = primarySelectedId ?? items[0]?.id ?? null
  const showDirInSub = navScope === 'all' || navScope === 'archived'

  const useWindowing = items.length > 48
  let listStart = 0
  let listEnd = items.length
  let listTopPad = 0
  let listBottomPad = 0
  let visFirstIdx = 0
  let visEndIdx = items.length

  if (useWindowing && viewMode === 'list') {
    const overscan = 10
    const totalHeight = items.length * listPitch
    const clampedTop = Math.min(viewport.scrollTop, Math.max(0, totalHeight - viewport.height))
    visFirstIdx = Math.min(
      Math.max(0, items.length - 1),
      Math.max(0, Math.floor((clampedTop + 4) / listPitch)),
    )
    visEndIdx = Math.max(
      visFirstIdx + 1,
      Math.min(items.length, Math.ceil((clampedTop + viewport.height - 4) / listPitch)),
    )
    const winLen = Math.min(items.length, Math.ceil(viewport.height / listPitch) + overscan * 2)
    listStart = Math.min(
      Math.max(0, Math.floor(clampedTop / listPitch) - overscan),
      Math.max(0, items.length - winLen),
    )
    listEnd = listStart + winLen
    listTopPad = listStart * listPitch
    listBottomPad = Math.max(0, (items.length - listEnd) * listPitch)
  }

  let gridStart = 0
  let gridEnd = items.length
  let gridTopPad = 0
  let gridBottomPad = 0

  if (useWindowing && viewMode === 'grid') {
    const cols = Math.max(1, gridCols)
    const totalRows = Math.max(1, Math.ceil(items.length / cols))
    const overscanRows = 3
    const totalHeight = totalRows * gridPitch
    const clampedTop = Math.min(viewport.scrollTop, Math.max(0, totalHeight - viewport.height))
    const visStartRow = Math.min(
      Math.max(0, totalRows - 1),
      Math.max(0, Math.floor((clampedTop + 4) / gridPitch)),
    )
    const visEndRow = Math.max(
      visStartRow + 1,
      Math.min(totalRows, Math.ceil((clampedTop + viewport.height - 4) / gridPitch)),
    )
    visFirstIdx = Math.min(Math.max(0, items.length - 1), visStartRow * cols)
    visEndIdx = Math.max(visFirstIdx + 1, Math.min(items.length, visEndRow * cols))
    const endRow = Math.max(
      1,
      Math.min(totalRows, Math.ceil((clampedTop + viewport.height) / gridPitch) + overscanRows),
    )
    const startRow = Math.min(
      Math.max(0, Math.floor(clampedTop / gridPitch) - overscanRows),
      Math.max(0, endRow - 1),
    )
    gridStart = startRow * cols
    gridEnd = Math.min(items.length, endRow * cols)
    gridTopPad = startRow * gridPitch
    gridBottomPad = Math.max(0, (totalRows - endRow) * gridPitch)
  }

  const renderedItems =
    viewMode === 'grid' ? items.slice(gridStart, gridEnd) : items.slice(listStart, listEnd)

  // Zero-DOM-churn slot pooling with surgical focus handoff:
  // - Never touches focus when activeElement is inside `.ctx-menu`, `.load-more-row`, or any non-row control!
  // - Only intervenes when: (a) a currently focused row/descendant (`activeRowEl !== null`) was just recycled to a
  //   different `data-transfer-id`, OR (b) this effect previously parked an offscreen row (`parkedOffscreenFocusRef`)
  //   and `activeElement` is still `document.body`.
  useLayoutEffect(() => {
    const active = document.activeElement as HTMLElement | null
    const activeRowEl = active?.closest<HTMLElement>('.transfer-views-root [data-transfer-id]') ?? null
    const activeTransferId = activeRowEl?.getAttribute('data-transfer-id') ?? null

    let lid = logicalFocusedIdRef.current
    if (lid && !items.some(i => i.id === lid)) {
      const replacement =
        primarySelectedId && items.some(i => i.id === primarySelectedId) ? primarySelectedId : null
      lid = replacement
      logicalFocusedIdRef.current = lid
      if (!lid) {
        parkedOffscreenFocusRef.current = false
        if (activeRowEl) {
          // Focused row was deleted with no selected replacement: release focus from the recycled pooled slot
          // without disturbing `.ctx-menu` or non-row controls!
          suppressBlurClearRef.current = true
          try {
            setKbdFocusedId(null)
            active?.blur()
          } finally {
            suppressBlurClearRef.current = false
          }
        }
        return
      }
    }
    if (!lid) return

    if (activeRowEl) {
      if (activeTransferId === lid) {
        parkedOffscreenFocusRef.current = false
        return
      }
      // This specific focused row/descendant slot was just recycled to another record!
      const targetEl = document.querySelector<HTMLElement>(
        `.transfer-views-root [data-transfer-id="${CSS.escape(lid)}"]`,
      )
      suppressBlurClearRef.current = true
      try {
        if (targetEl) {
          parkedOffscreenFocusRef.current = false
          targetEl.focus({ preventScroll: true })
        } else {
          // Blur the actual focused element (whether the row itself or a child action/check button)
          parkedOffscreenFocusRef.current = true
          active?.blur()
        }
      } finally {
        suppressBlurClearRef.current = false
      }
      return
    }

    if (parkedOffscreenFocusRef.current && (active === document.body || active === null)) {
      const targetEl = document.querySelector<HTMLElement>(
        `.transfer-views-root [data-transfer-id="${CSS.escape(lid)}"]`,
      )
      if (targetEl) {
        suppressBlurClearRef.current = true
        try {
          parkedOffscreenFocusRef.current = false
          targetEl.focus({ preventScroll: true })
        } finally {
          suppressBlurClearRef.current = false
        }
      }
    }
  }, [items, primarySelectedId, renderedItems, viewMode])

  // Choose Tab stop strictly from items intersecting the VISIBLE scroll viewport (never offscreen overscan rows!)
  const viewportVisibleSlice = items.slice(visFirstIdx, visEndIdx)
  const effectiveTabStopId = viewportVisibleSlice.some(i => i.id === preferredTabStopId)
    ? preferredTabStopId
    : (viewportVisibleSlice[0]?.id ?? renderedItems[0]?.id ?? null)

  const colGroup = showListCheckColumn ? COLGROUP_5 : COLGROUP_4
  const totalListHeight = items.length * listPitch
  const totalGridHeight = Math.max(1, Math.ceil(items.length / Math.max(1, gridCols))) * gridPitch
  const lastOverallIdx = items.length - 1

  return (
    <div className={`transfer-views-root${selectionMode ? ' selection-mode' : ''}`}>
      {viewMode === 'grid' ? (
        useWindowing ? (
          <div className="virtual-grid-stage" style={{ height: totalGridHeight }}>
            <div
              ref={setMergedGridRef}
              className="finder-grid"
              role="listbox"
              aria-multiselectable="true"
              aria-label={t.viewGrid}
              style={{
                transform: `translate3d(0, ${gridTopPad}px, 0)`,
                willChange: 'transform',
              }}
            >
              {renderedItems.map((item, slotIdx) => (
                <GridTileCard
                  key={slotIdx}
                  item={item}
                  lang={lang}
                  selected={selectedIds.has(item.id)}
                  isTabStop={item.id === effectiveTabStopId}
                  kbdFocused={kbdFocusedId === item.id}
                  multiActive={multiActive}
                  showDirInSub={showDirInSub}
                  baseUrl={baseUrl}
                  handlers={rowHandlers}
                />
              ))}
            </div>
          </div>
        ) : (
          <div
            ref={setMergedGridRef}
            className="finder-grid"
            role="listbox"
            aria-multiselectable="true"
            aria-label={t.viewGrid}
          >
            {renderedItems.map(item => (
              <GridTileCard
                key={item.id}
                item={item}
                lang={lang}
                selected={selectedIds.has(item.id)}
                isTabStop={item.id === effectiveTabStopId}
                kbdFocused={kbdFocusedId === item.id}
                multiActive={multiActive}
                showDirInSub={showDirInSub}
                baseUrl={baseUrl}
                handlers={rowHandlers}
              />
            ))}
          </div>
        )
      ) : useWindowing ? (
        <div className="finder-list-card">
          <table className="finder-table" aria-hidden="true">
            {colGroup}
            <thead>
              <tr>
                {showListCheckColumn && (
                  <th style={{ width: 34 }}>
                    <button
                      type="button"
                      className={`row-check-btn${allSelected ? ' checked' : ''}`}
                      aria-label={t.selectAllTitle}
                      title={t.selectAllTitle}
                      onClick={onSelectAll}
                    >
                      <Icon name="check" size={11} />
                    </button>
                  </th>
                )}
                <th>{t.colName}</th>
                <th style={{ width: 82 }}>{t.colStatus}</th>
                <th style={{ width: 76 }}>{t.colSize}</th>
                <th style={{ width: 96, textAlign: 'right' }}>{t.colTime}</th>
              </tr>
            </thead>
          </table>
          <div className="virtual-list-stage" style={{ height: totalListHeight }}>
            <table
              className={`finder-table virtual-body-table${showListCheckColumn ? ' has-check' : ''}`}
              role="grid"
              aria-rowcount={items.length}
              aria-label={t.viewList}
            >
              {colGroup}
              {(() => {
                const poolLen = renderedItems.length
                const slots = new Array<{ item: TransferItem; absIdx: number }>(poolLen)
                const orderedIds = new Array<string>(poolLen)
                for (let i = 0; i < poolLen; i++) {
                  const absIdx = listStart + i
                  const slotIdx = absIdx % poolLen
                  slots[slotIdx] = { item: renderedItems[i], absIdx }
                  orderedIds[i] = `ab-slot-${slotIdx}`
                }
                return (
                  <tbody ref={tbodyRef} aria-owns={orderedIds.join(' ')}>
                    {slots.map((slot, slotIdx) => (
                      <ListRowItem
                        key={slotIdx}
                        id={`ab-slot-${slotIdx}`}
                        item={slot.item}
                        lang={lang}
                        selected={selectedIds.has(slot.item.id)}
                        isTabStop={slot.item.id === effectiveTabStopId}
                        isLastRow={slot.absIdx === lastOverallIdx}
                        offsetY={slot.absIdx * listPitch}
                        ariaRowIndex={slot.absIdx + 1}
                        kbdFocused={kbdFocusedId === slot.item.id}
                        multiActive={multiActive}
                        showListCheckColumn={showListCheckColumn}
                        baseUrl={baseUrl}
                        handlers={rowHandlers}
                      />
                    ))}
                  </tbody>
                )
              })()}
            </table>
          </div>
        </div>
      ) : (
        <div className="finder-list-card">
          <table className="finder-table" role="grid" aria-label={t.viewList}>
            {colGroup}
            <thead>
              <tr>
                {showListCheckColumn && (
                  <th style={{ width: 34 }}>
                    <button
                      type="button"
                      className={`row-check-btn${allSelected ? ' checked' : ''}`}
                      aria-label={t.selectAllTitle}
                      title={t.selectAllTitle}
                      onClick={onSelectAll}
                    >
                      <Icon name="check" size={11} />
                    </button>
                  </th>
                )}
                <th>{t.colName}</th>
                <th style={{ width: 82 }}>{t.colStatus}</th>
                <th style={{ width: 76 }}>{t.colSize}</th>
                <th style={{ width: 96, textAlign: 'right' }}>{t.colTime}</th>
              </tr>
            </thead>
            <tbody ref={tbodyRef}>
              {renderedItems.map((item, idx) => (
                <ListRowItem
                  key={item.id}
                  item={item}
                  lang={lang}
                  selected={selectedIds.has(item.id)}
                  isTabStop={item.id === effectiveTabStopId}
                  isLastRow={idx === lastOverallIdx}
                  kbdFocused={kbdFocusedId === item.id}
                  multiActive={multiActive}
                  showListCheckColumn={showListCheckColumn}
                  baseUrl={baseUrl}
                  handlers={rowHandlers}
                />
              ))}
            </tbody>
          </table>
        </div>
      )}

      {hasMore && onLoadMore && (
        <div className="load-more-row">
          <button
            type="button"
            className="btn btn-secondary"
            disabled={loadingMore}
            onClick={onLoadMore}
          >
            {loadingMore ? t.loadingMoreBtn : t.loadMoreBtn}
          </button>
        </div>
      )}

      {ctxPresence.mounted && ctxData && (
        <div
          ref={ctxMenuRef}
          role="menu"
          tabIndex={-1}
          className={`ctx-menu ${ctxPresence.stage}`}
          style={{ left: ctxPos.left, top: ctxPos.top }}
          onMouseDown={e => e.stopPropagation()}
          onKeyDown={handleContextKeyDown}
        >
          {visibleSelectedCount > 1 && selectedIds.has(ctxData.item.id) ? (
            <>
              <button
                type="button"
                role="menuitem"
                className="ctx-item"
                onClick={() => {
                  setCtxOpen(false)
                  onBatchArchive(!isArchiveView)
                }}
              >
                <Icon name={isArchiveView ? 'unarchive' : 'archive'} size={14} />
                {lang === 'en'
                  ? `${isArchiveView ? 'Unarchive' : 'Archive'} (${visibleSelectedCount})`
                  : isArchiveView
                    ? `批量移出归档 (${visibleSelectedCount} 项)`
                    : `批量归档 (${visibleSelectedCount} 项)`}
              </button>
              <div className="ctx-sep" />
              {batchHasLocal && (
                <button type="button" role="menuitem" className="ctx-item" onClick={() => {
                  setCtxOpen(false)
                  onBatchDelete(false)
                }}>
                  <Icon name="close" size={14} />
                  {t.ctxRemoveOnly} ({visibleSelectedCount})
                </button>
              )}
              <button
                type="button"
                role="menuitem"
                className="ctx-item danger"
                onClick={() => {
                  setCtxOpen(false)
                  onBatchDelete(batchHasLocal)
                }}
              >
                <Icon name="trash" size={14} />
                {batchHasLocal ? t.ctxRecycle : t.dockDelete} ({visibleSelectedCount})
                <small>Del</small>
              </button>
            </>
          ) : (
            <>
              <button
                type="button"
                role="menuitem"
                className="ctx-item"
                onClick={() => {
                  const target = ctxData.item
                  setCtxOpen(false)
                  onQuickLook(target)
                }}
              >
                <Icon name="eye" size={14} />
                {t.ctxQuickLook}
                <small>Space</small>
              </button>
              <button
                type="button"
                role="menuitem"
                className="ctx-item"
                onClick={() => {
                  const target = ctxData.item
                  setCtxOpen(false)
                  onCopy(target)
                }}
              >
                <Icon name="copy" size={14} />
                {t.ctxCopy}
                <small>Ctrl+C</small>
              </button>
              {isTauriDesktop() && (
                <>
                  <button
                    type="button"
                    role="menuitem"
                    className="ctx-item"
                    onClick={() => {
                      const target = ctxData.item
                      setCtxOpen(false)
                      onReveal(target)
                    }}
                  >
                    <Icon name="folder" size={14} />
                    {t.ctxReveal}
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="ctx-item"
                    onClick={() => {
                      const target = ctxData.item
                      setCtxOpen(false)
                      onOpenDefault(target)
                    }}
                  >
                    <Icon name="external" size={14} />
                    {t.ctxOpenDefault}
                  </button>
                </>
              )}
              <div className="ctx-sep" />
              <button
                type="button"
                role="menuitem"
                className="ctx-item"
                onClick={() => {
                  const target = ctxData.item
                  setCtxOpen(false)
                  onTogglePin(target)
                }}
              >
                <Icon name="pin" size={14} />
                {ctxData.item.pinned ? t.ctxUnpin : t.ctxPin}
              </button>
              <button
                type="button"
                role="menuitem"
                className="ctx-item"
                onClick={() => {
                  const target = ctxData.item
                  setCtxOpen(false)
                  onToggleArchive(target)
                }}
              >
                <Icon name={ctxData.item.archived_at ? 'unarchive' : 'archive'} size={14} />
                {ctxData.item.archived_at ? t.ctxUnarchive : t.ctxArchive}
                <small>E</small>
              </button>
              <div className="ctx-sep" />
              {hasLocalInbound(ctxData.item) && (
                <button type="button" role="menuitem" className="ctx-item" onClick={() => {
                  setCtxOpen(false)
                  onDelete(ctxData.item, false)
                }}>
                  <Icon name="close" size={14} />
                  {t.ctxRemoveOnly}
                </button>
              )}
              <button
                type="button"
                role="menuitem"
                className="ctx-item danger"
                onClick={() => {
                  const target = ctxData.item
                  setCtxOpen(false)
                  onDelete(target, hasLocalInbound(target))
                }}
              >
                <Icon name="trash" size={14} />
                {deleteLabel(ctxData.item, t)}
                <small>Del</small>
              </button>
            </>
          )}
        </div>
      )}
    </div>
  )
})
