import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  ApiError,
  apiBase,
  apiFetch,
  batchTransfers,
  bumpSettingsHttpSeq,
  consumeDesktopBootstrap,
  copyTextCrossContext,
  deleteTransferSnapshot,
  fetchSettingsWithRev,
  fetchTransferById,
  fetchTransferFullText,
  fetchTransfers,
  formatBytes,
  formatError,
  isSameTransferSnapshot,
  matchesDeletedEvent,
  mergeTransferPreservingText,
  patchSettingsQueuedWithRev,
  updateTransfer,
  uploadFilesWithProgress,
  type AppSettings,
  type DesktopBootstrapPrefetch,
  type RealtimeMessage,
  type ServerStatus,
  type TransferItem,
  type VersionedSettings,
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
  syncNativeLanguage,
  toggleMaximize,
  updateCachedRuntimeLanguage,
} from '../desktop'
import { Icon } from '../icons'
import { getActiveUiLang, getDict, normalizeLang, setActiveUiLang, type UiLang } from '../i18n'
import { SlidingSegmented, useAnimatedPresence } from '../motion'
import { QuickLook } from './QuickLook'
import { QuickSendBar } from './QuickSendBar'
import { SettingsPane } from './SettingsPane'
import { DEFAULT_GRID_PITCH, DEFAULT_LIST_PITCH, TransferViews } from './TransferViews'

type NavTab = 'all' | 'inbound' | 'outbound' | 'archived' | 'settings'
type KindFilter = 'all' | 'image' | 'video' | 'pdf' | 'text' | 'other'

const PAGE_SIZE = 350
const EMPTY_ITEMS: TransferItem[] = []
const EMPTY_ID_SET: Set<string> = new Set()

const KIND_KEYS: ReadonlyArray<KindFilter> = ['all', 'image', 'video', 'pdf', 'text', 'other']

function matchesActiveFilter(
  item: TransferItem,
  nav: NavTab,
  kindFilter: KindFilter,
  query: string,
): boolean {
  if (nav === 'settings') return false
  if (nav === 'archived') {
    if (!item.archived_at) return false
  } else {
    if (item.archived_at) return false
    if (nav === 'inbound' && item.direction !== 'inbound') return false
    if (nav === 'outbound' && item.direction !== 'outbound') return false
  }

  if (kindFilter !== 'all') {
    if (kindFilter === 'text') {
      if (item.kind !== 'text' && item.kind !== 'code') return false
    } else if (kindFilter === 'other') {
      if (['image', 'video', 'pdf', 'text', 'code'].includes(item.kind)) return false
    } else if (item.kind !== kindFilter) {
      return false
    }
  }

  const q = query.trim().toLowerCase()
  if (q) {
    const hitName = item.name.toLowerCase().includes(q)
    const hitText = Boolean((item.text_content ?? item.text_preview)?.toLowerCase().includes(q))
    if (!hitName && !hitText) return false
  }
  return true
}

function makeScopeKey(nav: NavTab, kindFilter: KindFilter, query: string): string {
  return `${nav}|${kindFilter}|${query.trim()}`
}

function compareTransferOrder(
  a: Pick<TransferItem, 'pinned' | 'created_at' | 'id'>,
  b: Pick<TransferItem, 'pinned' | 'created_at' | 'id'>,
): number {
  if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
  if (a.created_at !== b.created_at) return b.created_at.localeCompare(a.created_at)
  return b.id.localeCompare(a.id)
}

interface PageCursor {
  scopeKey: string
  pinned: boolean
  created_at: string
  id: string
}

