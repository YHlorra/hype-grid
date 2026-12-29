export const color = {
  bg: '#0c1016', panel: '#121820', surface: '#171f2a', chrome: '#0f141b', hover: '#1c2633', selected: '#192638',
  line: '#232d3a', rowLine: '#19212c', tableHead: '#10161e', scroll: '#334152',
  text: '#e2e9f1', soft: '#a1aebe', bright: '#ffffff', credit: '#93a2b5', clear: 'transparent', current: 'currentColor',
  buy: '#2dd4a8', buyBg: '#102421', sell: '#f56c7e', sellBg: '#26151b',
  warning: '#f5b851', warningBg: '#2b2214', accent: '#7aa2ff', accentBg: '#172338', softBg: '#1a222d',
  overlay: '#121820ee', plan: '#adbccd', bid: '#2c7768', ask: '#874654', label: '#0c1118',
  axis: '#98a6b7', gridX: '#161e28', gridY: '#1a232e', crosshair: '#8493a8',
  volumeUp: '#205045', volumeDown: '#5d333f',
} as const

export const px = {
  radiusSm: 4, radiusMd: 6, radiusPill: 999,
  hairline: 1, stroke: 2, focusInset: -2, dot: 6, event: 7, sample: 18, sampleSmall: 12,
  micro: 11, small: 12, body: 13, value: 14, title: 15, instrument: 19, quote: 24,
  mobileInstrument: 16, mobileQuote: 20, tracking: 0.3,
  control: 30, toolbar: 43, tab: 42, mobileControl: 36, banner: 34, mobileReadout: 46,
  header: 44, market: 76, footer: 28, embedHeader: 36, embedMarket: 62, field: 20,
  tier: 22, badge: 21, badgeSm: 18, shortId: 100,
  minHeight: 700, stackedLedger: 280, row: 33, mobileRow: 38, reason: 205, orderId: 185,
  gap2: 2, gap3: 3, gap4: 4, gap5: 5, gap6: 6, gap7: 7, gap8: 8, gap9: 9, gap10: 10,
  gap12: 12, gap14: 14, gap16: 16, gap18: 18, gap20: 20, gap22: 22, gap24: 24, gap30: 30,
} as const

export const style = {
  ease: '140ms ease',
  sans: "'Segoe UI', 'PingFang SC', 'Microsoft YaHei', sans-serif",
  heading: "'Segoe UI', 'Microsoft YaHei', sans-serif",
  mono: "Consolas, 'SFMono-Regular', 'Liberation Mono', monospace",
  regular: 400, medium: 500, bold: 600, tight: 1.15, short: 1.2, numeric: 1.35,
  normal: 1.5, paragraph: 1.65, detail: 1.7, disabled: 0.65, muted: 0.3,
  pad: 'clamp(14px, 1.35vw, 22px)', quoteGap: 'clamp(12px, 1.6vw, 32px)',
  sidebar: 'clamp(278px, 21.5vw, 326px)',
  ledger: 'clamp(202px, 28vh, 346px)', chart: 'clamp(390px, 58dvh, 560px)',
  embedChart: 'clamp(340px, 58dvh, 480px)', viewport: '100dvh', input: '10ch',
  annotation: '75%',
} as const

export const breakpoint = { wide: 1150, compact: 1000, stacked: 840, mobile: 620, tiny: 360 } as const

export const plot = {
  typography: { fontFamily: style.mono, fontSize: px.small }, scaleMargins: { top: 0.09, bottom: 0.22 },
  volumeMargins: { top: 0.86, bottom: 0 }, rightOffset: 5, timeInset: 20, labelGap: 17,
  barWidth: 11, minBarSpacing: 3, minimumBars: 20, fillSize: 1.1, eventSize: 0.6, pointRadius: 3,
  markerBars: 4, labelBars: 6, showDeltaBelow: 0.001, maxSeriesBars: 320,
} as const
