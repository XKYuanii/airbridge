import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  ApiError,
  acknowledgeTransferSnapshot,
  apiFetch,
  compareTransferOrder,
  copyTextCrossContext,
  fetchMyShortcutUrls,
  fetchTransferFullText,
  formatBytes,
  formatError,
  formatRelativeTime,
  isSameTransferSnapshot,
  logoutMobileSession,
  matchesDeletedEvent,
  mediaUrl,
  mergeTransferPreservingText,
  previewVersionTag,
  setMobileToken,
  uploadFilesWithProgress,
  type RealtimeMessage,
  type ShortcutUrls,
  type TransferItem,
} from '../api'
import { Icon, kindIconName } from '../icons'
import { getInitialMobileLang, setMobileUiLang, type UiLang } from '../i18n'
import { SlidingSegmented, useAnimatedPresence } from '../motion'
import { ClipboardShortcutSteps } from './ClipboardShortcutSteps'

const OUTBOUND_PAGE_SIZE = 30

interface OutboundPageCursor {
  pinned: boolean
  created_at: string
  id: string
}

const compareOutboundOrder = compareTransferOrder

function applyOutboundRealtimeOp(
  list: TransferItem[],
  msg: RealtimeMessage,
  cursorBound: OutboundPageCursor | null,
): TransferItem[] {
  if (msg.event === 'transfer_added') {
    if (msg.data.direction !== 'outbound' || msg.data.archived_at) return list
    if (cursorBound && compareOutboundOrder(msg.data, cursorBound) > 0) {
      return list.filter(x => x.id !== msg.data.id)
    }
    const existing = list.find(x => x.id === msg.data.id)
    const mergedItem = mergeTransferPreservingText(existing, msg.data)
    return [mergedItem, ...list.filter(x => x.id !== msg.data.id)].sort(compareOutboundOrder)
  }
  if (msg.event === 'transfer_updated') {
    const existing = list.find(x => x.id === msg.data.id)
    if (
      existing &&
      (existing.sha256 !== msg.data.sha256 || existing.created_at !== msg.data.created_at)
    ) {
      return list
    }
    if (msg.data.archived_at || msg.data.direction !== 'outbound') {
      return existing ? list.filter(x => x.id !== msg.data.id) : list
    }
    const exists = Boolean(existing)
    if (cursorBound && compareOutboundOrder(msg.data, cursorBound) > 0) {
      return exists ? list.filter(x => x.id !== msg.data.id) : list
    }
    const next = exists
      ? list.map(x => (x.id === msg.data.id ? mergeTransferPreservingText(x, msg.data) : x))
      : [msg.data, ...list]
    return next.sort(compareOutboundOrder)
  }
  if (msg.event === 'transfer_deleted') {
    return list.filter(x => !matchesDeletedEvent(x, msg.data))
  }
  return list
}

