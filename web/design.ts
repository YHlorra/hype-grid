import { parse, type Plugin } from 'postcss'
import { breakpoint, color, px, style } from './src/tokens.ts'

const values = new Map(Object.entries({ ...color, ...style }).map(([key, value]) => [key, String(value)]))
for (const [key, value] of Object.entries(px)) values.set(key, `${value}px`)

export const design: Plugin = {
  postcssPlugin: 'grid-design',
  Once(root) {
    const used = new Set<string>()
    root.walkAtRules('media', rule => {
      if (!/\bwidth\b|\(\s*--/i.test(rule.params)) return
      const key = /^\(--(\w+)\)$/.exec(rule.params)?.[1]
      if (!key || !Object.hasOwn(breakpoint, key)) throw rule.error('Use a named breakpoint from src/tokens.ts')
      rule.params = `(max-width: ${breakpoint[key as keyof typeof breakpoint]}px)`
    })
    root.walkDecls(decl => {
      const prop = decl.prop.toLowerCase()
      if (prop.startsWith('--')) throw decl.error('Define tokens in src/tokens.ts')
      const rest = decl.value.replace(/var\(\s*--([\w-]+)\s*\)/g, (_, key: string) => {
        if (!values.has(key)) throw decl.error(`Unknown --${key}. Check src/tokens.ts`)
        const needsColor = prop === 'color' || prop.endsWith('-color') || prop === 'background'
        const needsLength = /^(?:gap|margin|padding|(?:min-|max-)?(?:height|width)|font-size)(?:-|$)/.test(prop)
        if ((needsColor && !Object.hasOwn(color, key)) || (needsLength && Object.hasOwn(color, key))) {
          throw decl.error(`Wrong token --${key} for ${prop}. Check src/tokens.ts`)
        }
        used.add(key)
        return ''
      }).trim()
      const visual = /^(?:color$|.*-color$|background|border|outline|font|line-height|letter-spacing|opacity|box-shadow|text-shadow)/.test(prop)
      if (/\bvar\(|#|\d(?:[a-z]+|%)(?![\w-])|\b(?:rgba?|hsla?|hwb|(?:ok)?l(?:ab|ch)|color)\(/i.test(rest.replace(/\b1fr\b|^100%$/g, ''))
        || (visual && rest && !/^(?:0|none|inherit|normal|tabular-nums|currentColor|transparent|solid|dashed|thin|\/)$/.test(rest))) {
        throw decl.error(`Use var(--token) from src/tokens.ts for ${decl.prop}`)
      }
    })
    if (used.size) {
      const vars = Array.from(used, key => `--${key}:${values.get(key)}`).join(';')
      const compact = used.has('pad') ? `@media (max-width:${breakpoint.mobile}px){:root{--pad:${px.gap12}px}}` : ''
      root.prepend(parse(`:root{${vars}}${compact}`, { from: root.source?.input.file }))
    }
  },
}
