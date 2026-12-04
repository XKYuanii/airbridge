import React, { useCallback, useEffect, useState } from 'react'
import {
  apiBase,
  apiFetch,
  copyTextCrossContext,
  formatError,
  issueShortcutToken,
  patchSettingsQueued,
  TRADITIONAL_PALETTES,
  type AppSettings,
  type DeviceRecord,
  type IssuedShortcutToken,
  type ServerStatus,
  type ShortcutsGuide,
} from '../api'
import {
  getAutostart,
  isTauriDesktop,
  openSaveDir,
  pickSaveDir,
  setAutostart,
} from '../desktop'
import { Icon } from '../icons'
import { SlidingSegmented, SmoothCollapse } from '../motion'

interface SettingsPaneProps {
  settings: AppSettings
  status: ServerStatus | null
  highlightPairing?: boolean
  onSettingsChanged: (next: AppSettings) => void
  onStatusReload: () => Promise<void>
  notify: (msg: string) => void
}

interface PairingPanelState {
  deviceId: string
  title: string
  code: string
  qrSvg: string
  primaryToken?: string
}

function formatFolderSummary(fullPath: string): { shortName: string; full: string } {
  const clean = fullPath.replace(/[\\/]+$/, '')
  const parts = clean.split(/[\\/]/)
  const last = parts[parts.length - 1] || clean
  const parent = parts.length >= 2 ? parts[parts.length - 2] : ''
  return {
    shortName: parent ? `${parent}\\${last}` : last,
    full: fullPath,
  }
}

