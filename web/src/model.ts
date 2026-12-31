export function apiUrl(path: `v1/${string}`, page = location.href): string {
  const base = new URL(page)
  base.pathname = base.pathname.replace(/\/embed\/?$/, '/')
  return new URL(path, base).href
}

export type Side = 'buy' | 'sell'
export type Interval = '1m' | '30m' | '1h' | '1d'
export type Candle = {
  t: number; T: number; s: string; i: string; n: number
  o: string; h: string; l: string; c: string; v: string
}
export type Signal = {
  market: string; closeMs: number; close: string
  center: number; step: number; candidateCenter: number; candidateStep: number
  trend: -1 | 0 | 1; side: -1 | 0 | 1; stage: 'open' | 'confirmed' | 'watch'
  reason: 'none' | 'hour' | 'failed' | 'decay' | 'reclaim' | 'range'
  rebuild: boolean; dipRelease: boolean; established: boolean
  atrPct: number; bbLower: number; bbUpper: number; er: number
  bids: string[]; asks: string[]; edge: number; since: number
  safe: number; guardQuiet: number; quiet: number
}
export type Summary = {
  seq: number; time: number; observedAt?: number; status?: string; price: string; side: Signal['side']; stage: Signal['stage']
  rebuild: boolean; dipRelease: boolean; released: boolean; halted: boolean; reason: string
}
export type Monitor = {
  strategy?: string; policy?: { bids: string; levels: number } | null
  observedAt: number; lastSync: number | null; verified: boolean; pending: number
  withdrawals: number; alarm: string | null; intent: 'running' | 'paused' | 'stopped'; window: number
}
export type Snapshot = ({ mode: 'live'; monitor: Monitor } | { mode: 'simulation' | 'paper'; monitor?: never }) & {
  seq: number; status: string
  reason: string; next: string; market: string; signal: Signal; candles: Candle[]
  funds: {
    cash: string; freeCash: string | null; hype: string; freeHype: string | null; lockedHype?: string | null; base: string
    reserve: string; reserved: string | null; gap: string | null; cost: string; equity: string
    dipFrozen?: string; parkedCash?: string | null; heldHype?: string | null; lockedCash?: string | null
    initialEquity?: string; pnlUsdc?: string; pnlPct?: string
    excessUsdc: string; excessHype: string; initialHype: string; initialCash: string; released: boolean
  }
  orders: {
    id: string; key?: string; side: Side; price: string; qty: string; status: string
    purpose?: string; source?: string; created: number; onBook?: boolean
    allocation?: {
      qty: string; feeReserve: string; minPrice: string; minPriceBasis?: string
      lots: { qty: string; unitCost: string }[]
    }
  }[]
  fills: { time: number; side: Side; price: string; qty: string; fee: string; token: string }[]
  timeline: Summary[]; crash: string | null
}

// Reuse ICU formatters across chart ticks and ledger cells.
const numberFormats = new Map<string, Intl.NumberFormat>()

export function number(value: string | number | null, min = 0, max = 6, signed = false) {
  if (value === null) return '待核账'
  if (value == null || value === '' || !Number.isFinite(+value)) return '—'
  const key = `${min}:${max}:${signed}`
  let formatter = numberFormats.get(key)
  if (!formatter) {
    formatter = new Intl.NumberFormat('en-US', {
      minimumFractionDigits: min, maximumFractionDigits: max,
      signDisplay: signed ? 'exceptZero' : 'auto',
    })
    numberFormats.set(key, formatter)
  }
  return formatter.format(+value)
}
export const BAR_MINUTES = 30
export const BAR_MS = BAR_MINUTES * 60_000
export const PRICE_DIGITS = 3
export const PRICE_STEP = 10 ** -PRICE_DIGITS
export const price = (value: string | number) => number(value, PRICE_DIGITS, PRICE_DIGITS)

const widths: Record<Interval, number> = { '1m': 60_000, '30m': BAR_MS, '1h': 3_600_000, '1d': 86_400_000 }

export function validCandle(bar: Candle, interval: Interval): boolean {
  const width = widths[interval]
  return !!bar && bar.i === interval && typeof bar.s === 'string' && !!bar.s
    && Number.isSafeInteger(bar.t) && bar.t >= 0 && bar.t % width === 0
    && Number.isSafeInteger(bar.T) && bar.T === bar.t + width - 1
    && Number.isSafeInteger(bar.n) && bar.n >= 0
    && [bar.o, bar.h, bar.l, bar.c, bar.v].every(v => typeof v === 'string' && +v > 0 && Number.isFinite(+v))
    && +bar.h >= Math.max(+bar.o, +bar.c) && +bar.l <= Math.min(+bar.o, +bar.c)
}

