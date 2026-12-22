import React, { useCallback, useEffect, useState } from 'react'
import {
  apiBase,
  apiFetch,
  copyTextCrossContext,
  formatError,
  invalidateApiBaseCache,
  issueShortcutToken,
  patchSettingsQueuedWithRev,
  TRADITIONAL_PALETTES,
  type AppSettings,
  type DeviceRecord,
  type IssuedShortcutToken,
  type ServerStatus,
  type ShortcutsGuide,
  type VersionedSettings,
} from '../api'
import {
  getAutostart,
  isTauriDesktop,
  openSaveDir,
  pickSaveDir,
  refreshRuntimeInfo,
  setAutostart,
} from '../desktop'
import { PALETTE_LABELS, type UiLang } from '../i18n'
import { Icon } from '../icons'
import { SlidingSegmented, SmoothCollapse } from '../motion'
import { ClipboardShortcutSteps } from './ClipboardShortcutSteps'

interface SettingsPaneProps {
  settings: AppSettings
  lang: UiLang
  status: ServerStatus | null
  highlightPairing?: boolean
  onSwitchLanguage: (next: UiLang) => Promise<void>
  onReloadSettings: () => Promise<void>
  onSettingsChanged: (res: VersionedSettings) => void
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
  lang,
  status,
  highlightPairing,
  onSwitchLanguage,
  onReloadSettings,
  onSettingsChanged,
  onStatusReload,
  notify,
}: SettingsPaneProps) {
  const isEn = lang === 'en'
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
    const targetName = newDeviceName.trim() || (isEn ? 'My iPhone' : '我的 iPhone')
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
      notify(isEn ? `Pairing code generated for "${res.device.name}"` : `已为「${res.device.name}」生成配对码`)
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
      notify(isEn ? 'Device access revoked' : '已移除该设备权限')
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
      const res = await patchSettingsQueuedWithRev(patch)
      onSettingsChanged(res)
      const networkTouched =
        patch.listen_lan !== undefined ||
        patch.port !== undefined ||
        patch.tailscale_domain !== undefined
      if (patch.port !== undefined) {
        invalidateApiBaseCache()
        await refreshRuntimeInfo().catch(() => {})
      }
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
    notify(
      isEn
        ? ok
          ? `Copied ${label}`
          : 'Copy failed'
        : ok
          ? `已复制${label}`
          : '复制失败',
    )
  }

  function handleLanguageSwitch(nextLang: UiLang) {
    if (nextLang === lang) return
    void onSwitchLanguage(nextLang)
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
      {/* 1. Paired Devices */}
      <section>
        <h2 className="apple-group-title">{isEn ? 'My Devices' : '我的设备'}</h2>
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
                      {recentlyActive && <span className="status-dot ready" />}
                      {dev.name}
                    </strong>
                    <small>
                      {dev.last_seen_at
                        ? isEn
                          ? `Paired · Last seen ${new Date(dev.last_seen_at).toLocaleString('en-US', {
                              month: 'short',
                              day: 'numeric',
                              hour: '2-digit',
                              minute: '2-digit',
                              hour12: false,
                            })}`
                          : `已配对 · 上次通信 ${new Date(dev.last_seen_at).toLocaleString('zh-CN', {
                              month: 'numeric',
                              day: 'numeric',
                              hour: '2-digit',
                              minute: '2-digit',
                              hour12: false,
                            })}`
                        : isEn
                          ? 'Not paired yet · Click Scan QR to connect'
                          : '尚未配对 · 点击右侧扫码连接'}
                    </small>
                  </div>
                  <div className="row-btn-cluster">
                    <button
                      type="button"
                      className={`btn btn-secondary${isShortcutOpen ? ' active-btn' : ''}`}
                      aria-expanded={isShortcutOpen}
                      title={isEn ? 'Set up Copy to PC and file transfers' : '设置「复制到电脑」与文件收发快捷指令'}
                      disabled={busy}
                      onClick={() => void handleIssueShortcut(dev)}
                    >
                      <Icon name="link" size={13} />
                      {isEn ? 'Shortcuts' : '快捷指令'}
                    </button>
                    <button
                      type="button"
                      className={`btn btn-secondary${isPairing ? ' active-btn' : ''}`}
                      aria-expanded={isPairing}
                      disabled={busy}
                      onClick={() => void handleRefreshPairCode(dev)}
                    >
                      {isEn ? 'Scan QR' : '扫码配对'}
                    </button>
                    <button
                      type="button"
                      className="subtle-danger-btn"
                      onClick={() => void handleRevoke(dev.device_id)}
                    >
                      {isEn ? 'Remove' : '移除'}
                    </button>
                  </div>
                </div>

                <SmoothCollapse open={isShortcutOpen}>
                  {issuedShortcut && isShortcutOpen && (
                    <div className="inline-drawer">
                      <div className="inline-drawer-actions clipboard-shortcut-header">
                        <div>
                          <strong>{isEn ? 'Copy to PC' : '复制到电脑'}</strong>
                          <div className="inline-drawer-hint">
                            {isEn ? 'Paste text and links with Ctrl+V. Nothing goes to your inbox.' : '文字或链接直接按 Ctrl+V 粘贴，不存入收件箱。'}
                          </div>
                        </div>
                        <button
                          type="button"
                          className="btn btn-primary"
                          onClick={() =>
                            void copyText(
                              issuedShortcut.urls.clipboard_url,
                              isEn ? 'clipboard URL' : '剪贴板专属链接',
                            )
                          }
                        >
                          <Icon name="copy" size={13} />
                          {isEn ? 'Copy Clipboard URL' : '复制剪贴板专属链接'}
                        </button>
                      </div>
                      <ClipboardShortcutSteps isEn={isEn} />
                      {!settings.auto_clipboard && (
                        <span className="inline-drawer-hint" style={{ color: 'var(--danger)' }}>
                          {isEn
                            ? 'Turn on “Auto-Copy Inbound to Clipboard” under Receive & Sync to use this shortcut.'
                            : '请先在下方「接收与同步」中开启「手机来件自动写入剪贴板」。'}
                        </span>
                      )}
                      <div className="inline-drawer-actions">
                        <button
                          type="button"
                          className="btn btn-secondary"
                          onClick={() =>
                            void copyText(
                              issuedShortcut.urls.send_url,
                              isEn ? '"Send to PC" URL' : '「发往电脑」链接',
                            )
                          }
                        >
                          <Icon name="copy" size={13} />
                          {isEn ? 'Copy "Send to PC" URL' : '复制「发往电脑」链接'}
                        </button>
                        <button
                          type="button"
                          className="btn btn-secondary"
                          onClick={() =>
                            void copyText(
                              issuedShortcut.urls.pull_url,
                              isEn ? '"Pull File" URL' : '「拉取文件」链接',
                            )
                          }
                        >
                          <Icon name="copy" size={13} />
                          {isEn ? 'Copy "Pull File" URL' : '复制「拉取文件」链接'}
                        </button>
                        <button
                          type="button"
                          className="subtle-action-btn"
                          onClick={() => setIssuedShortcut(null)}
                        >
                          {isEn ? 'Hide' : '收起'}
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
                              <span>{isEn ? 'Enter pairing code on web page' : '请在网页端输入配对码'}</span>
                            </div>
                          )}
                          <div className="pairing-drawer-body">
                            <div className="pairing-drawer-top">
                              <div>
                                <small className="pairing-caption">
                                  {isEn
                                    ? `Scan with iPhone Camera to pair "${pairingPanel.title}", or enter 6-digit code:`
                                    : `用 iPhone 相机扫码连接「${pairingPanel.title}」，或在网页端输入 6 位码：`}
                                </small>
                                <span className="otp-badge">{pairingPanel.code}</span>
                              </div>
                            </div>
                            {pairingPanel.primaryToken && (
                              <div className="pairing-token-row">
                                <span>
                                  {isEn
                                    ? 'Device token issued (compatible with WebDAV clients)'
                                    : '设备凭据已签发（兼容第三方 WebDAV 挂载）'}
                                </span>
                                <button
                                  type="button"
                                  className="btn btn-secondary"
                                  onClick={() =>
                                    void copyText(
                                      pairingPanel.primaryToken!,
                                      isEn ? 'device token' : '设备凭据',
                                    )
                                  }
                                >
                                  {isEn ? 'Copy Token' : '复制凭据'}
                                </button>
                              </div>
                            )}
                          </div>
                        </>
                      ) : (
                        <div className="pairing-local-only-bar">
                          <div>
                            <strong>
                              {isEn
                                ? 'Local-only mode is active — iPhone cannot reach this PC yet'
                                : '当前处于「仅本机模式」，手机暂无法扫码访问'}
                            </strong>
                            <small className="pairing-caption">
                              {isEn
                                ? `Enable LAN Direct to display the QR code for "${pairingPanel.title}" (code ${pairingPanel.code} ready).`
                                : `开启局域网直连后，此处将自动显示「${pairingPanel.title}」的可用配对二维码（配对码 ${pairingPanel.code} 已就绪）。`}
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
                              {isEn ? 'Go to LAN Setting' : '前往局域网设置'}
                            </button>
                            <button
                              type="button"
                              className="subtle-action-btn"
                              onClick={() => setPairingPanel(null)}
                            >
                              {isEn ? 'Hide' : '收起'}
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
              <strong>{isEn ? 'Add Device' : '添加新设备'}</strong>
              <small>
                {isEn
                  ? 'Generate a dedicated pairing QR code & Shortcuts token'
                  : '生成独立配对二维码与快捷指令凭据'}
              </small>
            </div>
            <div className="row-btn-cluster">
              <input
                className="text-input"
                aria-label={isEn ? 'New device name' : '新设备名称'}
                value={newDeviceName}
                onChange={e => setNewDeviceName(e.target.value)}
                placeholder={isEn ? 'e.g. My iPhone' : '例如：我的 iPhone'}
                style={{ width: 148 }}
              />
              <button className="btn btn-primary" type="submit" disabled={busy}>
                <Icon name="plus" size={13} />
                {isEn ? 'Add' : '添加'}
              </button>
            </div>
          </form>

          {revokedDevices.length > 0 && (
            <div className="apple-row revoked-strip">
              <small>
                {isEn
                  ? `Revoked devices: ${revokedDevices.map(d => d.name).join(', ')}`
                  : `已吊销设备：${revokedDevices.map(d => d.name).join('、')}`}
              </small>
              <button
                type="button"
                className="subtle-action-btn"
                onClick={() => {
                  revokedDevices.forEach(d => void handleDeleteRecord(d.device_id))
                }}
              >
                {isEn ? 'Clear History' : '清理记录'}
              </button>
            </div>
          )}
        </div>
      </section>

      {/* 2. Receive & Sync */}
      <section>
        <h2 className="apple-group-title">{isEn ? 'Receive & Sync' : '接收与同步'}</h2>
        <div className="apple-group">
          <div className="apple-row">
            <div className="apple-row-label">
              <strong>{isEn ? 'Auto-Copy Inbound to Clipboard' : '手机来件自动写入剪贴板'}</strong>
              <small>
                {isEn
                  ? 'Paste with Ctrl+V. Set up Copy to PC under My Devices → Shortcuts.'
                  : '收到后按 Ctrl+V 粘贴。在「我的设备 → 快捷指令」设置「复制到电脑」。'}
              </small>
            </div>
            <button
              type="button"
              role="switch"
              aria-label={isEn ? 'Auto-Copy Inbound to Clipboard' : '手机来件自动写入剪贴板'}
              aria-checked={settings.auto_clipboard}
              className={`ios-switch${settings.auto_clipboard ? ' on' : ''}`}
              onClick={() => void applyPatch({ auto_clipboard: !settings.auto_clipboard })}
            />
          </div>

          <div className="apple-row">
            <div className="apple-row-label">
              <strong>{isEn ? 'Corner Notification Capsule' : '桌面角落通知'}</strong>
              <small>
                {isEn
                  ? 'Silent non-activating toast that never steals keyboard focus'
                  : '来件时静默浮现卡片，不抢占当前窗口输入焦点'}
              </small>
            </div>
            <div className="row-btn-cluster">
              <SlidingSegmented
                ariaLabel={isEn ? 'Capsule position' : '通知位置'}
                value={settings.capsule_position || 'bottom-right'}
                onChange={pos => void applyPatch({ capsule_position: pos })}
                options={[
                  { value: 'bottom-right', label: isEn ? 'Bottom' : '右下' },
                  { value: 'top-right', label: isEn ? 'Top' : '右上' },
                ]}
              />
              <button
                type="button"
                role="switch"
                aria-label={isEn ? 'Corner Notification Capsule' : '桌面角落通知'}
                aria-checked={settings.capsule_banner}
                className={`ios-switch${settings.capsule_banner ? ' on' : ''}`}
                onClick={() => void applyPatch({ capsule_banner: !settings.capsule_banner })}
              />
            </div>
          </div>

          <div className="apple-row">
            <div className="apple-row-label" style={{ flex: 1, minWidth: 0 }}>
              <strong>{isEn ? 'Local Sync Folder' : '本地同步文件夹'}</strong>
              <small className="path-subtext" title={folderInfo.full}>
                {isEn
                  ? `${folderInfo.shortName} · Outbound files mirror to "发往手机" subfolder`
                  : `${folderInfo.shortName} · 发往手机文件自动同步至「发往手机」子目录`}
              </small>
            </div>
            <div className="row-btn-cluster">
              <button
                type="button"
                className="subtle-action-btn"
                title={folderInfo.full}
                onClick={() => void copyText(folderInfo.full, isEn ? 'folder path' : '文件夹路径')}
              >
                {isEn ? 'Copy Path' : '复制路径'}
              </button>
              {isTauriDesktop() && (
                <>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() =>
                      void pickSaveDir()
                        .then(async chosen => {
                          if (chosen) {
                            await onReloadSettings().catch(() => {})
                            notify(
                              isEn
                                ? 'Updated sync folder & migrated pending files'
                                : '已更新同步文件夹并迁移待收文件',
                            )
                          }
                        })
                        .catch(e => notify(formatError(e)))
                    }
                  >
                    {isEn ? 'Change…' : '更改…'}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void openSaveDir().catch(e => notify(formatError(e)))}
                  >
                    {isEn ? 'Open' : '打开'}
                  </button>
                </>
              )}
              <button
                type="button"
                role="switch"
                aria-label={isEn ? 'Auto-save to local sync folder' : '自动保存到本地同步文件夹'}
                aria-checked={settings.auto_save_files}
                className={`ios-switch${settings.auto_save_files ? ' on' : ''}`}
                onClick={() => void applyPatch({ auto_save_files: !settings.auto_save_files })}
              />
            </div>
          </div>
        </div>
      </section>

      {/* 3. Appearance & General */}
      <section>
        <h2 className="apple-group-title">{isEn ? 'Appearance & General' : '外观与通用'}</h2>
        <div className="apple-group">
          <div className="apple-row">
            <div className="apple-row-label">
              <strong>{isEn ? 'Language' : '界面语言'}</strong>
            </div>
            <SlidingSegmented
              ariaLabel={isEn ? 'Interface language' : '界面语言'}
              value={lang}
              onChange={handleLanguageSwitch}
              options={[
                { value: 'zh', label: '简体中文' },
                { value: 'en', label: 'English' },
              ]}
            />
          </div>

          <div className="apple-row">
            <div className="apple-row-label">
              <strong>{isEn ? 'Appearance' : '外观模式'}</strong>
            </div>
            <SlidingSegmented
              ariaLabel={isEn ? 'Theme mode' : '明暗外观模式'}
              value={settings.theme_mode}
              onChange={mode => void applyPatch({ theme_mode: mode })}
              options={[
                { value: 'system', label: isEn ? 'Auto' : '自动' },
                { value: 'light', label: isEn ? 'Light' : '浅色' },
                { value: 'dark', label: isEn ? 'Dark' : '深色' },
              ]}
            />
          </div>

          <div className="apple-row">
            <div className="apple-row-label">
              <strong>{isEn ? 'Accent Palette' : '强调色'}</strong>
            </div>
            <div className="swatch-dots">
              {TRADITIONAL_PALETTES.map(p => {
                const active = (settings.palette || 'apple-blue') === p.id
                const palLabel = PALETTE_LABELS[lang][p.id] || p.label
                return (
                  <button
                    key={p.id}
                    type="button"
                    title={palLabel}
                    aria-label={palLabel}
                    aria-pressed={active}
                    className={`swatch-dot-btn${active ? ' active' : ''}`}
                    onClick={() => void applyPatch({ palette: p.id })}
                  >
                    <span className="swatch-dot-circle" style={{ background: p.swatch }} />
                    <span>{palLabel}</span>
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
              <strong>{isEn ? 'LAN Direct Access' : '局域网直连'}</strong>
              <small>
                {status?.listening_lan
                  ? isEn
                    ? `Enabled · ${lanIp || '0.0.0.0'}:${status.port}`
                    : `已开启 · ${lanIp || '0.0.0.0'}:${status.port}`
                  : isEn
                    ? `Localhost only (127.0.0.1:${status?.port || settings.port})`
                    : `仅本机访问 (127.0.0.1:${status?.port || settings.port})`}
              </small>
            </div>
            <div className="row-btn-cluster">
              {reachableDropUrl && (
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() =>
                    void copyText(reachableDropUrl, isEn ? 'Web Drop URL' : '手机网页端地址')
                  }
                >
                  {isEn ? 'Copy Web URL' : '复制网页端地址'}
                </button>
              )}
              <button
                type="button"
                role="switch"
                aria-label={isEn ? 'LAN Direct Access' : '局域网直连'}
                aria-checked={settings.listen_lan}
                className={`ios-switch${settings.listen_lan ? ' on' : ''}`}
                onClick={() => void applyPatch({ listen_lan: !settings.listen_lan })}
              />
            </div>
          </div>

          {isTauriDesktop() && (
            <div className="apple-row">
              <div className="apple-row-label">
                <strong>{isEn ? 'Launch Silently at Sign-In' : '开机静默启动'}</strong>
                <small>
                  {isEn
                    ? 'Stay ready in the system tray when Windows starts'
                    : '登录系统后驻留系统托盘随时接收'}
                </small>
              </div>
              <button
                type="button"
                role="switch"
                aria-label={isEn ? 'Launch Silently at Sign-In' : '开机静默启动'}
                aria-checked={autostart}
                className={`ios-switch${autostart ? ' on' : ''}`}
                onClick={() =>
                  void setAutostart(!autostart)
                    .then(() => {
                      setAutostartState(!autostart)
                      notify(
                        isEn
                          ? !autostart
                            ? 'Silent autostart enabled'
                            : 'Autostart disabled'
                          : !autostart
                            ? '已开启开机静默自启'
                            : '已关闭开机自启',
                      )
                    })
                    .catch(e => notify(formatError(e)))
                }
              />
            </div>
          )}
        </div>
      </section>

      {/* 4. Disclosure: Connection Guide & Advanced Network */}
      <details className="apple-disclosure">
        <summary className="apple-disclosure-summary">
          <div>
            <strong>{isEn ? 'Connection Guide & Advanced Network' : '连接指南与高级网络'}</strong>
            <small>
              {isEn
                ? 'iOS Shortcuts setup, SMB & WebDAV mounting, Bark push & Tailscale'
                : 'iOS 快捷指令配法、局域网共享挂载、Bark 推送与跨网访问'}
            </small>
          </div>
          <Icon name="chevronRight" size={15} className="disclosure-chevron" />
        </summary>

        <div className="apple-disclosure-body">
          <div className="guide-compact-item">
            <strong>
              {isEn ? '1. iOS Shortcuts (Share Sheet Instant Send)' : '1. iOS 快捷指令（系统分享菜单秒传）'}
            </strong>
            {isEn ? (
              <p>
                Enable <strong>Local Network</strong> under iPhone Settings → Apps → Shortcuts. Wrap Share Sheet input in <strong>Repeat with Each</strong>, add <em>Get Contents of URL</em> inside (method <code>POST</code>, Headers empty, Form file field <code>file</code> bound to <strong>Repeat Item</strong>).
              </p>
            ) : (
              <p>
                首次运行请在 iPhone「设置 → App → 快捷指令」开启<strong>本地网络</strong>。「发往电脑」需在共享表单输入外层套<strong>「重复每一项」</strong>，内部放「获取 URL 内容」（方法 <code>POST</code>，头部留空，请求体选表单 → 文件字段 <code>file</code> 绑定<strong>「重复项目」</strong>）。
              </p>
            )}
          </div>

          <div className="guide-compact-item">
            <div className="guide-compact-header">
              <strong>
                {isEn
                  ? '2. Native iOS Files App Direct Read (Windows SMB)'
                  : '2. iPhone 自带「文件」App 局域网直读（Windows SMB）'}
              </strong>
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => void copyText(smbUrl, isEn ? 'SMB URL' : 'SMB 地址')}
              >
                {isEn ? `Copy ${smbUrl}` : `复制 ${smbUrl}`}
              </button>
            </div>
            {isEn ? (
              <p>
                iOS Files → <em>Connect to Server</em> uses native Windows <code>smb://</code> sharing: enable Windows Sharing on your sync folder, connect to <code>{smbUrl}</code> on iPhone, and browse directly (outbound files mirror into the <code>发往手机/</code> subfolder).
              </p>
            ) : (
              <p>
                iOS 自带「文件 → 连接服务器」仅支持 <code>smb://</code> 协议（由 Windows 系统文件共享提供，独立于本软件 HTTP 端口）：右键电脑同步文件夹开启 Windows 共享后，在手机输入 <code>{smbUrl}</code> 并登录 Windows 账号，即可直读收发文件（发往手机的文件自动同步在 <code>发往手机/</code> 子目录）。
              </p>
            )}
          </div>

          {guide && status?.listening_lan && (
            <div className="guide-compact-item">
              <div className="guide-compact-header">
                <strong>
                  {isEn
                    ? '3. Third-Party WebDAV Clients (Documents / Owlfiles / macOS Finder)'
                    : '3. 第三方 WebDAV 客户端（Documents / Owlfiles / Mac 访达）'}
                </strong>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() =>
                    void copyText(guide.webdav_endpoint, isEn ? 'WebDAV URL' : 'WebDAV 地址')
                  }
                >
                  {isEn ? 'Copy WebDAV URL' : '复制 WebDAV 地址'}
                </button>
              </div>
              {isEn ? (
                <p>
                  Server <code>{guide.webdav_endpoint}</code>, username <code>{guide.webdav_username}</code>, password = device token.
                </p>
              ) : (
                <p>
                  地址 <code>{guide.webdav_endpoint}</code>，用户名 <code>{guide.webdav_username}</code>，密码填写设备凭据。
                </p>
              )}
            </div>
          )}

          <div className="guide-advanced-inputs">
            <form
              className="advanced-input-row"
              onSubmit={e => {
                e.preventDefault()
                if (barkDraft.trim() !== settings.bark_url.trim()) {
                  void applyPatch(
                    { bark_url: barkDraft.trim() },
                    isEn ? 'Saved Bark push URL' : '已保存 Bark 配置',
                  )
                }
              }}
            >
              <label htmlFor="bark-url-input">
                {isEn ? 'Bark Push URL (Optional)' : 'Bark 推送地址（可选）'}
              </label>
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
                {isEn ? 'Save' : '保存'}
              </button>
            </form>

            <form
              className="advanced-input-row"
              onSubmit={e => {
                e.preventDefault()
                if (tailscaleDraft.trim() !== settings.tailscale_domain.trim()) {
                  void applyPatch(
                    { tailscale_domain: tailscaleDraft.trim() },
                    isEn ? 'Saved Tailscale domain' : '已保存跨网域名',
                  )
                }
              }}
            >
              <label htmlFor="ts-domain-input">
                {isEn ? 'Tailscale Domain (Optional)' : 'Tailscale 域名（可选）'}
              </label>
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
                {isEn ? 'Save' : '保存'}
              </button>
            </form>
          </div>
        </div>
      </details>
    </div>
  )
}
