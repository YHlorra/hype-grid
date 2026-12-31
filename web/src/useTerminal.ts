import { useEffect, useRef, useState } from 'react'
import { historyPage, snapshot, subscribe } from './feed'
import type { Snapshot } from './model'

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

  useEffect(() => subscribe({ setLatest, setConnection, setFailure }), [reload])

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