export function aggregateCandles(bars: Candle[], interval: '1h' | '1d'): Candle[] {
  const duration = widths[interval]
  const groups: Candle[] = []
  let last = -1
  for (const bar of bars.filter(b => validCandle(b, '30m')).sort((a, b) => a.t - b.t)) {
    if (bar.t === last || (groups[0] && bar.s !== groups[0].s)) continue
    last = bar.t
    const start = Math.floor(bar.t / duration) * duration
    const group = groups.at(-1)
    if (group?.t !== start) groups.push({ ...bar, t: start, T: start + duration - 1, i: interval })
    else {
      if (+bar.h > +group.h) group.h = bar.h
      if (+bar.l < +group.l) group.l = bar.l
      group.c = bar.c
      group.v = String(+group.v + +bar.v)
      group.n += bar.n
    }
  }
  return groups
}

// Persisted snapshots from before the onBook field only have a localized status.
export function isOnBook(order: Pick<Snapshot['orders'][number], 'status' | 'onBook'>) {
  return order.onBook === undefined
    ? /^(?:模拟)?(?:挂单中|部分成交|已挂单|(?:已确认)?在簿)$/.test(order.status)
    : order.onBook === true
}
export const utc = (ms: number) => new Date(ms).toISOString().slice(0, 16).replace('T', ' ')
export const direction = (side: Side) => side === 'buy' ? '买入' : '卖出'
export const guard = ({ side, stage }: Pick<Summary, 'side' | 'stage'>) =>
  side ? `${side < 0 ? '下跌' : '上涨'}保护${stage === 'watch' ? '观察' : ''}` : '无方向保护'

type DecisionEvent = { kind: 'critical' | 'guard' | 'reserve' | 'rebuild'; label: string }
export function decisionEvent(event: Summary, prev?: Summary): DecisionEvent | undefined {
  const circuit = event.halted !== !!prev?.halted ? (event.halted ? '急跌熔断' : '熔断解除') : ''
  if (event.dipRelease) {
    const label = event.released ? '专款已释放' : '拦截释放'
    return { kind: circuit ? 'critical' : 'reserve', label: circuit ? `${circuit} · ${label}` : label }
  }
  if (circuit) return { kind: 'critical', label: circuit }
  if (prev?.released && !event.released) return { kind: 'reserve', label: '专款恢复' }
  if (event.side && (event.side !== prev?.side || event.stage !== prev.stage)) return { kind: 'guard', label: guard(event) }
  if (prev?.side && !event.side) return { kind: 'critical', label: '解除保护' }
  return event.rebuild ? { kind: 'rebuild', label: '重建网格' } : undefined
}

// A live trade at the exact boundary belongs to the newly opened bar. Simulation fills settle at close.
export const closeTime = (ms: number, live = false) => Math.ceil((ms + (live ? 1 : 0)) / BAR_MS) * BAR_MS
export const utcSeconds = (ms: number) => new Date(ms).toISOString().slice(0, 19).replace('T', ' ')

export function strategyName(monitor: Pick<Monitor, 'strategy' | 'policy'>): string {
  const version = monitor.strategy
  if (!version) return '—'
  if (version.startsWith('carry-v3/')) {
    const policy = monitor.policy?.bids
    const names: Record<string, string> = { anchored: 'Anchored', flexible: 'Flexible', continuous: 'Continuous', ladder: 'Ladder' }
    return policy ? `Carry V3 · ${names[policy] ?? policy}` : 'Carry V3'
  }
  if (version.startsWith('range-v3/')) return 'V3 自动区间'
  return version
}

export function allocationPriceLabel(basis?: string): string {
  if (basis === 'priceLimit') return '价格下限'
  return basis == null ? '最低卖价' : '参考价格'
}

export function reserveStatus(funds: Pick<Snapshot['funds'], 'gap' | 'released' | 'dipFrozen'>): string {
  if (funds.dipFrozen === undefined) {
    return funds.released ? '已释放' : funds.gap == null ? '待核账' : +funds.gap > 0 ? '缺口' : '保留中'
  }
  if (funds.gap == null) return '待核账'
  if (+funds.gap > 0) return '缺口'
  return +funds.dipFrozen > 0 ? '挂单冻结' : '保留中'
}
