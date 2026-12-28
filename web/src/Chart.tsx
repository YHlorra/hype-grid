import { useEffect, useEffectEvent, useMemo, useRef, useState } from 'react'
import * as Toggle from '@radix-ui/react-toggle'
import {
  CandlestickSeries, ColorType, CrosshairMode, HistogramSeries, LineSeries, LineStyle,
  createChart, createSeriesMarkers, type AutoscaleInfo, type IPriceLine, type SeriesMarker, type Time, type UTCTimestamp,
} from 'lightweight-charts'
import { closeTime, eventLabel, number, price, utc, type Snapshot } from './model'

const buy = '#37c9a3', sell = '#fa7584', amber = '#f6bd63', blue = '#91adff'
const time = (ms: number) => (ms / 1000) as UTCTimestamp
const layers = { plan: '计划', orders: '在簿', cost: '成本', events: '成交与决策' }
type Layer = keyof typeof layers

function makeChart(host: HTMLDivElement) {
  const chart = createChart(host, {
    autoSize: true,
    layout: {
      background: { type: ColorType.Solid, color: '#101419' }, textColor: '#98a6b7',
      fontFamily: 'Consolas, monospace', fontSize: 12, attributionLogo: false,
    },
    localization: { locale: 'zh-CN', timeFormatter: (t: Time) => utc(Number(t) * 1000) + ' UTC' },
    grid: { vertLines: { color: '#1c222a' }, horzLines: { color: '#202731' } },
    crosshair: { mode: CrosshairMode.Normal, vertLine: { color: '#8493a8' }, horzLine: { color: '#8493a8' } },
    rightPriceScale: { borderColor: '#29313b', entireTextOnly: true, scaleMargins: { top: 0.09, bottom: 0.22 } },
    timeScale: { timeVisible: true, secondsVisible: false, fixLeftEdge: true, borderColor: '#29313b', rightOffset: 5 },
    handleScroll: { vertTouchDrag: false, horzTouchDrag: true, pressedMouseMove: true, mouseWheel: true },
    handleScale: { mouseWheel: true, pinch: true, axisPressedMouseMove: true },
  })
  const candles = chart.addSeries(CandlestickSeries, {
    upColor: buy, downColor: sell, borderVisible: false, wickUpColor: buy, wickDownColor: sell,
    priceFormat: { type: 'price', precision: 3, minMove: 0.001 },
    priceLineStyle: LineStyle.Dotted,
  })
  const volume = chart.addSeries(HistogramSeries, {
    priceScaleId: 'volume', priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false,
  })
  volume.priceScale().applyOptions({ scaleMargins: { top: 0.86, bottom: 0 } })
  const markers = createSeriesMarkers(candles)
  const axis = chart.timeScale()
  // Tick text is cached by time. Refresh only when a bar centre crosses the label margin.
  const margin = 20 // half of HH:mm at 12px, including a little padding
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
  axis.subscribeVisibleLogicalRangeChange(refreshEdges)
  axis.subscribeSizeChange(refreshEdges)
  candles.subscribeDataChanged(refreshEdges)
  const reset = () => {
    chart.priceScale('right').applyOptions({ autoScale: true })
    const n = candles.data().length
    if (n) chart.timeScale().setVisibleLogicalRange({ from: Math.max(0, n - Math.max(20, Math.floor(host.clientWidth / 11))), to: n + 4 })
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
      if (ts - (lastMarker.get(group) ?? -Infinity) < 4 * 1_800_000) return false
      lastMarker.set(group, ts)
    }
    markers.push(marker)
    return true
  }
  for (const fill of data.fills) {
    const ts = closeTime(fill.time, data.mode === 'live'), isBuy = fill.side === 'buy'
    add(ts, `${isBuy ? '买入' : '卖出'} ${number(fill.qty)} @ ${price(fill.price)}`, {
      time: time(ts), position: isBuy ? 'atPriceBottom' : 'atPriceTop', price: +fill.price,
      shape: isBuy ? 'arrowUp' : 'arrowDown', color: isBuy ? buy : sell, size: 1.1,
    }, fill.side)
  }
  let lastLabel = -Infinity
  data.timeline.forEach((entry, i, rows) => {
    // Compare the first snapshot of each close with the state immediately before it.
    if (data.monitor && rows[i - 1]?.time === entry.time) return
    const event = eventLabel(entry, rows[i - 1])
    if (!event) return
    const rebuild = event === '重建网格'
    const title = data.monitor && rebuild ? '重建信号' : event
    const critical = entry.halted !== !!rows[i - 1]?.halted || title.includes('解除')
    const group = critical ? undefined : rebuild ? 'rebuild' : entry.side ? `guard-${entry.side}` : title
    const showLabel = !rebuild && entry.time - lastLabel >= 6 * 1_800_000
    const drawn = add(entry.time, title, {
      time: time(entry.time), position: 'aboveBar', shape: rebuild ? 'circle' : 'square',
      color: rebuild ? blue : amber, size: 0.6,
      text: showLabel ? title : '',
    }, group)
    if (drawn && showLabel) lastLabel = entry.time
  })
  return { markers: markers.sort((a, b) => a.time - b.time), labels }
}

