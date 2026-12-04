import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  apiBase,
  apiFetch,
  batchTransfers,
  copyTextCrossContext,
  fetchTransferFullText,
  fetchTransfers,
  formatBytes,
  formatError,
  updateTransfer,
  uploadFilesWithProgress,
  type AppSettings,
  type RealtimeMessage,
  type ServerStatus,
  type TransferItem,
} from '../api'
import {
  copyTransferToClipboard,
  getRuntimeInfo,
  hideToTray,
  importDroppedPaths,
  isMaximized,
  isTauriDesktop,
  minimizeWindow,
  onTauriEvent,
  openSaveDir,
  openTransferDefault,
  pickOutboxFiles,
  revealTransferInExplorer,
  startWindowDrag,
  toggleMaximize,
} from '../desktop'
import { Icon } from '../icons'
import { SlidingSegmented, useAnimatedPresence } from '../motion'
import { QuickLook } from './QuickLook'
import { QuickSendBar } from './QuickSendBar'
import { SettingsPane } from './SettingsPane'
import { GRID_ROW_ESTIMATE, LIST_ROW_ESTIMATE, TransferViews } from './TransferViews'

type NavTab = 'all' | 'inbound' | 'outbound' | 'archived' | 'settings'
type KindFilter = 'all' | 'image' | 'video' | 'pdf' | 'text' | 'other'

const PAGE_SIZE = 350

const KIND_OPTIONS: ReadonlyArray<readonly [KindFilter, string]> = [
  ['all', '全部类型'],
  ['image', '图片'],
  ['video', '视频'],
  ['pdf', 'PDF'],
  ['text', '文本'],
  ['other', '其他'],
]

