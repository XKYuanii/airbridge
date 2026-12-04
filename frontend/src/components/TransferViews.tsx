import React, { memo, useEffect, useRef, useState } from 'react'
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

interface TransferViewsProps {
  items: TransferItem[]
  viewMode: 'grid' | 'list'
  selectedIds: Set<string>
  selectionMode: boolean
  isArchiveView: boolean
  baseUrl: string
  gridRef?: React.RefObject<HTMLDivElement | null>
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
  selectedIds,
  selectionMode,
  isArchiveView,
  baseUrl,
  gridRef,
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
  const ctxPresence = useAnimatedPresence(ctxOpen, 95)
  const dragRef = useRef<{ id: string; kind: string; x: number; y: number } | null>(null)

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

  function handlePointerDown(e: React.PointerEvent, item: TransferItem) {
    if (e.button !== 0) return
    if ((e.target as HTMLElement).closest('button')) return

    const toggle = selectionMode || e.ctrlKey || e.metaKey
    const range = e.shiftKey
    onSelectClick(item.id, { toggle, range })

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
  const showListCheckColumn = selectionMode || visibleSelectedCount > 1

  return (
    <div className={selectionMode ? 'selection-mode' : ''}>
      {viewMode === 'grid' ? (
        <div
          ref={gridRef}
          className="finder-grid"
          role="listbox"
          aria-multiselectable="true"
          aria-label="传输项目网格"
        >
          {items.map(item => {
            const selected = selectedIds.has(item.id)
            const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)
            const snippet = (item.text_content ?? item.text_preview ?? '').slice(0, 120)

            return (
              <div
                key={item.id}
                data-transfer-id={item.id}
                role="option"
                aria-selected={selected}
                className={`tile-card${selected ? ' selected' : ''}`}
                onPointerDown={e => handlePointerDown(e, item)}
                onPointerMove={handlePointerMove}
                onPointerUp={handlePointerUp}
                onDoubleClick={() => {
                  if (!selectionMode) onQuickLook(item)
                }}
                onContextMenu={e => openContext(e, item)}
              >
                <div className="tile-thumb">
                  <button
                    type="button"
                    className={`select-check${selected ? ' checked' : ''}`}
                    aria-label={`${selected ? '取消选中' : '选中'} ${item.name}`}
                    onClick={e => {
                      e.stopPropagation()
                      onSelectClick(item.id, { toggle: true, range: e.shiftKey })
                    }}
                  >
                    <Icon name="check" size={11} />
                  </button>

                  {showImg ? (
                    <img
                      src={mediaUrl(baseUrl, item.id, 'preview')}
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

                  <div className="tile-badges">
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
                    {item.pinned && <span className="dir-tag">置顶</span>}
                  </div>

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
          <table className="finder-table">
            <thead>
              <tr>
                {showListCheckColumn && (
                  <th style={{ width: 32 }}>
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
                <th style={{ width: 96 }}>时间</th>
                <th style={{ width: 112, textAlign: 'right' }}>操作</th>
              </tr>
            </thead>
            <tbody>
              {items.map(item => {
                const selected = selectedIds.has(item.id)
                const showImg = item.kind === 'image' && item.has_preview && Boolean(baseUrl)
                return (
                  <tr
                    key={item.id}
                    data-transfer-id={item.id}
                    className={`finder-row${selected ? ' selected' : ''}`}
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
                    <td>
                      <div className="row-name-cell">
                        <div className="row-mini-thumb">
                          {showImg ? (
                            <img src={mediaUrl(baseUrl, item.id, 'preview')} alt="" loading="lazy" decoding="async" />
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
                    <td className="row-muted-cell">{formatRelativeTime(item.created_at)}</td>
                    <td style={{ textAlign: 'right' }}>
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
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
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
