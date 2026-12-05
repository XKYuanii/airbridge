import React, { memo, useCallback, useRef, useState } from 'react'
import { apiFetch, formatError, type TransferItem } from '../api'
import { getDict, type UiLang } from '../i18n'
import { Icon } from '../icons'

interface QuickSendBarProps {
  lang: UiLang
  onBeforeSend?: () => unknown
  onSent: (created: TransferItem, token?: unknown) => void
  onSendSettled?: (token?: unknown) => void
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
  lang,
  onBeforeSend,
  onSent,
  onSendSettled,
  onPickFiles,
  notify,
}: QuickSendBarProps) {
  const t = getDict(lang)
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
    const token = onBeforeSend?.()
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
      onSent(created, token)
      notify(t.quickSentToast)
    } catch (err) {
      notify(formatError(err))
    } finally {
      onSendSettled?.(token)
      setSending(false)
    }
  }, [draft, notify, onBeforeSend, onSendSettled, onSent, sending, t.quickSentToast])

  const hasText = draft.trim().length > 0

  return (
    <div className="quick-send-bar">
      <div className="quick-send-input-wrap">
        <textarea
          ref={textareaRef}
          rows={1}
          value={draft}
          aria-label={t.quickSendAria}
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
          placeholder={t.quickSendPlaceholder}
        />
        {hasText ? (
          <button
            type="button"
            className="btn btn-primary quick-send-submit"
            disabled={sending}
            onClick={() => void submit()}
          >
            {sending ? t.quickSendingBtn : t.quickSendBtn}
          </button>
        ) : (
          focused && <kbd className="quick-send-hint">{t.quickSendHint}</kbd>
        )}
      </div>

      <button type="button" className="btn btn-secondary quick-file-btn" onClick={onPickFiles}>
        <Icon name="plus" size={14} />
        {t.quickSendFileBtn}
      </button>
    </div>
  )
})
