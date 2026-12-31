import * as Tabs from '@radix-ui/react-tabs'
import { Fragment, useEffect, useRef, useState } from 'react'
import { historyPage } from './feed'
import { allocationPriceLabel, closeTime, direction, decisionEvent, guard, number, price, utc, utcSeconds, type Snapshot, type Summary } from './model'

type Props = { data: Snapshot; select: (target: { seq: number } | { time: number }) => void }

function Decisions({ data, select }: Props) {
  const [pageRows, setPageRows] = useState<Summary[]>()
  const [state, setState] = useState<'ready' | 'busy' | 'failed' | 'end'>('ready')
  const request = useRef<AbortController | null>(null)
  useEffect(() => () => request.current?.abort(), [])
  const rows = pageRows ?? data.timeline
  async function load() {
    const controller = new AbortController()
    request.current = controller
    setState('busy')
    try {
      const page = await historyPage(rows[0]?.seq ?? data.seq, controller.signal)
      if (controller.signal.aborted) return
      if (page.length) setPageRows(page)
      setState(page.length === 0 ? 'end' : 'ready')
    } catch { if (!controller.signal.aborted) setState('failed') }
  }
  return <>
    {data.monitor && <form className="jump" onSubmit={event => {
      event.preventDefault()
      const seq = Number(new FormData(event.currentTarget).get('record'))
      if (Number.isSafeInteger(seq) && seq > 0) select({ seq })
    }}>
      <label>快照序号 <input name="record" type="number" min="1" step="1" required /></label>
      <button type="submit">回看</button>
    </form>}
    {pageRows && rows[0] && <button className="more" disabled={state === 'busy'} onClick={() => {
      setPageRows(undefined)
      setState('ready')
    }}>已固定 #{rows[0].seq}–#{rows.at(-1)?.seq} · 返回当前快照列表</button>}
    <table className="decisions">
      <thead><tr><th>{data.monitor ? '快照' : '收盘'}时间 · UTC</th><th>收盘价</th><th>{data.monitor ? '执行状态' : '策略动作'}</th><th>{data.monitor ? '核账与风险' : '决策依据'}</th><th>序号</th></tr></thead>
      <tbody>{rows.map((row, i) => <tr key={row.seq} className="clickable" aria-current={row.seq === data.seq}
        onClick={() => select({ seq: row.seq })}>
        <td><button className="time" title={`回看快照 #${row.seq}`}>{row.observedAt ? utcSeconds(row.observedAt) : utc(row.time)}</button></td>
        <td>{price(row.price)}</td>
        <td className={row.side || row.dipRelease ? 'warning' : ''}>{row.status || decisionEvent(row, rows[i - 1])?.label || (row.halted ? '熔断中 · 禁买' : row.side ? guard(row) : '维持网格')}</td>
        <td className="reason">{row.reason}</td><td>#{row.seq}</td>
      </tr>).reverse()}</tbody>
    </table>
    {state === 'end' ? <p className="end">已到最早记录</p> : <button className="more" disabled={state === 'busy'} onClick={load}>
      {state === 'busy' ? '读取中…' : state === 'failed' ? '读取失败，重试' : '查看更早决策'}
    </button>}
  </>
}

export function Ledger({ data, select, pinned }: Props & { pinned: boolean }) {
  const [tab, setTab] = useState('orders')
  const [detail, setDetail] = useState('')
  const idLabel = data.monitor ? '快照内编号' : '订单编号'
  const close = +data.signal.close
  const validClose = Number.isFinite(close) && close > 0
  return <Tabs.Root className="ledger" value={tab} onValueChange={setTab}>
    <Tabs.List aria-label="策略账本">
      <Tabs.Trigger value="orders">挂单 <span>{data.orders.length}</span></Tabs.Trigger>
      <Tabs.Trigger value="fills">成交 <span>{data.fills.length}</span></Tabs.Trigger>
      <Tabs.Trigger value="timeline">{data.monitor ? '状态历史' : '决策'}</Tabs.Trigger>
      <span className="ledger-seq">快照 #{data.seq}</span>
    </Tabs.List>
    <Tabs.Content value="orders">
      <table className="open-orders">
        <thead><tr>
          <th>方向</th><th>价格 / USDC</th><th>数量 / HYPE</th>
          <th className="order-notional">名义额 / USDC</th><th className="order-distance">距现价</th>
          <th className="order-source">来源</th><th>状态</th><th className="order-id">{idLabel}</th>
        </tr></thead>
        <tbody>{data.orders.map(order => {
          const key = order.key ?? order.id
          const expanded = detail === key
          const a = order.allocation
          const distance = validClose ? (+order.price / close - 1) * 100 : NaN
          return <Fragment key={key}>
            <tr>
              <td className={order.side}><span className={`pill ${order.side}`}>{direction(order.side)}</span></td><td className={order.side}>{price(order.price)}</td>
              <td title={order.qty}>{number(order.qty, 2, 8)}</td>
              <td className="order-notional">{number(+order.price * +order.qty, 2, 2)}</td>
              <td className="order-distance">{Number.isFinite(distance) ? `${number(distance, 2, 2, true)}%` : '—'}</td>
              <td className="order-source">{order.purpose ?? order.source}</td>
              <td><button className="id-reveal" aria-expanded={expanded} title={expanded ? '收起详情' : '展开详情'}
                onClick={() => setDetail(expanded ? '' : key)}>{order.status.replace(/^(模拟)?(?:已确认)?在簿$/, '$1挂单中')}<span aria-hidden="true"> {expanded ? '▴' : '▾'}</span></button></td>
              <td className="order-id" title={order.id}>{order.id}</td>
            </tr>
            {expanded && <tr className="id-detail"><td colSpan={8}>
              <div>挂单时间 {utc(order.created)} UTC · 距现价 {validClose ? `${price(Math.abs(+order.price - close))} USDC` : '—'}</div>
              {order.side === 'sell' && (a ? <div className="fifo">
                <strong>FIFO 分配 {a.qty} HYPE · {allocationPriceLabel(a.minPriceBasis)} {price(a.minPrice)} USDC</strong>
                {a.minPriceBasis === 'priceLimit' && <div>FIFO 仅追溯成本，卖价不受历史成本约束</div>}
                {data.monitor && <div>其中手续费预留 {a.feeReserve} HYPE</div>}
                {a.lots.map((lot, i) => <div key={i}>批次 {i + 1} · {lot.qty} HYPE · 单位成本 <span title={lot.unitCost}>{number(lot.unitCost, 3, 8)}</span> USDC</div>)}
              </div> : <div>此快照缺少批次分配明细</div>)}
              <div>{idLabel} {order.id}</div>
            </td></tr>}
          </Fragment>
        })}</tbody>
      </table>
      {!data.orders.length && <p className="empty">此时没有挂单</p>}
    </Tabs.Content>
    <Tabs.Content value="fills">
      <table>
        <thead><tr><th>成交时间 · UTC</th><th>方向</th><th>价格 / USDC</th><th>数量 / HYPE</th><th>手续费</th></tr></thead>
        <tbody>{[...data.fills].sort((a,b) => b.time - a.time).map((fill, i) => {
          const time = closeTime(fill.time, data.mode === 'live')
          const forming = time > data.signal.closeMs
          return <tr key={i} className={forming ? '' : 'clickable'} onClick={forming ? undefined : () => select({ time })}>
          <td>{forming ? `${utcSeconds(fill.time)} · 未收盘` : <button className="time" title="回看所在 K 线的决策">{utcSeconds(fill.time)}</button>}</td>
          <td className={fill.side}>{direction(fill.side)}</td><td>{price(fill.price)}</td>
          <td title={fill.qty}>{number(fill.qty, 2, 8)}</td><td title={fill.fee}>{number(fill.fee, 0, 12)} {fill.token}</td>
        </tr>})}</tbody>
      </table>
      {data.monitor && <p className="end">最近 {data.monitor.window} 笔策略成交 · 所在 K 线闭合后上图</p>}
      {!data.fills.length && <p className="empty">此快照暂无成交</p>}
    </Tabs.Content>
    <Tabs.Content value="timeline"><Decisions key={pinned ? data.seq : 'current'} data={data} select={select} /></Tabs.Content>
  </Tabs.Root>
}
