import React, { useEffect, useState } from 'react'
import {
  apiFetch,
  channelLabels,
  copyTextCrossContext,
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
  onToggleArchive: (item: TransferItem) => void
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

  useEffect(() => {
    setZoomed(false)
    setImgFailed(false)
  }, [item.id])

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

  const fullText = item.text_content ?? item.text_preview

  async function handleCopy() {
    try {
      if (isTauriDesktop()) {
        const msg = await copyTransferToClipboard(item.id, 'auto')
        notify(msg)
      } else if (fullText) {
        const ok = await copyTextCrossContext(fullText)
        notify(ok ? '已复制文本内容' : '复制失败，请手动选中复制')
      }
    } catch (e) {
      notify(formatError(e))
    }
  }

  const rawSrc = mediaUrl(baseUrl, item.id, 'raw')
  const previewSrc = mediaUrl(baseUrl, item.id, 'preview')
  const isHttpUrl =
    item.kind === 'text' &&
    Boolean(fullText?.trim().match(/^https?:\/\/\S+$/i))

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
      <div className={`quicklook-window ${stage}`}>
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
                <button className="icon-btn compact" title="向左旋转 90°" onClick={() => void rotate(-90)}>
                  <Icon name="rotateCcw" size={14} />
                </button>
                <button className="icon-btn compact" title="向右旋转 90°" onClick={() => void rotate(90)}>
                  <Icon name="rotateCw" size={14} />
                </button>
              </>
            )}

            <button className="btn btn-secondary" onClick={() => void handleCopy()}>
              <Icon name="copy" size={13} />
              {item.kind === 'text' || item.kind === 'code' ? '复制文本' : item.kind === 'image' ? '复制图片' : '复制'}
            </button>

            <button
              className="btn btn-secondary"
              onClick={() => {
                onToggleArchive(item)
                onClose()
              }}
            >
              <Icon name={item.archived_at ? 'unarchive' : 'archive'} size={13} />
              {item.archived_at ? '移出归档' : '归档'}
            </button>

            {isTauriDesktop() && (
              <>
                <button
                  className="btn btn-secondary"
                  title="在资源管理器中显示"
                  onClick={() => void revealTransferInExplorer(item.id).catch(e => notify(formatError(e)))}
                >
                  <Icon name="folder" size={13} />
                  定位
                </button>
                <button
                  className="btn btn-secondary"
                  title="用系统默认应用打开"
                  onClick={() => void openTransferDefault(item.id).catch(e => notify(formatError(e)))}
                >
                  <Icon name="external" size={13} />
                  打开
                </button>
              </>
            )}

            <button className="icon-btn compact" aria-label="关闭快速查看" onClick={onClose}>
              <Icon name="close" size={15} />
            </button>
          </div>
        </header>

        <div className="ql-stage">
          {hasPrev && (
            <button className="ql-nav-arrow prev" title="上一个 (←)" onClick={onPrev}>
              <Icon name="chevronLeft" size={19} />
            </button>
          )}
          {hasNext && (
            <button className="ql-nav-arrow next" title="下一个 (→)" onClick={onNext}>
              <Icon name="chevronRight" size={19} />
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
              <div style={{ textAlign: 'center', padding: 32, width: 'min(460px, 90%)' }}>
                <div className="empty-icon-ring" style={{ margin: '0 auto 16px' }}>
                  <Icon name="audio" size={30} />
                </div>
                <p style={{ fontWeight: 600, marginBottom: 16 }}>{item.name}</p>
                <audio src={rawSrc} controls autoPlay style={{ width: '100%' }} />
              </div>
            ) : item.kind === 'pdf' ? (
              <iframe className="ql-pdf-frame" src={`${rawSrc}#view=FitH`} title={item.name} />
            ) : (item.kind === 'text' || item.kind === 'code') && fullText !== null ? (
              <div className="ql-code-sheet">
                {isHttpUrl && (
                  <div style={{ marginBottom: 14 }}>
                    <a
                      href={fullText.trim()}
                      target="_blank"
                      rel="noreferrer"
                      className="btn btn-primary"
                      style={{ textDecoration: 'none', display: 'inline-flex' }}
                    >
                      <Icon name="external" size={15} />
                      在浏览器中打开此链接
                    </a>
                  </div>
                )}
                {fullText}
              </div>
            ) : (
              <div className="empty-state">
                <div className="empty-icon-ring">
                  <Icon name={kindIconName(item.kind)} size={30} />
                </div>
                <h3>{item.name}</h3>
                <p>
                  {item.kind === 'image' && imgFailed
                    ? '原件已完整保留。当前 Windows 未安装 HEIF 图像解码扩展，可在默认看图应用中打开。'
                    : `文件大小 ${formatBytes(item.size_bytes)} · SHA-256 前缀 ${item.sha256.slice(0, 16)}…`}
                </p>
                {isTauriDesktop() && (
                  <div style={{ display: 'flex', gap: 10, marginTop: 18 }}>
                    <button
                      className="btn btn-primary"
                      onClick={() => void openTransferDefault(item.id).catch(e => notify(formatError(e)))}
                    >
                      <Icon name="external" size={15} />
                      使用系统默认程序打开
                    </button>
                    <button
                      className="btn btn-secondary"
                      onClick={() => void revealTransferInExplorer(item.id).catch(e => notify(formatError(e)))}
                    >
                      <Icon name="folder" size={15} />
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
            来源：{item.direction === 'inbound' ? item.device_name || 'iPhone 来件' : 'Windows 本机投送'} ·{' '}
            {channelLabels[item.channel] || item.channel}
          </span>
          <span>Space / Esc 关闭 · ← → 切换 · E 归档</span>
        </footer>
      </div>
    </div>
  )
}
