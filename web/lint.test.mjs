import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { test } from 'node:test'
import postcss from 'postcss'
import ts from 'typescript'
import { design } from './design.ts'
import { breakpoint, color, px, style } from './src/tokens.ts'
const compile = (text, from) => postcss([design]).process(text, { from }).css

function checkModule(name, text) {
  const file = ts.createSourceFile(name, text, ts.ScriptTarget.Latest, true)
  function visit(node) {
    const fail = message => {
      const { line, character } = file.getLineAndCharacterOfPosition(node.getStart())
      throw Error(`src/${name}:${line + 1}:${character + 1} ${message}`)
    }
    if (['model.ts', 'feed.ts', 'tokens.ts'].includes(name)) {
      const spec = node.moduleSpecifier ?? (ts.isCallExpression(node) &&
        node.expression.kind === ts.SyntaxKind.ImportKeyword ? node.arguments[0] : undefined)
      if (spec && !(name === 'feed.ts' && ['./model', './model.ts'].includes(spec.text))) {
        fail('Keep data, transport and tokens independent of components')
      }
    }
    if (name === 'tokens.ts') return ts.forEachChild(node, visit)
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
    if (/\.[cm]?[jt]sx?$/.test(name)) checkModule(name, readFileSync(source, 'utf8'))
  }
})

test('model, feed and tokens cannot import the React layer', () => {
  for (const name of ['model.ts', 'feed.ts', 'tokens.ts']) {
    for (const text of ["import React from 'react'", "export * from './Chart'", "import('./main')"]) {
      assert.throws(() => checkModule(name, text), /independent of components/)
    }
  }
  assert.throws(() => checkModule('model.ts', "import './feed'"), /independent of components/)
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

test('JSX and chart violations fail with a source location', () => {
  for (const code of ["const x = '#123456'", 'const chart = { fontSize: 12 }',
    'const node = <div style={{ margin: 0 }} />', "window.fetch('/v1/snapshot')", "new WebSocket('ws://example.invalid')"]) {
    assert.throws(() => checkModule('Box.tsx', code), /Box.tsx:1:/, code)
  }
  checkModule('Box.tsx', "// color: '#abcdef'\nconst x = { color: palette.buy }")
})

test('read contract declares the candles route', () => {
  const source = readFileSync(new URL('./src/feed.ts', import.meta.url), 'utf8')
  const file = ts.createSourceFile('feed.ts', source, ts.ScriptTarget.Latest, true)
  const readPath = file.statements.find(node => ts.isTypeAliasDeclaration(node) && node.name.text === 'ReadPath')
  assert.ok(readPath.type.getText().includes("'candles'"))
})
