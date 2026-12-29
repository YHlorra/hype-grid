import { useEffect, useEffectEvent, useMemo, useRef, useState } from 'react'
import * as Toggle from '@radix-ui/react-toggle'
import {
  CandlestickSeries, ColorType, CrosshairMode, HistogramSeries, LineStyle,
  createChart, createSeriesMarkers, type AutoscaleInfo, type IPriceLine, type SeriesMarker, type Time, type UTCTimestamp,
} from 'lightweight-charts'
import { fetchCandles } from './feed'
import {
  BAR_MS, PRICE_DIGITS, PRICE_STEP, aggregateCandles, closeTime, decisionEvent, isOnBook,
  number, price, utc, type Candle, type Interval, type Snapshot,
} from './model'
import { breakpoint, color as palette, plot, px as sizes } from './tokens'

const { buy, sell, warning, accent } = palette
const time = (ms: number) => (ms / 1000) as UTCTimestamp
// Only the decision chart is keyed by close time. A partial UTC day belongs to its start date.
const barTime = (bar: Candle) => bar.i === '30m' ? bar.T + 1 : bar.t
const intervals = ['1m', '30m', '1h', '1d'] as const
const layers = { orders: '当前挂单', plan: '网格区间', cost: '持仓均价', events: '成交标记' }
type Layer = keyof typeof layers
const empty: Candle[] = []

function useBars(source: Candle[], interval: Interval, online: boolean) {
  const remote = online && interval !== '30m' ? interval : undefined
  const [result, setResult] = useState<{ interval: Interval; bars?: Candle[] }>()
  useEffect(() => {
    if (!remote) { setResult(undefined); return }
    const controller = new AbortController()
    const { signal } = controller
    const refresh = async () => {
      try {
        const bars = await fetchCandles(remote, signal)
        if (!signal.aborted) setResult({ interval: remote, bars })
      } catch {
        if (!signal.aborted) setResult({ interval: remote })
      }
    }
    refresh()
    const timer = window.setInterval(refresh, remote === '1m' ? 15_000 : 60_000)
    return () => { controller.abort(); window.clearInterval(timer) }
  }, [remote])

  return useMemo(() => {
    if (interval === '30m') return { bars: source }
    if (remote && result?.interval !== remote) return { bars: empty, hint: '正在读取行情…' }
    if (remote && result?.bars?.length) return { bars: result.bars }
    if (interval === '1m') return { bars: empty, hint: '1m 暂不可用' }
    return { bars: aggregateCandles(source, interval), aggregated: true }
  }, [source, interval, remote, result])
}