export function DesktopApp() {
  const [nav, setNav] = useState<NavTab>('all')
  const [highlightPairing, setHighlightPairing] = useState(false)
  const [kindFilter, setKindFilter] = useState<KindFilter>('all')
  const [viewMode, setViewMode] = useState<'grid' | 'list'>('list')
  const [selectionMode, setSelectionMode] = useState(false)
  const [searchInput, setSearchInput] = useState('')
  const [debouncedQuery, setDebouncedQuery] = useState('')
  const [initialLoading, setInitialLoading] = useState(true)

  const [items, setItems] = useState<TransferItem[]>([])
  const [committedScopeKey, setCommittedScopeKey] = useState('')
  const [hasMore, setHasMore] = useState(false)
  const [loadingMore, setLoadingMore] = useState(false)

  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set())
  const [anchorId, setAnchorId] = useState<string | null>(null)

  const [qlSession, setQlSession] = useState<{
    openSeq: number
    id: string
    sha256?: string
    created_at?: string
  } | null>(null)
  const quickLookId = qlSession?.id ?? null
  const [fetchedQlItem, setFetchedQlItem] = useState<TransferItem | null>(null)
  const [closingQlItem, setClosingQlItem] = useState<TransferItem | null>(null)
  const [settings, setSettings] = useState<AppSettings | null>(null)
  const [lang, setLang] = useState<UiLang>(() => getActiveUiLang())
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
  const pitchRef = useRef({ list: DEFAULT_LIST_PITCH, grid: DEFAULT_GRID_PITCH })
  const contextMenuOpenRef = useRef(false)
  const queryGenRef = useRef(0)
  const itemsRef = useRef<TransferItem[]>([])
  itemsRef.current = items
  const hasMoreRef = useRef(false)
  hasMoreRef.current = hasMore
  const pageCursorRef = useRef<PageCursor | null>(null)
  const qlOpenSeqRef = useRef(0)
  const qlSessionRef = useRef<{
    openSeq: number
    id: string
    sha256?: string
    created_at?: string
  } | null>(null)
  qlSessionRef.current = qlSession
  const inFlightQlFetchRef = useRef<{
    openSeq: number
    id: string
    sha256?: string
    created_at?: string
    invalidated: boolean
    deletedSnaps: Array<{ sha256?: string; created_at?: string }>
  } | null>(null)
  const fetchedQlItemRef = useRef<TransferItem | null>(null)
  fetchedQlItemRef.current = fetchedQlItem
  const inFlightDesktopCopyRef = useRef<{
    id: string
    sha256: string
    created_at: string
    invalidated: boolean
    startBatchEpoch: number
  } | null>(null)
  const desktopBatchEpochRef = useRef(0)
  const reconciledDesktopBatchEpochRef = useRef(0)
  const failedDesktopBatchEpochRef = useRef(0)
  const inFlightDesktopBatchRef = useRef<Promise<void> | null>(null)
  const deskSseSeqRef = useRef(0)
  const deskEvictedSseSeqRef = useRef(0)
  const activeDeskQueryCountRef = useRef(0)
  const deskSseJournalRef = useRef<Array<{ seq: number; msg: RealtimeMessage }>>([])

  const commitFetchedQlItem = useCallback(
    (
      nextOrUpdater:
        | TransferItem
        | null
        | ((prev: TransferItem | null) => TransferItem | null),
    ) => {
      const next =
        typeof nextOrUpdater === 'function'
          ? nextOrUpdater(fetchedQlItemRef.current)
          : nextOrUpdater
      fetchedQlItemRef.current = next
      setFetchedQlItem(next)
    },
    [],
  )

  const commitItems = useCallback(
    (nextOrUpdater: TransferItem[] | ((prev: TransferItem[]) => TransferItem[])) => {
      const next =
        typeof nextOrUpdater === 'function' ? nextOrUpdater(itemsRef.current) : nextOrUpdater
      itemsRef.current = next
      setItems(next)
    },
    [],
  )

  const openQuickLookForItem = useCallback(
    (target: Pick<TransferItem, 'id' | 'sha256' | 'created_at'>) => {
      setClosingQlItem(prev => (isSameTransferSnapshot(prev, target) ? prev : null))
      const next = {
        openSeq: ++qlOpenSeqRef.current,
        id: target.id,
        sha256: target.sha256,
        created_at: target.created_at,
      }
      qlSessionRef.current = next
      setQlSession(next)
    },
    [],
  )

  const openQuickLookTarget = useCallback(
    (id: string, sha256?: string | null, created_at?: string | null) => {
      const cleanSha = sha256?.trim() || undefined
      const cleanCreated = created_at?.trim() || undefined
      setClosingQlItem(prev => {
        if (!prev || prev.id !== id) return null
        if (cleanSha && prev.sha256 !== cleanSha) return null
        if (cleanCreated && prev.created_at !== cleanCreated) return null
        return prev
      })
      if (
        fetchedQlItemRef.current?.id === id &&
        ((cleanSha && fetchedQlItemRef.current.sha256 !== cleanSha) ||
          (cleanCreated && fetchedQlItemRef.current.created_at !== cleanCreated))
      ) {
        commitFetchedQlItem(null)
      }
      const next = {
        openSeq: ++qlOpenSeqRef.current,
        id,
        sha256: cleanSha,
        created_at: cleanCreated,
      }
      qlSessionRef.current = next
      setQlSession(next)
    },
    [commitFetchedQlItem],
  )

  const closeQuickLook = useCallback(
    (
      expected?:
        | Pick<TransferItem, 'id' | 'sha256' | 'created_at'>
        | { openSeq: number },
    ) => {
      const curr = qlSessionRef.current
      if (!curr) return
      if (expected) {
        if ('openSeq' in expected) {
          if (curr.openSeq !== expected.openSeq) return
        } else {
          if (curr.id !== expected.id) return
          if (curr.sha256 && curr.sha256 !== expected.sha256) return
          if (curr.created_at && curr.created_at !== expected.created_at) return
          const known =
            itemsRef.current.find(x => x.id === curr.id) ??
            (fetchedQlItemRef.current?.id === curr.id ? fetchedQlItemRef.current : null)
          if (known && !isSameTransferSnapshot(known, expected)) return
        }
      }
      qlSessionRef.current = null
      setQlSession(null)
    },
    [],
  )

  const applyDesktopRealtimeOp = useCallback(
    (
      list: TransferItem[],
      msg: RealtimeMessage,
      cNav: NavTab,
      cKind: KindFilter,
      cQ: string,
      cursorBound: PageCursor | null,
    ): TransferItem[] => {
      if (msg.event === 'transfer_added') {
        if (matchesActiveFilter(msg.data, cNav, cKind, cQ)) {
          if (cursorBound && compareTransferOrder(msg.data, cursorBound) > 0) {
            return list.filter(x => x.id !== msg.data.id)
          }
          const existing = list.find(x => x.id === msg.data.id)
          const merged = mergeTransferPreservingText(existing, msg.data)
          return [merged, ...list.filter(x => x.id !== msg.data.id)].sort(compareTransferOrder)
        }
        return list.filter(x => x.id !== msg.data.id)
      }
      if (msg.event === 'transfer_updated') {
        const item = msg.data
        const existingItem = list.find(x => x.id === item.id)
        if (existingItem && !isSameTransferSnapshot(existingItem, item)) {
          return list
        }
        const mergedItem = mergeTransferPreservingText(existingItem, item)
        const exists = Boolean(existingItem)
        const fits = matchesActiveFilter(mergedItem, cNav, cKind, cQ)
        if (!fits) return exists ? list.filter(x => !isSameTransferSnapshot(x, mergedItem)) : list
        if (cursorBound && compareTransferOrder(mergedItem, cursorBound) > 0) {
          return exists ? list.filter(x => !isSameTransferSnapshot(x, mergedItem)) : list
        }
        const next = exists
          ? list.map(x => (isSameTransferSnapshot(x, mergedItem) ? mergedItem : x))
          : [mergedItem, ...list]
        return next.sort(compareTransferOrder)
      }
      if (msg.event === 'transfer_deleted') {
        return list.filter(x => !matchesDeletedEvent(x, msg.data))
      }
      return list
    },
    [],
  )
  const statusInFlightRef = useRef<Promise<void> | null>(null)
  const statusQueuedRef = useRef(false)

  const activeCriteriaRef = useRef({ nav, kindFilter, debouncedQuery })
  activeCriteriaRef.current = { nav, kindFilter, debouncedQuery }

  const pendingScrollAnchorRef = useRef<{
    id: string
    prevViewportOffset: number
    estimated?: boolean
  } | null>(null)
  const searchInputRef = useRef<HTMLInputElement>(null)
  const webFileInputRef = useRef<HTMLInputElement>(null)
  const headerDragStart = useRef<{ x: number; y: number } | null>(null)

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

  // Debounce server search query by 80ms so typing stays 240Hz-instant while searching full SQLite history!
  useEffect(() => {
    const trimmed = searchInput.trim()
    if (!trimmed) {
      setDebouncedQuery('')
      return
    }
    const timer = window.setTimeout(() => setDebouncedQuery(trimmed), 80)
    return () => window.clearTimeout(timer)
  }, [searchInput])

  const captureFirstVisibleAnchor = useCallback(() => {
    const scroller = scrollPaneRef.current
    if (!scroller) return null
    const scrollerTop = scroller.getBoundingClientRect().top
    const nodes = scroller.querySelectorAll<HTMLElement>('[data-transfer-id]')
    let best: { id: string; prevViewportOffset: number; top: number } | null = null
    for (const node of nodes) {
      const rect = node.getBoundingClientRect()
      if (rect.bottom > scrollerTop + 4) {
        if (!best || rect.top < best.top) {
          const id = node.getAttribute('data-transfer-id')
          if (id) {
            best = { id, prevViewportOffset: rect.top - scrollerTop, top: rect.top }
          }
        }
      }
    }
    return best ? { id: best.id, prevViewportOffset: best.prevViewportOffset } : null
  }, [])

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

  const handleKindFilterChange = useCallback((next: KindFilter) => {
    setKindFilter(next)
    scrollPaneRef.current?.scrollTo({ top: 0 })
  }, [])

  const handleViewModeChange = useCallback(
    (next: 'grid' | 'list') => {
      pendingScrollAnchorRef.current = captureFirstVisibleAnchor()
      setViewMode(next)
    },
    [captureFirstVisibleAnchor],
  )

  const handleToggleSelectionMode = useCallback(() => {
    pendingScrollAnchorRef.current = captureFirstVisibleAnchor()
    setSelectionMode(prev => {
      if (prev) setSelectedIds(new Set())
      return !prev
    })
  }, [captureFirstVisibleAnchor])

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
  }, [nav, lang, measureSidebarPill])

  // Decoupled Theme & Palette: theme_mode strictly governs light/dark, palette strictly governs accent/surface!
  useEffect(() => {
    document.body.className = 'desktop-mode'
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    const applyTheme = () => {
      const palette = settings?.palette || 'apple-blue'
      const mode = settings?.theme_mode || 'system'
      const resolved = mode === 'system' ? (mq.matches ? 'dark' : 'light') : mode
      document.documentElement.setAttribute('data-theme', resolved)
      document.documentElement.setAttribute('data-palette', palette)
    }
    applyTheme()
    mq.addEventListener('change', applyTheme)
    return () => mq.removeEventListener('change', applyTheme)
  }, [settings?.theme_mode, settings?.palette])

  // Coalesce `/api/status` refreshes to at most 1 in-flight + 1 trailing call under rapid SSE bursts!
  const refreshStatusOnly = useCallback(async () => {
    if (statusInFlightRef.current) {
      statusQueuedRef.current = true
      return statusInFlightRef.current
    }
    const run = (async () => {
      try {
        do {
          statusQueuedRef.current = false
          const st = await apiFetch<ServerStatus>('/api/status')
          setStatus(st)
        } while (statusQueuedRef.current)
      } finally {
        statusInFlightRef.current = null
      }
    })()
    statusInFlightRef.current = run
    return run
  }, [])

  const serverConfirmedLangRef = useRef<UiLang>(getActiveUiLang())
  const latestServerSettingsRef = useRef<AppSettings | null>(null)
  const appliedServerEpochRef = useRef<bigint>(0n)
  const appliedServerRevRef = useRef<bigint>(0n)
  const maxSeenEpochRef = useRef<bigint>(0n)
  const settingsProtoModeRef = useRef<'versioned' | 'legacy'>('legacy')
  const settingsBarrierSeqRef = useRef(0)
  const pendingLangCountRef = useRef(0)
  const langOpSeqRef = useRef(0)
  const optimisticLangRef = useRef<UiLang>(getActiveUiLang())
  optimisticLangRef.current = lang
  const didSeedRuntimeLangRef = useRef(false)
  const lastSyncedNativeLangRef = useRef<UiLang | null>(null)

  const syncUiAndTrayLang = useCallback((target: UiLang) => {
    setActiveUiLang(target)
    updateCachedRuntimeLanguage(target)
    setLang(prev => (prev === target ? prev : target))
    if (isTauriDesktop() && lastSyncedNativeLangRef.current !== target) {
      lastSyncedNativeLangRef.current = target
      void syncNativeLanguage(target).catch(() => {})
    }
  }, [])

  const acceptServerVersionedResponse = useCallback(
    (epoch: bigint, rev: bigint, reqSeq: number): boolean => {
      if (epoch > 0n && rev > 0n) {
        if (settingsProtoModeRef.current === 'legacy' && maxSeenEpochRef.current > 0n) {
          if (epoch <= maxSeenEpochRef.current && reqSeq <= settingsBarrierSeqRef.current) {
            return false
          }
        }
        if (epoch < appliedServerEpochRef.current) return false
        if (epoch === appliedServerEpochRef.current && rev < appliedServerRevRef.current) return false
        settingsProtoModeRef.current = 'versioned'
        appliedServerEpochRef.current = epoch
        appliedServerRevRef.current = rev
        if (epoch > maxSeenEpochRef.current) {
          maxSeenEpochRef.current = epoch
        }
        settingsBarrierSeqRef.current = bumpSettingsHttpSeq()
        return true
      }
      if (reqSeq <= settingsBarrierSeqRef.current) return false
      settingsProtoModeRef.current = 'legacy'
      appliedServerEpochRef.current = 0n
      appliedServerRevRef.current = 0n
      settingsBarrierSeqRef.current = bumpSettingsHttpSeq()
      return true
    },
    [],
  )

  const applyVersionedSettings = useCallback(
    (res: VersionedSettings) => {
      const { epoch, rev, reqSeq, settings: cfg } = res
      if (!acceptServerVersionedResponse(epoch, rev, reqSeq)) {
        if (pendingLangCountRef.current === 0 && latestServerSettingsRef.current) {
          const latest = latestServerSettingsRef.current
          syncUiAndTrayLang(normalizeLang(latest.language))
          setSettings(latest)
        }
        return
      }

      latestServerSettingsRef.current = cfg
      if (cfg.language) {
        const resolved = normalizeLang(cfg.language)
        didSeedRuntimeLangRef.current = true
        serverConfirmedLangRef.current = resolved
        if (pendingLangCountRef.current > 0) {
          const currentUi = optimisticLangRef.current
          setSettings({ ...cfg, language: currentUi })
          return
        }
        syncUiAndTrayLang(resolved)
      }
      setSettings(cfg)
    },
    [acceptServerVersionedResponse, syncUiAndTrayLang],
  )

  const reloadSettingsMonotonic = useCallback(async () => {
    const res = await fetchSettingsWithRev()
    applyVersionedSettings(res)
  }, [applyVersionedSettings])

  const handleSwitchLanguage = useCallback(
    async (nextLang: UiLang) => {
      if (nextLang === optimisticLangRef.current && pendingLangCountRef.current === 0) return
      const mySeq = ++langOpSeqRef.current
      pendingLangCountRef.current += 1
      optimisticLangRef.current = nextLang
      syncUiAndTrayLang(nextLang)
      setSettings(prev => (prev ? { ...prev, language: nextLang } : prev))
      try {
        const res = await patchSettingsQueuedWithRev({ language: nextLang })
        pendingLangCountRef.current = Math.max(0, pendingLangCountRef.current - 1)
        if (acceptServerVersionedResponse(res.epoch, res.rev, res.reqSeq)) {
          latestServerSettingsRef.current = res.settings
          serverConfirmedLangRef.current = normalizeLang(res.settings.language)
        }
        if (mySeq === langOpSeqRef.current) {
          const effective = latestServerSettingsRef.current ?? res.settings
          syncUiAndTrayLang(normalizeLang(effective.language))
          setSettings(effective)
        }
      } catch (err) {
        pendingLangCountRef.current = Math.max(0, pendingLangCountRef.current - 1)
        if (mySeq === langOpSeqRef.current) {
          const fallback = serverConfirmedLangRef.current
          const baseCfg = latestServerSettingsRef.current
          syncUiAndTrayLang(fallback)
          if (baseCfg) {
            setSettings({ ...baseCfg, language: fallback })
          }
        }
        notify(formatError(err))
      }
    },
    [acceptServerVersionedResponse, notify, syncUiAndTrayLang],
  )

  const bootPrefetchRef = useRef<DesktopBootstrapPrefetch | null | undefined>(undefined)
  if (bootPrefetchRef.current === undefined) {
    bootPrefetchRef.current = consumeDesktopBootstrap()
  }

  const loadStatusAndSettings = useCallback(async () => {
    const pre = bootPrefetchRef.current
    const info = await (pre ? pre.runtime : getRuntimeInfo())
    setBaseUrl(info.backend_url)
    if (!didSeedRuntimeLangRef.current && info.language) {
      didSeedRuntimeLangRef.current = true
      const earlyLang = normalizeLang(info.language)
      serverConfirmedLangRef.current = earlyLang
      setActiveUiLang(earlyLang)
      setLang(prev => (prev === earlyLang ? prev : earlyLang))
    }
    const [st, versioned] = await Promise.all([
      pre ? pre.status : apiFetch<ServerStatus>('/api/status'),
      pre ? pre.settings : fetchSettingsWithRev(),
    ])
    setStatus(st)
    applyVersionedSettings(versioned)
  }, [applyVersionedSettings])

  const fetchServerQuery = useCallback(
    async (
      targetNav: NavTab,
      targetKind: KindFilter,
      targetQ: string,
      desiredMinCount = PAGE_SIZE,
    ): Promise<'committed' | 'superseded' | 'failed'> => {
      if (targetNav === 'settings') return 'committed'
      const myGen = ++queryGenRef.current
      const startSseSeq = deskSseSeqRef.current
      activeDeskQueryCountRef.current += 1
      const scopeKey = makeScopeKey(targetNav, targetKind, targetQ)
      const archived = targetNav === 'archived' ? 1 : 0
      const direction =
        targetNav === 'inbound' || targetNav === 'outbound' ? targetNav : 'all'
      const useBootTransfers =
        bootPrefetchRef.current &&
        targetNav === 'all' &&
        targetKind === 'all' &&
        !targetQ &&
        desiredMinCount === PAGE_SIZE
          ? bootPrefetchRef.current.initialTransfers
          : null
      bootPrefetchRef.current = null
      try {
        const accumulated: TransferItem[] = []
        const seen = new Set<string>()
        let cursor: { pinned: 0 | 1; created_at: string; id: string } | null = null
        let moreAvailable = false
        const maxPages = Math.max(1, Math.ceil(desiredMinCount / PAGE_SIZE))

        for (let p = 0; p < maxPages; p++) {
          const page: TransferItem[] =
            p === 0 && useBootTransfers
              ? await useBootTransfers
              : await fetchTransfers({
                  archived,
                  direction,
                  kind: targetKind,
                  q: targetQ || undefined,
                  limit: PAGE_SIZE,
                  summary: 1,
                  ...(cursor
                    ? {
                        after_pinned: cursor.pinned,
                        after_created: cursor.created_at,
                        after_id: cursor.id,
                      }
                    : {}),
                })
          if (myGen !== queryGenRef.current) return 'superseded'
          for (const row of page) {
            if (!seen.has(row.id)) {
              seen.add(row.id)
              accumulated.push(row)
            }
          }
          if (page.length > 0) {
            const tail = page[page.length - 1]
            cursor = {
              pinned: tail.pinned ? 1 : 0,
              created_at: tail.created_at,
              id: tail.id,
            }
          }
          moreAvailable = page.length >= PAGE_SIZE
          if (!moreAvailable || accumulated.length >= desiredMinCount) break
        }

        if (myGen !== queryGenRef.current) return 'superseded'
        if (deskEvictedSseSeqRef.current > startSseSeq) {
          return await fetchServerQuery(targetNav, targetKind, targetQ, desiredMinCount)
        }
        const nextCursorObj: PageCursor | null = cursor
          ? {
              scopeKey,
              pinned: cursor.pinned === 1,
              created_at: cursor.created_at,
              id: cursor.id,
            }
          : null
        pageCursorRef.current = nextCursorObj
        const prevById = new Map(itemsRef.current.map(x => [x.id, x]))
        let merged = accumulated.map(x => mergeTransferPreservingText(prevById.get(x.id), x))
        const replayOps = deskSseJournalRef.current
          .filter(e => e.seq > startSseSeq)
          .map(e => e.msg)
        const bound = moreAvailable ? nextCursorObj : null
        for (const op of replayOps) {
          merged = applyDesktopRealtimeOp(merged, op, targetNav, targetKind, targetQ, bound)
        }
        hasMoreRef.current = moreAvailable
        commitItems(merged)
        setCommittedScopeKey(scopeKey)
        setHasMore(moreAvailable)
        return 'committed'
      } catch (e) {
        if (myGen === queryGenRef.current) {
          notify(formatError(e))
        }
        return 'failed'
      } finally {
        activeDeskQueryCountRef.current = Math.max(0, activeDeskQueryCountRef.current - 1)
        if (activeDeskQueryCountRef.current === 0) {
          deskSseJournalRef.current.length = 0
        }
        if (myGen === queryGenRef.current) {
          setInitialLoading(false)
        }
      }
    },
    [applyDesktopRealtimeOp, commitItems, notify],
  )

  useEffect(() => {
    void loadStatusAndSettings().catch(e => notify(formatError(e)))
  }, [loadStatusAndSettings, notify])

  // Re-query authoritative SQLite backend whenever tab, kindFilter, or debouncedQuery changes!
  useEffect(() => {
    if (nav === 'settings') return
    scrollPaneRef.current?.scrollTo({ top: 0 })
    void fetchServerQuery(nav, kindFilter, debouncedQuery, PAGE_SIZE)
  }, [debouncedQuery, fetchServerQuery, kindFilter, nav])

  // Composite cursor pagination strictly anchored to the last SERVER PAGE cursor (immune to SSE updates on #700!)
  const handleLoadMore = useCallback(async () => {
    if (loadingMore || !hasMore || nav === 'settings') return
    const expectedScope = makeScopeKey(nav, kindFilter, debouncedQuery)
    const srvCursor =
      pageCursorRef.current?.scopeKey === expectedScope ? pageCursorRef.current : null
    const fallbackTail = items[items.length - 1]
    const cursorSource = srvCursor ?? fallbackTail
    if (!cursorSource) return

    const genAtStart = queryGenRef.current
    const startSseSeq = deskSseSeqRef.current
    activeDeskQueryCountRef.current += 1
    setLoadingMore(true)
    try {
      const archived = nav === 'archived' ? 1 : 0
      const direction = nav === 'inbound' || nav === 'outbound' ? nav : 'all'
      const more = await fetchTransfers({
        archived,
        direction,
        kind: kindFilter,
        q: debouncedQuery || undefined,
        limit: PAGE_SIZE,
        summary: 1,
        after_pinned: cursorSource.pinned ? 1 : 0,
        after_created: cursorSource.created_at,
        after_id: cursorSource.id,
      })
      if (genAtStart !== queryGenRef.current) return
      if (deskEvictedSseSeqRef.current > startSseSeq) {
        void fetchServerQuery(nav, kindFilter, debouncedQuery, Math.max(PAGE_SIZE, itemsRef.current.length + PAGE_SIZE))
        return
      }
      const moreAvail = more.length >= PAGE_SIZE
      if (more.length > 0) {
        const last = more[more.length - 1]
        pageCursorRef.current = {
          scopeKey: expectedScope,
          pinned: last.pinned,
          created_at: last.created_at,
          id: last.id,
        }
      }
      const replayOps = deskSseJournalRef.current
        .filter(e => e.seq > startSseSeq)
        .map(e => e.msg)
      const bound = moreAvail ? pageCursorRef.current : null
      hasMoreRef.current = moreAvail
      commitItems(prev => {
        const seen = new Set(prev.map(x => x.id))
        let merged = [...prev, ...more.filter(x => !seen.has(x.id))]
        for (const op of replayOps) {
          merged = applyDesktopRealtimeOp(merged, op, nav, kindFilter, debouncedQuery, bound)
        }
        return merged
      })
      setHasMore(moreAvail)
    } catch (e) {
      notify(formatError(e))
    } finally {
      activeDeskQueryCountRef.current = Math.max(0, activeDeskQueryCountRef.current - 1)
      if (activeDeskQueryCountRef.current === 0) {
        deskSseJournalRef.current.length = 0
      }
      setLoadingMore(false)
    }
  }, [applyDesktopRealtimeOp, commitItems, debouncedQuery, fetchServerQuery, hasMore, items, kindFilter, loadingMore, nav, notify])

  const reconcileCurrentViewAndCounts = useCallback((): Promise<void> => {
    const batchEpochAtStart = desktopBatchEpochRef.current
    const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
    const keepLen = Math.max(PAGE_SIZE, itemsRef.current.length)
    if (cNav !== 'settings' && scrollPaneRef.current && scrollPaneRef.current.scrollTop > 16) {
      pendingScrollAnchorRef.current = captureFirstVisibleAnchor()
    }
    let selfP: Promise<void> | null = null
    const runP = (async () => {
      try {
        const [, queryStatus] = await Promise.all([
          refreshStatusOnly().catch(() => {}),
          cNav !== 'settings'
            ? fetchServerQuery(cNav, cKind, cQ, keepLen)
            : Promise.resolve<'committed'>('committed'),
        ])
        if (queryStatus === 'committed') {
          if (batchEpochAtStart > reconciledDesktopBatchEpochRef.current) {
            reconciledDesktopBatchEpochRef.current = batchEpochAtStart
          }
          const op = inFlightDesktopCopyRef.current
          if (op && !itemsRef.current.some(x => isSameTransferSnapshot(x, op))) {
            op.invalidated = true
          }
        } else if (queryStatus === 'superseded') {
          if (inFlightDesktopBatchRef.current && inFlightDesktopBatchRef.current !== selfP) {
            await inFlightDesktopBatchRef.current
          }
        } else {
          if (batchEpochAtStart > failedDesktopBatchEpochRef.current) {
            failedDesktopBatchEpochRef.current = batchEpochAtStart
          }
        }
      } catch {
        if (batchEpochAtStart > failedDesktopBatchEpochRef.current) {
          failedDesktopBatchEpochRef.current = batchEpochAtStart
        }
      } finally {
        if (selfP && inFlightDesktopBatchRef.current === selfP) {
          inFlightDesktopBatchRef.current = null
        }
      }
    })()
    selfP = runP
    inFlightDesktopBatchRef.current = runP
    return runP
  }, [captureFirstVisibleAnchor, fetchServerQuery, refreshStatusOnly])

  // Subscribe to SSE real-time stream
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
          void reconcileCurrentViewAndCounts()
        }
        connectedOnce = true
        void reloadSettingsMonotonic().catch(() => {})
      }
      es.onmessage = ev => {
        try {
          const msg = JSON.parse(ev.data) as RealtimeMessage
          if (
            msg.event === 'transfer_added' ||
            msg.event === 'transfer_updated' ||
            msg.event === 'transfer_deleted'
          ) {
            const seq = ++deskSseSeqRef.current
            if (activeDeskQueryCountRef.current > 0) {
              deskSseJournalRef.current.push({ seq, msg })
              if (deskSseJournalRef.current.length > 512) {
                const dropped = deskSseJournalRef.current.splice(
                  0,
                  deskSseJournalRef.current.length - 512,
                )
                if (dropped.length > 0) {
                  const lastEv = dropped[dropped.length - 1].seq
                  if (lastEv > deskEvictedSseSeqRef.current) {
                    deskEvictedSseSeqRef.current = lastEv
                  }
                }
              }
            }
          }
          if (msg.event === 'transfer_added') {
            if (
              inFlightDesktopCopyRef.current &&
              inFlightDesktopCopyRef.current.id === msg.data.id &&
              !isSameTransferSnapshot(inFlightDesktopCopyRef.current, msg.data)
            ) {
              inFlightDesktopCopyRef.current.invalidated = true
            }
            if (
              qlSessionRef.current?.id === msg.data.id &&
              qlSessionRef.current.sha256 &&
              qlSessionRef.current.created_at &&
              !isSameTransferSnapshot(
                {
                  id: qlSessionRef.current.id,
                  sha256: qlSessionRef.current.sha256,
                  created_at: qlSessionRef.current.created_at,
                },
                msg.data,
              )
            ) {
              closeQuickLook({ openSeq: qlSessionRef.current.openSeq })
              commitFetchedQlItem(prev =>
                prev?.id === msg.data.id && !isSameTransferSnapshot(prev, msg.data) ? null : prev,
              )
            }
            void refreshStatusOnly().catch(() => {})
            const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
            const activeScope = makeScopeKey(cNav, cKind, cQ)
            const cur =
              hasMoreRef.current && pageCursorRef.current?.scopeKey === activeScope
                ? pageCursorRef.current
                : null
            if (matchesActiveFilter(msg.data, cNav, cKind, cQ)) {
              const scroller = scrollPaneRef.current
              if (scroller && scroller.scrollTop > 24 && !itemsRef.current.some(x => x.id === msg.data.id)) {
                pendingScrollAnchorRef.current = captureFirstVisibleAnchor()
              }
            }
            commitItems(prev => applyDesktopRealtimeOp(prev, msg, cNav, cKind, cQ, cur))
          } else if (msg.event === 'transfer_updated') {
            const item = msg.data
            if (
              inFlightDesktopCopyRef.current &&
              inFlightDesktopCopyRef.current.id === item.id &&
              (!isSameTransferSnapshot(inFlightDesktopCopyRef.current, item) ||
                (activeCriteriaRef.current.nav !== 'archived' && item.archived_at !== null))
            ) {
              inFlightDesktopCopyRef.current.invalidated = true
            }
            const prevExisting = itemsRef.current.find(x => x.id === item.id)
            if (
              !prevExisting ||
              prevExisting.direction !== item.direction ||
              Boolean(prevExisting.acknowledged_at) !== Boolean(item.acknowledged_at) ||
              Boolean(prevExisting.archived_at) !== Boolean(item.archived_at)
            ) {
              void refreshStatusOnly().catch(() => {})
            }
            commitFetchedQlItem(prev =>
              prev?.id === item.id
                ? isSameTransferSnapshot(prev, item)
                  ? mergeTransferPreservingText(prev, item)
                  : prev
                : prev,
            )
            const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
            const activeScope = makeScopeKey(cNav, cKind, cQ)
            const cur =
              hasMoreRef.current && pageCursorRef.current?.scopeKey === activeScope
                ? pageCursorRef.current
                : null
            commitItems(prev => applyDesktopRealtimeOp(prev, msg, cNav, cKind, cQ, cur))
          } else if (msg.event === 'transfer_deleted') {
            if (
              inFlightDesktopCopyRef.current &&
              matchesDeletedEvent(inFlightDesktopCopyRef.current, msg.data)
            ) {
              inFlightDesktopCopyRef.current.invalidated = true
            }
            void refreshStatusOnly().catch(() => {})
            const del = msg.data
            const pendingQl = inFlightQlFetchRef.current
            if (pendingQl && pendingQl.id === del.id) {
              if (
                pendingQl.sha256 &&
                pendingQl.created_at &&
                matchesDeletedEvent(
                  {
                    id: pendingQl.id,
                    sha256: pendingQl.sha256,
                    created_at: pendingQl.created_at,
                  },
                  del,
                )
              ) {
                pendingQl.invalidated = true
              } else {
                pendingQl.deletedSnaps.push({
                  sha256: del.sha256,
                  created_at: del.created_at,
                })
              }
            }
            const liveItem = itemsRef.current.find(x => x.id === del.id) ?? null
            const knownQlItem =
              liveItem ??
              (fetchedQlItemRef.current?.id === del.id ? fetchedQlItemRef.current : null)
            const sess = qlSessionRef.current
            if (sess && sess.id === del.id) {
              if (sess.sha256 && sess.created_at) {
                if (
                  matchesDeletedEvent(
                    { id: sess.id, sha256: sess.sha256, created_at: sess.created_at },
                    del,
                  )
                ) {
                  closeQuickLook({ openSeq: sess.openSeq })
                }
              } else if (knownQlItem) {
                if (matchesDeletedEvent(knownQlItem, del)) {
                  closeQuickLook({ openSeq: sess.openSeq })
                }
              } else if (!del.sha256 && !del.created_at) {
                closeQuickLook({ openSeq: sess.openSeq })
              }
            }
            commitFetchedQlItem(prev =>
              prev && matchesDeletedEvent(prev, del) ? null : prev,
            )
            commitItems(prev => prev.filter(x => !matchesDeletedEvent(x, del)))
            const shouldClearSelection = liveItem
              ? matchesDeletedEvent(liveItem, del)
              : !knownQlItem || matchesDeletedEvent(knownQlItem, del)
            if (shouldClearSelection) {
              setSelectedIds(prev => {
                if (!prev.has(del.id)) return prev
                const next = new Set(prev)
                next.delete(del.id)
                return next
              })
            }
          } else if (msg.event === 'transfers_batch_changed') {
            desktopBatchEpochRef.current += 1
            void reconcileCurrentViewAndCounts()
            void reloadSettingsMonotonic().catch(() => {})
          } else if (msg.event === 'device_changed') {
            void loadStatusAndSettings()
          } else if (msg.event === 'settings_changed') {
            void reloadSettingsMonotonic().catch(() => {})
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
  }, [captureFirstVisibleAnchor, loadStatusAndSettings, reconcileCurrentViewAndCounts, refreshStatusOnly, reloadSettingsMonotonic])

  // Tauri native events
  useEffect(() => {
    if (!isTauriDesktop()) return
    let maxRaf: number | null = null
    const syncMax = () => {
      if (maxRaf !== null) return
      maxRaf = window.requestAnimationFrame(() => {
        maxRaf = null
        void isMaximized()
          .then(v => setMaximized(prev => (prev === v ? prev : v)))
          .catch(() => {})
      })
    }
    syncMax()
    window.addEventListener('resize', syncMax, { passive: true })

    const unsubs: Array<() => void> = []
    void onTauriEvent<boolean>('native-drag-hover', hovering =>
      setDragHover(prev => (prev === hovering ? prev : hovering)),
    ).then(u => unsubs.push(u))
    void onTauriEvent<string[]>('native-files-dropped', paths => {
      if (!paths.length) return
      void importDroppedPaths<TransferItem>(paths)
        .then(created => {
          if (created.length) {
            void refreshStatusOnly().catch(() => {})
            const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
            const matching = created.filter(c => matchesActiveFilter(c, cNav, cKind, cQ))
            if (matching.length) {
              commitItems(prev => {
                const ids = new Set(matching.map(c => c.id))
                return [...matching, ...prev.filter(x => !ids.has(x.id))]
              })
            }
            setSelectedIds(new Set([created[0].id]))
            setAnchorId(created[0].id)
            notify(
              getActiveUiLang() === 'en'
                ? `Queued ${created.length} file(s) for iPhone`
                : `已加入发往手机队列（${created.length} 项）`,
            )
          }
        })
        .catch(e => notify(formatError(e)))
    }).then(u => unsubs.push(u))

    void onTauriEvent<
      string | { id: string; sha256?: string | null; created_at?: string | null }
    >('focus-transfer', payload => {
      const tid = typeof payload === 'string' ? payload : payload.id
      const tsha = typeof payload === 'string' ? undefined : payload.sha256
      const tcreated = typeof payload === 'string' ? undefined : payload.created_at
      navigateTo('all')
      setSelectedIds(new Set([tid]))
      setAnchorId(tid)
      openQuickLookTarget(tid, tsha, tcreated)
    }).then(u => unsubs.push(u))

    return () => {
      window.removeEventListener('resize', syncMax)
      if (maxRaf !== null) window.cancelAnimationFrame(maxRaf)
      unsubs.forEach(u => u())
    }
  }, [commitItems, navigateTo, notify, openQuickLookTarget, refreshStatusOnly])

  // Scope-verified client filter: O(1) zero-allocation pass-through when server scope is settled & search box is empty,
  // while still filtering immediately during tab transitions or live typing!
  const expectedScopeKey = makeScopeKey(nav, kindFilter, debouncedQuery)
  const trimmedSearch = searchInput.trim()
  const isScopeSettled =
    committedScopeKey === expectedScopeKey && trimmedSearch === debouncedQuery

  const filteredItems = useMemo(() => {
    if (isScopeSettled && !trimmedSearch) return items
    return items.filter(item => matchesActiveFilter(item, nav, kindFilter, trimmedSearch))
  }, [isScopeSettled, items, kindFilter, nav, trimmedSearch])

  // Restore exact reading anchor after viewMode / selectionMode toggle or top-inserted inbound item!
  useLayoutEffect(() => {
    const anchor = pendingScrollAnchorRef.current
    if (!anchor) return
    const scroller = scrollPaneRef.current
    if (!scroller) {
      pendingScrollAnchorRef.current = null
      return
    }
    const el = scroller.querySelector<HTMLElement>(`[data-transfer-id="${CSS.escape(anchor.id)}"]`)
    if (el) {
      pendingScrollAnchorRef.current = null
      const scrollerTop = scroller.getBoundingClientRect().top
      const currOffset = el.getBoundingClientRect().top - scrollerTop
      const delta = currOffset - anchor.prevViewportOffset
      if (Math.abs(delta) > 1) {
        scroller.scrollTop += delta
      }
      return
    }
    // If switching list <-> grid at deep scroll placed the anchor outside the mounted window,
    // jump to its estimated row offset first, then refine to the exact pixel on the next layout pass!
    if (!anchor.estimated) {
      const idx = filteredItems.findIndex(i => i.id === anchor.id)
      if (idx >= 0) {
        anchor.estimated = true
        const pitch = viewMode === 'grid' ? pitchRef.current.grid : pitchRef.current.list
        const estItemTop =
          viewMode === 'grid'
            ? Math.floor(idx / Math.max(1, gridColsRef.current)) * pitch
            : idx * pitch
        scroller.scrollTop = Math.max(0, estItemTop - anchor.prevViewportOffset)
        return
      }
    }
    pendingScrollAnchorRef.current = null
  }, [filteredItems, items, selectionMode, viewMode])

  // Authoritative sidebar counts from SQLite `/api/status`
  const totalActiveCount =
    status?.active_total_count ??
    (nav === 'all' && kindFilter === 'all' && !searchInput ? filteredItems.length : 0)
  const inboundCount = status?.inbound_count ?? 0
  const outboundPendingCount = status?.outbound_pending_count ?? 0
  const displayArchivedCount = status?.archived_count ?? 0

  const archivableVisibleItems = useMemo(
    () =>
      !isScopeSettled || nav === 'archived' || nav === 'settings'
        ? EMPTY_ITEMS
        : filteredItems.filter(
            i => !i.pinned && (i.direction === 'inbound' || Boolean(i.acknowledged_at)),
          ),
    [filteredItems, isScopeSettled, nav],
  )

  const visibleSelectedItems = useMemo(
    () => (selectedIds.size === 0 ? EMPTY_ITEMS : filteredItems.filter(i => selectedIds.has(i.id))),
    [filteredItems, selectedIds],
  )

  const visibleSelectedSet = useMemo(
    () =>
      visibleSelectedItems.length === 0
        ? EMPTY_ID_SET
        : new Set(visibleSelectedItems.map(i => i.id)),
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

  const multiActive = selectionMode || visibleSelectedItems.length > 1
  const showBatchDock = nav !== 'settings' && multiActive
  const batchDockPresence = useAnimatedPresence(showBatchDock, 115)
  const toastPresence = useAnimatedPresence(Boolean(toast), 115)

  const liveQuickLookItem = useMemo(() => {
    if (!qlSession) return null
    const found = items.find(i => i.id === qlSession.id) || null
    if (!found) return null
    if (qlSession.sha256 && found.sha256 !== qlSession.sha256) return null
    if (qlSession.created_at && found.created_at !== qlSession.created_at) return null
    return found
  }, [items, qlSession])

  // Strictly match `(id, sha256, created_at)` of `qlSession` so opening notification A can NEVER display or archive replacement B!
  const resolvedQlItem = useMemo(() => {
    if (!qlSession) return null
    if (liveQuickLookItem) return liveQuickLookItem
    if (
      fetchedQlItem &&
      fetchedQlItem.id === qlSession.id &&
      (!qlSession.sha256 || fetchedQlItem.sha256 === qlSession.sha256) &&
      (!qlSession.created_at || fetchedQlItem.created_at === qlSession.created_at)
    ) {
      return fetchedQlItem
    }
    return null
  }, [fetchedQlItem, liveQuickLookItem, qlSession])

  useEffect(() => {
    if (resolvedQlItem) {
      setClosingQlItem(resolvedQlItem)
    }
  }, [resolvedQlItem])

  useEffect(() => {
    if (!qlSession || resolvedQlItem) {
      return
    }
    const reqState = {
      openSeq: qlSession.openSeq,
      id: qlSession.id,
      sha256: qlSession.sha256,
      created_at: qlSession.created_at,
      invalidated: false,
      deletedSnaps: [] as Array<{ sha256?: string; created_at?: string }>,
    }
    inFlightQlFetchRef.current = reqState
    void fetchTransferById(reqState.id)
      .then(res => {
        if (qlSessionRef.current?.openSeq !== reqState.openSeq) return
        if (
          reqState.invalidated ||
          res.id !== reqState.id ||
          (reqState.sha256 && res.sha256 !== reqState.sha256) ||
          (reqState.created_at && res.created_at !== reqState.created_at) ||
          reqState.deletedSnaps.some(d =>
            matchesDeletedEvent(res, {
              id: reqState.id,
              sha256: d.sha256,
              created_at: d.created_at,
            }),
          )
        ) {
          closeQuickLook({ openSeq: reqState.openSeq })
          return
        }
        commitFetchedQlItem(res)
      })
      .catch(err => {
        if (qlSessionRef.current?.openSeq === reqState.openSeq) {
          closeQuickLook({ openSeq: reqState.openSeq })
          notify(
            err instanceof ApiError && err.status === 404
              ? getActiveUiLang() === 'en'
                ? 'This transfer item has been deleted'
                : '该文件记录已被删除'
              : formatError(err),
          )
        }
      })
      .finally(() => {
        if (inFlightQlFetchRef.current === reqState) {
          inFlightQlFetchRef.current = null
        }
      })
  }, [closeQuickLook, commitFetchedQlItem, notify, qlSession, resolvedQlItem])

  const qlPresence = useAnimatedPresence(Boolean(quickLookId && resolvedQlItem), 95)
  const activeQlItem = quickLookId ? resolvedQlItem : closingQlItem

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
      if (indexHint !== undefined && indexHint >= 0) {
        const pitch = viewMode === 'grid' ? pitchRef.current.grid : pitchRef.current.list
        const estTop =
          viewMode === 'grid'
            ? Math.floor(indexHint / Math.max(1, gridColsRef.current)) * pitch
            : indexHint * pitch
        container.scrollTo({
          top: Math.max(0, estTop - container.clientHeight * 0.35),
        })
        let attempts = 0
        const tryFocusMounted = () => {
          const mounted = container.querySelector<HTMLElement>(selector)
          if (mounted) {
            mounted.scrollIntoView({ block: 'nearest' })
            mounted.focus({ preventScroll: true })
          } else if (attempts < 4) {
            attempts += 1
            window.requestAnimationFrame(tryFocusMounted)
          }
        }
        window.requestAnimationFrame(tryFocusMounted)
      }
    },
    [viewMode],
  )

  const handleGridColumnsChange = useCallback((cols: number) => {
    gridColsRef.current = Math.max(1, cols)
  }, [])

  const handlePitchMeasured = useCallback((listPitch: number, gridPitch: number) => {
    pitchRef.current = { list: listPitch, grid: gridPitch }
  }, [])

  const handleContextOpenChange = useCallback((open: boolean) => {
    contextMenuOpenRef.current = open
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
          const msg = await copyTransferToClipboard(item.id, isTextLike ? 'text' : 'auto', {
            sha256: item.sha256,
            created_at: item.created_at,
          })
          notify(msg)
        } else if (isTextLike) {
          const copyOp = {
            id: item.id,
            sha256: item.sha256,
            created_at: item.created_at,
            invalidated: false,
            startBatchEpoch: desktopBatchEpochRef.current,
          }
          inFlightDesktopCopyRef.current = copyOp
          const hasUnreconciledBatch = () =>
            reconciledDesktopBatchEpochRef.current < desktopBatchEpochRef.current
          const isStillActive = () =>
            !copyOp.invalidated &&
            !hasUnreconciledBatch() &&
            inFlightDesktopCopyRef.current === copyOp &&
            itemsRef.current.some(x => isSameTransferSnapshot(x, copyOp))
          const ensureValidAsync = async (): Promise<boolean> => {
            while (!copyOp.invalidated && inFlightDesktopCopyRef.current === copyOp && hasUnreconciledBatch()) {
              if (
                !inFlightDesktopBatchRef.current &&
                failedDesktopBatchEpochRef.current > copyOp.startBatchEpoch
              ) {
                copyOp.invalidated = true
                return false
              }
              const pending = inFlightDesktopBatchRef.current ?? reconcileCurrentViewAndCounts()
              await pending
              if (hasUnreconciledBatch() && !inFlightDesktopBatchRef.current) {
                copyOp.invalidated = true
                return false
              }
            }
            return isStillActive()
          }
          try {
            if (item.text_content !== null) {
              if (hasUnreconciledBatch() && !(await ensureValidAsync())) return
              const ok = await copyTextCrossContext(item.text_content, isStillActive)
              if (!ok || !(await ensureValidAsync())) return
              const dt = getDict(getActiveUiLang())
              notify(dt.toastCopied)
            } else {
              const full = await fetchTransferFullText(copyOp.id, copyOp)
              if (!(await ensureValidAsync())) return
              const ok = await copyTextCrossContext(full, isStillActive)
              if (!ok || !(await ensureValidAsync())) return
              const dt = getDict(getActiveUiLang())
              notify(dt.toastCopied)
            }
          } finally {
            if (inFlightDesktopCopyRef.current === copyOp) {
              inFlightDesktopCopyRef.current = null
            }
          }
        }
      } catch (e) {
        notify(formatError(e))
      }
    },
    [notify, reconcileCurrentViewAndCounts],
  )

  const handleDeleteItem = useCallback(
    async (item: TransferItem) => {
      const focusWasInRecords = Boolean(
        (document.activeElement as HTMLElement | null)?.closest('.transfer-views-root'),
      )
      const prevIdx = filteredItems.findIndex(x => isSameTransferSnapshot(x, item))
      const neighbor =
        prevIdx >= 0
          ? (filteredItems[prevIdx + 1] ?? filteredItems[prevIdx - 1] ?? null)
          : null
      try {
        await deleteTransferSnapshot(item)
        closeQuickLook(item)
        commitFetchedQlItem(prev => (isSameTransferSnapshot(prev, item) ? null : prev))
        commitItems(prev => prev.filter(x => !isSameTransferSnapshot(x, item)))
        const replacedByOther = itemsRef.current.some(
          x => x.id === item.id && !isSameTransferSnapshot(x, item),
        )
        if (!replacedByOther) {
          setSelectedIds(prev => {
            const next = new Set(prev)
            const wasOnlySelected = next.size <= 1 && next.has(item.id)
            next.delete(item.id)
            if (wasOnlySelected && neighbor) {
              next.add(neighbor.id)
            }
            return next
          })
          if (neighbor && (anchorId === item.id || focusWasInRecords)) {
            setAnchorId(neighbor.id)
            if (focusWasInRecords) {
              window.requestAnimationFrame(() => {
                document
                  .querySelector<HTMLElement>(
                    `.transfer-views-root [data-transfer-id="${CSS.escape(neighbor.id)}"]`,
                  )
                  ?.focus({ preventScroll: true })
              })
            }
          }
        }
        void refreshStatusOnly().catch(() => {})
        notify(
          getActiveUiLang() === 'en' ? `Deleted "${item.name}"` : `已删除「${item.name}」`,
        )
      } catch (e) {
        notify(formatError(e))
      }
    },
    [anchorId, filteredItems, notify, refreshStatusOnly],
  )

  const handleTogglePin = useCallback(
    async (item: TransferItem) => {
      try {
        const updated = await updateTransfer(item.id, { pinned: !item.pinned }, item)
        commitFetchedQlItem(prev =>
          isSameTransferSnapshot(prev, updated) ? mergeTransferPreservingText(prev, updated) : prev,
        )
        commitItems(prev =>
          prev
            .map(x =>
              isSameTransferSnapshot(x, updated) ? mergeTransferPreservingText(x, updated) : x,
            )
            .sort((a, b) => {
              if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
              if (a.created_at !== b.created_at) return b.created_at.localeCompare(a.created_at)
              return b.id.localeCompare(a.id)
            }),
        )
        const dt = getDict(getActiveUiLang())
        notify(!item.pinned ? dt.toastPinned : dt.toastUnpinned)
      } catch (e) {
        notify(formatError(e))
      }
    },
    [commitFetchedQlItem, commitItems, notify],
  )

  const handleToggleArchive = useCallback(
    async (item: TransferItem): Promise<boolean> => {
      const nextArchived = !item.archived_at
      try {
        const updated = await updateTransfer(item.id, { archived: nextArchived }, item)
        const merged = mergeTransferPreservingText(item, updated)
        commitFetchedQlItem(prev =>
          isSameTransferSnapshot(prev, merged) ? mergeTransferPreservingText(prev, merged) : prev,
        )
        const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
        if (!matchesActiveFilter(merged, cNav, cKind, cQ)) {
          commitItems(prev => prev.filter(x => !isSameTransferSnapshot(x, merged)))
        } else {
          commitItems(prev => {
            const existing = prev.find(x => x.id === merged.id)
            if (existing && !isSameTransferSnapshot(existing, merged)) {
              return prev
            }
            return [
              mergeTransferPreservingText(existing, merged),
              ...prev.filter(x => x.id !== merged.id),
            ]
          })
        }
        const replacedByOther = itemsRef.current.some(
          x => x.id === item.id && !isSameTransferSnapshot(x, item),
        )
        if (!replacedByOther) {
          setSelectedIds(prev => {
            const next = new Set(prev)
            next.delete(item.id)
            return next
          })
        }
        void refreshStatusOnly().catch(() => {})
        const dt = getDict(getActiveUiLang())
        notify(nextArchived ? dt.toastArchived : dt.toastUnarchived)
        return true
      } catch (e) {
        notify(formatError(e))
        return false
      }
    },
    [notify, refreshStatusOnly],
  )

  const handleBatchArchive = useCallback(
    async (archive: boolean) => {
      const snaps = visibleSelectedItems.map(i => ({
        id: i.id,
        sha256: i.sha256,
        created_at: i.created_at,
      }))
      if (!snaps.length) return
      try {
        const res = await batchTransfers(archive ? 'archive' : 'unarchive', snaps)
        setSelectedIds(new Set())
        setSelectionMode(false)
        const isEnNow = getActiveUiLang() === 'en'
        notify(
          isEnNow
            ? archive
              ? `Archived ${res.changed} item(s)`
              : `Unarchived ${res.changed} item(s)`
            : archive
              ? `已归档 ${res.changed} 项`
              : `已移出归档 ${res.changed} 项`,
        )
      } catch (e) {
        notify(formatError(e))
      }
    },
    [notify, visibleSelectedItems],
  )

  const handleBatchDelete = useCallback(async () => {
    const snaps = visibleSelectedItems.map(i => ({
      id: i.id,
      sha256: i.sha256,
      created_at: i.created_at,
    }))
    if (!snaps.length) return
    const idSet = new Set(snaps.map(s => s.id))
    const focusWasInRecords = Boolean(
      (document.activeElement as HTMLElement | null)?.closest('.transfer-views-root'),
    )
    const firstDelIdx = filteredItems.findIndex(x => idSet.has(x.id))
    let neighbor: TransferItem | null = null
    if (firstDelIdx >= 0) {
      for (let i = firstDelIdx + 1; i < filteredItems.length; i++) {
        if (!idSet.has(filteredItems[i].id)) {
          neighbor = filteredItems[i]
          break
        }
      }
      if (!neighbor) {
        for (let i = firstDelIdx - 1; i >= 0; i--) {
          if (!idSet.has(filteredItems[i].id)) {
            neighbor = filteredItems[i]
            break
          }
        }
      }
    }
    try {
      const res = await batchTransfers('delete', snaps)
      const currSess = qlSessionRef.current
      if (currSess) {
        const matchingSnap = snaps.find(s => s.id === currSess.id)
        if (matchingSnap) {
          closeQuickLook(matchingSnap)
        }
      }
      const survivingReplacedIds = new Set(
        itemsRef.current
          .filter(x => idSet.has(x.id) && !snaps.some(s => isSameTransferSnapshot(x, s)))
          .map(x => x.id),
      )
      setSelectedIds(prev => {
        if (survivingReplacedIds.size === 0) return new Set()
        const kept = new Set<string>()
        for (const sid of prev) {
          if (survivingReplacedIds.has(sid)) kept.add(sid)
        }
        return kept
      })
      setSelectionMode(false)
      if (neighbor && survivingReplacedIds.size === 0) {
        setAnchorId(neighbor.id)
        if (focusWasInRecords) {
          window.requestAnimationFrame(() => {
            document
              .querySelector<HTMLElement>(
                `.transfer-views-root [data-transfer-id="${CSS.escape(neighbor.id)}"]`,
              )
              ?.focus({ preventScroll: true })
          })
        }
      }
      notify(
        getActiveUiLang() === 'en'
          ? `Deleted ${res.changed} item(s)`
          : `已删除 ${res.changed} 项`,
      )
    } catch (e) {
      notify(formatError(e))
    }
  }, [closeQuickLook, filteredItems, notify, visibleSelectedItems])

  const handleArchiveVisibleProcessed = useCallback(async () => {
    const isEnNow = getActiveUiLang() === 'en'
    if (!archivableVisibleItems.length) {
      notify(getDict(getActiveUiLang()).toastNoProcessed)
      return
    }
    const snaps = archivableVisibleItems.map(i => ({
      id: i.id,
      sha256: i.sha256,
      created_at: i.created_at,
    }))
    try {
      const res = await batchTransfers('archive', snaps)
      notify(isEnNow ? `Archived ${res.changed} item(s)` : `已归档当前视图 ${res.changed} 项`)
    } catch (e) {
      notify(formatError(e))
    }
  }, [archivableVisibleItems, notify])

  const handleInlineTextSent = useCallback(
    (created: TransferItem) => {
      void refreshStatusOnly().catch(() => {})
      const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
      if (matchesActiveFilter(created, cNav, cKind, cQ)) {
        commitItems(prev => [created, ...prev.filter(x => x.id !== created.id)])
        setSelectedIds(new Set([created.id]))
        setAnchorId(created.id)
      }
    },
    [refreshStatusOnly],
  )

  const handleQuickLookOpen = useCallback(
    (item: TransferItem) => {
      setSelectedIds(prev => (prev.size > 1 && prev.has(item.id) ? prev : new Set([item.id])))
      setAnchorId(item.id)
      openQuickLookForItem(item)
    },
    [openQuickLookForItem],
  )

  const handleRevealItem = useCallback(
    (item: TransferItem) => {
      void revealTransferInExplorer(item.id, {
        sha256: item.sha256,
        created_at: item.created_at,
      }).catch(e => notify(formatError(e)))
    },
    [notify],
  )

  const handleOpenDefaultItem = useCallback(
    (item: TransferItem) => {
      void openTransferDefault(item.id, {
        sha256: item.sha256,
        created_at: item.created_at,
      }).catch(e => notify(formatError(e)))
    },
    [notify],
  )

  const handlePickSendFiles = useCallback(async () => {
    try {
      if (isTauriDesktop()) {
        const created = await pickOutboxFiles<TransferItem>()
        if (created.length) {
          void refreshStatusOnly().catch(() => {})
          const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
          if (cNav === 'settings' || cNav === 'archived') {
            navigateTo('outbound')
          } else {
            const matching = created.filter(c => matchesActiveFilter(c, cNav, cKind, cQ))
            if (matching.length) {
              commitItems(prev => {
                const ids = new Set(matching.map(c => c.id))
                return [...matching, ...prev.filter(x => !ids.has(x.id))]
              })
            }
          }
          setSelectedIds(new Set([created[0].id]))
          setAnchorId(created[0].id)
          notify(
  getActiveUiLang() === 'en'
    ? `Queued ${created.length} file(s) for iPhone`
    : `已加入发往手机队列（${created.length} 项）`,
)
        }
      } else {
        webFileInputRef.current?.click()
      }
    } catch (e) {
      notify(formatError(e))
    }
  }, [debouncedQuery, kindFilter, nav, navigateTo, notify, refreshStatusOnly])

  // Global keyboard shortcuts
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if (contextMenuOpenRef.current) return

      if (quickLookId) {
        if (e.code === 'Space') {
          const t = e.target as HTMLElement | null
          if (!t?.closest('button, a, input, textarea, video, audio')) {
            e.preventDefault()
            closeQuickLook()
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
        if (target?.closest('button, a, summary, [role="tab"], .batch-dock')) return
        e.preventDefault()
        const focusedAttr = target?.closest('[data-transfer-id]')?.getAttribute('data-transfer-id')
        const current =
          (focusedAttr ? filteredItems.find(i => i.id === focusedAttr) : null) ||
          filteredItems.find(i => i.id === primarySelectedId) ||
          filteredItems[0] ||
          null
        if (!current) return

        // In multi-select state (explicit button OR Ctrl/Shift multi-selection), Space toggles the focused item's selection (Shift+Space previews without losing multi-selection!)
        if (multiActive && !e.shiftKey) {
          handleSelectClick(current.id, { toggle: true, range: false })
        } else {
          if (!multiActive) {
            setSelectedIds(new Set([current.id]))
          }
          setAnchorId(current.id)
          openQuickLookForItem(current)
        }
        return
      }

      if (
        ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(e.key) &&
        nav !== 'settings' &&
        filteredItems.length > 0
      ) {
        // Respond only when focus is on document body or inside `.transfer-views-root` (never toolbar/sidebar/batch-dock)
        const inRecordsOrBody =
          !target || target === document.body || Boolean(target.closest('.transfer-views-root'))
        if (!inRecordsOrBody) return

        e.preventDefault()
        const focusedAttr = target?.closest('[data-transfer-id]')?.getAttribute('data-transfer-id')
        const baseId = focusedAttr || primarySelectedId
        const idx = filteredItems.findIndex(i => i.id === baseId)
        let step = 1
        if (viewMode === 'grid' && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
          step = Math.max(1, gridColsRef.current)
        }
        const delta = e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -step : step
        const nextIdx = idx < 0 ? 0 : Math.max(0, Math.min(filteredItems.length - 1, idx + delta))
        const nextItem = filteredItems[nextIdx]
        if (nextItem) {
          if (!multiActive) {
            setSelectedIds(new Set([nextItem.id]))
          }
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
              void refreshStatusOnly().catch(() => {})
              const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
              const matching = created.filter(c => matchesActiveFilter(c, cNav, cKind, cQ))
              if (matching.length) {
                commitItems(prev => {
                  const ids = new Set(matching.map(c => c.id))
                  return [...matching, ...prev.filter(x => !ids.has(x.id))]
                })
              }
              setSelectedIds(new Set([created[0].id]))
              setAnchorId(created[0].id)
              notify(
                getActiveUiLang() === 'en'
                  ? `Queued ${created.length} clipboard file(s) for iPhone`
                  : `已将剪贴板文件加入发往手机（${created.length} 项）`,
              )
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
            void refreshStatusOnly().catch(() => {})
            const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
            if (matchesActiveFilter(created, cNav, cKind, cQ)) {
              commitItems(prev => [created, ...prev.filter(x => x.id !== created.id)])
            }
            setSelectedIds(new Set([created.id]))
            setAnchorId(created.id)
            notify(getDict(getActiveUiLang()).toastClipTextSent)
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
    commitItems,
    filteredItems,
    handleBatchArchive,
    handleBatchDelete,
    handleCopyItem,
    handleDeleteItem,
    handleSelectClick,
    handleToggleArchive,
    multiActive,
    nav,
    navigateTo,
    notify,
    primarySelectedId,
    quickLookId,
    refreshStatusOnly,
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
        void refreshStatusOnly().catch(() => {})
        const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
        if (cNav === 'settings' || cNav === 'archived') {
          navigateTo('outbound')
        } else {
          const matching = created.filter(c => matchesActiveFilter(c, cNav, cKind, cQ))
          if (matching.length) {
            commitItems(prev => {
              const ids = new Set(matching.map(c => c.id))
              return [...matching, ...prev.filter(x => !ids.has(x.id))]
            })
          }
        }
        setSelectedIds(new Set([created[0].id]))
        setAnchorId(created[0].id)
        notify(
  getActiveUiLang() === 'en'
    ? `Queued ${created.length} file(s) for iPhone`
    : `已加入发往手机队列（${created.length} 项）`,
)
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

  const qlIndex = useMemo(
    () =>
      qlPresence.mounted && activeQlItem
        ? filteredItems.findIndex(i => isSameTransferSnapshot(i, activeQlItem))
        : -1,
    [activeQlItem, filteredItems, qlPresence.mounted],
  )
  const networkReachable = Boolean(status?.listening_lan || settings?.tailscale_domain.trim())
  const pairedReady = Boolean(status && networkReachable && status.paired_devices > 0)
  const selectedTotalBytes = useMemo(
    () => visibleSelectedItems.reduce((sum, it) => sum + it.size_bytes, 0),
    [visibleSelectedItems],
  )

  const t = getDict(lang)
  const isEn = lang === 'en'

  const kindLabelFor = (k: KindFilter): string => {
    switch (k) {
      case 'all':
        return t.filterAllTypes
      case 'image':
        return t.filterImage
      case 'video':
        return t.filterVideo
      case 'pdf':
        return t.filterPdf
      case 'text':
        return t.filterText
      default:
        return t.filterOther
    }
  }

  const navTitle =
    nav === 'all'
      ? t.navRecentTitle
      : nav === 'inbound'
        ? t.navInbound
        : nav === 'outbound'
          ? t.navOutbound
          : nav === 'archived'
            ? t.navArchived
            : t.navSettings

  const showQuickSendBar = nav === 'all' || nav === 'inbound' || nav === 'outbound'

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
                void refreshStatusOnly().catch(() => {})
                const { nav: cNav, kindFilter: cKind, debouncedQuery: cQ } = activeCriteriaRef.current
                const matching = created.filter(c => matchesActiveFilter(c, cNav, cKind, cQ))
                if (matching.length) {
                  commitItems(prev => {
                    const ids = new Set(matching.map(c => c.id))
                    return [...matching, ...prev.filter(x => !ids.has(x.id))]
                  })
                }
                setSelectedIds(new Set([created[0].id]))
                setAnchorId(created[0].id)
                notify(
  getActiveUiLang() === 'en'
    ? `Queued ${created.length} file(s) for iPhone`
    : `已加入发往手机队列（${created.length} 项）`,
)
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
          <span className="sidebar-brand-title">{t.appName}</span>
        </div>

        <nav
          ref={navListRef}
          className={`nav-list${navPill.ready ? ' has-pill' : ''}`}
          aria-label={t.navMainAria}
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
            {t.navAll}
            {totalActiveCount > 0 && <span className="nav-badge">{totalActiveCount}</span>}
          </button>

          <button
            type="button"
            data-nav-active={nav === 'inbound' ? 'true' : 'false'}
            className={`nav-btn${nav === 'inbound' ? ' active' : ''}`}
            onClick={() => navigateTo('inbound')}
          >
            <Icon name="inbox" size={15} />
            {t.navInbound}
            {inboundCount > 0 && <span className="nav-badge">{inboundCount}</span>}
          </button>

          <button
            type="button"
            data-nav-active={nav === 'outbound' ? 'true' : 'false'}
            className={`nav-btn${nav === 'outbound' ? ' active' : ''}`}
            onClick={() => navigateTo('outbound')}
          >
            <Icon name="outbox" size={15} />
            {t.navOutbound}
            {outboundPendingCount > 0 && <span className="nav-badge">{outboundPendingCount}</span>}
          </button>

          <button
            type="button"
            data-nav-active={nav === 'archived' ? 'true' : 'false'}
            className={`nav-btn${nav === 'archived' ? ' active' : ''}`}
            onClick={() => navigateTo('archived')}
          >
            <Icon name="archive" size={15} />
            {t.navArchived}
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
            {t.navSettings}
          </button>
        </nav>

        <div className="sidebar-footer">
          <button
            type="button"
            className="sidebar-status-btn"
            onClick={() => navigateTo('settings', !pairedReady)}
            title={
              status?.listening_lan
                ? `${t.tipLanPrefix}${status.lan_ips[0] || status.mdns_host}`
                : settings?.tailscale_domain.trim()
                  ? `${t.tipTailscalePrefix}${settings.tailscale_domain.trim()}`
                  : t.tipLocalOnly
            }
          >
            <span className={`status-dot ${pairedReady ? 'ready' : 'waiting'}`} />
            <span className="sidebar-status-text">
              {pairedReady ? t.statusPaired : networkReachable ? t.statusWaitingPair : t.statusLocalOnly}
            </span>
          </button>

          {isTauriDesktop() && (
            <button
              type="button"
              className="icon-btn compact"
              title={t.openSyncFolder}
              aria-label={t.openSyncFolder}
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

        <header
          className={`toolbar${showQuickSendBar ? ' has-send-bar' : ''}`}
          {...bindDragRegion()}
        >
          <div className="toolbar-left">
            <h1>{navTitle}</h1>

            {nav !== 'settings' && (
              <>
                <div className="filter-pills" role="tablist" aria-label={t.filterAria}>
                  {KIND_KEYS.map(key => (
                    <button
                      key={key}
                      type="button"
                      role="tab"
                      aria-selected={kindFilter === key}
                      className={`filter-pill${kindFilter === key ? ' active' : ''}`}
                      onClick={() => handleKindFilterChange(key === 'all' ? 'all' : key)}
                    >
                      {key === 'all' ? t.filterAll : kindLabelFor(key)}
                    </button>
                  ))}
                </div>

                <select
                  className="filter-compact-select"
                  aria-label={t.filterAria}
                  value={kindFilter}
                  onChange={e => handleKindFilterChange(e.target.value as KindFilter)}
                >
                  {KIND_KEYS.map(key => (
                    <option key={key} value={key}>
                      {kindLabelFor(key)}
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
                    aria-label={t.searchAria}
                    value={searchInput}
                    onChange={e => setSearchInput(e.target.value)}
                    placeholder={t.searchPlaceholder}
                  />
                  {searchInput && (
                    <button
                      type="button"
                      className="search-clear-btn"
                      aria-label={t.searchClearAria}
                      onClick={() => setSearchInput('')}
                    >
                      <Icon name="close" size={12} />
                    </button>
                  )}
                </div>

                <SlidingSegmented
                  ariaLabel={t.viewModeAria}
                  value={viewMode}
                  onChange={handleViewModeChange}
                  options={[
                    { value: 'list', title: t.viewList, label: <Icon name="list" size={14} /> },
                    { value: 'grid', title: t.viewGrid, label: <Icon name="grid" size={14} /> },
                  ]}
                />

                {nav !== 'archived' && archivableVisibleItems.length > 0 && (
                  <>
                    <button
                      type="button"
                      className="subtle-action-btn hide-narrow"
                      title={
                        isEn
                          ? `Archive ${archivableVisibleItems.length} processed item(s) in this view`
                          : `将当前列表 ${archivableVisibleItems.length} 项已处理记录移入已归档`
                      }
                      onClick={() => void handleArchiveVisibleProcessed()}
                    >
                      {t.cleanProcessedBtn}
                    </button>
                    <button
                      type="button"
                      className="icon-btn compact show-narrow-inline"
                      title={
                        isEn
                          ? `Archive processed (${archivableVisibleItems.length})`
                          : `归档当前列表已处理项 (${archivableVisibleItems.length})`
                      }
                      aria-label={t.cleanProcessedBtn}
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
                    onClick={handleToggleSelectionMode}
                  >
                    {selectionMode ? t.doneBtn : t.selectBtn}
                  </button>
                )}
              </>
            )}

            {showWinChrome && (
              <div className="win-controls">
                <button
                  type="button"
                  title={t.winMinimize}
                  aria-label={t.winMinimize}
                  onClick={() => isTauriDesktop() && void minimizeWindow()}
                >
                  <Icon name="minimize" size={13} />
                </button>
                <button
                  type="button"
                  title={maximized ? t.winRestore : t.winMaximize}
                  aria-label={maximized ? t.winRestore : t.winMaximize}
                  onClick={() =>
                    isTauriDesktop() && void toggleMaximize().then(isMaximized).then(setMaximized)
                  }
                >
                  <Icon name={maximized ? 'restore' : 'maximize'} size={12} />
                </button>
                <button
                  type="button"
                  className="win-close"
                  title={t.winCloseToTray}
                  aria-label={t.winCloseToTray}
                  onClick={() => isTauriDesktop() && void hideToTray()}
                >
                  <Icon name="close" size={14} />
                </button>
              </div>
            )}
          </div>
        </header>

        {showQuickSendBar && (
          <QuickSendBar
            lang={lang}
            onSent={handleInlineTextSent}
            onPickFiles={() => void handlePickSendFiles()}
            notify={notify}
          />
        )}

        <div className="workspace-body">
          <div ref={scrollPaneRef} className="content-scroll">
            <div key={nav} className="view-stage">
              {nav === 'settings' ? (
                settings ? (
                  <SettingsPane
                    settings={settings}
                    lang={lang}
                    status={status}
                    highlightPairing={highlightPairing}
                    onSwitchLanguage={handleSwitchLanguage}
                    onReloadSettings={reloadSettingsMonotonic}
                    onSettingsChanged={applyVersionedSettings}
                    onStatusReload={loadStatusAndSettings}
                    notify={notify}
                  />
                ) : null
              ) : initialLoading ? (
                <div className="empty-state">
                  <p>{t.loadingRecords}</p>
                </div>
              ) : filteredItems.length === 0 ? (
                <div className="empty-state">
                  <div className="empty-icon-ring">
                    <Icon
                      name={
                        searchInput || kindFilter !== 'all'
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
                    {searchInput
                      ? t.emptyNoMatchTitle
                      : kindFilter !== 'all' && totalActiveCount > 0
                        ? isEn
                          ? `No ${kindLabelFor(kindFilter)} in This View`
                          : `当前视图暂无「${kindLabelFor(kindFilter)}」`
                        : nav === 'archived'
                          ? t.emptyNoArchiveTitle
                          : nav === 'outbound'
                            ? t.emptyNoOutboundTitle
                            : totalActiveCount === 0 && !pairedReady
                              ? t.emptyUnpairedTitle
                              : t.emptyNoTransfersTitle}
                  </h3>
                  <p>
                    {searchInput
                      ? isEn
                        ? `No transfers matching "${searchInput}" in the current view.`
                        : `当前范围未找到包含「${searchInput}」的记录。`
                      : kindFilter !== 'all' && totalActiveCount > 0
                        ? t.emptySwitchAllHint
                        : nav === 'archived'
                          ? t.emptyArchiveHint
                          : pairedReady || nav === 'outbound'
                            ? t.emptySendHint
                            : t.emptyFirstPairHint}
                  </p>
                  {searchInput ? (
                    <button
                      type="button"
                      className="btn btn-secondary"
                      style={{ marginTop: 12 }}
                      onClick={() => setSearchInput('')}
                    >
                      {t.clearSearchBtn}
                    </button>
                  ) : kindFilter !== 'all' && totalActiveCount > 0 ? (
                    <button
                      type="button"
                      className="btn btn-secondary"
                      style={{ marginTop: 12 }}
                      onClick={() => handleKindFilterChange('all')}
                    >
                      {t.viewAllTypesBtn}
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
                        {t.goPairPhoneBtn}
                      </button>
                    )
                  )}
                </div>
              ) : (
                <TransferViews
                  items={filteredItems}
                  lang={lang}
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
                  onPitchMeasured={handlePitchMeasured}
                  onContextOpenChange={handleContextOpenChange}
                  hasMore={hasMore}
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

          {batchDockPresence.mounted && (
            <div className={`batch-dock ${batchDockPresence.stage}`} role="toolbar" aria-label={t.dockAria}>
              <span className="batch-dock-count">
                {visibleSelectedItems.length > 0
                  ? isEn
                    ? `${visibleSelectedItems.length} selected (${formatBytes(selectedTotalBytes)})`
                    : `已选 ${visibleSelectedItems.length} 项 (${formatBytes(selectedTotalBytes)})`
                  : t.dockEmptyHint}
              </span>

              <button type="button" className="dock-btn" onClick={handleSelectAll}>
                {filteredItems.length > 0 && visibleSelectedItems.length === filteredItems.length
                  ? t.dockDeselectAll
                  : t.dockSelectAll}
              </button>

              <div className="batch-dock-sep" />

              <button
                type="button"
                className="dock-btn primary"
                disabled={visibleSelectedItems.length === 0}
                onClick={() => void handleBatchArchive(nav !== 'archived')}
              >
                <Icon name={nav === 'archived' ? 'unarchive' : 'archive'} size={13} />
                {nav === 'archived' ? t.ctxUnarchive : t.ctxArchive}
              </button>

              <button
                type="button"
                className="dock-btn danger"
                disabled={visibleSelectedItems.length === 0}
                onClick={() => void handleBatchDelete()}
              >
                <Icon name="trash" size={13} />
                {t.dockDelete}
              </button>

              <button
                type="button"
                className="dock-btn"
                onClick={() => {
                  setSelectedIds(new Set())
                  setSelectionMode(false)
                }}
              >
                {t.dockCancel}
              </button>
            </div>
          )}

          {dragHover && (
            <div className="drop-frame-indicator">
              <div className="drop-frame-pill">
                <Icon name="send" size={16} />
                <strong>{t.dropTitle}</strong>
                {settings?.auto_save_files && <small>{t.dropMirrorSub}</small>}
              </div>
            </div>
          )}
        </div>
      </main>

      {qlPresence.mounted && activeQlItem && (
        <QuickLook
          item={activeQlItem}
          lang={lang}
          stage={qlPresence.stage}
          baseUrl={baseUrl}
          hasPrev={qlIndex > 0}
          hasNext={qlIndex >= 0 && qlIndex < filteredItems.length - 1}
          onPrev={() => {
            if (qlIndex > 0) {
              const prev = filteredItems[qlIndex - 1]
              setSelectedIds(new Set([prev.id]))
              setAnchorId(prev.id)
              openQuickLookForItem(prev)
            }
          }}
          onNext={() => {
            if (qlIndex >= 0 && qlIndex < filteredItems.length - 1) {
              const next = filteredItems[qlIndex + 1]
              setSelectedIds(new Set([next.id]))
              setAnchorId(next.id)
              openQuickLookForItem(next)
            }
          }}
          onClose={expectedSnap => closeQuickLook(expectedSnap)}
          onUpdated={updated => {
            commitFetchedQlItem(prev =>
              isSameTransferSnapshot(prev, updated)
                ? mergeTransferPreservingText(prev, updated)
                : prev,
            )
            commitItems(prev =>
              prev.map(x =>
                isSameTransferSnapshot(x, updated) ? mergeTransferPreservingText(x, updated) : x,
              ),
            )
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
