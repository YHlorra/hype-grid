import { createRoot } from 'react-dom/client'
import { Chart } from './Chart'
import { Ledger } from './Ledger'
import { useTerminal } from './useTerminal'
import { BAR_MINUTES, PRICE_STEP, guard, strategyName, reserveStatus, isOnBook, number, price, utc, utcSeconds, type Side, type Snapshot } from './model'
import './app.css'

const modes = { simulation: '离线模拟', paper: '纸面交易', live: '实盘' }
const embedded = location.pathname.replace(/\/$/, '').endsWith('/embed')
const tone = (n: number) => n > 0 ? 'buy' : n < 0 ? 'sell' : ''
const validLevel = (v?: string): v is string => v != null && Number.isFinite(+v) && +v > 0

type SnapshotProps = { data: Snapshot; book: Snapshot['orders'] }

function BookCounts({ book }: Pick<SnapshotProps, 'book'>) {
  const buys = book.filter(o => o.side === 'buy').length
  const sells = book.filter(o => o.side === 'sell').length
  return <><span className="buy">{buys} 买</span> · <span className="sell">{sells} 卖</span></>
}

function Market({ data, book, history }: SnapshotProps & { history: boolean }) {
  const { signal: s, monitor } = data
  const last = data.candles.at(-1)
  const change = last && last.T + 1 === s.closeMs ? (+last.c / +last.o - 1) * 100 : undefined
  const low = s.bids.at(-1), high = s.asks.at(-1)
  return <div className={`market ${history ? 'past' : ''}`}>
    <div className="instrument"><strong>HYPE/USDC</strong><small>现货 · {data.market}</small></div>
    <div className="quote">
      <strong className={change == null ? '' : tone(change)}>{price(s.close)}</strong>
      {change != null && <small className={`pill ${tone(change)}`}>{BAR_MINUTES}m {number(change, 2, 2, true)}%</small>}
    </div>
    <div className="range"><small>网格区间</small>
      <b>{validLevel(low) && validLevel(high) ? `${price(low)} – ${price(high)}` : '—'}</b>
    </div>
    <div className="center" title="步距相对网格中心计算"><small>{s.established ? '网格中心' : '候选中心'} / 步距</small>
      <b>{price(s.center)} / {number(s.step * 100, 2, 2)}%</b>
    </div>
    <div className="book"><small>当前挂单{data.crash && <span className="warning"> · 熔断禁买</span>}</small>
      <b><BookCounts book={book} /></b>
    </div>
    <div className="indicator"><small>ATR / ER</small><b>{number(s.atrPct, 2, 2)}% / {number(s.er, 2, 2)}</b></div>
    <div className="stamp"><small>{history ? `历史回看 #${data.seq}` : monitor ? '快照时间' : '决策收盘'} · UTC</small>
      <b>{monitor ? utcSeconds(monitor.observedAt) : utc(s.closeMs)}</b>
    </div>
  </div>
}

