import React, { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  channelLabels,
  formatBytes,
  formatRelativeTime,
  mediaUrl,
  type TransferItem,
} from '../api'
import { isTauriDesktop, startNativeFileDrag } from '../desktop'
import { Icon, kindIconName } from '../icons'
import { useAnimatedPresence } from '../motion'

export const DEFAULT_LIST_PITCH = 48
export const DEFAULT_GRID_PITCH = 175

function formatSourceSubline(item: TransferItem): string {
  const ch = channelLabels[item.channel] || item.channel
  if (item.direction === 'outbound') {
    return item.channel === 'desktop' ? '本机投送' : `本机 · ${ch}`
  }
  const rawDev = (item.device_name || '').trim()
  if (!rawDev) {
    return item.channel === 'desktop' ? '本机投送' : ch
  }
  return rawDev === ch ? rawDev : `${rawDev} · ${ch}`
}

interface TransferViewsProps {
  items: TransferItem[]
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
  onDelete: (item: TransferItem) => void
  onBatchArchive: (archive: boolean) => void
  onBatchDelete: () => void
}

export const TransferViews = memo(function TransferViews({
  items,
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
  onBatchDelete,
}: TransferViewsProps) {
  const [ctxOpen, setCtxOpen] = useState(false)
  const [ctxData, setCtxData] = useState<{ x: number; y: number; item: TransferItem } | null>(null)
  const [ctxPos, setCtxPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 })
  const [hoveredId, setHoveredId] = useState<string | null>(null)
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
  const ctxPresence = useAnimatedPresence(ctxOpen, 95)
  const dragRef = useRef<{ id: string; kind: string; x: number; y: number } | null>(null)

  useEffect(() => {
    onContextOpenChange?.(ctxOpen)
  }, [ctxOpen, onContextOpenChange])

  const setMergedGridRef = (el: HTMLDivElement | null) => {
    localGridRef.current = el
    if (gridRef && 'current' in gridRef) {
      ;(gridRef as React.MutableRefObject<HTMLDivElement | null>).current = el
    }
  }

  // Track scroll container position & height, committing state only when row buckets or height change!
  useLayoutEffect(() => {
    const scroller = scrollContainerRef?.current
    if (!scroller) return

    let rafId: number | null = null
    const updateViewport = () => {
      rafId = null
      const nextTop = scroller.scrollTop
      const nextH = scroller.clientHeight || 600
      const step = viewMode === 'grid' ? gridPitch : listPitch
      setViewport(prev => {
        const prevBucket = Math.floor(prev.scrollTop / Math.max(24, step))
        const nextBucket = Math.floor(nextTop / Math.max(24, step))
        return prevBucket === nextBucket && prev.height === nextH
          ? prev
          : { scrollTop: nextTop, height: nextH }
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
      ro = new ResizeObserver(updateViewport)
      ro.observe(scroller)
    }
    return () => {
      scroller.removeEventListener('scroll', onScroll)
      ro?.disconnect()
      if (rafId !== null) window.cancelAnimationFrame(rafId)
    }
  }, [gridPitch, listPitch, scrollContainerRef, viewMode])

  // Cache grid column count & measure real rendered row/grid pitch once on mount / resize!
  useLayoutEffect(() => {
    const measureGeometry = () => {
      let nextList = listPitch
      let nextGrid = gridPitch

      if (viewMode === 'list' && tbodyRef.current) {
        const rows = tbodyRef.current.querySelectorAll<HTMLElement>('tr.finder-row')
        if (rows.length >= 2) {
          const diff = rows[1].getBoundingClientRect().top - rows[0].getBoundingClientRect().top
          if (diff >= 32 && diff <= 96) nextList = Math.round(diff)
        } else if (rows.length === 1) {
          const h = rows[0].getBoundingClientRect().height
          if (h >= 32 && h <= 96) nextList = Math.round(h)
        }
      }

      if (viewMode === 'grid' && localGridRef.current) {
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
            if (diff >= 120 && diff <= 260) nextGrid = Math.round(diff)
          } else if (cards.length >= 1) {
            const h = cards[0].getBoundingClientRect().height
            if (h >= 110 && h <= 250) nextGrid = Math.round(h + 10)
          }
        }
      }

      if (nextList !== listPitch) setListPitch(nextList)
      if (nextGrid !== gridPitch) setGridPitch(nextGrid)
      onPitchMeasured?.(nextList, nextGrid)
    }

    measureGeometry()
    const target = viewMode === 'grid' ? localGridRef.current : tbodyRef.current
    if (!target || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(measureGeometry)
    ro.observe(target)
    return () => ro.disconnect()
  }, [gridPitch, items.length, listPitch, onGridColumnsChange, onPitchMeasured, viewMode])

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

  function handlePointerDown(e: React.PointerEvent<HTMLElement>, item: TransferItem) {
    if (e.button !== 0) return
    if ((e.target as HTMLElement).closest('button')) return

    const toggle = selectionMode || e.ctrlKey || e.metaKey
    const range = e.shiftKey
    onSelectClick(item.id, { toggle, range })

    // Mark pointer-originated focus so mouse selection stays visually uncluttered while Spacebar still works!
    pointerFocusGuardRef.current = true
    setKbdFocusedId(null)
    e.currentTarget.focus({ preventScroll: true })
    pointerFocusGuardRef.current = false

    if (!selectionMode && !toggle && !range && isTauriDesktop()) {
      dragRef.current = { id: item.id, kind: item.kind, x: e.clientX, y: e.clientY }
    }
  }

  function handleItemFocus(id: string) {
    if (!pointerFocusGuardRef.current) {
      setKbdFocusedId(id)
    }
  }

  function handlePointerMove(e: React.PointerEvent) {
    if (e.buttons !== 1 || !dragRef.current) return
    if (Math.hypot(e.clientX - dragRef.current.x, e.clientY - dragRef.current.y) >= 6) {
      const targetId = dragRef.current.id
      dragRef.current = null
      void startNativeFileDrag(targetId)
    }
  }

  function handlePointerUp() {
    dragRef.current = null
  }

  function openContext(e: React.MouseEvent, item: TransferItem) {
    e.preventDefault()
    if (!selectedIds.has(item.id)) {
      onSelectClick(item.id, { toggle: false, range: false })
    }
    ctxTriggerIdRef.current = item.id
    setCtxPos({ left: e.clientX, top: e.clientY })
    setCtxData({ x: e.clientX, y: e.clientY, item })
    setCtxOpen(true)
  }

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

  // Memoize selection count outside scroll render path!
  const visibleSelectedCount = useMemo(
    () => items.reduce((acc, i) => acc + (selectedIds.has(i.id) ? 1 : 0), 0),
    [items, selectedIds],
  )
  const allSelected = items.length > 0 && visibleSelectedCount === items.length
  const multiActive = selectionMode || visibleSelectedCount > 1
  const showListCheckColumn = multiActive
  const preferredTabStopId = primarySelectedId ?? items[0]?.id ?? null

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
    listEnd = Math.max(
      1,
      Math.min(items.length, Math.ceil((clampedTop + viewport.height) / listPitch) + overscan),
    )
    listStart = Math.min(
      Math.max(0, Math.floor(clampedTop / listPitch) - overscan),
      Math.max(0, listEnd - 1),
    )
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

  // Choose Tab stop strictly from items intersecting the VISIBLE scroll viewport (never offscreen overscan rows!)
  const viewportVisibleSlice = items.slice(visFirstIdx, visEndIdx)
  const effectiveTabStopId = viewportVisibleSlice.some(i => i.id === preferredTabStopId)
    ? preferredTabStopId
    : (viewportVisibleSlice[0]?.id ?? renderedItems[0]?.id ?? null)

  const colSpanCount = showListCheckColumn ? 5 : 4

  return (
    <div className={`transfer-views-root${selectionMode ? ' selection-mode' : ''}`}>
      {viewMode === 'grid' ? (
        <div
          ref={setMergedGridRef}
          className="finder-grid"
          role="listbox"
          aria-multiselectable="true"
          aria-label="传输项目网格"
          style={
            gridTopPad > 0 || gridBottomPad > 0
              ? { paddingTop: gridTopPad, paddingBottom: gridBottomPad }
              : undefined
          }
        >
          {renderedItems.map(item => {
            const selected = selectedIds.has(item.id)
            const actionVisible =
              !multiActive && (hoveredId === item.id || kbdFocusedId === item.id)
            const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)
            const snippet = (item.text_content ?? item.text_preview ?? '').slice(0, 120)
            const pendingOut = item.direction === 'outbound' && !item.acknowledged_at
            const subMetaLabel =
              navScope === 'all' || navScope === 'archived'
                ? `${formatBytes(item.size_bytes)} · ${item.direction === 'inbound' ? '来件' : item.acknowledged_at ? '已收' : '发往手机'}`
                : formatBytes(item.size_bytes)

            return (
              <div
                key={item.id}
                data-transfer-id={item.id}
                role="option"
                tabIndex={item.id === effectiveTabStopId ? 0 : -1}
                aria-selected={selected}
                className={`tile-card${selected ? ' selected' : ''}`}
                onPointerEnter={() => setHoveredId(item.id)}
                onPointerLeave={() => setHoveredId(curr => (curr === item.id ? null : curr))}
                onFocus={() => handleItemFocus(item.id)}
                onBlur={e => {
                  if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                    setKbdFocusedId(curr => (curr === item.id ? null : curr))
                  }
                }}
                onPointerDown={e => handlePointerDown(e, item)}
                onPointerMove={handlePointerMove}
                onPointerUp={handlePointerUp}
                onDoubleClick={() => {
                  if (!selectionMode) onQuickLook(item)
                }}
                onContextMenu={e => openContext(e, item)}
              >
                <div className="tile-thumb">
                  {multiActive && (
                    <button
                      type="button"
                      tabIndex={-1}
                      className={`select-check${selected ? ' checked' : ''}`}
                      aria-label={`${selected ? '取消选中' : '选中'} ${item.name}`}
                      onClick={e => {
                        e.stopPropagation()
                        onSelectClick(item.id, { toggle: true, range: e.shiftKey })
                      }}
                    >
                      <Icon name="check" size={11} />
                    </button>
                  )}

                  {showImg ? (
                    <img
                      src={mediaUrl(baseUrl, item.id, 'thumb')}
                      alt={item.name}
                      loading="lazy"
                      decoding="async"
                      style={item.rotation_deg ? { transform: `rotate(${item.rotation_deg}deg)` } : undefined}
                    />
                  ) : (item.kind === 'text' || item.kind === 'code') && snippet ? (
                    <div
                      className={`tile-text-snippet${multiActive || pendingOut || item.pinned ? ' has-top-badge' : ''}`}
                    >
                      {snippet}
                    </div>
                  ) : (
                    <div className="tile-kind-icon">
                      <Icon name={kindIconName(item.kind)} size={22} />
                    </div>
                  )}

                  {(pendingOut || item.pinned) && (
                    <div className="tile-badges">
                      {pendingOut && <span className="dir-tag outbound">待收</span>}
                      {item.pinned && <span className="dir-tag">置顶</span>}
                    </div>
                  )}

                  {actionVisible && (
                    <div className="tile-hover-actions">
                      <button
                        type="button"
                        className="tile-action-btn"
                        title="复制 (Ctrl+C)"
                        aria-label={`复制 ${item.name}`}
                        onClick={e => {
                          e.stopPropagation()
                          onCopy(item)
                        }}
                      >
                        <Icon name="copy" size={13} />
                      </button>
                      <button
                        type="button"
                        className="tile-action-btn"
                        title="快速查看 (Space)"
                        aria-label={`快速查看 ${item.name}`}
                        onClick={e => {
                          e.stopPropagation()
                          onQuickLook(item)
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
                    <span>{formatRelativeTime(item.created_at)}</span>
                  </div>
                </div>
              </div>
            )
          })}
        </div>
      ) : (
        <div className="finder-list-card">
          <table className="finder-table" role="grid" aria-label="传输项目列表">
            <thead>
              <tr>
                {showListCheckColumn && (
                  <th style={{ width: 34 }}>
                    <button
                      type="button"
                      className={`row-check-btn${allSelected ? ' checked' : ''}`}
                      aria-label="全选或取消全选当前列表"
                      title="全选 / 取消全选"
                      onClick={onSelectAll}
                    >
                      <Icon name="check" size={11} />
                    </button>
                  </th>
                )}
                <th>名称</th>
                <th style={{ width: 82 }}>状态</th>
                <th style={{ width: 76 }}>大小</th>
                <th style={{ width: 96, textAlign: 'right' }}>时间</th>
              </tr>
            </thead>
            <tbody ref={tbodyRef}>
              {listTopPad > 0 && (
                <tr aria-hidden="true" style={{ height: listTopPad }}>
                  <td colSpan={colSpanCount} style={{ padding: 0, border: 0 }} />
                </tr>
              )}
              {renderedItems.map(item => {
                const selected = selectedIds.has(item.id)
                const actionVisible =
                  !multiActive && (hoveredId === item.id || kbdFocusedId === item.id)
                const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)
                const isPendingOut = item.direction === 'outbound' && !item.acknowledged_at
                return (
                  <tr
                    key={item.id}
                    data-transfer-id={item.id}
                    tabIndex={item.id === effectiveTabStopId ? 0 : -1}
                    aria-selected={selected}
                    className={`finder-row${selected ? ' selected' : ''}`}
                    onPointerEnter={() => setHoveredId(item.id)}
                    onPointerLeave={() => setHoveredId(curr => (curr === item.id ? null : curr))}
                    onFocus={() => handleItemFocus(item.id)}
                    onBlur={e => {
                      if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                        setKbdFocusedId(curr => (curr === item.id ? null : curr))
                      }
                    }}
                    onPointerDown={e => handlePointerDown(e, item)}
                    onPointerMove={handlePointerMove}
                    onPointerUp={handlePointerUp}
                    onDoubleClick={() => {
                      if (!selectionMode) onQuickLook(item)
                    }}
                    onContextMenu={e => openContext(e, item)}
                  >
                    {showListCheckColumn && (
                      <td>
                        <button
                          type="button"
                          tabIndex={-1}
                          className={`row-check-btn${selected ? ' checked' : ''}`}
                          aria-label={`${selected ? '取消选中' : '选中'} ${item.name}`}
                          onClick={e => {
                            e.stopPropagation()
                            onSelectClick(item.id, { toggle: true, range: e.shiftKey })
                          }}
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
                              src={mediaUrl(baseUrl, item.id, 'thumb')}
                              alt=""
                              loading="lazy"
                              decoding="async"
                            />
                          ) : (
                            <Icon name={kindIconName(item.kind)} size={15} />
                          )}
                        </div>
                        <div className="row-name-stack">
                          <div className="row-title" title={item.name}>
                            {item.pinned ? '📌 ' : ''}
                            {item.name}
                          </div>
                          <small className="row-subtitle">{formatSourceSubline(item)}</small>
                        </div>
                      </div>
                    </td>
                    <td>
                      <span className={`row-status-text${isPendingOut ? ' pending-out' : ''}`}>
                        {item.direction === 'inbound'
                          ? '来件'
                          : item.acknowledged_at
                            ? '已接收'
                            : '待手机收'}
                      </span>
                    </td>
                    <td className="row-muted-cell">{formatBytes(item.size_bytes)}</td>
                    <td className="row-tail-cell">
                      {actionVisible ? (
                        <div className="row-actions">
                          <button
                            type="button"
                            className="icon-btn compact"
                            title="复制 (Ctrl+C)"
                            aria-label={`复制 ${item.name}`}
                            onClick={e => {
                              e.stopPropagation()
                              onCopy(item)
                            }}
                          >
                            <Icon name="copy" size={13} />
                          </button>
                          <button
                            type="button"
                            className="icon-btn compact"
                            title="快速查看 (Space)"
                            aria-label={`快速查看 ${item.name}`}
                            onClick={e => {
                              e.stopPropagation()
                              onQuickLook(item)
                            }}
                          >
                            <Icon name="eye" size={14} />
                          </button>
                        </div>
                      ) : (
                        <span className="row-time-label">{formatRelativeTime(item.created_at)}</span>
                      )}
                    </td>
                  </tr>
                )
              })}
              {listBottomPad > 0 && (
                <tr aria-hidden="true" style={{ height: listBottomPad }}>
                  <td colSpan={colSpanCount} style={{ padding: 0, border: 0 }} />
                </tr>
              )}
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
            {loadingMore ? '正在加载…' : '加载更早记录'}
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
                {isArchiveView
                  ? `批量移出归档 (${visibleSelectedCount} 项)`
                  : `批量归档 (${visibleSelectedCount} 项)`}
              </button>
              <div className="ctx-sep" />
              <button
                type="button"
                role="menuitem"
                className="ctx-item danger"
                onClick={() => {
                  setCtxOpen(false)
                  onBatchDelete()
                }}
              >
                <Icon name="trash" size={14} />
                批量删除 ({visibleSelectedCount} 项)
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
                快速查看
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
                复制到剪贴板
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
                    在文件夹中显示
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
                    使用默认应用打开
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
                {ctxData.item.pinned ? '取消置顶' : '置顶'}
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
                {ctxData.item.archived_at ? '移出归档' : '归档'}
                <small>E</small>
              </button>
              <div className="ctx-sep" />
              <button
                type="button"
                role="menuitem"
                className="ctx-item danger"
                onClick={() => {
                  const target = ctxData.item
                  setCtxOpen(false)
                  onDelete(target)
                }}
              >
                <Icon name="trash" size={14} />
                删除记录
                <small>Del</small>
              </button>
            </>
          )}
        </div>
      )}
    </div>
  )
})
