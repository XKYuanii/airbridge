import React, { memo, useEffect, useLayoutEffect, useRef, useState } from 'react'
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

export const LIST_ROW_ESTIMATE = 49
export const GRID_ROW_ESTIMATE = 172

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
  const [hoveredId, setHoveredId] = useState<string | null>(null)
  const [focusedId, setFocusedId] = useState<string | null>(null)
  const [gridCols, setGridCols] = useState(4)
  const [viewport, setViewport] = useState({ scrollTop: 0, height: 600 })

  const localGridRef = useRef<HTMLDivElement | null>(null)
  const ctxPresence = useAnimatedPresence(ctxOpen, 95)
  const dragRef = useRef<{ id: string; kind: string; x: number; y: number } | null>(null)

  const setMergedGridRef = (el: HTMLDivElement | null) => {
    localGridRef.current = el
    if (gridRef && 'current' in gridRef) {
      ;(gridRef as React.MutableRefObject<HTMLDivElement | null>).current = el
    }
  }

  // Track scroll container position & height for lightweight windowing when items > 48
  useLayoutEffect(() => {
    const scroller = scrollContainerRef?.current
    if (!scroller) return

    let rafId: number | null = null
    const updateViewport = () => {
      rafId = null
      const nextTop = scroller.scrollTop
      const nextH = scroller.clientHeight || 600
      setViewport(prev =>
        Math.abs(prev.scrollTop - nextTop) < 24 && prev.height === nextH
          ? prev
          : { scrollTop: nextTop, height: nextH },
      )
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
  }, [scrollContainerRef])

  // Cache grid column count via ResizeObserver (zero synchronous layout reads on ArrowUp/ArrowDown!)
  useLayoutEffect(() => {
    if (viewMode !== 'grid') return
    const el = localGridRef.current
    if (!el || typeof ResizeObserver === 'undefined') return

    const computeCols = () => {
      const w = el.clientWidth
      if (w <= 0) return
      const cols = Math.max(1, Math.floor((w + 10) / (154 + 10)))
      setGridCols(prev => (prev === cols ? prev : cols))
      onGridColumnsChange?.(cols)
    }
    computeCols()
    const ro = new ResizeObserver(computeCols)
    ro.observe(el)
    return () => ro.disconnect()
  }, [onGridColumnsChange, viewMode, items.length])

  useEffect(() => {
    if (!ctxOpen) return
    const close = () => setCtxOpen(false)
    window.addEventListener('mousedown', close)
    window.addEventListener('scroll', close, true)
    window.addEventListener('keydown', close)
    return () => {
      window.removeEventListener('mousedown', close)
      window.removeEventListener('scroll', close, true)
      window.removeEventListener('keydown', close)
    }
  }, [ctxOpen])

  function handlePointerDown(e: React.PointerEvent<HTMLElement>, item: TransferItem) {
    if (e.button !== 0) return
    if ((e.target as HTMLElement).closest('button')) return

    const toggle = selectionMode || e.ctrlKey || e.metaKey
    const range = e.shiftKey
    onSelectClick(item.id, { toggle, range })

    // Move keyboard focus directly onto the item so Spacebar reliably opens Quick Look immediately!
    e.currentTarget.focus({ preventScroll: true })

    if (!selectionMode && !toggle && !range && isTauriDesktop()) {
      dragRef.current = { id: item.id, kind: item.kind, x: e.clientX, y: e.clientY }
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
    const x = Math.min(e.clientX, window.innerWidth - 210)
    const y = Math.min(e.clientY, window.innerHeight - 256)
    setCtxData({ x, y, item })
    setCtxOpen(true)
  }

  const visibleSelectedCount = items.reduce((acc, i) => acc + (selectedIds.has(i.id) ? 1 : 0), 0)
  const allSelected = items.length > 0 && visibleSelectedCount === items.length
  const multiActive = selectionMode || visibleSelectedCount > 1
  const showListCheckColumn = multiActive
  const activeTabStopId = primarySelectedId ?? items[0]?.id ?? null

  const useWindowing = items.length > 48
  let listStart = 0
  let listEnd = items.length
  let listTopPad = 0
  let listBottomPad = 0

  if (useWindowing && viewMode === 'list') {
    const overscan = 10
    listStart = Math.max(0, Math.floor(viewport.scrollTop / LIST_ROW_ESTIMATE) - overscan)
    listEnd = Math.min(
      items.length,
      Math.ceil((viewport.scrollTop + viewport.height) / LIST_ROW_ESTIMATE) + overscan,
    )
    listTopPad = listStart * LIST_ROW_ESTIMATE
    listBottomPad = Math.max(0, (items.length - listEnd) * LIST_ROW_ESTIMATE)
  }

  let gridStart = 0
  let gridEnd = items.length
  let gridTopPad = 0
  let gridBottomPad = 0

  if (useWindowing && viewMode === 'grid') {
    const cols = Math.max(1, gridCols)
    const totalRows = Math.ceil(items.length / cols)
    const overscanRows = 3
    const startRow = Math.max(0, Math.floor(viewport.scrollTop / GRID_ROW_ESTIMATE) - overscanRows)
    const endRow = Math.min(
      totalRows,
      Math.ceil((viewport.scrollTop + viewport.height) / GRID_ROW_ESTIMATE) + overscanRows,
    )
    gridStart = startRow * cols
    gridEnd = Math.min(items.length, endRow * cols)
    gridTopPad = startRow * GRID_ROW_ESTIMATE
    gridBottomPad = Math.max(0, (totalRows - endRow) * GRID_ROW_ESTIMATE)
  }

  const renderedItems =
    viewMode === 'grid' ? items.slice(gridStart, gridEnd) : items.slice(listStart, listEnd)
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
            const interactive = hoveredId === item.id || focusedId === item.id
            const showCheck = multiActive || interactive
            const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)
            const snippet = (item.text_content ?? item.text_preview ?? '').slice(0, 120)
            const showDirBadge = !(navScope === 'inbound' && item.direction === 'inbound')

            return (
              <div
                key={item.id}
                data-transfer-id={item.id}
                role="option"
                tabIndex={item.id === activeTabStopId ? 0 : -1}
                aria-selected={selected}
                className={`tile-card${selected ? ' selected' : ''}`}
                onPointerEnter={() => setHoveredId(item.id)}
                onPointerLeave={() => setHoveredId(curr => (curr === item.id ? null : curr))}
                onFocus={() => setFocusedId(item.id)}
                onBlur={e => {
                  if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                    setFocusedId(curr => (curr === item.id ? null : curr))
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
                  {showCheck && (
                    <button
                      type="button"
                      tabIndex={-1}
                      className={`select-check${selected && multiActive ? ' checked' : ''}`}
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
                    <div className="tile-text-snippet">{snippet}</div>
                  ) : (
                    <div className="tile-kind-icon">
                      <Icon name={kindIconName(item.kind)} size={22} />
                    </div>
                  )}

                  {(showDirBadge || item.pinned) && (
                    <div className="tile-badges">
                      {showDirBadge && (
                        <span
                          className={`dir-tag${
                            item.direction === 'outbound'
                              ? item.acknowledged_at
                                ? ' acked'
                                : ' outbound'
                              : ''
                          }`}
                        >
                          {item.direction === 'inbound'
                            ? '来件'
                            : item.acknowledged_at
                              ? '已收'
                              : '待收'}
                        </span>
                      )}
                      {item.pinned && <span className="dir-tag">置顶</span>}
                    </div>
                  )}

                  {interactive && !multiActive && (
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
                      {isTauriDesktop() && (
                        <button
                          type="button"
                          className="tile-action-btn"
                          title="在文件夹中显示"
                          aria-label={`定位 ${item.name}`}
                          onClick={e => {
                            e.stopPropagation()
                            onReveal(item)
                          }}
                        >
                          <Icon name="folder" size={13} />
                        </button>
                      )}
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
                    <span>{formatBytes(item.size_bytes)}</span>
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
                <th style={{ width: 84 }}>状态</th>
                <th style={{ width: 76 }}>大小</th>
                <th style={{ width: 112, textAlign: 'right' }}>时间</th>
              </tr>
            </thead>
            <tbody>
              {listTopPad > 0 && (
                <tr aria-hidden="true" style={{ height: listTopPad }}>
                  <td colSpan={colSpanCount} style={{ padding: 0, border: 0 }} />
                </tr>
              )}
              {renderedItems.map(item => {
                const selected = selectedIds.has(item.id)
                const interactive = hoveredId === item.id || focusedId === item.id
                const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)
                return (
                  <tr
                    key={item.id}
                    data-transfer-id={item.id}
                    tabIndex={item.id === activeTabStopId ? 0 : -1}
                    aria-selected={selected}
                    className={`finder-row${selected ? ' selected' : ''}`}
                    onPointerEnter={() => setHoveredId(item.id)}
                    onPointerLeave={() => setHoveredId(curr => (curr === item.id ? null : curr))}
                    onFocus={() => setFocusedId(item.id)}
                    onBlur={e => {
                      if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                        setFocusedId(curr => (curr === item.id ? null : curr))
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
                            <img src={mediaUrl(baseUrl, item.id, 'thumb')} alt="" loading="lazy" decoding="async" />
                          ) : (
                            <Icon name={kindIconName(item.kind)} size={15} />
                          )}
                        </div>
                        <div className="row-name-stack">
                          <div className="row-title" title={item.name}>
                            {item.pinned ? '📌 ' : ''}
                            {item.name}
                          </div>
                          <small className="row-subtitle">
                            {item.direction === 'inbound' ? item.device_name || 'iPhone' : '本机'} ·{' '}
                            {channelLabels[item.channel] || item.channel}
                          </small>
                        </div>
                      </div>
                    </td>
                    <td>
                      <span
                        className="row-status-text"
                        style={{
                          color:
                            item.direction === 'outbound'
                              ? item.acknowledged_at
                                ? 'var(--success)'
                                : 'var(--accent)'
                              : 'var(--ink-secondary)',
                        }}
                      >
                        {item.direction === 'inbound'
                          ? '手机来件'
                          : item.acknowledged_at
                            ? '手机已收'
                            : '待手机收'}
                      </span>
                    </td>
                    <td className="row-muted-cell">{formatBytes(item.size_bytes)}</td>
                    <td className="row-tail-cell">
                      {interactive && !multiActive ? (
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
                          {isTauriDesktop() && (
                            <button
                              type="button"
                              className="icon-btn compact"
                              title="在资源管理器中定位"
                              aria-label={`定位 ${item.name}`}
                              onClick={e => {
                                e.stopPropagation()
                                onReveal(item)
                              }}
                            >
                              <Icon name="folder" size={13} />
                            </button>
                          )}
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
                          <button
                            type="button"
                            className="icon-btn compact"
                            title={item.archived_at ? '移出归档' : '归档 (E)'}
                            aria-label={`${item.archived_at ? '移出归档' : '归档'} ${item.name}`}
                            onClick={e => {
                              e.stopPropagation()
                              onToggleArchive(item)
                            }}
                          >
                            <Icon name={item.archived_at ? 'unarchive' : 'archive'} size={13} />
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
          className={`ctx-menu ${ctxPresence.stage}`}
          style={{ left: ctxData.x, top: ctxData.y }}
          onMouseDown={e => e.stopPropagation()}
        >
          {visibleSelectedCount > 1 && selectedIds.has(ctxData.item.id) ? (
            <>
              <button
                type="button"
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
