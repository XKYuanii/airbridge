import React, { memo, useCallback, useRef, useState } from 'react'
import { apiFetch, formatError, type TransferItem } from '../api'
import { Icon } from '../icons'

interface QuickSendBarProps {
  onSent: (created: TransferItem) => void
  onPickFiles: () => void
  notify: (msg: string) => void
}

/**
 * Isolated memoized Inline Quick-Send Bar:
 * - Owns its own draft state so typing causes ZERO React commits in the transfer list/grid (240Hz smooth).
 * - Tracks `editRevRef` so if the user keeps typing while a send request is in flight, the response never wipes new text.
 */
const SUPPORTS_FIELD_SIZING =
  typeof CSS !== 'undefined' && typeof CSS.supports === 'function' && CSS.supports('field-sizing', 'content')

export const QuickSendBar = memo(function QuickSendBar({
  onSent,
  onPickFiles,
  notify,
}: QuickSendBarProps) {
  const [draft, setDraft] = useState('')
  const [focused, setFocused] = useState(false)
  const [sending, setSending] = useState(false)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const editRevRef = useRef(0)
  const rafMeasureRef = useRef<number | null>(null)

  const syncHeight = useCallback((el: HTMLTextAreaElement | null) => {
    if (!el || SUPPORTS_FIELD_SIZING) return
    if (!el.value) {
      if (el.style.height !== '26px') el.style.height = '26px'
      return
    }
    if (rafMeasureRef.current !== null) {
      window.cancelAnimationFrame(rafMeasureRef.current)
    }
    rafMeasureRef.current = window.requestAnimationFrame(() => {
      rafMeasureRef.current = null
      el.style.height = 'auto'
      const next = Math.min(92, Math.max(26, el.scrollHeight))
      el.style.height = `${next}px`
    })
  }, [])

  const submit = useCallback(async () => {
    const clean = draft.trim()
    if (!clean || sending) return
    const submittedRev = editRevRef.current
    setSending(true)
    try {
      const created = await apiFetch<TransferItem>('/api/transfers/text', {
        method: 'POST',
        body: JSON.stringify({ text: clean, direction: 'outbound', channel: 'desktop' }),
      })
      if (editRevRef.current === submittedRev) {
        setDraft('')
        if (textareaRef.current) {
          textareaRef.current.style.height = SUPPORTS_FIELD_SIZING ? '' : '26px'
        }
      }
      onSent(created)
      notify('已发往手机队列')
    } catch (err) {
      notify(formatError(err))
    } finally {
      setSending(false)
    }
  }, [draft, notify, onSent, sending])

  const hasText = draft.trim().length > 0

  return (
    <div className="quick-send-bar">
      <div className="quick-send-input-wrap">
        <textarea
          ref={textareaRef}
          rows={1}
          value={draft}
          aria-label="发文字或链接到手机"
          onFocus={() => setFocused(true)}
          onBlur={() => setFocused(false)}
          onChange={e => {
            editRevRef.current += 1
            setDraft(e.target.value)
            syncHeight(e.target)
          }}
          onKeyDown={e => {
            if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault()
              void submit()
            }
          }}
          placeholder="发文字或链接到手机…"
        />
        {hasText ? (
          <button
            type="button"
            className="btn btn-primary quick-send-submit"
            disabled={sending}
            onClick={() => void submit()}
          >
            {sending ? '发送中' : '发送'}
          </button>
        ) : (
          focused && <kbd className="quick-send-hint">Enter 发送 · Shift+Enter 换行</kbd>
        )}
      </div>

      <button type="button" className="btn btn-secondary quick-file-btn" onClick={onPickFiles}>
        <Icon name="plus" size={14} />
        发文件
      </button>
    </div>
  )
})
