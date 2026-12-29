import { createRoot } from 'react-dom/client'
import { Chart } from './Chart'
import { Ledger } from './Ledger'
import { useTerminal } from './feed'
import { BAR_MINUTES, guard, number, price, utc, utcSeconds, type Snapshot } from './model'
import './app.css'

const modes = { simulation: '离线模拟', paper: '纸面交易', live: '实盘' }
const embedded = location.pathname.replace(/\/$/, '').endsWith('/embed')

function Position({ data }: { data: Snapshot }) {
  const { funds: f, signal: s, monitor: m } = data
  const gap = Number(f.gap) > 0
  const change = +f.hype - +f.initialHype
  const rows = [
    ['现金余额', f.cash, 'USDC'], ['可用现金', f.freeCash, 'USDC'],
    ['净持币', f.hype, 'HYPE'], ['保护底仓', f.base, 'HYPE'],
    ['卖单占用', f.lockedHype ?? null, 'HYPE'], ['可卖数量', f.freeHype, 'HYPE'],
    ['持仓成本', f.cost, 'USDC'],
  ] as const
  const warning = s.side || data.crash || gap || data.status === '行情断线'
    || (m && (!m.verified || m.alarm || m.withdrawals || m.pending || m.intent !== 'running'))
  return <aside>
    <section className="decision">
      <h2>{m ? '执行状态' : '策略决策'} <span className={warning ? 'warning' : 'accent'}>{data.status}</span></h2>
      <p>{data.reason}</p>
      {m && <p className={m.verified ? 'baseline' : 'warning'}>账户余额{m.verified ? '已核实' : '未核实'} · 上次核账 {m.lastSync ? `${utcSeconds(m.lastSync)} UTC` : '暂无'}</p>}
      {data.crash && <p className="warning">{data.crash}</p>}
      <h3>下一条件</h3><p>{data.next}</p>
      {!!s.side && <p className="warning">{guard(s)}{s.edge > 0 && ` · 边界 ${price(s.edge)}`}</p>}
    </section>
    <section>
      <h2>策略资金 <small>USDC</small></h2>
      <div className="equity" title={f.equity}>{number(f.equity, 2, 2)}<small>{m ? '按收盘价估值' : '总权益'}</small></div>
      <dl>{rows.map(([label, value, unit]) => <div key={label}>
        <dt>{label}</dt><dd title={value ?? undefined}>{label === '持仓成本' ? (+value > 0 ? price(value) : '—') : number(value, 2, 8)} <small>{unit}</small></dd>
      </div>)}</dl>
      {m && <p className="baseline">仅计策略账本。可用量取策略和账户限制中的较小值。</p>}
    </section>
    <section>
      <h2>深跌专款 <span className={f.released ? 'warning' : ''}>{f.released ? '已释放' : f.gap === null ? '待核实' : '保留中'}</span></h2>
      <dl>
        <div><dt>专款目标</dt><dd>{number(f.reserve, 2)} <small>USDC</small></dd></div>
        <div><dt>已预留</dt><dd>{number(f.reserved, 2)} <small>USDC</small></dd></div>
        <div className={gap ? 'warning' : ''}><dt>资金缺口</dt><dd>{number(f.gap, 2)} <small>USDC</small></dd></div>
      </dl>
    </section>
    <section>
      <h2>相对静置 <small>同起点</small></h2>
      <dl>{([
        ['持币净变化', change, 'HYPE'], ['超额收益', f.excessUsdc, 'USDC'], ['超额折币', f.excessHype, 'HYPE'],
      ] as const).map(([label, value, unit]) => <div key={label}>
        <dt>{label}</dt><dd className={+value > 0 ? 'buy' : +value < 0 ? 'sell' : ''}>{number(value, 2, 8, true)} <small>{unit}</small></dd>
      </div>)}</dl>
      <p className="baseline">起始 {number(f.initialHype)} HYPE + {number(f.initialCash)} USDC</p>
    </section>
  </aside>
}

function Terminal() {
  const { current: data, latest, history, connection, failure, looking, notice, select, follow, dismiss, retry } = useTerminal()
  const online = connection === '推送已连接'
  const s = data?.signal
  const last = data?.candles.at(-1)
  const change = last && s && last.T + 1 === s.closeMs ? (+last.c / +last.o - 1) * 100 : undefined
  const warn = !online || !!failure
  return <main className={embedded ? 'embed' : ''}>
    <header>
      <h1>HYPE 网格</h1>
      {data && <><span className={`mode ${data.mode}`}>{modes[data.mode]}{data.monitor && ' · 只读'}</span>{!data.monitor && <span>只读</span>}</>}
      <div className={`connection ${online && !failure ? 'accent' : 'warning'}`} role="status">
        <i aria-hidden="true" />{connection}
      </div>
      {data && (history || looking ? <button className="follow" onClick={follow}>回到最新</button> :
        <span className="sync">{warn ? '最近快照' : '跟随最新'}</span>)}
    </header>
    {(failure || (warn && connection !== '连接中')) && <div role="alert" className="banner">
      <span>{failure || '连接中断'}{data && '，当前保留上次快照'}</span><button onClick={retry}>重新连接</button>
    </div>}
    {data && s ? <>
      <div className={`market ${history ? 'past' : ''}`}>
        <div className="instrument"><strong>HYPE/USDC</strong><small>现货 · {data.market}</small></div>
        <div className="quote"><strong className={change == null ? '' : change >= 0 ? 'buy' : 'sell'}>{price(s.close)}</strong>
          {change != null && <small className={change >= 0 ? 'buy' : 'sell'}>{`${BAR_MINUTES}m `}{number(change, 2, 2, true)}%</small>}
        </div>
        <div><small>{s.established ? '网格中心' : '候选中心'}</small><b>{price(s.center)}</b></div>
        <div><small>{s.established ? '网格步距' : '候选步距'}</small><b>{number(s.step * 100, 2, 2)}%</b></div>
        {data.crash && <div className="danger"><small>交易限制</small><b>熔断 · 禁买</b></div>}
        <div className="indicator"><small>ATR / ER</small><b>{number(s.atrPct, 2, 2)}% / {number(s.er, 2, 2)}</b></div>
        <div className="relative"><small>相对静置 · HYPE</small><b className={+data.funds.excessHype < 0 ? 'sell' : 'buy'}>{number(data.funds.excessHype, 4, 4, true)}</b></div>
        <div className="stamp"><small>{history ? `历史回看 #${data.seq}` : data.monitor ? '快照时间' : '决策收盘'} · UTC</small><b>{data.monitor ? utcSeconds(data.monitor.observedAt) : utc(s.closeMs)}</b></div>
      </div>
      {(looking || notice || history) && <div className="banner" role="status">
        <span>{looking ? '正在读取历史决策…' : notice || `历史快照 #${data.seq} · 最新 #${latest?.seq}，回看期间画面已固定`}</span>
        {notice && !looking && <button onClick={dismiss}>关闭</button>}
      </div>}
      <div className="workspace">
        <Chart data={data} onPick={time => select({ time })} />
        <Position data={data} />
        <Ledger data={data} select={select} pinned={history} />
      </div>
      <footer><span>H 模型 · {BAR_MINUTES} 分钟收盘</span><span>{utc(s.closeMs)} UTC · #{data.seq}</span></footer>
    </> : <div className="waiting" role="status">{failure ? '暂时无法获取策略快照' : '正在读取策略快照…'}</div>}
  </main>
}

createRoot(document.getElementById('root')!).render(<Terminal />)
