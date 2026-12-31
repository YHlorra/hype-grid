import assert from 'node:assert/strict'
import { test } from 'node:test'
import { setImmediate as nextTask } from 'node:timers/promises'
import { BAR_MS, PRICE_STEP, allocationPriceLabel, strategyName, reserveStatus, aggregateCandles, apiUrl, closeTime, decisionEvent, isOnBook, number } from './src/model.ts'
import { fetchCandles, snapshot, subscribe } from './src/feed.ts'

test('number formatting preserves rounding, signs, precision and missing values', () => {
  assert.equal(number(null), '待核账')
  for (const value of ['', NaN, Infinity, '-Infinity', 'invalid']) assert.equal(number(value), '—')
  assert.equal(number(1.23456789), '1.234568')
  assert.equal(number(-0, 3, 3), '-0.000')
  assert.equal(number(-0, 3, 3, true), '0.000')
  assert.equal(number(0, 2, 8, true), '0.00')
  assert.equal(number(-0.000001, 2, 8, true), '-0.000001')
  assert.equal(number(1234567.8905, 2, 2, true), '+1,234,567.89')
  assert.equal(number('0.000000000001', 0, 12), '0.000000000001')
  assert.equal(number(1.235, 2, 2), '1.24')
})

test('API reads preserve proxy prefixes and normalize embed routes', () => {
  for (const [page, prefix] of [
    ['/', '/'], ['/embed', '/'], ['/embed/', '/'],
    ['/proxy/hype-grid/ui/', '/proxy/hype-grid/ui/'],
    ['/proxy/hype-grid/ui/embed', '/proxy/hype-grid/ui/'],
    ['/proxy/hype-grid/ui/embed/', '/proxy/hype-grid/ui/'],
  ]) {
    for (const path of ['v1/snapshot', 'v1/snapshot?seq=7', 'v1/history?before=8', 'v1/candles?interval=1m', 'v1/events']) {
      assert.equal(apiUrl(path, `https://example.invalid${page}?key=example#view`), `https://example.invalid${prefix}${path}`)
    }
  }
})

test('live fills at the close enter the next candle, simulated fills settle at the close', () => {
  assert.equal(BAR_MS, 1_800_000)
  assert.equal(PRICE_STEP, 0.001)
  for (const live of [false, true]) {
    assert.equal(closeTime(BAR_MS - 1, live), BAR_MS)
    assert.equal(closeTime(BAR_MS, live), live ? 2 * BAR_MS : BAR_MS)
    assert.equal(closeTime(BAR_MS + 1, live), 2 * BAR_MS)
  }
})

test('book membership survives label changes and old snapshots fail closed on unknown states', () => {
  assert.ok(isOnBook({ onBook: true, status: 'renamed' }))
  assert.ok(!isOnBook({ onBook: false, status: '在簿' }))
  for (const status of ['挂单中', '模拟挂单中', '模拟在簿', '在簿', '已挂单', '已确认在簿', '模拟部分成交', '部分成交']) assert.ok(isOnBook({ status }))
  for (const status of ['待发', '待核实', '撤单中', '待撤 · 未确认', '?']) assert.ok(!isOnBook({ status }))
})

const candle = (t, changes = {}) => ({
  t, T: t + BAR_MS - 1, i: '30m', s: '@107', n: 2,
  o: '10', h: '12', l: '9', c: '11', v: '3', ...changes,
})

test('hour and day candles group sorted closed bars at UTC boundaries', () => {
  const hour = 3_600_000, day = 86_400_000
  const bars = [candle(day), candle(day - BAR_MS, { o: '11', h: '14', l: '10', c: '13', v: '4', n: 3 }), candle(day - hour)]
  const expected = { t: day - hour, T: day - 1, i: '1h', s: '@107', n: 5, o: '10', h: '14', l: '9', c: '13', v: '7' }
  assert.deepEqual(aggregateCandles(bars, '1h'), [expected, { ...bars[0], i: '1h', T: day + hour - 1 }])
  assert.deepEqual(aggregateCandles(bars, '1d'), [
    { ...expected, t: 0, T: day - 1, i: '1d' },
    { ...bars[0], i: '1d', T: day * 2 - 1 },
  ])
  assert.equal(bars[0].i, '30m', 'aggregation must preserve source snapshots')
  assert.deepEqual(aggregateCandles([candle(0), candle(0), candle(BAR_MS, { s: 'other' })], '1h'),
    [{ ...candle(0), i: '1h', T: hour - 1 }])
  assert.deepEqual(aggregateCandles([], '1d'), [])
  for (const changes of [{ v: '0' }, { h: '9' }, { l: '12' }, { T: BAR_MS }, { i: '1m' }, { t: 1 }, { n: -1 }]) {
    assert.deepEqual(aggregateCandles([candle(0, changes)], '1h'), [])
  }
})

test('candle reads use the same-origin GET path and reject malformed or unordered candles', async () => {
  const originalFetch = globalThis.fetch
  const originalLocation = globalThis.location
  let payload = [candle(0)]
  globalThis.location = { href: 'https://example.invalid/proxy/ui/embed' }
  globalThis.fetch = async (url, init) => {
    assert.equal(url, 'https://example.invalid/proxy/ui/v1/candles?interval=30m')
    assert.equal(init.mode, 'same-origin')
    assert.equal(init.redirect, 'error')
    assert.equal(init.method, undefined)
    assert.equal(init.body, undefined)
    return { ok: true, status: 200, json: async () => payload }
  }
  try {
    const signal = new AbortController().signal
    assert.deepEqual(await fetchCandles('30m', signal), payload)
    for (const invalid of [null, {}, [], [null], [candle(0, { i: '1h' })], [candle(0, { v: '0' })],
      [candle(0), candle(BAR_MS, { s: 'other' })], [candle(0, { v: true })], [candle(1)],
      [candle(0, { h: '9' })], [candle(0, { l: '12' })], [candle(0, { T: -1 })],
      [candle(0, { c: 'Infinity' })], [candle(BAR_MS), candle(0)], [candle(0), candle(0)]]) {
      payload = invalid
      await assert.rejects(fetchCandles('30m', signal), /行情时间或价格异常/)
    }
  } finally {
    globalThis.fetch = originalFetch
    if (originalLocation === undefined) delete globalThis.location
    else globalThis.location = originalLocation
  }
})

