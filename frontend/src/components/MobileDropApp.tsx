import React, { useCallback, useEffect, useRef, useState } from 'react'
import {
  ApiError,
  apiFetch,
  copyTextCrossContext,
  fetchMyShortcutUrls,
  formatBytes,
  formatError,
  formatRelativeTime,
  getMobileToken,
  mediaUrl,
  setMobileToken,
  uploadFilesWithProgress,
  type RealtimeMessage,
  type ShortcutUrls,
  type TransferItem,
} from '../api'
import { Icon, kindIconName } from '../icons'
import { SlidingSegmented, useAnimatedPresence } from '../motion'

export function MobileDropApp() {
  const [paired, setPaired] = useState<boolean | null>(null)
  const [deviceName, setDeviceName] = useState('iPhone')
  const [codeDigits, setCodeDigits] = useState('')
  const [tokenInput, setTokenInput] = useState('')
  const [authBusy, setAuthBusy] = useState(false)
  const [tab, setTab] = useState<'send' | 'receive' | 'shortcut'>('send')
  const [outboundItems, setOutboundItems] = useState<TransferItem[]>([])
  const [recentSent, setRecentSent] = useState<TransferItem[]>([])
  const [shortcutUrls, setShortcutUrls] = useState<ShortcutUrls | null>(null)
  const [textDraft, setTextDraft] = useState('')
  const [uploading, setUploading] = useState(false)
  const [progress, setProgress] = useState(0)
  const [toast, setToast] = useState('')
  const [toastText, setToastText] = useState('')
  const toastPresence = useAnimatedPresence(Boolean(toast), 170)
  const fileInputRef = useRef<HTMLInputElement>(null)

  const notify = useCallback((msg: string) => {
    setToastText(msg)
    setToast(msg)
  }, [])

  useEffect(() => {
    if (!toast) return
    const t = window.setTimeout(() => setToast(''), 2600)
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

  const loadData = useCallback(async () => {
    const [outList, inList, urls] = await Promise.all([
      apiFetch<TransferItem[]>('/api/transfers?direction=outbound&limit=80'),
      apiFetch<TransferItem[]>('/api/transfers?direction=inbound&limit=20'),
      fetchMyShortcutUrls().catch(() => null),
    ])
    setOutboundItems(outList)
    setRecentSent(inList)
    if (urls) setShortcutUrls(urls)
  }, [])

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
          notify('配对成功，已可收发文件或复制快捷指令链接')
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

  // Real-time SSE sync on paired mobile page
  useEffect(() => {
    if (!paired) return
    const es = new EventSource('/api/events')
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
          } else {
            setOutboundItems(prev => prev.map(x => (x.id === msg.data.id ? msg.data : x)))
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
      notify('配对成功')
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
      notify('凭据验证成功')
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
      notify(`已传回电脑 ${items.length} 项`)
    } catch (err) {
      notify(formatError(err))
    } finally {
      setUploading(false)
      setProgress(0)
    }
  }

  async function handleSendText(e: React.FormEvent) {
    e.preventDefault()
    if (!textDraft.trim()) return
    try {
      const created = await apiFetch<TransferItem>('/api/transfers/text', {
        method: 'POST',
        body: JSON.stringify({ text: textDraft.trim(), direction: 'inbound', channel: 'pwa' }),
      })
      setTextDraft('')
      setRecentSent(prev => [created, ...prev.filter(x => x.id !== created.id)].slice(0, 20))
      notify('已发送到电脑剪贴板')
    } catch (err) {
      notify(formatError(err))
    }
  }

  if (paired === null) {
    return (
      <div className="mobile-container" style={{ paddingTop: 80, textAlign: 'center' }}>
        <p style={{ color: 'var(--ink-secondary)' }}>正在连接隔空快传…</p>
      </div>
    )
  }

  if (!paired) {
    return (
      <div className="mobile-container">
        <header className="mobile-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
            <div className="brand-squircle">
              <Icon name="airdrop" size={18} />
            </div>
            <div>
              <strong style={{ fontSize: 17 }}>隔空快传</strong>
              <small style={{ display: 'block', fontSize: 12, color: 'var(--ink-secondary)' }}>
                设备安全配对
              </small>
            </div>
          </div>
        </header>

        <section className="mobile-card">
          <h2 style={{ margin: '0 0 6px', fontSize: 16 }}>输入电脑端 6 位配对码</h2>
          <p style={{ margin: '0 0 16px', fontSize: 13, color: 'var(--ink-secondary)', lineHeight: 1.5 }}>
            在电脑端「隔空快传 → 设置」点击扫码配对或生成配对码，验证后本浏览器将持久保持连接。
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
              {authBusy ? '正在验证…' : '立即连接电脑'}
            </button>
          </form>

          <details style={{ marginTop: 16, fontSize: 12.5, color: 'var(--ink-secondary)' }}>
            <summary style={{ cursor: 'pointer' }}>使用已有设备长期凭据连接</summary>
            <form onSubmit={handleTokenSave} style={{ display: 'flex', gap: 8, marginTop: 10 }}>
              <input
                type="password"
                placeholder="粘贴 ab_ 开头凭据"
                value={tokenInput}
                onChange={e => setTokenInput(e.target.value)}
                style={{
                  flex: 1,
                  height: 38,
                  padding: '0 10px',
                  borderRadius: 9,
                  border: '1px solid var(--hairline-strong)',
                  background: 'var(--bg-canvas)',
                }}
              />
              <button className="btn btn-secondary" type="submit" style={{ height: 38 }}>
                验证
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

  const unackedCount = outboundItems.filter(i => !i.acknowledged_at).length

  return (
    <div className="mobile-container">
      <header className="mobile-header" style={{ flexWrap: 'wrap', gap: 10 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
          <div className="brand-squircle" style={{ width: 38, height: 38 }}>
            <Icon name="airdrop" size={20} />
          </div>
          <div>
            <strong style={{ fontSize: 17 }}>隔空快传</strong>
            <small style={{ display: 'block', fontSize: 12.5, color: 'var(--success)' }}>
              ● 已连接 · {deviceName}
            </small>
          </div>
        </div>

        <SlidingSegmented
          ariaLabel="收发与指令切换"
          value={tab}
          onChange={setTab}
          buttonStyle={{ height: 32, padding: '0 11px', fontSize: 13 }}
          options={[
            { value: 'send', label: '发往电脑' },
            { value: 'receive', label: `来自电脑${unackedCount > 0 ? ` (${unackedCount})` : ''}` },
            { value: 'shortcut', label: '快捷指令' },
          ]}
        />
      </header>

      <div key={tab} className="view-stage" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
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
                <Icon name="inbox" size={30} />
                <strong style={{ fontSize: 15 }}>
                  {uploading ? `正在高速上传 ${progress}%…` : '选择照片、视频或任意文件'}
                </strong>
                <small style={{ color: 'var(--ink-secondary)', fontSize: 12 }}>
                  原片画质直传 Windows · 自动置入电脑剪贴板
                </small>
              </button>

              <form onSubmit={handleSendText} style={{ marginTop: 14, display: 'flex', gap: 8 }}>
                <input
                  value={textDraft}
                  onChange={e => setTextDraft(e.target.value)}
                  placeholder="发送文字或链接到电脑剪贴板…"
                  style={{
                    flex: 1,
                    height: 42,
                    padding: '0 12px',
                    borderRadius: 10,
                    border: '1px solid var(--hairline-strong)',
                    background: 'var(--bg-canvas)',
                    fontSize: 14,
                  }}
                />
                <button
                  className="btn btn-primary"
                  type="submit"
                  disabled={!textDraft.trim()}
                  style={{ height: 42, padding: '0 16px', borderRadius: 10 }}
                >
                  发送
                </button>
              </form>
            </section>

            {recentSent.length > 0 && (
              <section className="mobile-card">
                <h3 style={{ margin: '0 0 8px', fontSize: 13.5, color: 'var(--ink-secondary)' }}>
                  最近已传到电脑
                </h3>
                {recentSent.slice(0, 8).map(item => (
                  <div className="mobile-item-row" key={item.id}>
                    <Icon name={kindIconName(item.kind)} size={19} />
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
                      <small style={{ fontSize: 11.5, color: 'var(--ink-secondary)' }}>
                        {formatBytes(item.size_bytes)} · {formatRelativeTime(item.created_at)}
                      </small>
                    </div>
                    <span style={{ fontSize: 11.5, color: 'var(--success)' }}>已送达</span>
                  </div>
                ))}
              </section>
            )}
          </>
        )}

        {tab === 'receive' && (
          <section className="mobile-card">
            <h3 style={{ margin: '0 0 10px', fontSize: 14 }}>电脑发来的文件与剪贴板</h3>
            {outboundItems.length === 0 ? (
              <p style={{ color: 'var(--ink-secondary)', textAlign: 'center', padding: '26px 0', fontSize: 13.5 }}>
                在电脑上拖入文件或按 Ctrl+V 投送后，这里会实时显示。
              </p>
            ) : (
              outboundItems.map(item => {
                const fullText = item.text_content ?? item.text_preview
                return (
                  <div className="mobile-item-row" key={item.id} style={{ alignItems: 'flex-start' }}>
                    <div
                      className="row-mini-thumb"
                      style={{ width: 40, height: 40, borderRadius: 9, marginTop: 2 }}
                    >
                      {item.kind === 'image' && item.has_preview ? (
                        <img src={mediaUrl('', item.id, 'preview')} alt="" />
                      ) : (
                        <Icon name={kindIconName(item.kind)} size={19} />
                      )}
                    </div>

                    <div style={{ flex: 1, minWidth: 0 }}>
                      <div style={{ fontWeight: 600, wordBreak: 'break-all', fontSize: 14 }}>{item.name}</div>
                      {(item.kind === 'text' || item.kind === 'code') && fullText && (
                        <div
                          style={{
                            marginTop: 6,
                            padding: '8px 10px',
                            borderRadius: 8,
                            background: 'var(--bg-canvas)',
                            border: '1px solid var(--hairline)',
                            fontSize: 12.5,
                            lineHeight: 1.55,
                            wordBreak: 'break-all',
                            userSelect: 'text',
                          }}
                        >
                          {fullText.slice(0, 320)}
                          {fullText.length > 320 ? '…' : ''}
                        </div>
                      )}
                      <small style={{ display: 'block', marginTop: 4, fontSize: 11.5, color: 'var(--ink-secondary)' }}>
                        {formatBytes(item.size_bytes)} · {formatRelativeTime(item.created_at)}
                      </small>
                    </div>

                    {(item.kind === 'text' || item.kind === 'code') && fullText ? (
                      <button
                        type="button"
                        className="btn btn-primary"
                        style={{ height: 34, borderRadius: 9, flexShrink: 0 }}
                        onClick={() => {
                          void copyTextCrossContext(fullText).then(ok => {
                            if (!ok) {
                              notify('请长按上方文字手动复制')
                              return
                            }
                            notify('已复制到 iPhone 剪贴板')
                            void apiFetch(`/api/transfers/${encodeURIComponent(item.id)}/ack`, {
                              method: 'POST',
                            }).catch(() => {})
                          })
                        }}
                      >
                        <Icon name="copy" size={14} />
                        复制
                      </button>
                    ) : (
                      <a
                        href={mediaUrl('', item.id, 'raw', true)}
                        download={item.name}
                        className="btn btn-primary"
                        style={{ height: 34, borderRadius: 9, textDecoration: 'none', flexShrink: 0 }}
                      >
                        <Icon name="download" size={14} />
                        保存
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
              <h3 style={{ margin: '0 0 6px', fontSize: 15 }}>免请求头快捷指令链接（一键复制）</h3>
              <p style={{ margin: 0, fontSize: 12.5, color: 'var(--ink-secondary)', lineHeight: 1.55 }}>
                凭据已内嵌在下方专属路径中，粘贴到「获取 URL 内容」后<strong>无需填写任何请求头</strong>。首次使用请确认 iPhone「设置 → App → 快捷指令 → 本地网络」已开启。
              </p>
            </div>

            {shortcutUrls ? (
              <div style={{ display: 'grid', gap: 10 }}>
                <button
                  type="button"
                  className="btn btn-primary"
                  style={{ height: 42, borderRadius: 10, width: '100%' }}
                  onClick={() =>
                    void copyTextCrossContext(shortcutUrls.send_url).then(ok =>
                      notify(ok ? '已复制「发往电脑」专属链接' : '复制失败，请重试'),
                    )
                  }
                >
                  <Icon name="copy" size={15} />
                  复制「发往电脑」链接 (POST)
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  style={{ height: 42, borderRadius: 10, width: '100%' }}
                  onClick={() =>
                    void copyTextCrossContext(shortcutUrls.pull_url).then(ok =>
                      notify(ok ? '已复制「获取电脑文件」专属链接' : '复制失败，请重试'),
                    )
                  }
                >
                  <Icon name="copy" size={15} />
                  复制「获取电脑文件」链接 (GET)
                </button>
              </div>
            ) : (
              <p style={{ fontSize: 13, color: 'var(--ink-secondary)', margin: 0 }}>
                正在生成当前设备专属链接…
              </p>
            )}

            <div
              style={{
                padding: 12,
                borderRadius: 10,
                background: 'var(--bg-canvas)',
                border: '1px solid var(--hairline)',
                fontSize: 12.5,
                lineHeight: 1.65,
              }}
            >
              <strong>精确填法速查：</strong>
              <ol style={{ margin: '6px 0 0', paddingLeft: 18 }}>
                <li>
                  <strong>发往电脑（最省事法）：</strong>在快捷指令列表长按你现有的<strong>「扔进报销箱」→ 复制副本</strong>，只把里面的 URL 替换成上方复制的 <code>.../send</code> 链接即可（连头部和表单都不用动）！若新建，请务必像「扔进报销箱」一样外层加<strong>「重复［输入快捷指令的信息］中的每一项」</strong>，表单文件字段绑定<strong>「重复项目」</strong>。
                </li>
                <li>
                  <strong>获取电脑文件：</strong>动作「获取 URL 内容」粘贴上方拉取链接（方法 <code>GET</code>，头部留空）→ 如果「文件大小 大于 0」→「存储文件」到文件夹。
                </li>
              </ol>
            </div>
          </section>
        )}
      </div>

      {getMobileToken() && (
        <div style={{ textAlign: 'center', marginTop: 4 }}>
          <button
            type="button"
            style={{ fontSize: 12.5, color: 'var(--ink-tertiary)' }}
            onClick={() => {
              setShortcutUrls(null)
              setMobileToken('')
              setPaired(false)
            }}
          >
            退出当前设备连接
          </button>
        </div>
      )}

      {toastPresence.mounted && (
        <div className={`toast-pill ${toastPresence.stage}`}>{toastText}</div>
      )}
    </div>
  )
}
