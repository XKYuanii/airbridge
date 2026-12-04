import React, { useEffect, useRef, useState } from 'react'
import {
  apiFetch,
  channelLabels,
  copyTextCrossContext,
  fetchTransferFullText,
  formatBytes,
  formatError,
  kindLabels,
  mediaUrl,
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
  const [zoomed, setZoomed] = useState(false)
  const [imgFailed, setImgFailed] = useState(false)
  const [remoteText, setRemoteText] = useState<string | null>(null)
  const [loadingText, setLoadingText] = useState(false)
  const windowRef = useRef<HTMLDivElement>(null)
  const prevFocusRef = useRef<HTMLElement | null>(null)
  const currentItemIdRef = useRef(item.id)
  currentItemIdRef.current = item.id

  const isTextLike = item.kind === 'text' || item.kind === 'code'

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
    setZoomed(false)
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
      className={`quicklook-backdrop ${stage}`}
      role="dialog"
      aria-modal="true"
      aria-label={`快速查看：${item.name}`}
      onMouseDown={e => {
        if (e.target === e.currentTarget) onClose()
      }}
    >
      <div
        ref={windowRef}
        tabIndex={-1}
        className={`quicklook-window ${stage}`}
        onKeyDown={handleModalKeyDown}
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
            {item.kind === 'image' && (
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
              onClick={() => {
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
              <img
                className="ql-img"
                src={previewSrc}
                alt={item.name}
                onClick={() => setZoomed(z => !z)}
                onError={() => setImgFailed(true)}
                style={{
                  cursor: zoomed ? 'zoom-out' : 'zoom-in',
                  transform: `rotate(${item.rotation_deg}deg) scale(${zoomed ? 1.75 : 1})`,
                }}
              />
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
            ) : item.kind === 'pdf' ? (
              <iframe className="ql-pdf-frame" src={`${rawSrc}#view=FitH`} title={item.name} />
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
                    : `文件大小 ${formatBytes(item.size_bytes)} · SHA-256 前缀 ${item.sha256.slice(0, 16)}…`}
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
                    <button
                      type="button"
                      className="btn btn-secondary"
                      onClick={() => void revealTransferInExplorer(item.id).catch(e => notify(formatError(e)))}
                    >
                      <Icon name="folder" size={14} />
                      在资源管理器中显示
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
          <span>Space / Esc 关闭 · ← → 切换 · E {item.archived_at ? '移出归档' : '归档'}</span>
        </footer>
      </div>
    </div>
  )
}
