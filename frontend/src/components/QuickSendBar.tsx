import React, { memo, useCallback, useImperativeHandle, useRef, useState } from 'react'
import { apiFetch, formatBytes, formatError, uploadFilesWithProgress, type TransferItem } from '../api'
import { importDroppedPaths, type StagedLocalFile } from '../desktop'
import { getDict, type UiLang } from '../i18n'
import { Icon } from '../icons'

type Attachment = StagedLocalFile | File

function fileKey(file: Attachment): string {
  return 'path' in file
    ? 'local:' + file.path.replaceAll('/', '\\').toUpperCase()
    : JSON.stringify([file.name, file.size, file.lastModified])
}

export interface SendDraft {
  stage: (files: Attachment[]) => void
  pasteText: (text: string) => void
}

interface QuickSendBarProps {
  ref: React.Ref<SendDraft>
  hidden: boolean
  hovering: boolean
  lang: UiLang
  onBeforeSend?: () => unknown
  onSent: (created: TransferItem[], token?: unknown) => void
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
  ref,
  hidden,
  hovering,
  lang,
  onBeforeSend,
  onSent,
  onSendSettled,
  onPickFiles,
  notify,
}: QuickSendBarProps) {
  const t = getDict(lang)
  const [draft, setDraft] = useState('')
  const [files, setFiles] = useState<Attachment[]>([])
  const submitting = useRef(false)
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

  useImperativeHandle(ref, () => ({
    stage(incoming) {
      if (!incoming.length || hidden) return
      setFiles(prev => {
        const unique = new Map(prev.map(file => [fileKey(file), file]))
        for (const file of incoming) {
          const key = fileKey(file)
          if (!unique.has(key)) unique.set(key, file)
        }
        return Array.from(unique.values())
      })
      textareaRef.current?.focus({ preventScroll: true })
    },
    pasteText(text) {
      if (hidden) return
      editRevRef.current++
      setDraft(prev => prev ? prev + '\n' + text : text)
      textareaRef.current?.focus({ preventScroll: true })
      requestAnimationFrame(() => syncHeight(textareaRef.current))
    },
  }), [hidden, syncHeight])

  const submit = async () => {
    const clean = draft.trim()
    if (hidden || (!clean && !files.length) || submitting.current) return
    submitting.current = true
    const submittedRev = editRevRef.current
    const token = onBeforeSend?.()
    setSending(true)
    const created: TransferItem[] = []
    const sent = new Set<Attachment>()
    let failure = ''
    try {
      if (clean) {
        try {
          created.push(await apiFetch<TransferItem>('/api/transfers/text', {
            method: 'POST',
            body: JSON.stringify({ text: clean, direction: 'outbound', channel: 'desktop' }),
          }))
          if (editRevRef.current === submittedRev) {
            setDraft('')
            if (textareaRef.current) textareaRef.current.style.height = SUPPORTS_FIELD_SIZING ? '' : '26px'
          }
        } catch (e) {
          failure = formatError(e)
        }
      }
      // Acknowledge each import separately so a retry cannot resend earlier successes.
      for (const file of files) {
        try {
          const items = 'path' in file
            ? await importDroppedPaths<TransferItem>([file.path])
            : await uploadFilesWithProgress([file], 'outbound')
          if (!items.length) throw new Error(t.stageError)
          created.push(...items)
          sent.add(file)
        } catch (e) {
          failure ||= formatError(e)
        }
      }
      if (sent.size) setFiles(current => current.filter(file => !sent.has(file)))
      if (created.length) onSent(created, token)
      notify(failure ? `${t.sendFailed} · ${failure}` : t.quickSentToast)
    } finally {
      submitting.current = false
      onSendSettled?.(token)
      setSending(false)
    }
  }

  const hasText = draft.trim().length > 0

  return (
    <div className={`quick-send-bar${hovering ? ' is-staging' : ''}`} hidden={hidden}
      onKeyDown={e => {
        if (e.nativeEvent.isComposing) return
        if (e.key === 'Escape' && files.length && !sending) {
          e.preventDefault()
          e.stopPropagation()
          setFiles([])
          textareaRef.current?.focus()
        } else if (e.key === 'Enter' && !e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey
          && !(e.target as HTMLElement).closest('button')) {
          e.preventDefault()
          if (!e.repeat) void submit()
        }
      }}>
      {hovering && <div className="stage-hint" role="status">{t.dropTitle}</div>}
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
          placeholder={t.quickSendPlaceholder}
        />
        {hasText || files.length > 0 ? (
          <button
            type="button"
            className="btn btn-primary quick-send-submit"
            disabled={sending}
            onClick={() => void submit()}
          >
            {sending ? t.quickSendingBtn : files.length ? `${t.quickSendBtn} (${files.length})` : t.quickSendBtn}
          </button>
        ) : (
          focused && <kbd className="quick-send-hint">{t.quickSendHint}</kbd>
        )}
      </div>

      <button type="button" className="btn btn-secondary quick-file-btn" onClick={onPickFiles}>
        <Icon name="plus" size={14} />
        {t.quickSendFileBtn}
      </button>
      {files.length > 0 && (
        <div className="draft-files" tabIndex={0} role="group" aria-label={t.quickSendFileBtn}>
          {files.map(file => (
            <span className="draft-chip" key={fileKey(file)} title={'path' in file ? file.path : file.name}>
              <span>{file.name}</span>
              <small>{formatBytes('path' in file ? file.size_bytes : file.size)}</small>
              <button type="button" aria-label={`${t.removeAttachment} ${file.name}`} disabled={sending}
                onClick={() => {
                  setFiles(prev => prev.filter(f => f !== file))
                  textareaRef.current?.focus({ preventScroll: true })
                }}>
                <Icon name="close" size={12} />
              </button>
            </span>
          ))}
        </div>
      )}
    </div>
  )
})