export function Chart({ data, onPick }: { data: Snapshot; onPick: (time: number) => void }) {
  const host = useRef<HTMLDivElement>(null)
  const api = useRef<ReturnType<typeof makeChart> | null>(null)
  const [hover, setHover] = useState<number>()
  const [visible, setVisible] = useState({ plan: true, orders: true, cost: true, events: true })
  const [narrow, setNarrow] = useState(false)
  const events = useMemo(() => annotations(data, narrow), [data, narrow])
  const pick = useEffectEvent(onPick)
  const bars = data.candles
  const bar = bars.find(b => b.T + 1 === hover) ?? bars.at(-1)
  const details = bar && visible.events ? events.labels.get(bar.T + 1) : undefined

  useEffect(() => {
    const instance = makeChart(host.current!)
    api.current = instance
    instance.chart.subscribeCrosshairMove(e => setHover(e.time ? Number(e.time) * 1000 : undefined))
    instance.chart.subscribeClick(e => { if (e.time) pick(Number(e.time) * 1000) })
    const size = new ResizeObserver(([entry]) => setNarrow(entry.contentRect.width <= 620))
    size.observe(host.current!)
    return () => { size.disconnect(); instance.chart.remove(); api.current = null }
  }, [])

  useEffect(() => {
    const { candles, volume, reset } = api.current!
    const previous = candles.data()
    const prev = previous.at(-1)?.time
    const last = bars.at(-1)
    const ohlc = (b: typeof bars[number]) => ({ time: time(b.T + 1), open: +b.o, high: +b.h, low: +b.l, close: +b.c })
    const histogram = (b: typeof bars[number]) => ({ time: time(b.T + 1), value: +b.v, color: +b.c >= +b.o ? '#205045' : '#5d333f' })
    if (last && prev != null && time(last.t) === prev && previous.length < 320) {
      candles.update(ohlc(last))
      volume.update(histogram(last))
    } else {
      const scale = api.current!.chart.timeScale()
      const range = scale.getVisibleLogicalRange()
      candles.setData(bars.map(ohlc))
      volume.setData(bars.map(histogram))
      if (prev != null && last && time(last.t) === prev && range) {
        const shift = bars.length - previous.length
        scale.setVisibleLogicalRange({ from: range.from + shift, to: range.to + shift })
      } else if (prev !== time(data.signal.closeMs)) { setHover(undefined); reset() }
    }
  }, [bars, data.signal.closeMs])

  useEffect(() => {
    const { chart, candles, markers, formatter } = api.current!
    const cleanups: Array<() => void> = []
    markers.setMarkers(visible.events ? events.markers : [])
    const lines: IPriceLine[] = []
    const levels: number[] = []
    function line(raw: string, color: string, title: string, style: LineStyle) {
      if (!(+raw > 0) || !Number.isFinite(+raw)) return
      levels.push(+raw)
      lines.push(candles.createPriceLine({
        price: +raw, color, title, lineWidth: 1, lineStyle: style,
        axisLabelVisible: !!title, axisLabelTextColor: '#0c1118',
      }))
    }
    if (visible.plan) {
      data.signal.bids.forEach(v => line(v, '#2c7768', '', LineStyle.Dashed))
      data.signal.asks.forEach(v => line(v, '#874654', '', LineStyle.Dashed))
    }
    if (visible.cost) line(data.funds.cost, blue, '成本', LineStyle.LargeDashed)
    if (visible.orders) {
      for (const order of data.orders) {
        if (!/^(?:模拟)?(?:在簿|已挂单|已确认在簿|挂单中|部分成交)$/.test(order.status)) continue
        const isBuy = order.side === 'buy'
        const px = +order.price, color = isBuy ? buy : sell
        const distance = Math.abs(px - +data.signal.close)
        const title = `${isBuy ? '买' : '卖'} ${number(order.qty)}` + (distance / +data.signal.close < .001 ? ` Δ${price(distance)}` : '')
        levels.push(px)
        lines.push(candles.createPriceLine({ price: px, color, lineVisible: false, title, axisLabelTextColor: '#0c1118' }))
        if (!bars.length || order.created > data.signal.closeMs) continue
        const start = Math.max(closeTime(order.created), bars[0].T + 1)
        const lineSeries = chart.addSeries(LineSeries, {
          color, lineWidth: 1, lastValueVisible: false, priceLineVisible: false, crosshairMarkerVisible: false,
          pointMarkersVisible: start === data.signal.closeMs, pointMarkersRadius: 3,
        })
        const points = [{ time: time(start), value: px }]
        if (start < data.signal.closeMs) points.push({ time: time(data.signal.closeMs), value: px })
        lineSeries.setData(points)
        cleanups.push(() => chart.removeSeries(lineSeries))
      }
    }
    const labelPrices = [+data.signal.close, ...lines.filter(l => l.options().axisLabelVisible).map(l => l.options().price)]
    candles.applyOptions({
      priceFormat: {
        type: 'custom', minMove: 0.001, formatter: (value: number) => formatter.format(value),
        // Recalculate in CSS pixels on every native tick rebuild, including manual price scaling.
        tickmarksFormatter: (ticks: number[]) => {
          const labels = labelPrices.map(p => candles.priceToCoordinate(p)).filter(y => y != null)
          return ticks.map(p => {
            const y = candles.priceToCoordinate(p)
            return y != null && labels.some(label => Math.abs(label - y) < 17) ? '' : formatter.format(p)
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
        cleanups.forEach(remove => remove())
      }
    }
  }, [data, visible, events, bars])

  return <section className="chart" aria-label="30 分钟 K 线与网格">
    <div className="tools">
      <strong>30 分钟</strong>
      {(Object.keys(layers) as Layer[]).map(key => <Toggle.Root key={key} className={key}
        pressed={visible[key]} onPressedChange={on => setVisible(v => ({ ...v, [key]: on }))}>
        <i aria-hidden="true" />{key === 'plan' && !data.signal.established ? '候选' : layers[key]}
      </Toggle.Root>)}
      <span className="as-of">{data.monitor ? '收盘' : `快照 #${data.seq}`} · {utc(data.signal.closeMs).slice(5)} UTC</span>
      <button onClick={() => api.current?.reset()}>复位</button>
    </div>
    <div className="readout">{bar && <>
      <span>{hover ? '光标' : '收盘'} {utc(bar.T + 1).slice(5)}</span>
      {(['o','h','l','c','v'] as const).map((key, i) => <span key={key}>{'开高低收量'[i]}
        <b className={+bar.c >= +bar.o ? 'buy' : 'sell'}>{key === 'v' ? number(bar.v, 0, 2) : price(bar[key])}</b>
      </span>)}
    </>}</div>
    <div className="plot">
      <div ref={host} className="canvas" />
      {details && <div className="annotations">{details.join(' · ')}</div>}
      {!bars.length && <div className="empty">此快照暂无闭合行情</div>}
    </div>
    <div className="credit">
      <a href="https://www.tradingview.com/" rel="noopener noreferrer" target="_blank">TradingView Lightweight Charts™<wbr /> Copyright (с) 2025 TradingView, Inc.</a>
      <span>30 分钟 · 点击 K 线回看 · 虚线为快照计划与成本</span>
    </div>
  </section>
}
