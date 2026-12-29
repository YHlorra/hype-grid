import { useEffect, useRef, useState } from 'react'
import { apiUrl, validCandle, type Candle, type Interval, type Snapshot, type Summary } from './model.ts'

type ReadPath = `v1/${'snapshot' | 'history' | 'candles'}${'' | `?${string}`}`

async function get<T>(url: ReadPath, signal: AbortSignal): Promise<T> {
  const res = await fetch(apiUrl(url), {
    signal: AbortSignal.any([signal, AbortSignal.timeout(15000)]),
    cache: 'no-store', mode: 'same-origin', redirect: 'error',
  })
  if (res.status === 404) throw new Error('该序号或收盘时刻没有可回看的快照')
  if (!res.ok) throw new Error(`读取失败（HTTP ${res.status}）`)
  return res.json()
}

async function snapshot(signal: AbortSignal, seq?: number, close?: number) {
  const query = new URLSearchParams()
  if (seq != null) query.set('seq', String(seq))
  if (close != null) query.set('close', String(close))
  const data = await get<Snapshot>(query.size ? `v1/snapshot?${query}` : 'v1/snapshot', signal)
  const end = data.signal?.closeMs
  if (!Number.isSafeInteger(data.seq) || (seq != null && (close == null ? data.seq !== seq : data.seq > seq))
    || (close != null && end !== close) || !Number.isSafeInteger(end)
    || !data.funds || ![data.orders, data.candles, data.fills, data.timeline, data.signal.bids, data.signal.asks].every(Array.isArray)) {
    throw new Error('快照不完整或序号不符')
  }
  if (data.mode === 'live') {
    if (!Number.isSafeInteger(data.monitor?.observedAt)) throw new Error('缺少实盘快照时间')
  } else if (!['simulation', 'paper'].includes(data.mode) || data.monitor != null) {
    throw new Error('快照模式异常')
  }
  data.candles = data.candles.filter(bar => bar.T < end)
  data.fills = data.fills.filter(fill => fill.time <= (data.monitor?.observedAt ?? end))
  data.timeline = data.timeline.filter(row => row.seq <= data.seq && row.time <= end)
  if (data.candles.some((bar, i, all) => !Number.isSafeInteger(bar.T) || bar.T <= (all[i - 1]?.T ?? -Infinity)
    || [bar.o, bar.h, bar.l, bar.c, bar.v].some(value => !(+value > 0 && Number.isFinite(+value))))) {
    throw new Error('行情时间或价格异常')
  }
  return data
}

export async function historyPage(before: number, signal: AbortSignal) {
  const rows = await get<Summary[]>(`v1/history?before=${before}`, signal)
  if (!Array.isArray(rows) || rows.some(row => !Number.isSafeInteger(row.seq) || row.seq >= before || !Number.isSafeInteger(row.time))) {
    throw new Error('历史序号或时间异常')
  }
  return rows
}

export async function fetchCandles(interval: Interval, signal: AbortSignal): Promise<Candle[]> {
  const bars = await get<Candle[]>(`v1/candles?interval=${interval}`, signal)
  if (!Array.isArray(bars) || !bars.length || bars.some((bar, i) => !validCandle(bar, interval)
    || bar.s !== bars[0]?.s || bar.T <= (bars[i - 1]?.T ?? -Infinity))) {
    throw new Error('行情时间或价格异常')
  }
  return bars
}

export function useTerminal() {
  const [latest, setLatest] = useState<Snapshot>()
  const [pinned, setPinned] = useState<Snapshot>()
  const [connection, setConnection] = useState('连接中')
  const [failure, setFailure] = useState('')
  const [looking, setLooking] = useState(false)
  const [notice, setNotice] = useState('')
  const [reload, setReload] = useState(0)
  const selection = useRef<AbortController | null>(null)
  const current = pinned ?? latest

  useEffect(() => {
    const request = new AbortController()
    const events = new EventSource(apiUrl('v1/events'))
    let busy = false, queued = false
    let seen = -1, paper = false
    async function refresh() {
      if (busy) { queued = true; return }
      busy = true
      do {
        queued = false
        try {
          const data = await snapshot(request.signal)
          if (request.signal.aborted) return
          seen = data.seq
          paper = data.mode === 'paper'
          setLatest(data)
          setFailure('')
        } catch (err) {
          if (!request.signal.aborted) setFailure(`快照未更新 · ${err instanceof Error ? err.message : '请求失败'}`)
        }
      } while (queued && !request.signal.aborted)
      busy = false
    }
    setConnection('连接中')
    refresh()
    events.onopen = () => {
      setConnection('推送已连接')
      // Close the gap between the initial snapshot and each new subscription.
      refresh()
    }
    events.onerror = () => setConnection(events.readyState === EventSource.CLOSED ? '推送已断开' : '推送断线，重连中')
    events.onmessage = message => {
      try {
        const { seq } = JSON.parse(message.data)
        if (!Number.isSafeInteger(seq)) throw new Error()
        if (seq !== seen || paper) refresh()
      } catch { setFailure('推送格式异常，请重新连接') }
    }
    return () => { request.abort(); events.close() }
  }, [reload])

  useEffect(() => () => selection.current?.abort(), [])

  async function select(target: { seq: number } | { time: number }) {
    if (!current) return
    selection.current?.abort()
    const request = new AbortController()
    selection.current = request
    setLooking(true)
    setNotice('')
    try {
      let seq: number
      if ('seq' in target) seq = target.seq
      else if (current.monitor) {
        const data = await snapshot(request.signal, current.seq, target.time)
        if (!request.signal.aborted) setPinned(data)
        return
      } else {
        let rows = current.timeline
        while (rows[0] && rows[0].time > target.time) {
          rows = await historyPage(rows[0].seq, request.signal)
          if (request.signal.aborted) return
        }
        const hit = rows.find(row => row.time === target.time)
        if (!hit) { setNotice('该时刻没有可回看的决策'); return }
        seq = hit.seq
      }
      const data = await snapshot(request.signal, seq)
      if ('time' in target && data.signal.closeMs !== target.time) throw new Error('快照时间不符')
      if (!request.signal.aborted) setPinned(data)
    } catch (err) {
      if (!request.signal.aborted) setNotice(`无法回看 · ${err instanceof Error ? err.message : '请求失败'}`)
    } finally {
      if (!request.signal.aborted) setLooking(false)
    }
  }

  function follow() {
    selection.current?.abort()
    setLooking(false)
    setNotice('')
    setPinned(undefined)
    setReload(n => n + 1)
  }
  return {
    current, latest, history: !!pinned, connection, failure, looking, notice, select, follow,
    dismiss: () => setNotice(''), retry: () => setReload(n => n + 1),
  }
}