test('circuit and release events remain visible when a grid rebuild coincides', () => {
  const row = { halted: false, side: 0, rebuild: true, released: false, dipRelease: false }
  assert.equal(decisionEvent(row).kind, 'rebuild')
  assert.deepEqual(decisionEvent({ ...row, halted: true, dipRelease: true }), { kind: 'critical', label: '急跌熔断 · 拦截释放' })
  assert.equal(decisionEvent(row, { ...row, halted: true }).kind, 'critical')
  assert.equal(decisionEvent(row, { ...row, side: -1 }).kind, 'critical')
  assert.equal(decisionEvent({ ...row, rebuild: false }), undefined)
})

function fakeReads(t, respond) {
  const saved = new Map(['fetch', 'location', 'EventSource'].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]))
  t.after(() => {
    for (const [key, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor)
      else delete globalThis[key]
    }
  })
  globalThis.location = { href: 'https://example.invalid/ui/' }
  globalThis.fetch = async (url, init) => ({ ok: true, json: () => respond(url, init) })
}

function frame(seq) {
  return { seq, mode: 'simulation', signal: { closeMs: BAR_MS, bids: [], asks: [] },
    candles: [candle(0), candle(BAR_MS)], funds: {}, orders: [], fills: [{ time: BAR_MS + 1 }],
    timeline: [{ seq, time: BAR_MS }, { seq: seq + 1, time: BAR_MS }] }
}

test('snapshot binds pinned responses to the query and drops future observations', async t => {
  let data = frame(3)
  fakeReads(t, () => data)
  const signal = new AbortController().signal
  const row = await snapshot(signal, 3)
  assert.deepEqual([row.candles.length, row.fills.length, row.timeline.length], [1, 0, 1])
  await assert.rejects(snapshot(signal, 4), /序号/)
  await assert.rejects(snapshot(signal, 3, BAR_MS * 2), /序号/)
  data = { ...frame(4), mode: 'live' }
  await assert.rejects(snapshot(signal), /实盘/)
})

test('SSE reconnect and bursts coalesce, deduplicate and dispose without a React mount', async t => {
  let stream, closed = false
  const pending = [], seen = [], errors = []
  fakeReads(t, (url, init) => new Promise(resolve => pending.push({ resolve, signal: init.signal })))
  globalThis.EventSource = class {
    constructor(url) { assert.equal(url, 'https://example.invalid/ui/v1/events'); stream = this }
    close() { closed = true }
  }
  const stop = subscribe({ setLatest: data => seen.push(data.seq), setConnection: () => {}, setFailure: text => errors.push(text) })
  await nextTask()
  stream.onopen()
  stream.onmessage({ data: '{"seq":2}' })
  assert.equal(pending.length, 1)
  pending[0].resolve(frame(1))
  await nextTask()
  assert.equal(pending.length, 2)
  pending[1].resolve(frame(2))
  await nextTask()
  stream.onmessage({ data: '{"seq":2}' })
  await nextTask()
  assert.equal(pending.length, 2)
  stream.onmessage({ data: 'invalid' })
  assert.match(errors.at(-1), /推送/)
  stream.onmessage({ data: '{"seq":3}' })
  await nextTask()
  stop()
  assert.ok(closed && pending[2].signal.aborted)
  pending[2].resolve(frame(3))
  await nextTask()
  assert.deepEqual(seen, [1, 2])
})

test('sell allocation prices preserve legacy floors and identify V3 limits', () => {
  assert.equal(allocationPriceLabel(), '最低卖价')
  assert.equal(allocationPriceLabel('priceLimit'), '价格下限')
  assert.equal(allocationPriceLabel('futureBasis'), '参考价格')
})

test('strategy labels preserve unknown versions and policies', () => {
  assert.equal(strategyName({}), '—')
  assert.equal(strategyName({ strategy: 'range-v3/7d-6h-020/1' }), 'V3 自动区间')
  assert.equal(strategyName({ strategy: 'carry-v3/7d-6h/1', policy: { bids: 'continuous', levels: 4 } }), 'Carry V3 · Continuous')
  assert.equal(strategyName({ strategy: 'carry-v3/7d-6h/1', policy: { bids: 'next', levels: 2 } }), 'Carry V3 · next')
  assert.equal(strategyName({ strategy: 'next-v4/custom' }), 'next-v4/custom')
})

test('frozen dip funding is not a funding gap and unchecked balances stay unchecked', () => {
  assert.equal(reserveStatus({ gap: '0', released: true, dipFrozen: '20' }), '挂单冻结')
  assert.equal(reserveStatus({ gap: '5', released: false, dipFrozen: '20' }), '缺口')
  assert.equal(reserveStatus({ gap: null, released: true, dipFrozen: '20' }), '待核账')
  assert.equal(reserveStatus({ gap: '0', released: false, dipFrozen: '0' }), '保留中')
  assert.equal(reserveStatus({ gap: null, released: true }), '已释放')
  assert.equal(reserveStatus({ gap: null, released: false }), '待核账')
})
