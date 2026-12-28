export type Side = 'buy' | 'sell'
export type Candle = {
  t: number; T: number; s: string; i: string; n: number
  o: string; h: string; l: string; c: string; v: string
}
export type Signal = {
  market: string; closeMs: number; close: string
  center: number; step: number; candidateCenter: number; candidateStep: number
  trend: number; side: number; stage: 'open' | 'confirmed' | 'watch'
  reason: 'none' | 'hour' | 'failed' | 'decay' | 'reclaim' | 'range'
  rebuild: boolean; dipRelease: boolean; established: boolean
  atrPct: number; bbLower: number; bbUpper: number; er: number
  bids: string[]; asks: string[]; edge: number; since: number
  safe: number; guardQuiet: number; quiet: number
}
export type Summary = {
  seq: number; time: number; observedAt?: number; status?: string; price: string; side: number; stage: string
  rebuild: boolean; dipRelease: boolean; released: boolean; halted: boolean; reason: string
}
export type Snapshot = {
  seq: number; mode: 'simulation' | 'paper' | 'live'; status: string
  reason: string; next: string; market: string; signal: Signal; candles: Candle[]
  monitor?: {
    observedAt: number; lastSync: number | null; verified: boolean; pending: number
    withdrawals: number; alarm: string | null; intent: 'running' | 'paused' | 'stopped'; window: number
  }
  funds: {
    cash: string; freeCash: string | null; hype: string; freeHype: string | null; lockedHype?: string | null; base: string
    reserve: string; reserved: string | null; gap: string | null; cost: string; equity: string
    excessUsdc: string; excessHype: string; initialHype: string; initialCash: string; released: boolean
  }
  orders: {
    id: string; key?: string; side: Side; price: string; qty: string; status: string
    purpose?: string; source?: string; created: number
    allocation?: {
      qty: string; feeReserve: string; minPrice: string
      lots: { qty: string; unitCost: string }[]
    }
  }[]
  fills: { time: number; side: Side; price: string; qty: string; fee: string; token: string }[]
  timeline: Summary[]; crash: string | null
}

export function number(value: string | number | null, min = 0, max = 6, signed = false) {
  if (value === null) return '未知'
  if (value == null || value === '' || !Number.isFinite(+value)) return '—'
  return (+value).toLocaleString('en-US', {
    minimumFractionDigits: min, maximumFractionDigits: max,
    signDisplay: signed ? 'exceptZero' : 'auto',
  })
}
export const price = (value: string | number) => number(value, 3, 3)
export const utc = (ms: number) => new Date(ms).toISOString().slice(0, 16).replace('T', ' ')
export const direction = (side: Side) => side === 'buy' ? '买入' : '卖出'
export const guard = ({ side, stage }: Pick<Summary, 'side' | 'stage'>) =>
  side ? `${side < 0 ? '下跌' : '上涨'}保护${stage === 'watch' ? '观察' : ''}` : '无方向保护'

export function eventLabel(event: Summary, prev?: Summary) {
  const circuit = event.halted !== !!prev?.halted ? (event.halted ? '急跌熔断' : '熔断解除') : ''
  if (event.dipRelease) return [circuit, event.released ? '专款已释放' : '拦截释放'].filter(Boolean).join(' · ')
  if (circuit) return circuit
  if (prev?.released && !event.released) return '专款恢复'
  if (event.side && (!prev || event.side !== prev.side || event.stage !== prev.stage)) return guard(event)
  if (prev?.side && !event.side) return '解除保护'
  return event.rebuild ? '重建网格' : ''
}

// A live trade at the exact boundary belongs to the newly opened bar. Simulation fills settle at close.
export const closeTime = (ms: number, live = false) => Math.ceil((ms + (live ? 1 : 0)) / 1_800_000) * 1_800_000
export const utcSeconds = (ms: number) => new Date(ms).toISOString().slice(0, 19).replace('T', ' ')