function makeChart(host: HTMLDivElement) {
  const chart = createChart(host, {
    autoSize: true,
    layout: {
      background: { type: ColorType.Solid, color: palette.bg }, textColor: palette.axis,
      ...plot.typography, attributionLogo: false,
    },
    localization: { locale: 'zh-CN', timeFormatter: (t: Time) => utc(Number(t) * 1000) + ' UTC' },
    grid: { vertLines: { color: palette.gridX }, horzLines: { color: palette.gridY } },
    crosshair: { mode: CrosshairMode.Normal, vertLine: { color: palette.crosshair }, horzLine: { color: palette.crosshair } },
    rightPriceScale: { borderColor: palette.line, entireTextOnly: true, scaleMargins: plot.scaleMargins },
    timeScale: {
      timeVisible: true, secondsVisible: false, fixLeftEdge: true, borderColor: palette.line,
      rightOffset: plot.rightOffset, minBarSpacing: plot.minBarSpacing,
    },
    handleScroll: { vertTouchDrag: false, horzTouchDrag: true, pressedMouseMove: true, mouseWheel: true },
    handleScale: { mouseWheel: true, pinch: true, axisPressedMouseMove: true },
  })
  const candles = chart.addSeries(CandlestickSeries, {
    upColor: buy, downColor: sell, borderVisible: false, wickUpColor: buy, wickDownColor: sell,
    priceFormat: { type: 'price', precision: PRICE_DIGITS, minMove: PRICE_STEP },
    priceLineStyle: LineStyle.Dotted,
  })
  const volume = chart.addSeries(HistogramSeries, {
    priceScaleId: 'volume', priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false,
  })
  volume.priceScale().applyOptions({ scaleMargins: plot.volumeMargins })
  const markers = createSeriesMarkers(candles)
  const axis = chart.timeScale()
  // Tick text is cached by time. Refresh only when a bar centre crosses the label margin.
  const margin = plot.timeInset
  let previousEdges = ''
  const refreshEdges = () => {
    const inset = margin + axis.options().barSpacing / 2
    const edges = `${axis.coordinateToTime(inset)}:${axis.coordinateToTime(axis.width() - inset)}`
    if (edges === previousEdges) return
    previousEdges = edges
    chart.applyOptions({ timeScale: { tickMarkFormatter: (t: Time) => {
      const x = axis.timeToCoordinate(t)
      return x != null && (x < margin || x > axis.width() - margin) ? '' : null
    } } })
  }
  let n = 0
  // A few locally aggregated days should not leave half the pane empty.
  const rightOffset = () => n < plot.minimumBars ? 1 : plot.rightOffset
  let lastMinBarSpacing: number = plot.minBarSpacing
  const refreshScale = () => {
    const width = axis.width()
    const fitSpacing = n > 0 && width > 0
      ? width / (n + rightOffset())
      : plot.minBarSpacing
    const nextMin = Math.max(plot.minBarSpacing, fitSpacing)
    if (nextMin !== lastMinBarSpacing) {
      lastMinBarSpacing = nextMin
      axis.applyOptions({ minBarSpacing: nextMin })
    }
    refreshEdges()
  }
  axis.subscribeSizeChange(refreshScale)
  candles.subscribeDataChanged(() => {
    n = candles.data().length
    refreshScale()
  })
  let clamping = false
  axis.subscribeVisibleLogicalRangeChange(range => {
    if (clamping) return
    const to = n - 1 + rightOffset()
    // An appended bar can advance the axis before the data callback updates n.
    if (n > 0 && range && range.to > to && axis.scrollPosition() > rightOffset()) {
      clamping = true
      try {
        axis.setVisibleLogicalRange({ from: Math.max(0, to - (range.to - range.from)), to })
      } finally {
        clamping = false
      }
    }
    refreshEdges()
  })
  const reset = () => {
    chart.priceScale('right').applyOptions({ autoScale: true })
    const count = Math.max(plot.minimumBars, Math.floor(host.clientWidth / plot.barWidth))
    if (n) axis.setVisibleLogicalRange({ from: Math.max(0, n - count), to: n - 1 + rightOffset() })
  }
  return { chart, candles, volume, markers, reset, formatter: candles.priceFormatter() }
}

function annotations(data: Snapshot, narrow: boolean) {
  const times = new Set(data.candles.map(bar => bar.T + 1))
  const markers: SeriesMarker<UTCTimestamp>[] = []
  const labels = new Map<number, string[]>()
  const lastMarker = new Map<string, number>()
  function add(ts: number, text: string, marker: SeriesMarker<UTCTimestamp>, group?: string) {
    if (!times.has(ts)) return false
    labels.set(ts, [...(labels.get(ts) ?? []), text])
    if (narrow && group) {
      if (ts - (lastMarker.get(group) ?? -Infinity) < plot.markerBars * BAR_MS) return false
      lastMarker.set(group, ts)
    }
    markers.push(marker)
    return true
  }
  for (const fill of data.fills) {
    const ts = closeTime(fill.time, data.mode === 'live'), isBuy = fill.side === 'buy'
    add(ts, `${isBuy ? '买入' : '卖出'} ${number(fill.qty)} @ ${price(fill.price)}`, {
      time: time(ts), position: isBuy ? 'atPriceBottom' : 'atPriceTop', price: +fill.price,
      shape: isBuy ? 'arrowUp' : 'arrowDown', color: isBuy ? buy : sell, size: plot.fillSize,
    }, fill.side)
  }
  let lastLabel = -Infinity
  data.timeline.forEach((entry, i, rows) => {
    // Compare the first snapshot of each close with the state immediately before it.
    if (data.monitor && rows[i - 1]?.time === entry.time) return
    const event = decisionEvent(entry, rows[i - 1])
    if (!event || event.kind === 'rebuild') return
    const title = event.label
    const group = event.kind === 'critical' ? undefined : entry.side ? `guard-${entry.side}` : title
    const showLabel = entry.time - lastLabel >= plot.labelBars * BAR_MS
    const drawn = add(entry.time, title, {
      time: time(entry.time), position: 'aboveBar', shape: 'square',
      color: warning, size: plot.eventSize,
      text: showLabel ? title : '',
    }, group)
    if (drawn && showLabel) lastLabel = entry.time
  })
  return { markers: markers.sort((a, b) => a.time - b.time), labels }
}

