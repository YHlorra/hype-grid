import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { test } from 'node:test'
import postcss from 'postcss'
import ts from 'typescript'
import { design } from './design.ts'
import { breakpoint, color, px, style } from './src/tokens.ts'
import { BAR_MS, PRICE_STEP, aggregateCandles, apiUrl, closeTime, decisionEvent, isOnBook, number } from './src/model.ts'
import { fetchCandles } from './src/feed.ts'

const compile = (text, from) => postcss([design]).process(text, { from }).css

test('number formatting preserves rounding, signs, precision and missing values', () => {
  assert.equal(number(null), '待核账')
  for (const value of ['', NaN, Infinity, '-Infinity', 'invalid']) assert.equal(number(value), '—')
  for (const [min, max] of [[0, 6], [3, 3], [2, 8], [0, 12], [2, 2]]) {
    for (const signed of [false, true]) {
      for (const value of [0, -0, 1.23456789, -0.000001, 1234567.8905, '0.000000000001']) {
        assert.equal(number(value, min, max, signed), (+value).toLocaleString('en-US', {
          minimumFractionDigits: min, maximumFractionDigits: max,
          signDisplay: signed ? 'exceptZero' : 'auto',
        }))
      }
    }
  }
})

function checkModule(name, text) {
  const file = ts.createSourceFile(name, text, ts.ScriptTarget.Latest, true)
  function visit(node) {
    const fail = message => {
      const { line, character } = file.getLineAndCharacterOfPosition(node.getStart())
      throw Error(`src/${name}:${line + 1}:${character + 1} ${message}`)
    }
    if (ts.isJsxAttribute(node) && node.name.getText() === 'style') fail('Use a class from app.css')
    if (ts.isStringLiteralLike(node) && /^(?:#[\da-f]{3,8}$|(?:rgba?|hsla?|oklch|color)\(|[.\d]+px$)/i.test(node.text.trim())) {
      fail('Use the palette or sizes in src/tokens.ts')
    }
    if (ts.isPropertyAssignment(node) && /^(?:.*[Cc]olor|fontSize|fontFamily|lineWidth|pointMarkersRadius|rightOffset|size)$/.test(node.name.getText())
        && (ts.isStringLiteralLike(node.initializer) || ts.isNumericLiteral(node.initializer))) {
      fail('Use chart settings from src/tokens.ts')
    }
    if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
      const expr = node.expression
      const callee = ts.isElementAccessExpression(expr) ? expr.argumentExpression.text : expr.getText().split('.').at(-1)
      if (['fetch', 'EventSource', 'XMLHttpRequest', 'WebSocket', 'sendBeacon'].includes(callee)) {
        if (name !== 'feed.ts') fail('Read snapshots through feed.ts')
        const [url, init] = node.arguments ?? []
        const local = url && ts.isCallExpression(url) && url.expression.getText() === 'apiUrl' && url.arguments.length === 1
        const pathArg = local ? url.arguments[0] : undefined
        if (callee === 'fetch') {
          const fn = ts.findAncestor(node, ts.isFunctionLike)
          const path = fn?.parameters[0]
          if (!pathArg || !ts.isIdentifier(pathArg) || path?.name.getText() !== pathArg.text || path.type?.getText() !== 'ReadPath') {
            fail('Pass the typed ReadPath parameter to fetch')
          }
          if (!init || !ts.isObjectLiteralExpression(init) || init.properties.some(p => !ts.isPropertyAssignment(p)
              || !['signal', 'cache', 'mode', 'redirect'].includes(p.name.getText()))) {
            fail('Keep fetch GET-only. Do not add a method, body or custom options')
          }
        } else if (callee !== 'EventSource' || !pathArg || !ts.isStringLiteral(pathArg) || pathArg.text !== 'v1/events') {
          fail('Only the local /v1/events stream is supported')
        }
      }
    }
    ts.forEachChild(node, visit)
  }
  visit(file)
}

test('components use the shared theme and read-only feed', () => {
  for (const name of readdirSync(new URL('./src/', import.meta.url), { recursive: true })) {
    const path = `src/${name}`
    const source = new URL(path, import.meta.url)
    if (name.endsWith('.css')) compile(readFileSync(source, 'utf8'), path)
    if (/\.[cm]?[jt]sx?$/.test(name) && name !== 'tokens.ts') checkModule(name, readFileSync(source, 'utf8'))
  }
})

test('CSS and chart consume the same typed values', () => {
  const keys = [color, px, style].flatMap(Object.keys)
  assert.equal(new Set(keys).size, keys.length, 'CSS token names must be unique')
  const css = compile('@media (--mobile) { a { color: var(--buy); font-size: var(--small) } }')
  assert.ok(css.includes(`max-width: ${breakpoint.mobile}px`))
  assert.ok(css.includes(`--buy:${color.buy}`) && css.includes(`--small:${px.small}px`))
  for (const invalid of ['color: red', 'border: 1px solid var(--line)', 'color: var(--missing)',
    'color: var(--gap4)', 'padding: var(--buy)',
    'background: rgb(0 0 0)', 'padding: .8rem', '--buy: var(--sell)', 'font-weight: 900']) {
    assert.throws(() => compile(`a { ${invalid} }`), /tokens.ts/, invalid)
  }
  assert.throws(() => compile('@media (max-width: 500px) {}'), /breakpoint/)
  assert.throws(() => compile('@media (--missing) {}'), /breakpoint/)
  assert.doesNotThrow(() => compile('@media print {} @media (prefers-reduced-motion: reduce) {}'))
})

test('even the data module can only use typed reads and the local event stream', () => {
  const feed = source => checkModule('feed.ts', source)
  assert.doesNotThrow(() => feed("function read(path: ReadPath) { fetch(apiUrl(path), { mode: 'same-origin' }) }"))
  assert.throws(() => feed("fetch('/v1/orders', {})"), /ReadPath/)
  assert.throws(() => feed("function read(path: ReadPath) { fetch(apiUrl(path), { method: 'POST' }) }"), /GET-only/)
  assert.throws(() => feed('function read(path: ReadPath) { fetch(apiUrl(path), { ...options }) }'), /GET-only/)
  assert.throws(() => feed("new EventSource('/v1/account')"), /events/)
  assert.throws(() => feed("navigator.sendBeacon('/v1/orders')"), /events/)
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

test('JSX and chart violations fail with a source location', () => {
  for (const code of ["const x = '#123456'", 'const chart = { fontSize: 12 }',
    'const node = <div style={{ margin: 0 }} />', "window.fetch('/v1/snapshot')", "new WebSocket('ws://example.invalid')"]) {
    assert.throws(() => checkModule('Box.tsx', code), /Box.tsx:1:/, code)
  }
  checkModule('Box.tsx', "// color: '#abcdef'\nconst x = { color: palette.buy }")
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
  const source = readFileSync(new URL('./src/feed.ts', import.meta.url), 'utf8')
  const file = ts.createSourceFile('feed.ts', source, ts.ScriptTarget.Latest, true)
  const readPath = file.statements.find(node => ts.isTypeAliasDeclaration(node) && node.name.text === 'ReadPath')
  assert.ok(readPath.type.getText().includes("'candles'"))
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