export function SettingsPane({
  settings,
  status,
  highlightPairing,
  onSettingsChanged,
  onStatusReload,
  notify,
}: SettingsPaneProps) {
  const [devices, setDevices] = useState<DeviceRecord[]>([])
  const [guide, setGuide] = useState<ShortcutsGuide | null>(null)
  const [newDeviceName, setNewDeviceName] = useState('')
  const [pairingPanel, setPairingPanel] = useState<PairingPanelState | null>(null)
  const [issuedShortcut, setIssuedShortcut] = useState<{
    deviceId: string
    deviceName: string
    urls: IssuedShortcutToken
  } | null>(null)
  const [autostart, setAutostartState] = useState(false)
  const [barkDraft, setBarkDraft] = useState(settings.bark_url)
  const [tailscaleDraft, setTailscaleDraft] = useState(settings.tailscale_domain)
  const [busy, setBusy] = useState(false)
  const [highlightLanRow, setHighlightLanRow] = useState(false)
  const pairingRef = React.useRef<HTMLDivElement>(null)
  const lanRowRef = React.useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!pairingPanel) return
    const raf = window.requestAnimationFrame(() => {
      pairingRef.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
    })
    return () => window.cancelAnimationFrame(raf)
  }, [pairingPanel])

  useEffect(() => {
    if (!highlightLanRow) return
    const t = window.setTimeout(() => setHighlightLanRow(false), 900)
    return () => window.clearTimeout(t)
  }, [highlightLanRow])

  // Refresh open pairing QR automatically whenever LAN / Tailscale reachability or endpoint changes!
  useEffect(() => {
    if (!pairingPanel) return
    const canReach = Boolean(status?.listening_lan || settings.tailscale_domain.trim())
    if (!canReach) return
    let cancelled = false
    void fetchQrSvg(pairingPanel.deviceId, pairingPanel.code)
      .then(svg => {
        if (!cancelled && svg && svg !== pairingPanel.qrSvg) {
          setPairingPanel(prev => (prev ? { ...prev, qrSvg: svg } : null))
        }
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [
    pairingPanel?.code,
    pairingPanel?.deviceId,
    pairingPanel?.qrSvg,
    settings.tailscale_domain,
    status?.drop_url,
    status?.listening_lan,
  ])

  useEffect(() => {
    setBarkDraft(settings.bark_url)
    setTailscaleDraft(settings.tailscale_domain)
  }, [settings.bark_url, settings.tailscale_domain])

  const loadDeviceAndGuide = useCallback(async () => {
    try {
      const [devRes, guideRes] = await Promise.all([
        apiFetch<{ devices: DeviceRecord[] }>('/api/devices'),
        apiFetch<ShortcutsGuide>('/api/shortcuts/guide'),
      ])
      setDevices(devRes.devices)
      setGuide(guideRes)
    } catch (e) {
      notify(formatError(e))
    }
  }, [notify])

  useEffect(() => {
    void loadDeviceAndGuide()
    if (isTauriDesktop()) {
      void getAutostart().then(setAutostartState).catch(() => {})
    }
  }, [loadDeviceAndGuide])

  async function fetchQrSvg(deviceId: string, code: string): Promise<string> {
    const { base, headers } = await apiBase()
    const res = await fetch(
      `${base}/api/devices/${encodeURIComponent(deviceId)}/qr?code=${encodeURIComponent(code)}`,
      { headers },
    )
    return res.ok ? await res.text() : ''
  }

  async function handleCreateDevice(e: React.FormEvent) {
    e.preventDefault()
    if (busy) return
    const targetName = newDeviceName.trim() || '我的 iPhone'
    setBusy(true)
    try {
      const res = await apiFetch<{
        device: DeviceRecord
        token: string
        pairing_code: string
      }>('/api/devices', {
        method: 'POST',
        body: JSON.stringify({ name: targetName }),
      })
      const [qrSvg, scUrls] = await Promise.all([
        fetchQrSvg(res.device.device_id, res.pairing_code).catch(() => ''),
        issueShortcutToken(res.device.device_id).catch(() => null),
      ])
      setNewDeviceName('')
      await loadDeviceAndGuide()
      await onStatusReload()
      setPairingPanel({
        deviceId: res.device.device_id,
        title: res.device.name,
        code: res.pairing_code,
        qrSvg,
        primaryToken: res.token,
      })
      if (scUrls) {
        setIssuedShortcut({
          deviceId: res.device.device_id,
          deviceName: res.device.name,
          urls: scUrls,
        })
      }
      notify(`已为「${res.device.name}」生成配对码`)
    } catch (err) {
      notify(formatError(err))
    } finally {
      setBusy(false)
    }
  }

  async function handleRefreshPairCode(dev: DeviceRecord) {
    if (busy) return
    if (pairingPanel?.deviceId === dev.device_id) {
      setPairingPanel(null)
      return
    }
    setBusy(true)
    try {
      const res = await apiFetch<{ code: string }>(
        `/api/devices/${encodeURIComponent(dev.device_id)}/pairing-code`,
        { method: 'POST' },
      )
      const qrSvg = await fetchQrSvg(dev.device_id, res.code).catch(() => '')
      setPairingPanel({
        deviceId: dev.device_id,
        title: dev.name,
        code: res.code,
        qrSvg,
      })
    } catch (err) {
      notify(formatError(err))
    } finally {
      setBusy(false)
    }
  }

  async function handleIssueShortcut(dev: DeviceRecord) {
    if (busy) return
    if (issuedShortcut?.deviceId === dev.device_id) {
      setIssuedShortcut(null)
      return
    }
    setBusy(true)
    try {
      const urls = await issueShortcutToken(dev.device_id)
      setIssuedShortcut({ deviceId: dev.device_id, deviceName: dev.name, urls })
      const ok = await copyTextCrossContext(urls.send_url)
      notify(ok ? '已生成并复制「发往电脑」链接' : '已生成专属快捷指令链接')
    } catch (err) {
      notify(formatError(err))
    } finally {
      setBusy(false)
    }
  }

  async function handleRevoke(deviceId: string) {
    try {
      await apiFetch(`/api/devices/${encodeURIComponent(deviceId)}`, { method: 'DELETE' })
      if (pairingPanel?.deviceId === deviceId) setPairingPanel(null)
      if (issuedShortcut?.deviceId === deviceId) setIssuedShortcut(null)
      await loadDeviceAndGuide()
      await onStatusReload()
      notify('已移除该设备权限')
    } catch (err) {
      notify(formatError(err))
    }
  }

  async function handleDeleteRecord(deviceId: string) {
    try {
      await apiFetch(`/api/devices/${encodeURIComponent(deviceId)}/record`, { method: 'DELETE' })
      await loadDeviceAndGuide()
      await onStatusReload()
    } catch (err) {
      notify(formatError(err))
    }
  }

  async function applyPatch(patch: Partial<AppSettings>, successMsg?: string) {
    try {
      const next = await patchSettingsQueued(patch)
      onSettingsChanged(next)
      const networkTouched =
        patch.listen_lan !== undefined ||
        patch.port !== undefined ||
        patch.tailscale_domain !== undefined
      if (networkTouched) {
        await onStatusReload()
        await loadDeviceAndGuide()
      }
      if (successMsg) notify(successMsg)
    } catch (err) {
      notify(formatError(err))
    }
  }

  async function copyText(val: string, label: string) {
    const ok = await copyTextCrossContext(val)
    notify(ok ? `已复制${label}` : '复制失败')
  }

  const activeDevices = devices.filter(d => !d.revoked_at)
  const revokedDevices = devices.filter(d => d.revoked_at)
  const lanIp = status?.lan_ips[0] || ''
  const smbUrl = guide?.smb_endpoint || (lanIp ? `smb://${lanIp}` : 'smb://192.168.1.x')
  const reachableDropUrl = status?.drop_url || ''
  const folderInfo = formatFolderSummary(settings.save_dir)
  const networkReachable = Boolean(status?.listening_lan || settings.tailscale_domain.trim())

  return (
    <div className="settings-wrap">
      {/* 1. 我的设备 */}
      <section>
        <h2 className="apple-group-title">我的设备</h2>
        <div className={`apple-group${highlightPairing ? ' highlight-pulse' : ''}`}>
          {activeDevices.map(dev => {
            const isPairing = pairingPanel?.deviceId === dev.device_id
            const isShortcutOpen = issuedShortcut?.deviceId === dev.device_id
            const recentlyActive =
              networkReachable &&
              Boolean(
                dev.last_seen_at &&
                  Date.now() - new Date(dev.last_seen_at).getTime() < 24 * 3600 * 1000,
              )
            return (
              <React.Fragment key={dev.device_id}>
                <div className="apple-row">
                  <div className="apple-row-label">
                    <strong className="device-row-title">
                      <span className={`status-dot ${recentlyActive ? 'ready' : 'waiting'}`} />
                      {dev.name}
                    </strong>
                    <small>
                      {dev.last_seen_at
                        ? `已配对 · 上次通信 ${new Date(dev.last_seen_at).toLocaleString('zh-CN', {
                            month: 'numeric',
                            day: 'numeric',
                            hour: '2-digit',
                            minute: '2-digit',
                            hour12: false,
                          })}`
                        : '尚未配对 · 点击右侧扫码连接'}
                    </small>
                  </div>
                  <div className="row-btn-cluster">
                    <button
                      type="button"
                      className={`btn btn-secondary${isShortcutOpen ? ' active-btn' : ''}`}
                      disabled={busy}
                      onClick={() => void handleIssueShortcut(dev)}
                    >
                      <Icon name="link" size={13} />
                      快捷指令
                    </button>
                    <button
                      type="button"
                      className={`btn btn-secondary${isPairing ? ' active-btn' : ''}`}
                      disabled={busy}
                      onClick={() => void handleRefreshPairCode(dev)}
                    >
                      扫码配对
                    </button>
                    <button
                      type="button"
                      className="subtle-danger-btn"
                      onClick={() => void handleRevoke(dev.device_id)}
                    >
                      移除
                    </button>
                  </div>
                </div>

                <SmoothCollapse open={isShortcutOpen}>
                  {issuedShortcut && isShortcutOpen && (
                    <div className="inline-drawer">
                      <span className="inline-drawer-hint">
                        免请求头专属链接（粘贴到 iPhone「获取 URL 内容」即可，无需填写头部）：
                      </span>
                      <div className="inline-drawer-actions">
                        <button
                          type="button"
                          className="btn btn-primary"
                          onClick={() => void copyText(issuedShortcut.urls.send_url, '「发往电脑」链接')}
                        >
                          <Icon name="copy" size={13} />
                          复制「发往电脑」链接
                        </button>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          onClick={() => void copyText(issuedShortcut.urls.pull_url, '「拉取文件」链接')}
                        >
                          <Icon name="copy" size={13} />
                          复制「拉取文件」链接
                        </button>
                        <button
                          type="button"
                          className="subtle-action-btn"
                          onClick={() => setIssuedShortcut(null)}
                        >
                          收起
                        </button>
                      </div>
                    </div>
                  )}
                </SmoothCollapse>

                <SmoothCollapse open={isPairing}>
                  {pairingPanel && isPairing && (
                    <div
                      ref={pairingRef}
                      className={`inline-drawer pairing-drawer${!networkReachable ? ' local-only-drawer' : ''}`}
                    >
                      {networkReachable ? (
                        <>
                          {pairingPanel.qrSvg ? (
                            <div
                              className="qr-frame"
                              dangerouslySetInnerHTML={{ __html: pairingPanel.qrSvg }}
                            />
                          ) : (
                            <div className="qr-frame qr-fallback">
                              <span>请在网页端输入配对码</span>
                            </div>
                          )}
                          <div className="pairing-drawer-body">
                            <div className="pairing-drawer-top">
                              <div>
                                <small className="pairing-caption">
                                  用 iPhone 相机扫码连接「{pairingPanel.title}」，或在网页端输入 6 位码：
                                </small>
                                <span className="otp-badge">{pairingPanel.code}</span>
                              </div>
                              <button
                                type="button"
                                className="subtle-action-btn"
                                onClick={() => setPairingPanel(null)}
                              >
                                完成
                              </button>
                            </div>
                            {pairingPanel.primaryToken && (
                              <div className="pairing-token-row">
                                <span>设备凭据已签发（兼容第三方 WebDAV 挂载）</span>
                                <button
                                  type="button"
                                  className="btn btn-secondary"
                                  onClick={() => void copyText(pairingPanel.primaryToken!, '设备凭据')}
                                >
                                  复制凭据
                                </button>
                              </div>
                            )}
                          </div>
                        </>
                      ) : (
                        <div className="pairing-local-only-bar">
                          <div>
                            <strong>当前处于「仅本机模式」，手机暂无法扫码访问</strong>
                            <small className="pairing-caption">
                              开启局域网直连后，此处将自动显示「{pairingPanel.title}」的可用配对二维码（配对码 {pairingPanel.code} 已就绪）。
                            </small>
                          </div>
                          <div className="row-btn-cluster">
                            <button
                              type="button"
                              className="btn btn-primary"
                              onClick={() => {
                                setHighlightLanRow(true)
                                lanRowRef.current?.scrollIntoView({ behavior: 'smooth', block: 'center' })
                              }}
                            >
                              前往局域网设置
                            </button>
                            <button
                              type="button"
                              className="subtle-action-btn"
                              onClick={() => setPairingPanel(null)}
                            >
                              收起
                            </button>
                          </div>
                        </div>
                      )}
                    </div>
                  )}
                </SmoothCollapse>
              </React.Fragment>
            )
          })}

          <form className="apple-row add-device-row" onSubmit={handleCreateDevice}>
            <div className="apple-row-label">
              <strong>添加新设备</strong>
              <small>生成独立配对二维码与快捷指令凭据</small>
            </div>
            <div className="row-btn-cluster">
              <input
                className="text-input"
                aria-label="新设备名称"
                value={newDeviceName}
                onChange={e => setNewDeviceName(e.target.value)}
                placeholder="例如：我的 iPhone"
                style={{ width: 148 }}
              />
              <button className="btn btn-primary" type="submit" disabled={busy}>
                <Icon name="plus" size={13} />
                添加
              </button>
            </div>
          </form>

          {revokedDevices.length > 0 && (
            <div className="apple-row revoked-strip">
              <small>已吊销设备：{revokedDevices.map(d => d.name).join('、')}</small>
              <button
                type="button"
                className="subtle-action-btn"
                onClick={() => {
                  revokedDevices.forEach(d => void handleDeleteRecord(d.device_id))
                }}
              >
                清理记录
              </button>
            </div>
          )}
        </div>
      </section>

      {/* 2. 接收与同步 */}
      <section>
        <h2 className="apple-group-title">接收与同步</h2>
        <div className="apple-group">
          <div className="apple-row">
            <div className="apple-row-label">
              <strong>手机来件自动写入剪贴板</strong>
              <small>收到图片或文字后直接按 Ctrl+V 即可粘贴</small>
            </div>
            <button
              type="button"
              role="switch"
              aria-label="手机来件自动写入剪贴板"
              aria-checked={settings.auto_clipboard}
              className={`ios-switch${settings.auto_clipboard ? ' on' : ''}`}
              onClick={() => void applyPatch({ auto_clipboard: !settings.auto_clipboard })}
            />
          </div>

          <div className="apple-row">
            <div className="apple-row-label">
              <strong>桌面角落通知</strong>
              <small>来件时静默浮现卡片，不抢占当前窗口输入焦点</small>
            </div>
            <div className="row-btn-cluster">
              <SlidingSegmented
                ariaLabel="通知位置"
                value={settings.capsule_position || 'bottom-right'}
                onChange={pos => void applyPatch({ capsule_position: pos })}
                options={[
                  { value: 'bottom-right', label: '右下' },
                  { value: 'top-right', label: '右上' },
                ]}
              />
              <button
                type="button"
                role="switch"
                aria-label="桌面角落通知"
                aria-checked={settings.capsule_banner}
                className={`ios-switch${settings.capsule_banner ? ' on' : ''}`}
                onClick={() => void applyPatch({ capsule_banner: !settings.capsule_banner })}
              />
            </div>
          </div>

          <div className="apple-row">
            <div className="apple-row-label" style={{ flex: 1, minWidth: 0 }}>
              <strong>本地同步文件夹</strong>
              <small className="path-subtext" title={folderInfo.full}>
                {folderInfo.shortName} · 发往手机文件自动同步至「发往手机」子目录
              </small>
            </div>
            <div className="row-btn-cluster">
              <button
                type="button"
                className="subtle-action-btn"
                title={folderInfo.full}
                onClick={() => void copyText(folderInfo.full, '文件夹路径')}
              >
                复制路径
              </button>
              {isTauriDesktop() && (
                <>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() =>
                      void pickSaveDir()
                        .then(chosen => {
                          if (chosen) {
                            onSettingsChanged({ ...settings, save_dir: chosen })
                            notify('已更新同步文件夹并迁移待收文件')
                          }
                        })
                        .catch(e => notify(formatError(e)))
                    }
                  >
                    更改…
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void openSaveDir().catch(e => notify(formatError(e)))}
                  >
                    打开
                  </button>
                </>
              )}
              <button
                type="button"
                role="switch"
                aria-label="自动保存到本地同步文件夹"
                aria-checked={settings.auto_save_files}
                className={`ios-switch${settings.auto_save_files ? ' on' : ''}`}
                onClick={() => void applyPatch({ auto_save_files: !settings.auto_save_files })}
              />
            </div>
          </div>
        </div>
      </section>

      {/* 3. 外观与通用 */}
      <section>
        <h2 className="apple-group-title">外观与通用</h2>
        <div className="apple-group">
          <div className="apple-row">
            <div className="apple-row-label">
              <strong>外观模式</strong>
            </div>
            <SlidingSegmented
              ariaLabel="明暗外观模式"
              value={settings.theme_mode}
              onChange={mode => void applyPatch({ theme_mode: mode })}
              options={[
                { value: 'system', label: '自动' },
                { value: 'light', label: '浅色' },
                { value: 'dark', label: '深色' },
              ]}
            />
          </div>

          <div className="apple-row">
            <div className="apple-row-label">
              <strong>强调色</strong>
            </div>
            <div className="swatch-dots">
              {TRADITIONAL_PALETTES.map(p => {
                const active = (settings.palette || 'apple-blue') === p.id
                return (
                  <button
                    key={p.id}
                    type="button"
                    title={p.label}
                    aria-label={p.label}
                    aria-pressed={active}
                    className={`swatch-dot-btn${active ? ' active' : ''}`}
                    onClick={() => void applyPatch({ palette: p.id })}
                  >
                    <span className="swatch-dot-circle" style={{ background: p.swatch }} />
                    <span>{p.label}</span>
                  </button>
                )
              })}
            </div>
          </div>

          <div
            ref={lanRowRef}
            className={`apple-row${highlightLanRow ? ' row-highlight-flash' : ''}`}
          >
            <div className="apple-row-label">
              <strong>局域网直连</strong>
              <small>
                {status?.listening_lan
                  ? `已开启 · ${lanIp || '0.0.0.0'}:${status.port}`
                  : `仅本机访问 (127.0.0.1:${status?.port || settings.port})`}
              </small>
            </div>
            <div className="row-btn-cluster">
              {reachableDropUrl && (
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void copyText(reachableDropUrl, '手机网页端地址')}
                >
                  复制网页端地址
                </button>
              )}
              <button
                type="button"
                role="switch"
                aria-label="局域网直连"
                aria-checked={settings.listen_lan}
                className={`ios-switch${settings.listen_lan ? ' on' : ''}`}
                onClick={() => void applyPatch({ listen_lan: !settings.listen_lan })}
              />
            </div>
          </div>

          {isTauriDesktop() && (
            <div className="apple-row">
              <div className="apple-row-label">
                <strong>开机静默启动</strong>
                <small>登录系统后驻留系统托盘随时接收</small>
              </div>
              <button
                type="button"
                role="switch"
                aria-label="开机静默启动"
                aria-checked={autostart}
                className={`ios-switch${autostart ? ' on' : ''}`}
                onClick={() =>
                  void setAutostart(!autostart)
                    .then(() => {
                      setAutostartState(!autostart)
                      notify(!autostart ? '已开启开机静默自启' : '已关闭开机自启')
                    })
                    .catch(e => notify(formatError(e)))
                }
              />
            </div>
          )}
        </div>
      </section>

      {/* 4. 折叠收纳：连接指南与高级网络 */}
      <details className="apple-disclosure">
        <summary className="apple-disclosure-summary">
          <div>
            <strong>连接指南与高级网络</strong>
            <small>iOS 快捷指令配法、局域网共享挂载、Bark 推送与跨网访问</small>
          </div>
          <Icon name="chevronRight" size={15} className="disclosure-chevron" />
        </summary>

        <div className="apple-disclosure-body">
          <div className="guide-compact-item">
            <strong>1. iOS 快捷指令（系统分享菜单秒传）</strong>
            <p>
              首次运行请在 iPhone「设置 → App → 快捷指令」开启<strong>本地网络</strong>。「发往电脑」需在共享表单输入外层套<strong>「重复每一项」</strong>，内部放「获取 URL 内容」（方法 <code>POST</code>，头部留空，请求体选表单 → 文件字段 <code>file</code> 绑定<strong>「重复项目」</strong>）。
            </p>
          </div>

          <div className="guide-compact-item">
            <div className="guide-compact-header">
              <strong>2. iPhone 自带「文件」App 局域网直读（Windows SMB）</strong>
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => void copyText(smbUrl, 'SMB 地址')}
              >
                复制 {smbUrl}
              </button>
            </div>
            <p>
              iOS 自带「文件 → 连接服务器」仅支持 <code>smb://</code> 协议（由 Windows 系统文件共享提供，独立于本软件 HTTP 端口）：右键电脑同步文件夹开启 Windows 共享后，在手机输入 <code>{smbUrl}</code> 并登录 Windows 账号，即可直读收发文件（发往手机的文件自动同步在 <code>发往手机/</code> 子目录）。
            </p>
          </div>

          {guide && status?.listening_lan && (
            <div className="guide-compact-item">
              <div className="guide-compact-header">
                <strong>3. 第三方 WebDAV 客户端（Documents / Owlfiles / Mac 访达）</strong>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void copyText(guide.webdav_endpoint, 'WebDAV 地址')}
                >
                  复制 WebDAV 地址
                </button>
              </div>
              <p>
                地址 <code>{guide.webdav_endpoint}</code>，用户名 <code>{guide.webdav_username}</code>，密码填写设备凭据。
              </p>
            </div>
          )}

          <div className="guide-advanced-inputs">
            <form
              className="advanced-input-row"
              onSubmit={e => {
                e.preventDefault()
                if (barkDraft.trim() !== settings.bark_url.trim()) {
                  void applyPatch({ bark_url: barkDraft.trim() }, '已保存 Bark 配置')
                }
              }}
            >
              <label htmlFor="bark-url-input">Bark 推送地址（可选）</label>
              <input
                id="bark-url-input"
                className="text-input"
                value={barkDraft}
                onChange={e => setBarkDraft(e.target.value)}
                placeholder="https://api.day.app/..."
              />
              <button
                type="submit"
                className="btn btn-secondary"
                disabled={barkDraft.trim() === settings.bark_url.trim()}
              >
                保存
              </button>
            </form>

            <form
              className="advanced-input-row"
              onSubmit={e => {
                e.preventDefault()
                if (tailscaleDraft.trim() !== settings.tailscale_domain.trim()) {
                  void applyPatch({ tailscale_domain: tailscaleDraft.trim() }, '已保存跨网域名')
                }
              }}
            >
              <label htmlFor="ts-domain-input">Tailscale 域名（可选）</label>
              <input
                id="ts-domain-input"
                className="text-input"
                value={tailscaleDraft}
                onChange={e => setTailscaleDraft(e.target.value)}
                placeholder="https://pc.tailnet.ts.net"
              />
              <button
                type="submit"
                className="btn btn-secondary"
                disabled={tailscaleDraft.trim() === settings.tailscale_domain.trim()}
              >
                保存
              </button>
            </form>
          </div>
        </div>
      </details>
    </div>
  )
}