export function Chart({ data, pinned, onPick }: { data: Snapshot; pinned: boolean; onPick: (time: number) => void }) {
  const host = useRef<HTMLDivElement>(null)
  const api = useRef<ReturnType<typeof makeChart> | null>(null)
  const [hover, setHover] = useState<number>()
  const [visible, setVisible] = useState({ plan: true, orders: true, cost: true, events: true })
  const [narrow, setNarrow] = useState(false)
  const [selected, setSelected] = useState<Interval>('30m')
  const online = !pinned && data.mode !== 'simulation'
  const interval = !online && selected === '1m' ? '30m' : selected
  const decisions = interval === '30m'
  const { bars, hint, aggregated } = useBars(data.candles, interval, online)
  const events = useMemo(() => decisions && visible.events ? annotations(data, narrow) : undefined,
    [decisions, visible.events, data, narrow])
  const pick = useEffectEvent((ts: number) => { if (decisions) onPick(ts) })
  const bar = bars.find(b => barTime(b) === hover) ?? bars.at(-1)
  const details = bar && events?.labels.get(bar.T + 1)
  const previousInterval = useRef<Interval>(interval)

  useEffect(() => {
    const instance = makeChart(host.current!)
    api.current = instance
    instance.chart.subscribeCrosshairMove(e => setHover(e.time ? Number(e.time) * 1000 : undefined))
    instance.chart.subscribeClick(e => { if (e.time) pick(Number(e.time) * 1000) })
    const size = new ResizeObserver(([entry]) => {
      if (entry) setNarrow(entry.contentRect.width <= breakpoint.mobile)
    })
    size.observe(host.current!)
    return () => { size.disconnect(); instance.chart.remove(); api.current = null }
  }, [])

  useEffect(() => {
    const { candles, volume, reset, chart } = api.current!
    const switched = previousInterval.current !== interval
    previousInterval.current = interval
    const previous = candles.data()
    const prev = previous.at(-1)?.time
    const last = bars.at(-1)
    const ohlc = (b: Candle) => ({ time: time(barTime(b)), open: +b.o, high: +b.h, low: +b.l, close: +b.c })
    const histogram = (b: Candle) => ({ time: time(barTime(b)), value: +b.v, color: +b.c >= +b.o ? palette.volumeUp : palette.volumeDown })
    const beforeLast = bars.at(-2)
    const appended = !switched && beforeLast && time(barTime(beforeLast)) === prev
    if (appended && decisions && last && previous.length < plot.maxSeriesBars) {
      candles.update(ohlc(last))
      volume.update(histogram(last))
    } else {
      const scale = chart.timeScale()
      const range = scale.getVisibleLogicalRange()
      candles.setData(bars.map(ohlc))
      volume.setData(bars.map(histogram))
      if (appended && range && (decisions || bars.length === previous.length)) {
        const shift = bars.length - previous.length
        scale.setVisibleLogicalRange({ from: range.from + shift, to: range.to + shift })
      } else if (switched || !last || prev !== time(barTime(last))) { setHover(undefined); reset() }
    }
  }, [bars, interval, decisions])

  useEffect(() => {
    const { candles, markers, formatter } = api.current!
    markers.setMarkers(events?.markers ?? [])
    const lines: IPriceLine[] = []
    const levels: number[] = []
    function line(raw: string | number | undefined, color: string, title: string, style: LineStyle) {
      if (raw == null || !(+raw > 0) || !Number.isFinite(+raw)) return
      levels.push(+raw)
      lines.push(candles.createPriceLine({
        price: +raw, color, title, lineWidth: sizes.hairline, lineStyle: style,
        axisLabelTextColor: color === palette.ask || color === palette.bid ? palette.bright : palette.label,
      }))
    }
    if (visible.plan) {
      line(data.signal.asks.at(-1), palette.ask, '上轨', LineStyle.Dashed)
      line(data.signal.center, palette.plan, '中心', LineStyle.Dashed)
      line(data.signal.bids.at(-1), palette.bid, '下轨', LineStyle.Dashed)
    }
    if (visible.cost && +data.funds.cost > 0) {
      const delta = (+data.signal.close / +data.funds.cost - 1) * 100
      line(data.funds.cost, accent, `均价 ${number(delta, 2, 2, true)}%`, LineStyle.LargeDashed)
    }
    if (visible.orders) {
      for (const order of data.orders) {
        if (!isOnBook(order)) continue
        const isBuy = order.side === 'buy'
        line(order.price, isBuy ? buy : sell, `${isBuy ? '买' : '卖'} ${number(order.qty)}`, LineStyle.Solid)
      }
    }
    const last = bars.at(-1)
    const labelPrices = last ? [+last.c, ...levels] : levels
    candles.applyOptions({
      priceFormat: {
        type: 'custom', minMove: PRICE_STEP, formatter: (value: number) => formatter.format(value),
        // Recalculate in CSS pixels on every native tick rebuild, including manual price scaling.
        tickmarksFormatter: (ticks: number[]) => {
          const labels = labelPrices.map(p => candles.priceToCoordinate(p)).filter(y => y != null)
          return ticks.map(p => {
            const y = candles.priceToCoordinate(p)
            return y != null && labels.some(label => Math.abs(label - y) < plot.labelGap) ? '' : formatter.format(p)
          })
        },
      },
      autoscaleInfoProvider: (original: () => AutoscaleInfo | null) => {
        const info = original()
        if (!info?.priceRange) return info
        const { minValue, maxValue } = info.priceRange
        return { ...info, priceRange: { minValue: Math.min(minValue, ...levels), maxValue: Math.max(maxValue, ...levels) } }
      },
    })
    return () => {
      if (api.current?.candles === candles) {
        lines.forEach(item => candles.removePriceLine(item))
      }
    }
  }, [data, visible, events, bars])

  return <section className="chart" aria-label={`${interval} K 线与网格`}>
    <div className="tools" role="group" aria-label="图层与视图">
      <div className="intervals" role="group" aria-label="K 线周期">
        {intervals.map(value => {
          const disabled = !online && value === '1m'
          return <button key={value} aria-pressed={interval === value} disabled={disabled}
            title={disabled ? '离线模拟或历史回看不支持 1m' : undefined}
            onClick={() => setSelected(value)}>{value}</button>
        })}
      </div>
      <div className="layers">
        {(Object.keys(layers) as Layer[]).map(key => <Toggle.Root key={key} className={key}
          disabled={key === 'events' && !decisions} title={key === 'events' ? '30m 显示成交和保护事件' : undefined}
          pressed={visible[key] && (key !== 'events' || decisions)} onPressedChange={on => setVisible(v => ({ ...v, [key]: on }))}>
          <i aria-hidden="true" />{layers[key]}
        </Toggle.Root>)}
      </div>
      <span className="as-of">{data.monitor ? '策略收盘' : `快照 #${data.seq}`} · {utc(data.signal.closeMs).slice(5)} UTC</span>
      <button onClick={() => api.current?.reset()}>复位</button>
    </div>
    <div className="readout">{bar && <>
      <span>{hover ? '光标' : decisions ? '收盘' : '开盘'} {utc(barTime(bar)).slice(5)}</span>
      {(['o','h','l','c','v'] as const).map((key, i) => <span key={key}>{'开高低收量'[i]}
        <b className={+bar.c >= +bar.o ? 'buy' : 'sell'}>{key === 'v' ? number(bar.v, 0, 2) : price(bar[key])}</b>
      </span>)}
    </>}</div>
    <div className="plot">
      <div ref={host} className="canvas" />
      {details && <div className="annotations">{details.join(' · ')}</div>}
      {!bars.length && <div className="empty" role="status">{hint ?? '此快照暂无闭合行情'}</div>}
    </div>
    <div className="credit">
      <a href="https://www.tradingview.com/" rel="noopener noreferrer" target="_blank">TradingView Lightweight Charts™<wbr /> Copyright (с) 2025 TradingView, Inc.</a>
      <span>{decisions ? '点击 K 线回看决策' : aggregated ? '由 30m 合成 · 首尾时段可能不完整' : '切换到 30m 回看决策'}</span>
    </div>
  </section>
}