export function DesktopApp() {
  const [nav, setNav] = useState<NavTab>('all')
  const [highlightPairing, setHighlightPairing] = useState(false)
  const [kindFilter, setKindFilter] = useState<KindFilter>('all')
  const [viewMode, setViewMode] = useState<'grid' | 'list'>('list')
  const [selectionMode, setSelectionMode] = useState(false)
  const [searchQuery, setSearchQuery] = useState('')
  const [initialLoading, setInitialLoading] = useState(true)

  const [activeItems, setActiveItems] = useState<TransferItem[]>([])
  const [archivedItems, setArchivedItems] = useState<TransferItem[]>([])
  const [archivedLoaded, setArchivedLoaded] = useState(false)
  const [archivedTotalCount, setArchivedTotalCount] = useState(0)
  const [hasMoreActive, setHasMoreActive] = useState(false)
  const [hasMoreArchived, setHasMoreArchived] = useState(false)
  const [loadingMore, setLoadingMore] = useState(false)

  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set())
  const [anchorId, setAnchorId] = useState<string | null>(null)

  const [quickLookId, setQuickLookId] = useState<string | null>(null)
  const [cachedQlItem, setCachedQlItem] = useState<TransferItem | null>(null)
  const [settings, setSettings] = useState<AppSettings | null>(null)
  const [status, setStatus] = useState<ServerStatus | null>(null)
  const [baseUrl, setBaseUrl] = useState('')
  const [maximized, setMaximized] = useState(false)
  const [dragHover, setDragHover] = useState(false)
  const [toast, setToast] = useState('')
  const [toastText, setToastText] = useState('')

  const showWinChrome = useMemo(() => {
    if (isTauriDesktop()) return true
    return new URLSearchParams(window.location.search).get('chrome') === '1'
  }, [])

  const navListRef = useRef<HTMLElement>(null)
  const scrollPaneRef = useRef<HTMLDivElement>(null)
  const gridContainerRef = useRef<HTMLDivElement>(null)
  const gridColsRef = useRef(4)
  const searchInputRef = useRef<HTMLInputElement>(null)
  const webFileInputRef = useRef<HTMLInputElement>(null)
  const headerDragStart = useRef<{ x: number; y: number } | null>(null)
  const archivedLoadedRef = useRef(false)
  const countedArchivedIdsRef = useRef<Set<string>>(new Set())

  useEffect(() => {
    archivedLoadedRef.current = archivedLoaded
  }, [archivedLoaded])

  const [navPill, setNavPill] = useState<{ top: number; height: number; ready: boolean }>({
    top: 0,
    height: 30,
    ready: false,
  })

  const notify = useCallback((msg: string) => {
    setToastText(msg)
    setToast(msg)
  }, [])

  useEffect(() => {
    if (!toast) return
    const timer = window.setTimeout(() => setToast(''), 2200)
    return () => window.clearTimeout(timer)
  }, [toast])

  const navigateTo = useCallback((target: NavTab, pulsePairing = false) => {
    setNav(prev => {
      if (prev !== target) {
        setSelectedIds(new Set())
        setAnchorId(null)
        setSelectionMode(false)
      }
      return target
    })
    setHighlightPairing(pulsePairing)
    scrollPaneRef.current?.scrollTo({ top: 0 })
  }, [])

  useEffect(() => {
    if (!highlightPairing) return
    const t = window.setTimeout(() => setHighlightPairing(false), 900)
    return () => window.clearTimeout(t)
  }, [highlightPairing])

  const measureSidebarPill = useCallback(() => {
    const el = navListRef.current
    if (!el) return
    const activeBtn = el.querySelector<HTMLButtonElement>('[data-nav-active="true"]')
    if (activeBtn) {
      setNavPill({
        top: activeBtn.offsetTop,
        height: activeBtn.offsetHeight,
        ready: true,
      })
    }
  }, [])

  useLayoutEffect(() => {
    measureSidebarPill()
  }, [nav, measureSidebarPill])

  // Theme & palette application
  useEffect(() => {
    document.body.className = 'desktop-mode'
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    const applyTheme = () => {
      const palette = settings?.palette || 'apple-blue'
      const mode = settings?.theme_mode || 'system'
      const resolved =
        palette === 'apple-space'
          ? 'dark'
          : mode === 'system'
            ? mq.matches
              ? 'dark'
              : 'light'
            : mode
      document.documentElement.setAttribute('data-theme', resolved)
      document.documentElement.setAttribute('data-palette', palette)
    }
    applyTheme()
    mq.addEventListener('change', applyTheme)
    return () => mq.removeEventListener('change', applyTheme)
  }, [settings?.theme_mode, settings?.palette])

  const loadStatusAndSettings = useCallback(async () => {
    const info = await getRuntimeInfo()
    setBaseUrl(info.backend_url)
    const [st, cfg] = await Promise.all([
      apiFetch<ServerStatus>('/api/status'),
      apiFetch<AppSettings>('/api/settings'),
    ])
    setStatus(st)
    setArchivedTotalCount(st.archived_count)
    setSettings(cfg)
  }, [])

  const loadActiveTransfers = useCallback(async () => {
    const act = await fetchTransfers({ archived: 0, limit: PAGE_SIZE, offset: 0 })
    setActiveItems(act)
    setHasMoreActive(act.length >= PAGE_SIZE)
  }, [])

  const loadArchivedTransfers = useCallback(async () => {
    const [arch, st] = await Promise.all([
      fetchTransfers({ archived: 1, limit: PAGE_SIZE, offset: 0 }),
      apiFetch<ServerStatus>('/api/status').catch(() => null),
    ])
    countedArchivedIdsRef.current = new Set(arch.map(x => x.id))
    setArchivedItems(arch)
    setArchivedLoaded(true)
    setHasMoreArchived(arch.length >= PAGE_SIZE)
    if (st) {
      setStatus(st)
      setArchivedTotalCount(st.archived_count)
    } else {
      setArchivedTotalCount(prev => Math.max(prev, arch.length))
    }
  }, [])

  const handleLoadMore = useCallback(async () => {
    if (loadingMore) return
    setLoadingMore(true)
    try {
      if (nav === 'archived') {
        const more = await fetchTransfers({
          archived: 1,
          limit: PAGE_SIZE,
          offset: archivedItems.length,
        })
        more.forEach(m => countedArchivedIdsRef.current.add(m.id))
        setArchivedItems(prev => {
          const seen = new Set(prev.map(x => x.id))
          return [...prev, ...more.filter(x => !seen.has(x.id))]
        })
        setHasMoreArchived(more.length >= PAGE_SIZE)
      } else {
        const more = await fetchTransfers({
          archived: 0,
          limit: PAGE_SIZE,
          offset: activeItems.length,
        })
        setActiveItems(prev => {
          const seen = new Set(prev.map(x => x.id))
          return [...prev, ...more.filter(x => !seen.has(x.id))]
        })
        setHasMoreActive(more.length >= PAGE_SIZE)
      }
    } catch (e) {
      notify(formatError(e))
    } finally {
      setLoadingMore(false)
    }
  }, [activeItems.length, archivedItems.length, loadingMore, nav, notify])

  const refreshAuthoritativeLists = useCallback(async () => {
    const tasks: Array<Promise<unknown>> = [loadActiveTransfers()]
    if (archivedLoadedRef.current) {
      tasks.push(loadArchivedTransfers())
    } else {
      tasks.push(
        apiFetch<ServerStatus>('/api/status').then(st => {
          setStatus(st)
          setArchivedTotalCount(st.archived_count)
        }),
      )
    }
    await Promise.all(tasks)
  }, [loadActiveTransfers, loadArchivedTransfers])

  const recordArchiveTransition = useCallback((id: string, isNowArchived: boolean) => {
    const set = countedArchivedIdsRef.current
    if (isNowArchived) {
      if (!set.has(id)) {
        set.add(id)
        setArchivedTotalCount(c => c + 1)
      }
    } else if (set.delete(id)) {
      setArchivedTotalCount(c => Math.max(0, c - 1))
    }
  }, [])

  useEffect(() => {
    void Promise.all([loadStatusAndSettings(), loadActiveTransfers()])
      .catch(e => notify(formatError(e)))
      .finally(() => setInitialLoading(false))
  }, [loadActiveTransfers, loadStatusAndSettings, notify])

  // Lazy-load archived items only when user opens the Archived view
  useEffect(() => {
    if (nav === 'archived' && !archivedLoaded) {
      void loadArchivedTransfers().catch(e => notify(formatError(e)))
    }
  }, [archivedLoaded, loadArchivedTransfers, nav, notify])

  // Subscribe to SSE real-time stream (authoritative reconcile on reconnect, zero duplicate refetches or double counts!)
  useEffect(() => {
    let es: EventSource | null = null
    let cancelled = false
    let connectedOnce = false

    async function connectSse() {
      const { base } = await apiBase()
      if (cancelled) return
      es = new EventSource(`${base}/api/events`)
      es.onopen = () => {
        if (connectedOnce) {
          void refreshAuthoritativeLists().catch(() => {})
        }
        connectedOnce = true
      }
      es.onmessage = ev => {
        try {
          const msg = JSON.parse(ev.data) as RealtimeMessage
          if (msg.event === 'transfer_added') {
            if (msg.data.archived_at) {
              recordArchiveTransition(msg.data.id, true)
              if (archivedLoadedRef.current) {
                setArchivedItems(prev => [msg.data, ...prev.filter(x => x.id !== msg.data.id)])
              }
            } else {
              const scroller = scrollPaneRef.current
              const preserveReadingOffset = Boolean(scroller && scroller.scrollTop > 48)
              setActiveItems(prev => {
                const existed = prev.some(x => x.id === msg.data.id)
                if (!existed && preserveReadingOffset && scroller) {
                  window.requestAnimationFrame(() => {
                    scroller.scrollTop += LIST_ROW_ESTIMATE
                  })
                }
                return [msg.data, ...prev.filter(x => x.id !== msg.data.id)]
              })
            }
          } else if (msg.event === 'transfer_updated') {
            const item = msg.data
            if (item.archived_at) {
              setActiveItems(prev => {
                if (prev.some(x => x.id === item.id)) {
                  recordArchiveTransition(item.id, true)
                }
                return prev.filter(x => x.id !== item.id)
              })
              if (archivedLoadedRef.current) {
                setArchivedItems(prev => {
                  const exists = prev.some(x => x.id === item.id)
                  return exists ? prev.map(x => (x.id === item.id ? item : x)) : [item, ...prev]
                })
              }
            } else {
              recordArchiveTransition(item.id, false)
              if (archivedLoadedRef.current) {
                setArchivedItems(prev => prev.filter(x => x.id !== item.id))
              }
              setActiveItems(prev => {
                const exists = prev.some(x => x.id === item.id)
                return exists ? prev.map(x => (x.id === item.id ? item : x)) : [item, ...prev]
              })
            }
          } else if (msg.event === 'transfer_deleted') {
            recordArchiveTransition(msg.data.id, false)
            setActiveItems(prev => prev.filter(x => x.id !== msg.data.id))
            if (archivedLoadedRef.current) {
              setArchivedItems(prev => prev.filter(x => x.id !== msg.data.id))
            }
            setSelectedIds(prev => {
              if (!prev.has(msg.data.id)) return prev
              const next = new Set(prev)
              next.delete(msg.data.id)
              return next
            })
          } else if (msg.event === 'transfers_batch_changed') {
            void refreshAuthoritativeLists()
          } else if (msg.event === 'device_changed' || msg.event === 'settings_changed') {
            void loadStatusAndSettings()
          }
        } catch {
          // ignore
        }
      }
    }
    void connectSse()
    return () => {
      cancelled = true
      es?.close()
    }
  }, [loadStatusAndSettings, recordArchiveTransition, refreshAuthoritativeLists])

  // Tauri native events
  useEffect(() => {
    if (!isTauriDesktop()) return
    const syncMax = () => {
      void isMaximized().then(setMaximized).catch(() => {})
    }
    syncMax()
    window.addEventListener('resize', syncMax)

    const unsubs: Array<() => void> = []
    void onTauriEvent<boolean>('native-drag-hover', hovering => setDragHover(hovering)).then(u =>
      unsubs.push(u),
    )
    void onTauriEvent<string[]>('native-files-dropped', paths => {
      if (!paths.length) return
      void importDroppedPaths<TransferItem>(paths)
        .then(created => {
          if (created.length) {
            setActiveItems(prev => {
              const ids = new Set(created.map(c => c.id))
              return [...created, ...prev.filter(x => !ids.has(x.id))]
            })
            setSelectedIds(new Set([created[0].id]))
            setAnchorId(created[0].id)
            notify(`已加入发往手机队列（${created.length} 项）`)
          }
        })
        .catch(e => notify(formatError(e)))
    }).then(u => unsubs.push(u))

    void onTauriEvent<string>('focus-transfer', tid => {
      navigateTo('all')
      setSelectedIds(new Set([tid]))
      setAnchorId(tid)
      setQuickLookId(tid)
    }).then(u => unsubs.push(u))

    return () => {
      window.removeEventListener('resize', syncMax)
      unsubs.forEach(u => u())
    }
  }, [navigateTo, notify])

  const inboundCount = useMemo(
    () => activeItems.filter(i => i.direction === 'inbound').length,
    [activeItems],
  )
  const outboundPendingCount = useMemo(
    () => activeItems.filter(i => i.direction === 'outbound' && !i.acknowledged_at).length,
    [activeItems],
  )
  const displayArchivedCount = Math.max(archivedTotalCount, archivedItems.length)

  const sourcePool = useMemo(() => {
    const base = nav === 'archived' ? archivedItems : activeItems
    if (nav === 'inbound') return base.filter(i => i.direction === 'inbound')
    if (nav === 'outbound') return base.filter(i => i.direction === 'outbound')
    return base
  }, [activeItems, archivedItems, nav])

  const filteredItems = useMemo(() => {
    const q = searchQuery.trim().toLowerCase()
    return sourcePool.filter(item => {
      if (kindFilter !== 'all') {
        if (kindFilter === 'text') {
          if (item.kind !== 'text' && item.kind !== 'code') return false
        } else if (kindFilter === 'other') {
          if (['image', 'video', 'pdf', 'text', 'code'].includes(item.kind)) return false
        } else if (item.kind !== kindFilter) {
          return false
        }
      }
      if (q) {
        const hitName = item.name.toLowerCase().includes(q)
        const hitText = Boolean((item.text_content ?? item.text_preview)?.toLowerCase().includes(q))
        if (!hitName && !hitText) return false
      }
      return true
    })
  }, [sourcePool, kindFilter, searchQuery])

  // Visible-scoped archivable items: strictly respects current tab, kind filter, and search query!
  const archivableVisibleIds = useMemo(
    () =>
      nav === 'archived' || nav === 'settings'
        ? []
        : filteredItems
            .filter(i => !i.pinned && (i.direction === 'inbound' || Boolean(i.acknowledged_at)))
            .map(i => i.id),
    [filteredItems, nav],
  )

  const visibleSelectedItems = useMemo(
    () => filteredItems.filter(i => selectedIds.has(i.id)),
    [filteredItems, selectedIds],
  )

  const visibleSelectedSet = useMemo(
    () => new Set(visibleSelectedItems.map(i => i.id)),
    [visibleSelectedItems],
  )

  useEffect(() => {
    if (anchorId && !filteredItems.some(i => i.id === anchorId)) {
      setAnchorId(visibleSelectedItems[0]?.id ?? null)
    }
  }, [anchorId, filteredItems, visibleSelectedItems])

  const primarySelectedId = useMemo(() => {
    if (anchorId && visibleSelectedSet.has(anchorId)) return anchorId
    return visibleSelectedItems[0]?.id ?? null
  }, [anchorId, visibleSelectedItems, visibleSelectedSet])

  const showBatchDock = nav !== 'settings' && (selectionMode || visibleSelectedItems.length > 1)
  const batchDockPresence = useAnimatedPresence(showBatchDock, 115)
  const qlPresence = useAnimatedPresence(Boolean(quickLookId), 115)
  const toastPresence = useAnimatedPresence(Boolean(toast), 115)

  const allCombined = useMemo(() => [...activeItems, ...archivedItems], [activeItems, archivedItems])

  const liveQuickLookItem = useMemo(
    () => (quickLookId ? allCombined.find(i => i.id === quickLookId) || null : null),
    [allCombined, quickLookId],
  )

  useEffect(() => {
    if (liveQuickLookItem) {
      setCachedQlItem(liveQuickLookItem)
    }
  }, [liveQuickLookItem])

  const activeQlItem = liveQuickLookItem || cachedQlItem

  const scrollItemIntoView = useCallback(
    (id: string, indexHint?: number) => {
      const container = scrollPaneRef.current
      if (!container) return
      const selector = `[data-transfer-id="${CSS.escape(id)}"]`
      const el = container.querySelector<HTMLElement>(selector)
      if (el) {
        el.scrollIntoView({ block: 'nearest' })
        el.focus({ preventScroll: true })
        return
      }
      // Target is currently outside virtualized window: scroll to estimated row first, then focus once mounted!
      if (indexHint !== undefined && indexHint >= 0) {
        const estTop =
          viewMode === 'grid'
            ? Math.floor(indexHint / Math.max(1, gridColsRef.current)) * GRID_ROW_ESTIMATE
            : indexHint * LIST_ROW_ESTIMATE
        container.scrollTo({
          top: Math.max(0, estTop - container.clientHeight * 0.35),
        })
        window.requestAnimationFrame(() => {
          const mounted = container.querySelector<HTMLElement>(selector)
          mounted?.scrollIntoView({ block: 'nearest' })
          mounted?.focus({ preventScroll: true })
        })
      }
    },
    [viewMode],
  )

  const handleGridColumnsChange = useCallback((cols: number) => {
    gridColsRef.current = Math.max(1, cols)
  }, [])

  const handleSelectClick = useCallback(
    (id: string, opts: { toggle: boolean; range: boolean }) => {
      if (opts.range && anchorId) {
        const idxA = filteredItems.findIndex(i => i.id === anchorId)
        const idxB = filteredItems.findIndex(i => i.id === id)
        if (idxA !== -1 && idxB !== -1) {
          const [lo, hi] = idxA < idxB ? [idxA, idxB] : [idxB, idxA]
          setSelectedIds(prev => {
            const next = opts.toggle ? new Set(prev) : new Set<string>()
            for (let k = lo; k <= hi; k++) {
              next.add(filteredItems[k].id)
            }
            return next
          })
          return
        }
      }

      if (opts.toggle) {
        setSelectedIds(prev => {
          const next = new Set(prev)
          if (next.has(id)) next.delete(id)
          else next.add(id)
          return next
        })
        setAnchorId(id)
      } else {
        setSelectedIds(new Set([id]))
        setAnchorId(id)
      }
    },
    [anchorId, filteredItems],
  )

  const handleSelectAll = useCallback(() => {
    const allChecked = filteredItems.length > 0 && visibleSelectedItems.length === filteredItems.length
    if (allChecked) {
      setSelectedIds(new Set())
    } else {
      setSelectedIds(new Set(filteredItems.map(i => i.id)))
      if (filteredItems[0]) setAnchorId(filteredItems[0].id)
    }
  }, [filteredItems, visibleSelectedItems.length])

  const handleCopyItem = useCallback(
    async (item: TransferItem) => {
      try {
        const isTextLike = item.kind === 'text' || item.kind === 'code'
        if (isTauriDesktop()) {
          const msg = await copyTransferToClipboard(item.id, isTextLike ? 'text' : 'auto')
          notify(msg)
        } else if (isTextLike) {
          const full = item.text_content ?? (await fetchTransferFullText(item.id))
          const ok = await copyTextCrossContext(full)
          notify(ok ? '已复制到剪贴板' : '复制失败')
        }
      } catch (e) {
        notify(formatError(e))
      }
    },
    [notify],
  )

  const handleDeleteItem = useCallback(
    async (item: TransferItem) => {
      try {
        await apiFetch(`/api/transfers/${encodeURIComponent(item.id)}`, { method: 'DELETE' })
        if (quickLookId === item.id) setQuickLookId(null)
        recordArchiveTransition(item.id, false)
        setActiveItems(prev => prev.filter(x => x.id !== item.id))
        setArchivedItems(prev => prev.filter(x => x.id !== item.id))
        setSelectedIds(prev => {
          const next = new Set(prev)
          next.delete(item.id)
          return next
        })
        notify(`已删除「${item.name}」`)
      } catch (e) {
        notify(formatError(e))
      }
    },
    [notify, quickLookId, recordArchiveTransition],
  )

  const handleTogglePin = useCallback(
    async (item: TransferItem) => {
      try {
        const updated = await updateTransfer(item.id, { pinned: !item.pinned })
        setActiveItems(prev => prev.map(x => (x.id === updated.id ? updated : x)))
        setArchivedItems(prev => prev.map(x => (x.id === updated.id ? updated : x)))
        notify(!item.pinned ? '已置顶' : '已取消置顶')
      } catch (e) {
        notify(formatError(e))
      }
    },
    [notify],
  )

  const handleToggleArchive = useCallback(
    async (item: TransferItem): Promise<boolean> => {
      const nextArchived = !item.archived_at
      try {
        const updated = await updateTransfer(item.id, { archived: nextArchived })
        if (updated.archived_at) {
          recordArchiveTransition(updated.id, true)
          setActiveItems(prev => prev.filter(x => x.id !== updated.id))
          if (archivedLoadedRef.current) {
            setArchivedItems(prev => [updated, ...prev.filter(x => x.id !== updated.id)])
          }
        } else {
          recordArchiveTransition(updated.id, false)
          if (archivedLoadedRef.current) {
            setArchivedItems(prev => prev.filter(x => x.id !== updated.id))
          }
          setActiveItems(prev => [updated, ...prev.filter(x => x.id !== updated.id)])
        }
        setSelectedIds(prev => {
          const next = new Set(prev)
          next.delete(item.id)
          return next
        })
        notify(nextArchived ? '已归档' : '已移出归档')
        return true
      } catch (e) {
        notify(formatError(e))
        return false
      }
    },
    [notify, recordArchiveTransition],
  )

  const handleBatchArchive = useCallback(
    async (archive: boolean) => {
      const ids = visibleSelectedItems.map(i => i.id)
      if (!ids.length) return
      try {
        const res = await batchTransfers(archive ? 'archive' : 'unarchive', ids)
        setSelectedIds(new Set())
        setSelectionMode(false)
        notify(archive ? `已归档 ${res.changed} 项` : `已移出归档 ${res.changed} 项`)
      } catch (e) {
        notify(formatError(e))
      }
    },
    [notify, visibleSelectedItems],
  )

  const handleBatchDelete = useCallback(async () => {
    const ids = visibleSelectedItems.map(i => i.id)
    if (!ids.length) return
    try {
      const res = await batchTransfers('delete', ids)
      if (quickLookId && ids.includes(quickLookId)) setQuickLookId(null)
      setSelectedIds(new Set())
      setSelectionMode(false)
      notify(`已删除 ${res.changed} 项`)
    } catch (e) {
      notify(formatError(e))
    }
  }, [notify, quickLookId, visibleSelectedItems])

  // Scoped strictly to visible `archivableVisibleIds` so filtered-out items are never unexpectedly archived!
  const handleArchiveVisibleProcessed = useCallback(async () => {
    if (!archivableVisibleIds.length) {
      notify('当前视图暂无可归档的已处理项')
      return
    }
    try {
      const res = await batchTransfers('archive', archivableVisibleIds)
      notify(`已归档当前视图 ${res.changed} 项`)
    } catch (e) {
      notify(formatError(e))
    }
  }, [archivableVisibleIds, notify])

  const handleInlineTextSent = useCallback((created: TransferItem) => {
    setActiveItems(prev => [created, ...prev.filter(x => x.id !== created.id)])
    setSelectedIds(new Set([created.id]))
    setAnchorId(created.id)
  }, [])

  const handleQuickLookOpen = useCallback((item: TransferItem) => {
    setSelectedIds(new Set([item.id]))
    setAnchorId(item.id)
    setQuickLookId(item.id)
  }, [])

  const handleRevealItem = useCallback(
    (item: TransferItem) => {
      void revealTransferInExplorer(item.id).catch(e => notify(formatError(e)))
    },
    [notify],
  )

  const handleOpenDefaultItem = useCallback(
    (item: TransferItem) => {
      void openTransferDefault(item.id).catch(e => notify(formatError(e)))
    },
    [notify],
  )

  const handlePickSendFiles = useCallback(async () => {
    try {
      if (isTauriDesktop()) {
        const created = await pickOutboxFiles<TransferItem>()
        if (created.length) {
          setActiveItems(prev => {
            const ids = new Set(created.map(c => c.id))
            return [...created, ...prev.filter(x => !ids.has(x.id))]
          })
          if (nav === 'settings' || nav === 'archived') navigateTo('outbound')
          setSelectedIds(new Set([created[0].id]))
          setAnchorId(created[0].id)
          notify(`已加入发往手机队列（${created.length} 项）`)
        }
      } else {
        webFileInputRef.current?.click()
      }
    } catch (e) {
      notify(formatError(e))
    }
  }, [nav, navigateTo, notify])

  // Global keyboard shortcuts
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if (quickLookId) {
        if (e.code === 'Space') {
          const t = e.target as HTMLElement | null
          if (!t?.closest('button, a, input, textarea, video, audio')) {
            e.preventDefault()
            setQuickLookId(null)
          }
        }
        return
      }

      const target = e.target as HTMLElement | null
      const inInput = Boolean(
        target &&
          (target.tagName === 'INPUT' ||
            target.tagName === 'TEXTAREA' ||
            target.tagName === 'SELECT' ||
            target.isContentEditable),
      )

      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        if (nav === 'settings') navigateTo('all')
        window.setTimeout(() => searchInputRef.current?.focus(), 0)
        return
      }

      if (e.key === 'Escape') {
        if (inInput && target) {
          target.blur()
          return
        }
        if (selectionMode || visibleSelectedItems.length > 1) {
          e.preventDefault()
          setSelectionMode(false)
          setSelectedIds(new Set())
          return
        }
      }

      if (inInput) return

      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'a' && nav !== 'settings') {
        e.preventDefault()
        setSelectedIds(new Set(filteredItems.map(i => i.id)))
        return
      }

      if (e.code === 'Space' && nav !== 'settings') {
        // Never hijack Space when a real button, link, or disclosure summary has focus
        if (target?.closest('button, a, summary, [role="tab"]')) return
        e.preventDefault()
        const current =
          filteredItems.find(i => i.id === primarySelectedId) || filteredItems[0] || null
        if (current) {
          setSelectedIds(new Set([current.id]))
          setAnchorId(current.id)
          setQuickLookId(current.id)
        }
        return
      }

      if (
        ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(e.key) &&
        nav !== 'settings' &&
        filteredItems.length > 0
      ) {
        // Scope arrow navigation to the workspace area (never hijack toolbar/sidebar focus)
        if (target?.closest('.toolbar, .sidebar, .quick-send-bar')) return
        e.preventDefault()
        const idx = filteredItems.findIndex(i => i.id === primarySelectedId)
        let step = 1
        if (viewMode === 'grid' && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
          step = Math.max(1, gridColsRef.current)
        }
        const delta = e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -step : step
        const nextIdx = idx < 0 ? 0 : Math.max(0, Math.min(filteredItems.length - 1, idx + delta))
        const nextItem = filteredItems[nextIdx]
        if (nextItem) {
          setSelectedIds(new Set([nextItem.id]))
          setAnchorId(nextItem.id)
          scrollItemIntoView(nextItem.id, nextIdx)
        }
        return
      }

      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c' && nav !== 'settings') {
        const current = filteredItems.find(i => i.id === primarySelectedId)
        if (current) {
          e.preventDefault()
          void handleCopyItem(current)
        }
        return
      }

      if (e.key.toLowerCase() === 'e' && !e.ctrlKey && !e.metaKey && nav !== 'settings') {
        if (visibleSelectedItems.length > 1) {
          e.preventDefault()
          void handleBatchArchive(nav !== 'archived')
        } else if (primarySelectedId) {
          const current = filteredItems.find(i => i.id === primarySelectedId)
          if (current) {
            e.preventDefault()
            void handleToggleArchive(current)
          }
        }
        return
      }

      if ((e.key === 'Delete' || e.key === 'Backspace') && nav !== 'settings') {
        if (visibleSelectedItems.length > 1) {
          e.preventDefault()
          void handleBatchDelete()
        } else if (primarySelectedId) {
          const current = filteredItems.find(i => i.id === primarySelectedId)
          if (current) {
            e.preventDefault()
            void handleDeleteItem(current)
          }
        }
      }
    }

    function onPaste(e: ClipboardEvent) {
      const target = e.target as HTMLElement | null
      const files = Array.from(e.clipboardData?.files || [])
      if (files.length > 0) {
        e.preventDefault()
        void uploadFilesWithProgress(files, 'outbound')
          .then(created => {
            if (created.length) {
              setActiveItems(prev => {
                const ids = new Set(created.map(c => c.id))
                return [...created, ...prev.filter(x => !ids.has(x.id))]
              })
              setSelectedIds(new Set([created[0].id]))
              setAnchorId(created[0].id)
              notify(`已将剪贴板文件加入发往手机（${created.length} 项）`)
            }
          })
          .catch(err => notify(formatError(err)))
        return
      }
      if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA')) return
      const text = e.clipboardData?.getData('text/plain')?.trim()
      if (text) {
        e.preventDefault()
        void apiFetch<TransferItem>('/api/transfers/text', {
          method: 'POST',
          body: JSON.stringify({ text, direction: 'outbound', channel: 'desktop' }),
        })
          .then(created => {
            setActiveItems(prev => [created, ...prev.filter(x => x.id !== created.id)])
            setSelectedIds(new Set([created.id]))
            setAnchorId(created.id)
            notify('已将剪贴板文本发往手机')
          })
          .catch(err => notify(formatError(err)))
      }
    }

    window.addEventListener('keydown', onKeyDown)
    window.addEventListener('paste', onPaste)
    return () => {
      window.removeEventListener('keydown', onKeyDown)
      window.removeEventListener('paste', onPaste)
    }
  }, [
    filteredItems,
    handleBatchArchive,
    handleBatchDelete,
    handleCopyItem,
    handleDeleteItem,
    handleToggleArchive,
    nav,
    navigateTo,
    notify,
    primarySelectedId,
    quickLookId,
    scrollItemIntoView,
    selectionMode,
    viewMode,
    visibleSelectedItems.length,
  ])

  async function handleWebFilesChosen(e: React.ChangeEvent<HTMLInputElement>) {
    const files = Array.from(e.target.files || [])
    e.target.value = ''
    if (!files.length) return
    try {
      const created = await uploadFilesWithProgress(files, 'outbound')
      if (created.length) {
        setActiveItems(prev => {
          const ids = new Set(created.map(c => c.id))
          return [...created, ...prev.filter(x => !ids.has(x.id))]
        })
        if (nav === 'settings' || nav === 'archived') navigateTo('outbound')
        setSelectedIds(new Set([created[0].id]))
        setAnchorId(created[0].id)
        notify(`已加入发往手机队列（${created.length} 项）`)
      }
    } catch (err) {
      notify(formatError(err))
    }
  }

  function bindDragRegion() {
    return {
      onPointerDown: (e: React.PointerEvent) => {
        if (!isTauriDesktop() || e.button !== 0) return
        if ((e.target as HTMLElement).closest('button, input, textarea, select, a, .segmented')) return
        headerDragStart.current = { x: e.clientX, y: e.clientY }
      },
      onPointerMove: (e: React.PointerEvent) => {
        if (e.buttons !== 1 || !headerDragStart.current) return
        if (Math.hypot(e.clientX - headerDragStart.current.x, e.clientY - headerDragStart.current.y) >= 4) {
          headerDragStart.current = null
          void startWindowDrag()
        }
      },
      onPointerUp: () => {
        headerDragStart.current = null
      },
      onDoubleClick: (e: React.MouseEvent) => {
        if (!isTauriDesktop()) return
        if ((e.target as HTMLElement).closest('button, input, textarea, select, a, .segmented')) return
        void toggleMaximize().then(isMaximized).then(setMaximized)
      },
    }
  }

  const qlIndex = activeQlItem ? filteredItems.findIndex(i => i.id === activeQlItem.id) : -1
  const pairedReady = Boolean(status && status.listening_lan && status.paired_devices > 0)
  const selectedTotalBytes = useMemo(
    () => visibleSelectedItems.reduce((sum, it) => sum + it.size_bytes, 0),
    [visibleSelectedItems],
  )

  const navTitle =
    nav === 'all'
      ? '最近记录'
      : nav === 'inbound'
        ? '手机来件'
        : nav === 'outbound'
          ? '发往手机'
          : nav === 'archived'
            ? '已归档'
            : '设置'

  const showQuickSendBar = nav === 'all' || nav === 'inbound' || nav === 'outbound'
  const canLoadMore =
    !searchQuery.trim() &&
    kindFilter === 'all' &&
    nav !== 'inbound' &&
    nav !== 'outbound' &&
    (nav === 'archived' ? hasMoreArchived : hasMoreActive)

  return (
    <div
      className={`window-frame${maximized ? ' maximized' : ''}`}
      onDragOver={e => {
        if (!isTauriDesktop()) {
          e.preventDefault()
          setDragHover(true)
        }
      }}
      onDragLeave={e => {
        if (!isTauriDesktop() && e.currentTarget === e.target) setDragHover(false)
      }}
      onDrop={e => {
        if (!isTauriDesktop()) {
          e.preventDefault()
          setDragHover(false)
          const files = Array.from(e.dataTransfer.files || [])
          if (files.length) {
            void uploadFilesWithProgress(files, 'outbound').then(created => {
              if (created.length) {
                setActiveItems(prev => {
                  const ids = new Set(created.map(c => c.id))
                  return [...created, ...prev.filter(x => !ids.has(x.id))]
                })
                setSelectedIds(new Set([created[0].id]))
                setAnchorId(created[0].id)
                notify(`已加入发往手机队列（${created.length} 项）`)
              }
            })
          }
        }
      }}
    >
      {/* Compact Native macOS Sidebar */}
      <aside className="sidebar">
        <div className="sidebar-brand" {...bindDragRegion()}>
          <div className="brand-squircle">
            <Icon name="airdrop" size={15} />
          </div>
          <span className="sidebar-brand-title">隔空快传</span>
        </div>

        <nav
          ref={navListRef}
          className={`nav-list${navPill.ready ? ' has-pill' : ''}`}
          aria-label="主导航"
        >
          {navPill.ready && (
            <span
              aria-hidden="true"
              className="nav-active-pill"
              style={{
                height: `${navPill.height}px`,
                transform: `translate3d(0, ${navPill.top}px, 0)`,
              }}
            />
          )}

          <button
            type="button"
            data-nav-active={nav === 'all' ? 'true' : 'false'}
            className={`nav-btn${nav === 'all' ? ' active' : ''}`}
            onClick={() => navigateTo('all')}
          >
            <Icon name="clock" size={15} />
            全部
            {activeItems.length > 0 && <span className="nav-badge">{activeItems.length}</span>}
          </button>

          <button
            type="button"
            data-nav-active={nav === 'inbound' ? 'true' : 'false'}
            className={`nav-btn${nav === 'inbound' ? ' active' : ''}`}
            onClick={() => navigateTo('inbound')}
          >
            <Icon name="inbox" size={15} />
            手机来件
            {inboundCount > 0 && <span className="nav-badge">{inboundCount}</span>}
          </button>

          <button
            type="button"
            data-nav-active={nav === 'outbound' ? 'true' : 'false'}
            className={`nav-btn${nav === 'outbound' ? ' active' : ''}`}
            onClick={() => navigateTo('outbound')}
          >
            <Icon name="outbox" size={15} />
            发往手机
            {outboundPendingCount > 0 && <span className="nav-badge">{outboundPendingCount}</span>}
          </button>

          <button
            type="button"
            data-nav-active={nav === 'archived' ? 'true' : 'false'}
            className={`nav-btn${nav === 'archived' ? ' active' : ''}`}
            onClick={() => navigateTo('archived')}
          >
            <Icon name="archive" size={15} />
            已归档
            {displayArchivedCount > 0 && <span className="nav-badge">{displayArchivedCount}</span>}
          </button>

          <div className="sidebar-divider" />

          <button
            type="button"
            data-nav-active={nav === 'settings' ? 'true' : 'false'}
            className={`nav-btn${nav === 'settings' ? ' active' : ''}`}
            onClick={() => navigateTo('settings')}
          >
            <Icon name="sliders" size={15} />
            设置
          </button>
        </nav>

        {/* Minimal Single-Line Connection Footer (Sibling Controls, Zero Redundant Loopback Noise) */}
        <div className="sidebar-footer">
          <button
            type="button"
            className="sidebar-status-btn"
            onClick={() => navigateTo('settings', !pairedReady)}
            title={
              status?.listening_lan
                ? `局域网直连：${status.lan_ips[0] || status.mdns_host}`
                : '当前仅本机模式，点击前往设置开启局域网直连'
            }
          >
            <span className={`status-dot ${pairedReady ? 'ready' : 'waiting'}`} />
            <span className="sidebar-status-text">
              {pairedReady ? '已连接 iPhone' : status?.listening_lan ? '等待手机配对' : '仅本机模式'}
            </span>
          </button>

          {isTauriDesktop() && (
            <button
              type="button"
              className="icon-btn compact"
              title="打开同步文件夹"
              aria-label="打开同步文件夹"
              onClick={() => void openSaveDir().catch(err => notify(formatError(err)))}
            >
              <Icon name="folder" size={14} />
            </button>
          )}
        </div>
      </aside>

      {/* Main Content Pane */}
      <main className="workspace-pane">
        <input ref={webFileInputRef} type="file" multiple hidden onChange={handleWebFilesChosen} />

        {/* Unified Header Plane (No middle double-hairline when QuickSendBar is open!) */}
        <header
          className={`toolbar${showQuickSendBar ? ' has-send-bar' : ''}`}
          {...bindDragRegion()}
        >
          <div className="toolbar-left">
            <h1>{navTitle}</h1>

            {nav !== 'settings' && (
              <>
                <div className="filter-pills" role="tablist" aria-label="类型筛选">
                  {KIND_OPTIONS.map(([key, label]) => (
                    <button
                      key={key}
                      type="button"
                      role="tab"
                      aria-selected={kindFilter === key}
                      className={`filter-pill${kindFilter === key ? ' active' : ''}`}
                      onClick={() => setKindFilter(key === 'all' ? 'all' : key)}
                    >
                      {key === 'all' ? '全部' : label}
                    </button>
                  ))}
                </div>

                <select
                  className="filter-compact-select"
                  aria-label="文件类型筛选"
                  value={kindFilter}
                  onChange={e => setKindFilter(e.target.value as KindFilter)}
                >
                  {KIND_OPTIONS.map(([key, label]) => (
                    <option key={key} value={key}>
                      {label}
                    </option>
                  ))}
                </select>
              </>
            )}
          </div>

          <div className="toolbar-right">
            {nav !== 'settings' && (
              <>
                <div className="search-box">
                  <Icon name="search" size={13} />
                  <input
                    ref={searchInputRef}
                    aria-label="搜索记录"
                    value={searchQuery}
                    onChange={e => setSearchQuery(e.target.value)}
                    placeholder="搜索…"
                  />
                  {searchQuery && (
                    <button
                      type="button"
                      className="search-clear-btn"
                      aria-label="清空搜索"
                      onClick={() => setSearchQuery('')}
                    >
                      <Icon name="close" size={12} />
                    </button>
                  )}
                </div>

                <SlidingSegmented
                  ariaLabel="视图模式"
                  value={viewMode}
                  onChange={setViewMode}
                  options={[
                    { value: 'list', title: '列表视图', label: <Icon name="list" size={14} /> },
                    { value: 'grid', title: '网格视图', label: <Icon name="grid" size={14} /> },
                  ]}
                />

                {nav !== 'archived' && archivableVisibleIds.length > 0 && (
                  <>
                    <button
                      type="button"
                      className="subtle-action-btn hide-narrow"
                      title={`将当前列表 ${archivableVisibleIds.length} 项已处理记录移入已归档`}
                      onClick={() => void handleArchiveVisibleProcessed()}
                    >
                      归档已处理
                    </button>
                    <button
                      type="button"
                      className="icon-btn compact show-narrow-inline"
                      title={`归档当前列表已处理项 (${archivableVisibleIds.length})`}
                      aria-label="归档当前列表已处理项"
                      onClick={() => void handleArchiveVisibleProcessed()}
                    >
                      <Icon name="archive" size={14} />
                    </button>
                  </>
                )}

                {filteredItems.length > 0 && (
                  <button
                    type="button"
                    className={`subtle-action-btn${selectionMode ? ' active' : ''}`}
                    onClick={() => {
                      setSelectionMode(prev => {
                        if (prev) setSelectedIds(new Set())
                        return !prev
                      })
                    }}
                  >
                    {selectionMode ? '完成' : '多选'}
                  </button>
                )}
              </>
            )}

            {showWinChrome && (
              <div className="win-controls">
                <button
                  type="button"
                  title="最小化"
                  aria-label="最小化窗口"
                  onClick={() => isTauriDesktop() && void minimizeWindow()}
                >
                  <Icon name="minimize" size={13} />
                </button>
                <button
                  type="button"
                  title={maximized ? '还原' : '最大化'}
                  aria-label={maximized ? '还原窗口' : '最大化窗口'}
                  onClick={() =>
                    isTauriDesktop() && void toggleMaximize().then(isMaximized).then(setMaximized)
                  }
                >
                  <Icon name={maximized ? 'restore' : 'maximize'} size={12} />
                </button>
                <button
                  type="button"
                  className="win-close"
                  title="隐藏到托盘（后台保持接收）"
                  aria-label="关闭窗口到系统托盘"
                  onClick={() => isTauriDesktop() && void hideToTray()}
                >
                  <Icon name="close" size={14} />
                </button>
              </div>
            )}
          </div>
        </header>

        {/* Isolated 240Hz Inline Quick-Send Bar */}
        {showQuickSendBar && (
          <QuickSendBar
            onSent={handleInlineTextSent}
            onPickFiles={() => void handlePickSendFiles()}
            notify={notify}
          />
        )}

        {/* Scrollable Main View */}
        <div className="workspace-body">
          <div ref={scrollPaneRef} className="content-scroll">
            <div key={nav} className="view-stage">
              {nav === 'settings' ? (
                settings ? (
                  <SettingsPane
                    settings={settings}
                    status={status}
                    highlightPairing={highlightPairing}
                    onSettingsChanged={setSettings}
                    onStatusReload={loadStatusAndSettings}
                    notify={notify}
                  />
                ) : null
              ) : initialLoading ? (
                <div className="empty-state">
                  <p>正在读取本地记录…</p>
                </div>
              ) : filteredItems.length === 0 ? (
                <div className="empty-state">
                  <div className="empty-icon-ring">
                    <Icon
                      name={
                        searchQuery || kindFilter !== 'all'
                          ? 'search'
                          : nav === 'archived'
                            ? 'archive'
                            : nav === 'outbound'
                              ? 'outbox'
                              : 'airdrop'
                      }
                      size={24}
                    />
                  </div>
                  <h3>
                    {searchQuery
                      ? '没有匹配的记录'
                      : kindFilter !== 'all' && sourcePool.length > 0
                        ? `当前列表暂无「${KIND_OPTIONS.find(k => k[0] === kindFilter)?.[1] || ''}」`
                        : nav === 'archived'
                          ? '暂无归档记录'
                          : nav === 'outbound'
                            ? '暂无待接收文件'
                            : activeItems.length === 0 && !pairedReady
                              ? '尚未连接手机'
                              : '暂无传输记录'}
                  </h3>
                  <p>
                    {searchQuery
                      ? `未找到包含「${searchQuery}」的文件或文本。`
                      : kindFilter !== 'all' && sourcePool.length > 0
                        ? `当前列表共有 ${sourcePool.length} 条其他类型的记录。`
                        : nav === 'archived'
                          ? '归档后的文件与文本会整齐保存在此处。'
                          : pairedReady || nav === 'outbound'
                            ? '可在上方直接发文字、点击「发文件」或将文件拖入窗口。'
                            : '首次使用请前往设置扫码连接你的 iPhone。'}
                  </p>
                  {searchQuery ? (
                    <button
                      type="button"
                      className="btn btn-secondary"
                      style={{ marginTop: 12 }}
                      onClick={() => setSearchQuery('')}
                    >
                      清空搜索词
                    </button>
                  ) : kindFilter !== 'all' && sourcePool.length > 0 ? (
                    <button
                      type="button"
                      className="btn btn-secondary"
                      style={{ marginTop: 12 }}
                      onClick={() => setKindFilter('all')}
                    >
                      查看全部类型
                    </button>
                  ) : (
                    !pairedReady &&
                    nav !== 'outbound' &&
                    nav !== 'archived' && (
                      <button
                        type="button"
                        className="btn btn-primary"
                        style={{ marginTop: 12 }}
                        onClick={() => navigateTo('settings', true)}
                      >
                        前往连接手机
                      </button>
                    )
                  )}
                </div>
              ) : (
                <TransferViews
                  items={filteredItems}
                  viewMode={viewMode}
                  navScope={nav === 'archived' ? 'archived' : nav}
                  selectedIds={visibleSelectedSet}
                  primarySelectedId={primarySelectedId}
                  selectionMode={selectionMode}
                  isArchiveView={nav === 'archived'}
                  baseUrl={baseUrl}
                  scrollContainerRef={scrollPaneRef}
                  gridRef={gridContainerRef}
                  onGridColumnsChange={handleGridColumnsChange}
                  hasMore={canLoadMore}
                  loadingMore={loadingMore}
                  onLoadMore={() => void handleLoadMore()}
                  onSelectClick={handleSelectClick}
                  onSelectAll={handleSelectAll}
                  onQuickLook={handleQuickLookOpen}
                  onCopy={handleCopyItem}
                  onReveal={handleRevealItem}
                  onOpenDefault={handleOpenDefaultItem}
                  onTogglePin={handleTogglePin}
                  onToggleArchive={item => void handleToggleArchive(item)}
                  onDelete={handleDeleteItem}
                  onBatchArchive={arch => void handleBatchArchive(arch)}
                  onBatchDelete={() => void handleBatchDelete()}
                />
              )}
            </div>
          </div>

          {/* Floating Multi-Select Action Bar (Visible-Scoped) */}
          {batchDockPresence.mounted && (
            <div className={`batch-dock ${batchDockPresence.stage}`} role="toolbar" aria-label="批量操作栏">
              <span className="batch-dock-count">
                {visibleSelectedItems.length > 0
                  ? `已选 ${visibleSelectedItems.length} 项 (${formatBytes(selectedTotalBytes)})`
                  : '点击勾选项目'}
              </span>

              <button type="button" className="dock-btn" onClick={handleSelectAll}>
                {filteredItems.length > 0 && visibleSelectedItems.length === filteredItems.length
                  ? '取消全选'
                  : '全选'}
              </button>

              <div className="batch-dock-sep" />

              <button
                type="button"
                className="dock-btn primary"
                disabled={visibleSelectedItems.length === 0}
                onClick={() => void handleBatchArchive(nav !== 'archived')}
              >
                <Icon name={nav === 'archived' ? 'unarchive' : 'archive'} size={13} />
                {nav === 'archived' ? '移出归档' : '归档'}
              </button>

              <button
                type="button"
                className="dock-btn danger"
                disabled={visibleSelectedItems.length === 0}
                onClick={() => void handleBatchDelete()}
              >
                <Icon name="trash" size={13} />
                删除
              </button>

              <button
                type="button"
                className="dock-btn"
                onClick={() => {
                  setSelectedIds(new Set())
                  setSelectionMode(false)
                }}
              >
                取消
              </button>
            </div>
          )}

          {dragHover && (
            <div className="drop-frame-indicator">
              <div className="drop-frame-pill">
                <Icon name="send" size={16} />
                <strong>松手发往手机</strong>
                {settings?.auto_save_files && <small>· 自动同步至「发往手机」目录</small>}
              </div>
            </div>
          )}
        </div>
      </main>

      {/* Spacebar Quick Look Modal */}
      {qlPresence.mounted && activeQlItem && (
        <QuickLook
          item={activeQlItem}
          stage={qlPresence.stage}
          baseUrl={baseUrl}
          hasPrev={qlIndex > 0}
          hasNext={qlIndex >= 0 && qlIndex < filteredItems.length - 1}
          onPrev={() => {
            if (qlIndex > 0) {
              const prev = filteredItems[qlIndex - 1]
              setSelectedIds(new Set([prev.id]))
              setAnchorId(prev.id)
              setQuickLookId(prev.id)
            }
          }}
          onNext={() => {
            if (qlIndex >= 0 && qlIndex < filteredItems.length - 1) {
              const next = filteredItems[qlIndex + 1]
              setSelectedIds(new Set([next.id]))
              setAnchorId(next.id)
              setQuickLookId(next.id)
            }
          }}
          onClose={() => setQuickLookId(null)}
          onUpdated={updated => {
            setActiveItems(prev => prev.map(x => (x.id === updated.id ? updated : x)))
            setArchivedItems(prev => prev.map(x => (x.id === updated.id ? updated : x)))
          }}
          onToggleArchive={handleToggleArchive}
          notify={notify}
        />
      )}

      {toastPresence.mounted && (
        <div className={`toast-pill ${toastPresence.stage}`}>{toastText}</div>
      )}
    </div>
  )
}
