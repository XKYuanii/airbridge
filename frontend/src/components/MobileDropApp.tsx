import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  ApiError,
  apiFetch,
  copyTextCrossContext,
  fetchMyShortcutUrls,
  fetchTransferFullText,
  formatBytes,
  formatError,
  formatRelativeTime,
  logoutMobileSession,
  mediaUrl,
  setMobileToken,
  uploadFilesWithProgress,
  type RealtimeMessage,
  type ShortcutUrls,
  type TransferItem,
} from '../api'
import { Icon, kindIconName } from '../icons'
import { getInitialMobileLang, setMobileUiLang, type UiLang } from '../i18n'
import { SlidingSegmented, useAnimatedPresence } from '../motion'

export function MobileDropApp() {
  const [lang, setLang] = useState<UiLang>(() => getInitialMobileLang())
  const isEn = lang === 'en'
  const [paired, setPaired] = useState<boolean | null>(null)
  const [deviceName, setDeviceName] = useState('iPhone')
  const [codeDigits, setCodeDigits] = useState('')
  const [tokenInput, setTokenInput] = useState('')
  const [authBusy, setAuthBusy] = useState(false)
  const [tab, setTab] = useState<'send' | 'receive' | 'shortcut'>('send')
  const [outboundItems, setOutboundItems] = useState<TransferItem[]>([])
  const [recentSent, setRecentSent] = useState<TransferItem[]>([])
  const [shortcutUrls, setShortcutUrls] = useState<ShortcutUrls | null>(null)
  const [shortcutFailed, setShortcutFailed] = useState(false)
  const [textDraft, setTextDraft] = useState('')
  const [sendingText, setSendingText] = useState(false)
  const [copyingId, setCopyingId] = useState<string | null>(null)
  const [uploading, setUploading] = useState(false)
  const [progress, setProgress] = useState(0)
  const [toast, setToast] = useState('')
  const [toastText, setToastText] = useState('')
  const toastPresence = useAnimatedPresence(Boolean(toast), 130)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const textRevRef = useRef(0)
  const unackedCount = useMemo(
    () => outboundItems.reduce((acc, i) => (i.acknowledged_at ? acc : acc + 1), 0),
    [outboundItems],
  )

  const notify = useCallback((msg: string) => {
    setToastText(msg)
    setToast(msg)
  }, [])

  useEffect(() => {
    if (!toast) return
    const t = window.setTimeout(() => setToast(''), 2200)
    return () => window.clearTimeout(t)
  }, [toast])

  useEffect(() => {
    document.body.className = 'mobile-mode'
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    const apply = () => document.documentElement.setAttribute('data-theme', mq.matches ? 'dark' : 'light')
    apply()
    mq.addEventListener('change', apply)
    return () => mq.removeEventListener('change', apply)
  }, [])

  const loadShortcutUrls = useCallback(async () => {
    setShortcutFailed(false)
    try {
      const urls = await fetchMyShortcutUrls()
      setShortcutUrls(urls)
    } catch {
      setShortcutFailed(true)
    }
  }, [])

  const loadData = useCallback(async () => {
    const [outList, inList] = await Promise.all([
      apiFetch<TransferItem[]>('/api/transfers?direction=outbound&limit=80'),
      apiFetch<TransferItem[]>('/api/transfers?direction=inbound&limit=20'),
    ])
    setOutboundItems(outList)
    setRecentSent(inList)
    void loadShortcutUrls()
  }, [loadShortcutUrls])

  useEffect(() => {
    async function bootstrap() {
      const params = new URLSearchParams(window.location.search)
      const urlCode = params.get('code')?.trim()
      if (urlCode && /^\d{6}$/.test(urlCode)) {
        try {
          const res = await apiFetch<{ token: string; device: { name: string } }>(
            '/api/devices/exchange',
            {
              method: 'POST',
              body: JSON.stringify({ code: urlCode }),
            },
          )
          setMobileToken(res.token)
          setDeviceName(res.device.name)
          window.history.replaceState({}, '', window.location.pathname)
          setPaired(true)
          await loadData()
          return
        } catch (e) {
          notify(formatError(e))
        }
      }

      try {
        const session = await apiFetch<{ authenticated: boolean; device?: { name: string } }>(
          '/api/session',
        )
        if (session.authenticated) {
          if (session.device?.name) setDeviceName(session.device.name)
          setPaired(true)
          await loadData()
          return
        }
      } catch (e) {
        if (e instanceof ApiError && e.status === 401) {
          setPaired(false)
          return
        }
      }
      setPaired(false)
    }
    void bootstrap()
  }, [loadData, notify])

  useEffect(() => {
    if (!paired) return
    let connectedOnce = false
    const es = new EventSource('/api/events')
    es.onopen = () => {
      if (connectedOnce) {
        void loadData()
      }
      connectedOnce = true
    }
    es.onmessage = ev => {
      try {
        const msg = JSON.parse(ev.data) as RealtimeMessage
        if (msg.event === 'transfer_added') {
          if (msg.data.direction === 'outbound') {
            setOutboundItems(prev => [msg.data, ...prev.filter(x => x.id !== msg.data.id)])
          } else {
            setRecentSent(prev => [msg.data, ...prev.filter(x => x.id !== msg.data.id)].slice(0, 20))
          }
        } else if (msg.event === 'transfer_updated') {
          if (msg.data.archived_at) {
            setOutboundItems(prev => prev.filter(x => x.id !== msg.data.id))
            setRecentSent(prev => prev.filter(x => x.id !== msg.data.id))
          } else if (msg.data.direction === 'outbound') {
            setOutboundItems(prev => {
              const exists = prev.some(x => x.id === msg.data.id)
              const next = exists
                ? prev.map(x => (x.id === msg.data.id ? msg.data : x))
                : [msg.data, ...prev]
              return next.sort((a, b) => {
                if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
                if (a.created_at !== b.created_at) return b.created_at.localeCompare(a.created_at)
                return b.id.localeCompare(a.id)
              })
            })
          } else {
            setRecentSent(prev => {
              const exists = prev.some(x => x.id === msg.data.id)
              const next = exists
                ? prev.map(x => (x.id === msg.data.id ? msg.data : x))
                : [msg.data, ...prev]
              return next
                .sort((a, b) => b.created_at.localeCompare(a.created_at) || b.id.localeCompare(a.id))
                .slice(0, 20)
            })
          }
        } else if (msg.event === 'transfer_deleted') {
          setOutboundItems(prev => prev.filter(x => x.id !== msg.data.id))
          setRecentSent(prev => prev.filter(x => x.id !== msg.data.id))
        } else if (msg.event === 'transfers_batch_changed') {
          void loadData()
        }
      } catch {
        // ignore heartbeat
      }
    }
    return () => es.close()
  }, [loadData, paired])

  async function handleRedeem(e: React.FormEvent) {
    e.preventDefault()
    if (authBusy || !/^\d{6}$/.test(codeDigits)) return
    setAuthBusy(true)
    try {
      const res = await apiFetch<{ token: string; device: { name: string } }>(
        '/api/devices/exchange',
        {
          method: 'POST',
          body: JSON.stringify({ code: codeDigits }),
        },
      )
      setMobileToken(res.token)
      setDeviceName(res.device.name)
      setPaired(true)
      await loadData()
      notify(isEn ? 'Paired' : '已配对')
    } catch (err) {
      notify(formatError(err))
    } finally {
      setAuthBusy(false)
    }
  }

  async function handleTokenSave(e: React.FormEvent) {
    e.preventDefault()
    const clean = tokenInput.trim()
    if (!clean || authBusy) return
    setAuthBusy(true)
    try {
      setMobileToken(clean)
      const session = await apiFetch<{ device?: { name: string } }>('/api/session')
      if (session.device?.name) setDeviceName(session.device.name)
      setPaired(true)
      await loadData()
      notify(isEn ? 'Connected' : '已连接')
    } catch (err) {
      setMobileToken('')
      notify(formatError(err))
    } finally {
      setAuthBusy(false)
    }
  }

  async function handleFilesChosen(e: React.ChangeEvent<HTMLInputElement>) {
    const files = Array.from(e.target.files || [])
    e.target.value = ''
    if (!files.length) return
    setUploading(true)
    setProgress(0)
    try {
      const items = await uploadFilesWithProgress(files, 'inbound', (loaded, total) => {
        setProgress(Math.round((loaded / Math.max(1, total)) * 100))
      })
      setRecentSent(prev => [...items, ...prev].slice(0, 20))
      notify(isEn ? `Sent ${items.length} item(s) to PC` : `已传回电脑 ${items.length} 项`)
    } catch (err) {
      notify(formatError(err))
    } finally {
      setUploading(false)
      setProgress(0)
    }
  }

  async function handleSendText(e: React.FormEvent) {
    e.preventDefault()
    const clean = textDraft.trim()
    if (!clean || sendingText) return
    const submittedRev = textRevRef.current
    setSendingText(true)
    try {
      const created = await apiFetch<TransferItem>('/api/transfers/text', {
        method: 'POST',
        body: JSON.stringify({ text: clean, direction: 'inbound', channel: 'pwa' }),
      })
      if (textRevRef.current === submittedRev) {
        setTextDraft('')
      }
      setRecentSent(prev => [created, ...prev.filter(x => x.id !== created.id)].slice(0, 20))
      notify(isEn ? 'Sent to PC' : '已发送到电脑')
    } catch (err) {
      notify(formatError(err))
    } finally {
      setSendingText(false)
    }
  }

  async function handleCopyOutboundText(item: TransferItem) {
    // If full text is inline, copy synchronously inside tap gesture; if >64 KiB, fetch full text first!
    if (item.text_content !== null) {
      const ok = await copyTextCrossContext(item.text_content)
      if (!ok) {
        notify(isEn ? 'Long-press the text above to copy manually' : '请长按上方文字手动复制')
        return
      }
      notify(isEn ? 'Copied to clipboard' : '已复制到剪贴板')
      void apiFetch(`/api/transfers/${encodeURIComponent(item.id)}/ack`, { method: 'POST' }).catch(() => {})
      return
    }

    setCopyingId(item.id)
    try {
      const full = await fetchTransferFullText(item.id)
      // Cache fetched text_content on item so second tap (if Safari requires sync gesture) succeeds immediately!
      setOutboundItems(prev => prev.map(x => (x.id === item.id ? { ...x, text_content: full } : x)))
      const ok = await copyTextCrossContext(full)
      if (!ok) {
        notify(isEn ? 'Full text loaded — tap Copy once more' : '完整正文已加载，请再点一次「复制」')
        return
      }
      notify(isEn ? 'Copied full text' : '已复制完整文本')
      void apiFetch(`/api/transfers/${encodeURIComponent(item.id)}/ack`, { method: 'POST' }).catch(() => {})
    } catch (err) {
      notify(formatError(err))
    } finally {
      setCopyingId(null)
    }
  }

  function toggleMobileLang() {
    const next: UiLang = lang === 'en' ? 'zh' : 'en'
    setMobileUiLang(next)
    setLang(next)
  }

  if (paired === null) {
    return (
      <div className="mobile-container" style={{ paddingTop: 80, textAlign: 'center' }}>
        <p style={{ color: 'var(--ink-secondary)' }}>
          {isEn ? 'Connecting to AirBridge…' : '正在连接隔空快传…'}
        </p>
      </div>
    )
  }

  if (!paired) {
    return (
      <div className="mobile-container">
        <header className="mobile-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
            <div className="brand-squircle" style={{ width: 32, height: 32, borderRadius: 8 }}>
              <Icon name="airdrop" size={17} />
            </div>
            <div>
              <strong style={{ fontSize: 17 }}>{isEn ? 'AirBridge' : '隔空快传'}</strong>
              <small style={{ display: 'block', fontSize: 12, color: 'var(--ink-secondary)' }}>
                {isEn ? 'Secure Device Pairing' : '设备安全配对'}
              </small>
            </div>
          </div>
          <button
            type="button"
            className="subtle-action-btn"
            style={{ height: 32, padding: '0 10px' }}
            onClick={toggleMobileLang}
          >
            {isEn ? '中文' : 'EN'}
          </button>
        </header>

        <section className="mobile-card">
          <h2 style={{ margin: '0 0 6px', fontSize: 16 }}>
            {isEn ? 'Enter 6-Digit Pairing Code' : '输入电脑端 6 位配对码'}
          </h2>
          <p style={{ margin: '0 0 16px', fontSize: 13, color: 'var(--ink-secondary)', lineHeight: 1.5 }}>
            {isEn
              ? 'Open AirBridge → Settings on your PC and click Scan QR to generate a code.'
              : '在电脑端「隔空快传 → 设置」点击扫码配对或生成配对码，验证后持久保持连接。'}
          </p>
          <form onSubmit={handleRedeem} style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            <input
              inputMode="numeric"
              autoComplete="one-time-code"
              pattern="[0-9]{6}"
              maxLength={6}
              placeholder="000000"
              value={codeDigits}
              onChange={e => setCodeDigits(e.target.value.replace(/\D/g, ''))}
              style={{
                height: 52,
                fontSize: 26,
                fontFamily: 'var(--font-mono)',
                letterSpacing: '0.28em',
                textAlign: 'center',
                borderRadius: 12,
                border: '1.5px solid var(--hairline-strong)',
                background: 'var(--bg-canvas)',
              }}
            />
            <button
              className="btn btn-primary"
              type="submit"
              disabled={authBusy || codeDigits.length !== 6}
              style={{ height: 46, borderRadius: 12, fontSize: 15 }}
            >
              {authBusy ? (isEn ? 'Verifying…' : '正在验证…') : isEn ? 'Connect to PC' : '连接电脑'}
            </button>
          </form>

          <details style={{ marginTop: 16, fontSize: 12.5, color: 'var(--ink-secondary)' }}>
            <summary style={{ cursor: 'pointer', padding: '4px 0' }}>
              {isEn ? 'Connect with an existing device token' : '使用已有设备凭据连接'}
            </summary>
            <form onSubmit={handleTokenSave} style={{ display: 'flex', gap: 8, marginTop: 10 }}>
              <input
                type="password"
                placeholder={isEn ? 'Paste ab_ token' : '粘贴 ab_ 开头凭据'}
                value={tokenInput}
                onChange={e => setTokenInput(e.target.value)}
                style={{
                  flex: 1,
                  height: 44,
                  padding: '0 12px',
                  borderRadius: 10,
                  border: '1px solid var(--hairline-strong)',
                  background: 'var(--bg-canvas)',
                  fontSize: 16,
                }}
              />
              <button className="btn btn-secondary" type="submit" style={{ height: 44, padding: '0 16px' }}>
                {isEn ? 'Verify' : '验证'}
              </button>
            </form>
          </details>
        </section>

        {toastPresence.mounted && (
          <div className={`toast-pill ${toastPresence.stage}`}>{toastText}</div>
        )}
      </div>
    )
  }

  return (
    <div className="mobile-container">
      <header className="mobile-header" style={{ flexDirection: 'column', alignItems: 'stretch', gap: 12 }}>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
            <div className="brand-squircle" style={{ width: 34, height: 34, borderRadius: 9 }}>
              <Icon name="airdrop" size={18} />
            </div>
            <div>
              <strong style={{ fontSize: 17 }}>{isEn ? 'AirBridge' : '隔空快传'}</strong>
              <small style={{ display: 'block', fontSize: 12.5, color: 'var(--success)' }}>
                ● {isEn ? 'Connected' : '已连接'} · {deviceName}
              </small>
            </div>
          </div>

          <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
            <button
              type="button"
              className="subtle-action-btn"
              style={{ height: 34, padding: '0 8px' }}
              onClick={toggleMobileLang}
            >
              {isEn ? '中文' : 'EN'}
            </button>
            <button
              type="button"
              className="subtle-action-btn"
              style={{ height: 34, padding: '0 10px' }}
              onClick={() => {
                void logoutMobileSession().finally(() => {
                  setShortcutUrls(null)
                  setPaired(false)
                })
              }}
            >
              {isEn ? 'Disconnect' : '断开'}
            </button>
          </div>
        </div>

        <SlidingSegmented
          ariaLabel={isEn ? 'Switch mode' : '收发与指令切换'}
          value={tab}
          onChange={setTab}
          buttonStyle={{ height: 38, padding: '0 12px', fontSize: 14 }}
          options={[
            { value: 'send', label: isEn ? 'Send to PC' : '发往电脑' },
            {
              value: 'receive',
              label: isEn
                ? `From PC${unackedCount > 0 ? ` (${unackedCount})` : ''}`
                : `来自电脑${unackedCount > 0 ? ` (${unackedCount})` : ''}`,
            },
            { value: 'shortcut', label: isEn ? 'Shortcuts' : '快捷指令' },
          ]}
        />
      </header>

      <div key={tab} className="view-stage" style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
        {tab === 'send' && (
          <>
            <section className="mobile-card">
              <input
                ref={fileInputRef}
                type="file"
                multiple
                hidden
                onChange={handleFilesChosen}
              />
              <button
                type="button"
                className="mobile-big-drop"
                disabled={uploading}
                onClick={() => fileInputRef.current?.click()}
              >
                <Icon name="inbox" size={28} />
                <strong style={{ fontSize: 15 }}>
                  {uploading
                    ? isEn
                      ? `Uploading ${progress}%…`
                      : `正在上传 ${progress}%…`
                    : isEn
                      ? 'Choose Photos, Videos, or Files'
                      : '选择照片、视频或文件'}
                </strong>
                <small style={{ color: 'var(--ink-secondary)', fontSize: 12.5 }}>
                  {isEn ? 'Original quality LAN transfer' : '原画质直传'}
                </small>
              </button>

              <form onSubmit={handleSendText} style={{ marginTop: 14, display: 'flex', gap: 8 }}>
                <input
                  value={textDraft}
                  onChange={e => {
                    textRevRef.current += 1
                    setTextDraft(e.target.value)
                  }}
                  placeholder={isEn ? 'Send text or link to PC…' : '发送文字或链接到电脑…'}
                  style={{
                    flex: 1,
                    height: 44,
                    padding: '0 12px',
                    borderRadius: 10,
                    border: '1px solid var(--hairline-strong)',
                    background: 'var(--bg-canvas)',
                    fontSize: 16,
                  }}
                />
                <button
                  className="btn btn-primary"
                  type="submit"
                  disabled={!textDraft.trim() || sendingText}
                  style={{ height: 44, padding: '0 18px', borderRadius: 10, fontSize: 15 }}
                >
                  {isEn ? 'Send' : '发送'}
                </button>
              </form>
            </section>

            {recentSent.length > 0 && (
              <section className="mobile-card">
                <h3 style={{ margin: '0 0 6px', fontSize: 13, color: 'var(--ink-secondary)' }}>
                  {isEn ? 'Recently Sent to PC' : '最近已传到电脑'}
                </h3>
                {recentSent.slice(0, 8).map(item => (
                  <div className="mobile-item-row" key={item.id}>
                    <Icon name={kindIconName(item.kind)} size={18} />
                    <div style={{ flex: 1, minWidth: 0 }}>
                      <div
                        style={{
                          fontWeight: 560,
                          whiteSpace: 'nowrap',
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                        }}
                      >
                        {item.name}
                      </div>
                      <small style={{ fontSize: 12, color: 'var(--ink-secondary)' }}>
                        {formatBytes(item.size_bytes)} · {formatRelativeTime(item.created_at, lang)}
                      </small>
                    </div>
                  </div>
                ))}
              </section>
            )}
          </>
        )}

        {tab === 'receive' && (
          <section className="mobile-card">
            <h3 style={{ margin: '0 0 8px', fontSize: 14 }}>
              {isEn ? 'Files & Text from PC' : '电脑发来的文件与文本'}
            </h3>
            {outboundItems.length === 0 ? (
              <p style={{ color: 'var(--ink-secondary)', textAlign: 'center', padding: '24px 0', fontSize: 13.5 }}>
                {isEn
                  ? 'Files and text sent from your PC appear here in real time.'
                  : '电脑上发送文件或文字后，这里会实时显示。'}
              </p>
            ) : (
              outboundItems.map(item => {
                const isTextLike = item.kind === 'text' || item.kind === 'code'
                const previewSnippet = item.text_content ?? item.text_preview
                return (
                  <div className="mobile-item-row" key={item.id} style={{ alignItems: 'flex-start' }}>
                    <div
                      className="row-mini-thumb"
                      style={{ width: 38, height: 38, borderRadius: 8, marginTop: 2 }}
                    >
                      {item.kind === 'image' && item.has_preview ? (
                        <img src={mediaUrl('', item.id, 'thumb')} alt="" loading="lazy" decoding="async" />
                      ) : (
                        <Icon name={kindIconName(item.kind)} size={18} />
                      )}
                    </div>

                    <div style={{ flex: 1, minWidth: 0 }}>
                      <div style={{ fontWeight: 600, wordBreak: 'break-all', fontSize: 14 }}>{item.name}</div>
                      {isTextLike && previewSnippet && (
                        <div className="mobile-text-clamp">
                          {previewSnippet}
                        </div>
                      )}
                      <small style={{ display: 'block', marginTop: 4, fontSize: 12, color: 'var(--ink-secondary)' }}>
                        {formatBytes(item.size_bytes)} · {formatRelativeTime(item.created_at, lang)}
                      </small>
                    </div>

                    {isTextLike ? (
                      <button
                        type="button"
                        className="btn btn-primary"
                        disabled={copyingId === item.id}
                        style={{ height: 40, padding: '0 14px', borderRadius: 9, flexShrink: 0 }}
                        onClick={() => void handleCopyOutboundText(item)}
                      >
                        <Icon name="copy" size={14} />
                        {copyingId === item.id ? (isEn ? 'Loading' : '加载中') : isEn ? 'Copy' : '复制'}
                      </button>
                    ) : (
                      <a
                        href={mediaUrl('', item.id, 'raw', true)}
                        download={item.name}
                        className="btn btn-primary"
                        style={{ height: 40, padding: '0 14px', borderRadius: 9, textDecoration: 'none', flexShrink: 0 }}
                      >
                        <Icon name="download" size={14} />
                        {isEn ? 'Save' : '保存'}
                      </a>
                    )}
                  </div>
                )
              })
            )}
          </section>
        )}

        {tab === 'shortcut' && (
          <section className="mobile-card" style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
            <div>
              <h3 style={{ margin: '0 0 6px', fontSize: 15 }}>
                {isEn ? 'Zero-Header iOS Shortcut URLs' : '免请求头快捷指令链接'}
              </h3>
              {isEn ? (
                <p style={{ margin: 0, fontSize: 13, color: 'var(--ink-secondary)', lineHeight: 1.55 }}>
                  Your token is embedded in the URL path—paste into <em>Get Contents of URL</em> with <strong>Headers left empty</strong>. Ensure iPhone Settings → Apps → Shortcuts → Local Network is enabled.
                </p>
              ) : (
                <p style={{ margin: 0, fontSize: 13, color: 'var(--ink-secondary)', lineHeight: 1.55 }}>
                  凭据已内嵌在下方路径中，粘贴到「获取 URL 内容」后<strong>无需填写任何请求头</strong>。首次使用请确认 iPhone「设置 → App → 快捷指令 → 本地网络」已开启。
                </p>
              )}
            </div>

            {shortcutUrls ? (
              <div style={{ display: 'grid', gap: 10 }}>
                <button
                  type="button"
                  className="btn btn-primary"
                  style={{ height: 44, borderRadius: 10, width: '100%', fontSize: 14 }}
                  onClick={() =>
                    void copyTextCrossContext(shortcutUrls.send_url).then(ok =>
                      notify(
                        isEn
                          ? ok
                            ? 'Copied "Send to PC" URL'
                            : 'Copy failed'
                          : ok
                            ? '已复制「发往电脑」链接'
                            : '复制失败',
                      ),
                    )
                  }
                >
                  <Icon name="copy" size={15} />
                  {isEn ? 'Copy "Send to PC" URL' : '复制「发往电脑」链接'}
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  style={{ height: 44, borderRadius: 10, width: '100%', fontSize: 14 }}
                  onClick={() =>
                    void copyTextCrossContext(shortcutUrls.pull_url).then(ok =>
                      notify(
                        isEn
                          ? ok
                            ? 'Copied "Pull from PC" URL'
                            : 'Copy failed'
                          : ok
                            ? '已复制「获取电脑文件」链接'
                            : '复制失败',
                      ),
                    )
                  }
                >
                  <Icon name="copy" size={15} />
                  {isEn ? 'Copy "Pull from PC" URL' : '复制「获取电脑文件」链接'}
                </button>
              </div>
            ) : shortcutFailed ? (
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                <span style={{ fontSize: 13, color: 'var(--danger)' }}>
                  {isEn ? 'Failed to fetch shortcut URLs' : '获取专属链接失败，请检查网络连接'}
                </span>
                <button type="button" className="btn btn-secondary" onClick={() => void loadShortcutUrls()}>
                  {isEn ? 'Retry' : '重试'}
                </button>
              </div>
            ) : (
              <p style={{ fontSize: 13, color: 'var(--ink-secondary)', margin: 0 }}>
                {isEn ? 'Generating device shortcut URLs…' : '正在生成当前设备专属链接…'}
              </p>
            )}

            <details className="apple-disclosure">
              <summary className="apple-disclosure-summary" style={{ padding: '10px 12px' }}>
                <div>
                  <strong style={{ fontSize: 13 }}>
                    {isEn ? 'Shortcut Setup Steps' : '查看快捷指令配置步骤'}
                  </strong>
                </div>
                <Icon name="chevronRight" size={14} className="disclosure-chevron" />
              </summary>
              <div className="apple-disclosure-body" style={{ fontSize: 12.5, lineHeight: 1.6 }}>
                {isEn ? (
                  <ol style={{ margin: 0, paddingLeft: 18 }}>
                    <li>
                      <strong>Send to PC:</strong> Wrap Share Sheet input in <strong>Repeat with Each</strong>, add <em>Get Contents of URL</em> inside (method <code>POST</code>, Headers empty, Form file field <code>file</code> = <strong>Repeat Item</strong>).
                    </li>
                    <li>
                      <strong>Pull from PC:</strong> <em>Get Contents of URL</em> (method <code>GET</code>, Headers empty) → If File Size &gt; 0 → <em>Save File</em>.
                    </li>
                  </ol>
                ) : (
                  <ol style={{ margin: 0, paddingLeft: 18 }}>
                    <li>
                      <strong>发往电脑：</strong>共享表单输入外层加<strong>「重复每一项」</strong>，内部放「获取 URL 内容」（方法 <code>POST</code>，头部留空，表单文件字段绑定<strong>「重复项目」</strong>）。
                    </li>
                    <li>
                      <strong>获取电脑文件：</strong>「获取 URL 内容」粘贴拉取链接（方法 <code>GET</code>，头部留空）→ 如果「文件大小 大于 0」→「存储文件」。
                    </li>
                  </ol>
                )}
              </div>
            </details>
          </section>
        )}
      </div>

      {toastPresence.mounted && (
        <div className={`toast-pill ${toastPresence.stage}`}>{toastText}</div>
      )}
    </div>
  )
}