function applyInboundRealtimeOp(list: TransferItem[], msg: RealtimeMessage): TransferItem[] {
  if (msg.event === 'transfer_added') {
    if (msg.data.direction !== 'inbound' || msg.data.archived_at) return list
    const existing = list.find(x => x.id === msg.data.id)
    const mergedItem = mergeTransferPreservingText(existing, msg.data)
    return [mergedItem, ...list.filter(x => x.id !== msg.data.id)]
      .sort(compareTransferOrder)
      .slice(0, 20)
  }
  if (msg.event === 'transfer_updated') {
    const existing = list.find(x => x.id === msg.data.id)
    if (
      existing &&
      (existing.sha256 !== msg.data.sha256 || existing.created_at !== msg.data.created_at)
    ) {
      return list
    }
    if (msg.data.archived_at || msg.data.direction !== 'inbound') {
      return existing ? list.filter(x => x.id !== msg.data.id) : list
    }
    const exists = Boolean(existing)
    const next = exists
      ? list.map(x => (x.id === msg.data.id ? mergeTransferPreservingText(x, msg.data) : x))
      : [msg.data, ...list]
    return next
      .sort(compareTransferOrder)
      .slice(0, 20)
  }
  if (msg.event === 'transfer_deleted') {
    return list.filter(x => !matchesDeletedEvent(x, msg.data))
  }
  return list
}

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
  const outboundItemsRef = useRef<TransferItem[]>(outboundItems)
  outboundItemsRef.current = outboundItems
  const commitOutboundItems = useCallback(
    (nextOrUpdater: TransferItem[] | ((prev: TransferItem[]) => TransferItem[])) => {
      const next =
        typeof nextOrUpdater === 'function'
          ? nextOrUpdater(outboundItemsRef.current)
          : nextOrUpdater
      outboundItemsRef.current = next
      setOutboundItems(next)
    },
    [],
  )
  const inFlightMobileCreatesRef = useRef<
    Set<{
      deletedEvents: Array<{ id: string; sha256?: string; created_at?: string }>
      updatedSnaps: Set<string>
      replacedIds: Map<string, { sha256: string; created_at: string }>
      batchChanged: boolean
    }>
  >(new Set())
  const pendingCopyOpRef = useRef<{
    id: string
    sha256: string
    created_at: string
    invalidated: boolean
    startBatchEpoch: number
  } | null>(null)
  const inFlightRefreshPromiseRef = useRef<Promise<void> | null>(null)
  const lastBatchChangedEpochRef = useRef(0)
  const reconciledBatchEpochRef = useRef(0)
  const lastFailedBatchEpochRef = useRef(0)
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
  const nextReqIdRef = useRef(0)
  const activeRefreshIdRef = useRef(0)
  const activePageReqIdRef = useRef(0)
  const sseSeqRef = useRef(0)
  const evictedSseSeqRef = useRef(0)
  const overflowRefreshScheduledRef = useRef(false)
  const loadDataRef = useRef<(() => Promise<void>) | null>(null)
  const sseJournalRef = useRef<Array<{ seq: number; msg: RealtimeMessage }>>([])
  const committedOutboundRef = useRef<{
    hasMore: boolean
    cursor: OutboundPageCursor | null
  }>({
    hasMore: false,
    cursor: null,
  })
  const [outboundHasMore, setOutboundHasMore] = useState(false)
  const [loadingMoreOutbound, setLoadingMoreOutbound] = useState(false)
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

  async function copyShortcutUrl(url: string, label: string) {
    const ok = await copyTextCrossContext(url)
    if (!ok) return notify(isEn ? 'Copy failed' : '复制失败')
    notify(isEn ? `Copied ${label} URL` : `已复制${label}链接`)
  }

  const pruneSseJournalIfIdle = useCallback(() => {
    if (activeRefreshIdRef.current === 0 && activePageReqIdRef.current === 0) {
      sseJournalRef.current.length = 0
    }
  }, [])

  const scheduleOverflowRefresh = useCallback(() => {
    if (overflowRefreshScheduledRef.current) return
    overflowRefreshScheduledRef.current = true
    queueMicrotask(() => {
      overflowRefreshScheduledRef.current = false
      if (activeRefreshIdRef.current === 0) {
        void loadDataRef.current?.().catch(() => {})
      }
    })
  }, [])

  const loadData = useCallback((): Promise<void> => {
    const reqId = ++nextReqIdRef.current
    activeRefreshIdRef.current = reqId
    // Permanently invalidate any in-flight `loadMoreOutbound` (even if this refresh later fails!)
    activePageReqIdRef.current = 0
    setLoadingMoreOutbound(false)
    sseJournalRef.current.length = 0
    const startSseSeq = sseSeqRef.current
    const batchEpochAtStart = lastBatchChangedEpochRef.current
    let selfPromise: Promise<void> | null = null
    const runPromise = (async () => {
      try {
        const [outList, inList] = await Promise.all([
          apiFetch<TransferItem[]>(`/api/transfers?direction=outbound&limit=${OUTBOUND_PAGE_SIZE}`),
          apiFetch<TransferItem[]>('/api/transfers?direction=inbound&limit=20&summary=1'),
        ])
        if (activeRefreshIdRef.current !== reqId) {
          if (inFlightRefreshPromiseRef.current && inFlightRefreshPromiseRef.current !== selfPromise) {
            await inFlightRefreshPromiseRef.current
          }
          return
        }
        activeRefreshIdRef.current = 0
        if (evictedSseSeqRef.current > startSseSeq) {
          pruneSseJournalIfIdle()
          await Promise.resolve()
          if (activeRefreshIdRef.current === 0) {
            await loadDataRef.current?.()
          } else if (inFlightRefreshPromiseRef.current) {
            await inFlightRefreshPromiseRef.current
          }
          return
        }
        const more = outList.length >= OUTBOUND_PAGE_SIZE
        const tail = outList[outList.length - 1]
        const nextCursor = tail
          ? { pinned: tail.pinned, created_at: tail.created_at, id: tail.id }
          : null
        const replayOps = sseJournalRef.current
          .filter(e => e.seq > startSseSeq)
          .map(e => e.msg)
        committedOutboundRef.current = {
          hasMore: more,
          cursor: nextCursor,
        }
        pruneSseJournalIfIdle()
        const bound = more ? nextCursor : null
        let mergedOut = outList
        let mergedIn = inList
        for (const op of replayOps) {
          mergedOut = applyOutboundRealtimeOp(mergedOut, op, bound)
          mergedIn = applyInboundRealtimeOp(mergedIn, op)
        }
        const inFlightCopy = pendingCopyOpRef.current
        if (
          inFlightCopy &&
          !mergedOut.some(
            x =>
              x.id === inFlightCopy.id &&
              x.sha256 === inFlightCopy.sha256 &&
              x.created_at === inFlightCopy.created_at &&
              !x.archived_at,
          )
        ) {
          inFlightCopy.invalidated = true
        }
        if (batchEpochAtStart > reconciledBatchEpochRef.current) {
          reconciledBatchEpochRef.current = batchEpochAtStart
        }
        setOutboundHasMore(more)
        commitOutboundItems(prev => {
          if (prev.length === 0) return mergedOut
          const prevById = new Map(prev.map(x => [x.id, x]))
          return mergedOut.map(x => mergeTransferPreservingText(prevById.get(x.id), x))
        })
        setRecentSent(prev => {
          if (prev.length === 0) return mergedIn
          const prevById = new Map(prev.map(x => [x.id, x]))
          return mergedIn.map(x => mergeTransferPreservingText(prevById.get(x.id), x))
        })
        void loadShortcutUrls()
      } catch (e) {
        if (activeRefreshIdRef.current === reqId) {
          activeRefreshIdRef.current = 0
          if (batchEpochAtStart > lastFailedBatchEpochRef.current) {
            lastFailedBatchEpochRef.current = batchEpochAtStart
          }
          pruneSseJournalIfIdle()
        }
        throw e
      } finally {
        if (selfPromise && inFlightRefreshPromiseRef.current === selfPromise) {
          inFlightRefreshPromiseRef.current = null
        }
      }
    })()
    selfPromise = runPromise
    inFlightRefreshPromiseRef.current = runPromise
    return runPromise
  }, [loadShortcutUrls, pruneSseJournalIfIdle])
  loadDataRef.current = loadData

  const loadMoreOutbound = useCallback(async () => {
    const snap = committedOutboundRef.current
    if (
      activeRefreshIdRef.current !== 0 ||
      activePageReqIdRef.current !== 0 ||
      !snap.hasMore ||
      !snap.cursor
    ) {
      return
    }
    if (reconciledBatchEpochRef.current < lastBatchChangedEpochRef.current) {
      void loadData().catch(err => notify(formatError(err)))
      return
    }
    const cur = snap.cursor
    const myPageReqId = ++nextReqIdRef.current
    activePageReqIdRef.current = myPageReqId
    const startSseSeq = sseSeqRef.current
    setLoadingMoreOutbound(true)
    try {
      const qs = new URLSearchParams({
        direction: 'outbound',
        limit: String(OUTBOUND_PAGE_SIZE),
        after_pinned: cur.pinned ? '1' : '0',
        after_created: cur.created_at,
        after_id: cur.id,
      })
      const nextPage = await apiFetch<TransferItem[]>(`/api/transfers?${qs.toString()}`)
      if (activeRefreshIdRef.current !== 0 || activePageReqIdRef.current !== myPageReqId) {
        return
      }
      activePageReqIdRef.current = 0
      if (evictedSseSeqRef.current > startSseSeq) {
        pruneSseJournalIfIdle()
        setLoadingMoreOutbound(false)
        scheduleOverflowRefresh()
        return
      }
      const more = nextPage.length >= OUTBOUND_PAGE_SIZE
      const tail = nextPage[nextPage.length - 1]
      const nextCursor = tail
        ? { pinned: tail.pinned, created_at: tail.created_at, id: tail.id }
        : committedOutboundRef.current.cursor
      const replayOps = sseJournalRef.current
        .filter(e => e.seq > startSseSeq)
        .map(e => e.msg)
      committedOutboundRef.current = {
        hasMore: more,
        cursor: nextCursor,
      }
      pruneSseJournalIfIdle()
      setLoadingMoreOutbound(false)
      setOutboundHasMore(more)
      if (nextPage.length > 0 || replayOps.length > 0) {
        const bound = more ? nextCursor : null
        commitOutboundItems(prev => {
          const seen = new Set(prev.map(x => x.id))
          let merged = [...prev, ...nextPage.filter(x => !seen.has(x.id))]
          for (const op of replayOps) {
            merged = applyOutboundRealtimeOp(merged, op, bound)
          }
          return merged
        })
      }
    } catch (e) {
      if (activeRefreshIdRef.current === 0 && activePageReqIdRef.current === myPageReqId) {
        activePageReqIdRef.current = 0
        pruneSseJournalIfIdle()
        setLoadingMoreOutbound(false)
        notify(formatError(e))
      }
    }
  }, [notify, pruneSseJournalIfIdle, scheduleOverflowRefresh])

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
        for (const g of inFlightMobileCreatesRef.current) {
          g.batchChanged = true
        }
        lastBatchChangedEpochRef.current += 1
        void loadData().catch(() => {})
      }
      connectedOnce = true
    }
    es.onmessage = ev => {
      try {
        const msg = JSON.parse(ev.data) as RealtimeMessage
        if (
          msg.event === 'transfer_added' ||
          msg.event === 'transfer_updated' ||
          msg.event === 'transfer_deleted'
        ) {
          const seq = ++sseSeqRef.current
          if (activeRefreshIdRef.current !== 0 || activePageReqIdRef.current !== 0) {
            sseJournalRef.current.push({ seq, msg })
            if (sseJournalRef.current.length > 512) {
              const dropped = sseJournalRef.current.splice(0, sseJournalRef.current.length - 512)
              if (dropped.length > 0) {
                const lastEvicted = dropped[dropped.length - 1].seq
                if (lastEvicted > evictedSseSeqRef.current) {
                  evictedSseSeqRef.current = lastEvicted
                }
              }
            }
          }
          const inFlightCopy = pendingCopyOpRef.current
          if (inFlightCopy && msg.data.id === inFlightCopy.id) {
            if (msg.event === 'transfer_deleted') {
              if (matchesDeletedEvent(inFlightCopy, msg.data)) {
                inFlightCopy.invalidated = true
              }
            } else if (
              msg.data.archived_at !== null ||
              msg.data.direction !== 'outbound' ||
              msg.data.sha256 !== inFlightCopy.sha256 ||
              msg.data.created_at !== inFlightCopy.created_at
            ) {
              inFlightCopy.invalidated = true
            }
          }
          for (const g of inFlightMobileCreatesRef.current) {
            if (msg.event === 'transfer_deleted') {
              g.deletedEvents.push(msg.data)
            } else if (msg.event === 'transfer_updated') {
              g.updatedSnaps.add(`${msg.data.id}:${msg.data.sha256}:${msg.data.created_at}`)
            } else if (msg.event === 'transfer_added') {
              g.replacedIds.set(msg.data.id, {
                sha256: msg.data.sha256,
                created_at: msg.data.created_at,
              })
            }
          }
          const st = committedOutboundRef.current
          const bound = st.hasMore ? st.cursor : null
          commitOutboundItems(prev => applyOutboundRealtimeOp(prev, msg, bound))
          setRecentSent(prev => applyInboundRealtimeOp(prev, msg))
        } else if (msg.event === 'transfers_batch_changed') {
          for (const g of inFlightMobileCreatesRef.current) {
            g.batchChanged = true
          }
          lastBatchChangedEpochRef.current += 1
          void loadData().catch(() => {})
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
    const guard = {
      deletedEvents: [] as Array<{ id: string; sha256?: string; created_at?: string }>,
      updatedSnaps: new Set<string>(),
      replacedIds: new Map<string, { sha256: string; created_at: string }>(),
      batchChanged: false,
    }
    inFlightMobileCreatesRef.current.add(guard)
    setUploading(true)
    setProgress(0)
    try {
      const items = await uploadFilesWithProgress(files, 'inbound', (loaded, total) => {
        setProgress(Math.round((loaded / Math.max(1, total)) * 100))
      })
      if (!guard.batchChanged) {
        const alive = items.filter(c => {
          if (guard.deletedEvents.some(d => matchesDeletedEvent(c, d))) return false
          const rep = guard.replacedIds.get(c.id)
          if (rep && (rep.sha256 !== c.sha256 || rep.created_at !== c.created_at)) return false
          return true
        })
        if (alive.length > 0) {
          setRecentSent(prev => {
            let next = [...prev]
            for (const c of alive) {
              const sk = `${c.id}:${c.sha256}:${c.created_at}`
              const ex = next.find(x => x.id === c.id)
              if (guard.updatedSnaps.has(sk)) {
                if (ex && isSameTransferSnapshot(ex, c)) {
                  next = next.map(x =>
                    isSameTransferSnapshot(x, c) ? mergeTransferPreservingText(c, x) : x,
                  )
                }
                continue
              }
              if (ex && !isSameTransferSnapshot(ex, c)) continue
              next = [mergeTransferPreservingText(ex, c), ...next.filter(x => x.id !== c.id)]
            }
            return next.sort(compareTransferOrder).slice(0, 20)
          })
        }
      }
      notify(isEn ? `Sent ${items.length} item(s) to PC` : `已传回电脑 ${items.length} 项`)
    } catch (err) {
      notify(formatError(err))
    } finally {
      inFlightMobileCreatesRef.current.delete(guard)
      setUploading(false)
      setProgress(0)
    }
  }

  async function handleSendText(e: React.FormEvent) {
    e.preventDefault()
    const clean = textDraft.trim()
    if (!clean || sendingText) return
    const submittedRev = textRevRef.current
    const guard = {
      deletedEvents: [] as Array<{ id: string; sha256?: string; created_at?: string }>,
      updatedSnaps: new Set<string>(),
      replacedIds: new Map<string, { sha256: string; created_at: string }>(),
      batchChanged: false,
    }
    inFlightMobileCreatesRef.current.add(guard)
    setSendingText(true)
    try {
      const created = await apiFetch<TransferItem>('/api/transfers/text', {
        method: 'POST',
        body: JSON.stringify({ text: clean, direction: 'inbound', channel: 'pwa' }),
      })
      if (textRevRef.current === submittedRev) {
        setTextDraft('')
      }
      const deleted = guard.deletedEvents.some(d => matchesDeletedEvent(created, d))
      const rep = guard.replacedIds.get(created.id)
      const replaced = Boolean(
        rep && (rep.sha256 !== created.sha256 || rep.created_at !== created.created_at),
      )
      if (!guard.batchChanged && !deleted && !replaced) {
        const sk = `${created.id}:${created.sha256}:${created.created_at}`
        setRecentSent(prev => {
          const ex = prev.find(x => x.id === created.id)
          if (guard.updatedSnaps.has(sk)) {
            return ex && isSameTransferSnapshot(ex, created)
              ? prev.map(x =>
                  isSameTransferSnapshot(x, created) ? mergeTransferPreservingText(created, x) : x,
                )
              : prev
          }
          if (ex && !isSameTransferSnapshot(ex, created)) return prev
          return [mergeTransferPreservingText(ex, created), ...prev.filter(x => x.id !== created.id)]
            .sort(compareTransferOrder)
            .slice(0, 20)
        })
      }
      notify(isEn ? 'Sent to PC' : '已发送到电脑')
    } catch (err) {
      notify(formatError(err))
    } finally {
      inFlightMobileCreatesRef.current.delete(guard)
      setSendingText(false)
    }
  }

  async function handleCopyOutboundText(item: TransferItem) {
    const copyOp = {
      id: item.id,
      sha256: item.sha256,
      created_at: item.created_at,
      invalidated: false,
      startBatchEpoch: lastBatchChangedEpochRef.current,
    }
    pendingCopyOpRef.current = copyOp
    const hasUnreconciledBatch = () =>
      reconciledBatchEpochRef.current < lastBatchChangedEpochRef.current
    const isSameLiveSnapshot = (x: TransferItem) =>
      x.id === copyOp.id &&
      x.sha256 === copyOp.sha256 &&
      x.created_at === copyOp.created_at &&
      !x.archived_at
    const isCopyStillValidSync = () =>
      !copyOp.invalidated &&
      !hasUnreconciledBatch() &&
      pendingCopyOpRef.current === copyOp &&
      outboundItemsRef.current.some(isSameLiveSnapshot)
    const ensureCopyValidAsync = async (): Promise<boolean> => {
      while (!copyOp.invalidated && pendingCopyOpRef.current === copyOp && hasUnreconciledBatch()) {
        // If a batch refresh arrived DURING this copy and already failed before we got here, fail closed with zero extra fetches!
        if (
          !inFlightRefreshPromiseRef.current &&
          lastFailedBatchEpochRef.current > copyOp.startBatchEpoch
        ) {
          copyOp.invalidated = true
          return false
        }
        const pendingRefresh = inFlightRefreshPromiseRef.current ?? loadData()
        try {
          await pendingRefresh
        } catch {
          copyOp.invalidated = true
          return false
        }
        if (hasUnreconciledBatch() && !inFlightRefreshPromiseRef.current) {
          copyOp.invalidated = true
          return false
        }
      }
      return isCopyStillValidSync()
    }

    // If full text is inline AND no batch change is unreconciled, copy synchronously inside tap gesture;
    // if a batch change is currently unreconciled, reconcile first so stale cached text is NEVER copied!
    if (item.text_content !== null) {
      try {
        if (hasUnreconciledBatch()) {
          if (!(await ensureCopyValidAsync())) {
            return
          }
        }
        const ok = await copyTextCrossContext(item.text_content, isCopyStillValidSync)
        if (!ok) {
          if (!copyOp.invalidated && !hasUnreconciledBatch()) {
            notify(isEn ? 'Long-press the text above to copy manually' : '请长按上方文字手动复制')
          }
          return
        }
        if (!(await ensureCopyValidAsync())) {
          return
        }
        notify(isEn ? 'Copied to clipboard' : '已复制到剪贴板')
        void acknowledgeTransferSnapshot(copyOp).catch(() => {})
      } finally {
        if (pendingCopyOpRef.current === copyOp) {
          pendingCopyOpRef.current = null
        }
      }
      return
    }

    setCopyingId(copyOp.id)
    try {
      const full = await fetchTransferFullText(copyOp.id, copyOp)
      // Wait for any concurrent `transfers_batch_changed` refresh AND verify snapshot before caching or copying!
      if (!(await ensureCopyValidAsync())) {
        return
      }
      // Cache fetched text_content strictly on matching snapshot so second tap succeeds synchronously!
      commitOutboundItems(prev =>
        prev.map(x => (isSameLiveSnapshot(x) ? { ...x, text_content: full } : x)),
      )
      const ok = await copyTextCrossContext(full, isCopyStillValidSync)
      if (!ok) {
        if (await ensureCopyValidAsync()) {
          notify(isEn ? 'Full text loaded — tap Copy once more' : '完整正文已加载，请再点一次「复制」')
        }
        return
      }
      if (!(await ensureCopyValidAsync())) {
        return
      }
      notify(isEn ? 'Copied full text' : '已复制完整文本')
      void acknowledgeTransferSnapshot(copyOp).catch(() => {})
    } catch (err) {
      if (!copyOp.invalidated) {
        notify(formatError(err))
      }
    } finally {
      if (pendingCopyOpRef.current === copyOp) {
        pendingCopyOpRef.current = null
      }
      setCopyingId(curr => (curr === copyOp.id ? null : curr))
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
              <button className="clipboard-setup-link" type="button" onClick={() => setTab('shortcut')}>
                <Icon name="copy" size={15} />
                {isEn ? 'Set up Copy to PC in Control Center' : '设置控制中心「复制到电脑」'}
                <Icon name="chevronRight" size={15} />
              </button>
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
              <>
              {outboundItems.map(item => {
                const isTextLike = item.kind === 'text' || item.kind === 'code'
                const previewSnippet = item.text_content ?? item.text_preview
                return (
                  <div className="mobile-item-row" key={item.id} style={{ alignItems: 'flex-start' }}>
                    <div
                      className="row-mini-thumb"
                      style={{ width: 38, height: 38, borderRadius: 8, marginTop: 2 }}
                    >
                      {item.kind === 'image' && item.has_preview ? (
                        <img
                          src={mediaUrl('', item.id, 'thumb', false, previewVersionTag(item), item)}
                          alt=""
                          loading="lazy"
                          decoding="async"
                        />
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
                        href={mediaUrl('', item.id, 'raw', true, undefined, item)}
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
              })}
              {outboundHasMore && (
                <div style={{ textAlign: 'center', paddingTop: 10 }}>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    disabled={loadingMoreOutbound}
                    style={{ height: 36, padding: '0 16px', fontSize: 13 }}
                    onClick={() => void loadMoreOutbound()}
                  >
                    {loadingMoreOutbound
                      ? isEn
                        ? 'Loading…'
                        : '加载中…'
                      : isEn
                        ? 'Show More'
                        : '展开更多'}
                  </button>
                </div>
              )}
              </>
            )}
          </section>
        )}

        {tab === 'shortcut' && (
          <>
            <section className="mobile-card shortcut-card">
              <div>
                <h3>{isEn ? 'Copy to PC' : '复制到电脑'}</h3>
                <p>
                  {isEn
                    ? 'Copy text or a link on iPhone, run the shortcut, then press Ctrl+V on Windows. Nothing is saved to your inbox.'
                    : '在 iPhone 复制文字或链接，运行一次指令，电脑上按 Ctrl+V 粘贴。内容不存入收件箱。'}
                </p>
              </div>

              {shortcutUrls ? (
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void copyShortcutUrl(shortcutUrls.clipboard_url, isEn ? 'clipboard' : '剪贴板专属')}
                >
                  <Icon name="copy" size={15} />
                  {isEn ? 'Copy Clipboard URL' : '复制剪贴板专属链接'}
                </button>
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
                <p>
                  {isEn ? 'Generating device shortcut URLs…' : '正在生成当前设备专属链接…'}
                </p>
              )}
              <ClipboardShortcutSteps isEn={isEn} />
              <p className="shortcut-note">
                {isEn
                  ? 'Keep these URLs private. Allow local network access when prompted. On your PC, enable “Auto-Copy Inbound to Clipboard” under Receive & Sync.'
                  : '专属链接请勿分享。首次运行时请允许访问本地网络，并在电脑「接收与同步」中开启「手机来件自动写入剪贴板」。'}
              </p>
            </section>

            <section className="mobile-card shortcut-card">
              <h3>{isEn ? 'File transfers' : '文件收发'}</h3>
              {shortcutUrls && (
                <>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void copyShortcutUrl(shortcutUrls.send_url, isEn ? '“Send to PC”' : '「发往电脑」')}
                  >
                    <Icon name="copy" size={15} />
                    {isEn ? 'Copy “Send to PC” URL' : '复制「发往电脑」链接'}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void copyShortcutUrl(shortcutUrls.pull_url, isEn ? '“Pull from PC”' : '「获取电脑文件」')}
                  >
                    <Icon name="copy" size={15} />
                    {isEn ? 'Copy “Pull from PC” URL' : '复制「获取电脑文件」链接'}
                  </button>
                </>
              )}
              <details className="apple-disclosure">
                <summary className="apple-disclosure-summary" style={{ padding: '10px 12px' }}>
                  <div>
                    <strong style={{ fontSize: 13 }}>
                      {isEn ? 'Set up file shortcuts' : '查看文件收发配置步骤'}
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
                        <strong>发往电脑：</strong>共享表单输入外层加<strong>「重复每一项」</strong>，内部放「获取 URL 内容」（方法 <code>POST</code>，头部留空，表单文件字段 <code>file</code> 绑定<strong>「重复项目」</strong>）。
                      </li>
                      <li>
                        <strong>获取电脑文件：</strong>「获取 URL 内容」粘贴拉取链接（方法 <code>GET</code>，头部留空）→ 如果「文件大小 大于 0」→「存储文件」。
                      </li>
                    </ol>
                  )}
                </div>
              </details>
            </section>
          </>
        )}
      </div>

      {toastPresence.mounted && (
        <div className={`toast-pill ${toastPresence.stage}`}>{toastText}</div>
      )}
    </div>
  )
}