function Position({ data, book }: SnapshotProps) {
  const { funds: f, signal: s, monitor: m } = data
  const gap = f.gap != null && +f.gap > 0
  const { pnlUsdc, pnlPct } = f
  const hasPnl = pnlUsdc && pnlPct && Number.isFinite(+pnlUsdc) && Number.isFinite(+pnlPct)
  const warning = s.side || data.crash || gap || data.status === '行情断线'
    || (m && (m.alarm || m.withdrawals || m.pending || m.intent !== 'running'))
  const carry = f.dipFrozen !== undefined
  const reserve = reserveStatus(f)
  const reason = m ? data.reason.replace(` · 未决 ${m.pending} · 待撤 ${m.withdrawals}`, '') : data.reason
  const sync = m?.lastSync ? utcSeconds(m.lastSync) : undefined
  const syncLabel = sync && m && sync.startsWith(utc(m.observedAt).slice(0, 10)) ? sync.slice(11) : sync
  const inventory = [
    ['净持币', f.hype], ['可卖数量', f.freeHype], ['卖单占用', f.lockedHype ?? null], ['保护底仓', f.base],
    ...(f.heldHype !== undefined ? [['额外留币', f.heldHype] as const] : []),
  ] as const

  function level(side: Side, value?: string) {
    if (!validLevel(value)) return '—'
    const active = book.some(o => o.side === side && Math.abs(+o.price - +value) < PRICE_STEP / 2)
    return active
      ? <span className={`pill ${side}`}><i role="img" aria-label="挂单中" />{price(value)}</span>
      : price(value)
  }

  return <aside>
    <section className="performance">
      <div>
        <h2 title="按收盘价估值">总权益 <small>USDC</small></h2>
        <div className="equity" title={f.equity}>{number(f.equity, 2, 2)}</div>
      </div>
      <div className="pnl">
        <small title={f.initialEquity && `初始权益 ${number(f.initialEquity, 2, 2)} USDC`}>总盈亏</small>
        {hasPnl ? <span className={`pill ${tone(+pnlUsdc)}`}>
          {number(pnlUsdc, 2, 2, true)} USDC ({number(pnlPct, 2, 2, true)}%)
        </span> : <span className="pill" title="此快照未记录总盈亏">—</span>}
      </div>
      <div className="excess" title="与保持初始持仓不交易相比">
        <small>跑赢死拿</small>
        <span className={tone(+f.excessUsdc)}>{number(f.excessUsdc, 2, 2, true)} USDC · {number(f.excessHype, 4, 4, true)} HYPE</span>
      </div>
    </section>
    <section className="decision">
      <h2>{m ? '执行状态' : '策略决策'}<span className={`pill ${warning ? 'warning' : m?.verified ? 'buy' : 'accent'}`}>{data.status}</span></h2>
      <p>{reason}</p>
      {data.crash && <p className="warning">{data.crash}</p>}
      {m && <dl className="facts">
        {m.strategy && <div><dt>运行策略</dt><dd>{strategyName(m)}</dd></div>}
        <div><dt>账户核账</dt><dd className={m.verified ? 'buy' : 'accent'}>{m.verified ? '已核实' : '待核账'}</dd></div>
        <div><dt>上次核账</dt><dd title={sync && `${sync} UTC`}>{syncLabel ? `${syncLabel} UTC` : '暂无'}</dd></div>
        <div><dt>挂单</dt><dd><BookCounts book={book} /></dd></div>
        <div><dt>未决 / 待撤</dt><dd className={m.pending || m.withdrawals ? 'warning' : ''}>{m.pending} / {m.withdrawals}</dd></div>
      </dl>}
      {m && !m.verified && <p className="baseline">正在核对交易所账户，可用余额将在本轮对账后刷新{carry && '，专款占用继续保留'}</p>}
      <p className="next"><small>下一条件</small> {data.next}</p>
      {!!s.side && <p className="warning">{guard(s)}{s.edge > 0 && ` · 边界 ${price(s.edge)}`}</p>}
    </section>
    <section className="funds">
      <h3>USDC 资金</h3>
      <dl>
        <div><dt>现金余额</dt><dd title={f.cash}>{number(f.cash, 2, 8)}</dd></div>
        <div><dt>可用现金</dt><dd title={f.freeCash ?? undefined}>{number(f.freeCash, 2, 8)}</dd></div>
        {f.lockedCash !== undefined && <div><dt>买单占用</dt><dd>{number(f.lockedCash, 2, 8)}</dd></div>}
        {f.parkedCash !== undefined && <div><dt>暂存资金</dt><dd>{number(f.parkedCash, 2, 8)}</dd></div>}
        <div><dt>深跌专款 <span className={`pill ${(!carry && f.released) || gap ? 'warning' : 'accent'}`}>{reserve}</span></dt>
          <dd title="专款目标">{number(f.reserve, 2)}</dd></div>
        {carry && <div><dt>专款可用</dt><dd>{number(f.reserved, 2, 8)}</dd></div>}
        {carry && <div><dt>专款挂单冻结</dt><dd>{number(f.dipFrozen ?? null, 2, 8)}</dd></div>}
        {gap && <div className="warning"><dt>资金缺口</dt><dd>{number(f.gap, 2)}</dd></div>}
      </dl>
      <h3>HYPE 仓位</h3>
      <dl>
        {inventory.map(([label, value]) => <div key={label}>
          <dt>{label}</dt><dd title={value ?? undefined}>{number(value, 2, 8)}</dd>
        </div>)}
        <div><dt>持仓成本</dt><dd title={f.cost}>{+f.cost > 0 ? price(f.cost) : '—'} <small>USDC</small></dd></div>
      </dl>
    </section>
    <section className="ladder">
      <h2>四档网格参考梯<small><i aria-hidden="true" />挂单中 · USDC</small></h2>
      <table>
        <thead><tr><th>买侧参考</th><th>档</th><th>卖侧参考</th></tr></thead>
        <tbody>{[0, 1, 2, 3].map(i => <tr key={i}>
          <td>{level('buy', s.bids[i])}</td><td>{i + 1}</td><td>{level('sell', s.asks[i])}</td>
        </tr>)}</tbody>
      </table>
    </section>
  </aside>
}

function Terminal() {
  const { current: data, latest, history, connection, failure, looking, notice, select, follow, dismiss, retry } = useTerminal()
  const warn = connection !== '推送已连接' || !!failure
  const book = data?.orders.filter(isOnBook) ?? []
  return <main className={embedded ? 'embed' : ''}>
    <header>
      <h1>HYPE 网格</h1>
      {data && <span className="mode"><span className={`pill ${data.monitor ? 'sell' : 'accent'}`}>{modes[data.mode]} · 只读</span></span>}
      <div className={`connection pill ${warn ? 'warning' : 'buy'}`} role="status">
        <i aria-hidden="true" />{connection}
      </div>
      {data && (history || looking ? <button className="follow" onClick={follow}>回到最新</button> :
        <span className="sync">{warn ? '最近快照' : '跟随最新'}</span>)}
    </header>
    {(failure || (warn && connection !== '连接中')) && <div role="alert" className="banner">
      <span>{failure || '连接中断'}{data && '，当前保留上次快照'}</span><button onClick={retry}>重新连接</button>
    </div>}
    {data ? <>
      <Market data={data} book={book} history={history} />
      {(looking || notice || history) && <div className="banner" role="status">
        <span>{looking ? '正在读取历史决策…' : notice || `历史快照 #${data.seq} · 最新 #${latest?.seq}，回看期间画面已固定`}</span>
        {notice && !looking && <button onClick={dismiss}>关闭</button>}
      </div>}
      <div className="workspace">
        <Chart data={data} pinned={history} onPick={time => select({ time })} />
        <Position data={data} book={book} />
        <Ledger data={data} select={select} pinned={history} />
      </div>
      <footer><span>H 模型 · {BAR_MINUTES} 分钟收盘</span><span>{utc(data.signal.closeMs)} UTC · #{data.seq}</span></footer>
    </> : <div className="waiting" role="status">{failure ? '暂时无法获取策略快照' : '正在读取策略快照…'}</div>}
  </main>
}

createRoot(document.getElementById('root')!).render(<Terminal />)
