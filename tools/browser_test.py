"""Bounded, isolated Chromium test of the compiled app (no wallet or public network)."""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]


def candle_span(page):
    """Measure candle columns in the main pane, excluding the price and time axes."""
    return page.locator('.canvas').evaluate("""plot => {
      const style = getComputedStyle(plot)
      const colors = ['--buy', '--sell'].map(key =>
        style.getPropertyValue(key).match(/[0-9a-f]{2}/gi).map(v => parseInt(v, 16)))
      const canvas = [...plot.querySelectorAll('canvas')].find(c =>
        c.clientWidth > plot.clientWidth / 2 && c.clientHeight > plot.clientHeight / 2)
      const {width, height} = canvas
      const pixels = canvas.getContext('2d').getImageData(0, 0, width, height).data
      const columns = []
      for (let x = 0; x < width; x++) {
        let run = 0
        for (let i = x * 4; i < pixels.length; i += width * 4) {
          const hit = pixels[i+3] === 255 && colors.some(c => c.every((v, j) => pixels[i+j] === v))
          run = hit ? run + 1 : 0
          // Ignore the horizontal last-price line.
          if (run >= 3) { columns.push(x); break }
        }
      }
      const bars = columns.filter((x, i) => !i || x > columns[i-1] + 1).length
      return {width, right: columns.at(-1) ?? -1, bars}
    }""")


def check_zoom(page, box, settle):
    # Overlays can obscure wicks or add lines and markers in the candle colors.
    layers = [page.locator('.tools .' + name) for name in ('plan', 'orders', 'cost', 'events')]
    for layer in layers:
        layer.click()
    reset = page.get_by_role('button', name='复位')
    reset.click()
    x, y = box['x'] + box['width'] * .5, box['y'] + box['height'] * .5
    page.mouse.move(x, y)
    settle()
    initial = candle_span(page)

    def wheel(delta, count):
        for _ in range(count):
            page.mouse.wheel(0, delta)
        settle()
        return candle_span(page)

    def pan(fraction):
        page.mouse.move(x, y)
        page.mouse.down()
        page.mouse.move(x + box['width'] * fraction, y, steps=5)
        page.mouse.up()
        page.mouse.move(x, y)
        settle()

    # Each wheel event changes spacing by at most 10%, even for large deltas.
    for step, total in ((5, 5), (25, 30)):
        fitted = wheel(1200, step)
        print('zoom out', total, fitted)
        assert fitted['right'] >= .70 * fitted['width'], fitted
    assert fitted['bars'] > initial['bars'], (initial, fitted)
    zoomed = wheel(-600, 3)
    assert 0 < zoomed['bars'] < fitted['bars'], (fitted, zoomed)
    detail = wheel(-600, 10)
    assert 20 <= detail['bars'] <= 60, detail
    readout = page.locator('.readout span').first
    before = readout.inner_text()
    pan(.2)
    assert readout.inner_text() != before
    reset.click()
    settle()
    restored = candle_span(page)
    assert restored == initial, (initial, restored)
    pan(-.35)
    clamped = candle_span(page)
    assert clamped == restored, (restored, clamped)
    print('zoom in, pan, reset, right edge', zoomed, detail, restored, clamped)
    for layer in layers:
        layer.click()


def check_timeframes(page, settle):
    """Local and pinned views switch the existing canvas without requesting a decision."""
    buttons = page.locator('.intervals button')
    assert buttons.all_text_contents() == ['1m', '30m', '1h', '1d']
    assert buttons.first.is_disabled() and buttons.first.get_attribute('title') == '离线模拟或历史回看不支持 1m'
    assert buttons.nth(1).get_attribute('aria-pressed') == 'true'
    canvas = page.locator('.canvas canvas').first.element_handle()
    reads = []

    def track(request):
        if '/v1/candles' in request.url or '/v1/snapshot?' in request.url:
            reads.append(request.url)

    page.on('request', track)
    counts = {}
    for interval in ['1h', '1d', '30m']:
        page.get_by_role('button', name=interval, exact=True).click()
        settle()
        assert page.locator('.intervals [aria-pressed=true]').inner_text() == interval
        assert page.locator('.tools .events').is_disabled() == (interval != '30m')
        assert page.locator('.readout b').count() == 5
        assert canvas.evaluate('c => c.isConnected && c.width > 0 && c.height > 0')
        assert page.evaluate("""() => document.documentElement.scrollWidth <= innerWidth &&
          [...document.querySelectorAll('.tools,.layers,.performance,.excess,.readout,.plot')]
            .every(el => el.scrollWidth <= el.clientWidth)""")
        counts[interval] = candle_span(page)['bars']
        if interval != '30m':
            assert '合成' in page.locator('.credit span').text_content()
            box = page.locator('.canvas').bounding_box()
            page.mouse.click(box['x'] + box['width'] * .35, box['y'] + box['height'] * .45)
            settle()
    page.remove_listener('request', track)
    assert not reads, reads
    assert 0 < counts['1d'] < min(counts['30m'], counts['1h']), counts
    print('local timeframes', page.viewport_size['width'], counts)


def monitor_controls(page, base):
    """Exercise the live-only UI with simulation snapshots, never a live endpoint."""
    from urllib.parse import parse_qs, urlsplit
    page.set_default_timeout(7000)
    errors, clicks = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.route('**/*', lambda r: r.continue_() if r.request.url.startswith(base) else r.abort())

    def fixture(route):
        query = parse_qs(urlsplit(route.request.url).query)
        seq = int(query['seq'][0]) if 'seq' in query else None
        if 'close' in query:
            close = int(query['close'][0])
            history = page.request.get(base + f'v1/history?before={seq+1}&limit=200').json()
            matched = next((r for r in history if r['time'] == close), None)
            if not matched:
                return route.fulfill(status=404)
            clicks.append((seq, matched['seq']))
            seq = matched['seq']
        response = page.request.get(base + 'v1/snapshot' + (f'?seq={seq}' if seq else ''))
        if not response.ok:
            return route.fulfill(status=response.status)
        snap = response.json()
        created = snap['signal']['closeMs'] + 1
        snap.update(mode='live', timeline=snap['timeline'][-5:], monitor=dict(
            observedAt=created, verified=False, lastSync=None,
            intent='paused', pending=0, withdrawals=0, alarm=None, window=5))
        snap['funds'].update(freeCash=None, freeHype=None, lockedHype=None, reserved=None, gap=None)
        snap['orders'] = [dict(id='forming', side='buy', price='50', qty='0.24',
                               status='挂单中', onBook=True, created=created)]
        for key in ['initialEquity', 'pnlUsdc', 'pnlPct']:
            snap['funds'].pop(key, None)
        route.fulfill(json=snap)

    intervals = []

    def candles(route):
        interval = parse_qs(urlsplit(route.request.url).query)['interval'][0]
        assert route.request.method == 'GET'
        intervals.append(interval)
        if len(intervals) > 1:
            return route.fulfill(status=503)
        rows = page.request.get(base + 'v1/snapshot').json()['candles']
        start = rows[-1]['T'] + 1 - len(rows) * 60_000
        route.fulfill(json=[dict(bar, i='1m', t=start + i * 60_000, T=start + (i+1) * 60_000 - 1)
                            for i, bar in enumerate(rows)])

    page.route(base+'v1/candles*', candles)
    page.route(base+'v1/snapshot*', fixture)
    page.goto(base)
    page.get_by_text('正在核对交易所账户，可用余额将在本轮对账后刷新').wait_for()
    # Unknown cash and inventory stay explicit. Reserved funds and unknown gaps have no row.
    assert page.locator('.funds dd').all_text_contents().count('待核账') == 3
    assert not any(label in page.locator('.funds').inner_text() for label in ['已预留', '资金缺口'])
    assert page.locator('.pnl .pill').inner_text() == '—'
    minute = page.get_by_role('button', name='1m', exact=True)
    minute.click()
    page.locator('.readout span').first.filter(has_text='开盘').wait_for()
    box = page.locator('.canvas').bounding_box()
    page.mouse.click(box['x']+box['width']*.5, box['y']+box['height']*.45)
    for interval in ['1h', '1d']:
        page.get_by_role('button', name=interval, exact=True).click()
        page.locator('.credit span').filter(has_text='合成').wait_for()
        assert page.locator('.readout b').count() == 5
    minute.click()
    page.get_by_text('1m 暂不可用').wait_for()
    assert intervals == ['1m', '1h', '1d', '1m'] and not clicks
    page.get_by_role('button', name='30m', exact=True).click()
    # Probe the same row across the plot, clear of the right-hand label on narrow charts.
    page.wait_for_function("""() => {
      const plot = document.querySelector('.canvas')
      const buy = getComputedStyle(plot).getPropertyValue('--buy').match(/[0-9a-f]{2}/gi).map(v => parseInt(v, 16))
      return [...plot.querySelectorAll('canvas')].some(c => {
        if (c.width < plot.clientWidth / 2 || !c.height) return false
        const ctx = c.getContext('2d')
        const columns = [0.05, 0.2, 0.4, 0.6, 0.8].map(x => ctx.getImageData(c.width*x, 0, 1, c.height).data)
        for (let i = 0; i < c.height*4; i += 4) {
          if (columns.every(col => buy.every((v, j) => col[i+j] === v))) return true
        }
        return false
      })
    }""")
    page.get_by_role('tab', name='状态历史').click()
    page.locator('.more').click()
    page.get_by_text(re.compile('返回当前快照列表')).wait_for()
    def ids():
        return [int(t[1:]) for t in page.locator('.decisions tbody td:last-child').all_text_contents()]
    older = ids()
    assert older == list(range(older[0], 0, -1))
    page.locator('.jump input').fill('40')
    page.wait_for_function('n=>Number(document.querySelector(".ledger-seq").textContent.split("#")[1])>n', arg=older[0]+5)
    assert ids() == older and page.locator('.jump input').input_value() == '40'
    page.locator('.jump button').click()
    page.get_by_text(re.compile('历史快照 #40 ·')).wait_for()
    assert minute.is_disabled()
    assert ids() == [40,39,38,37,36]
    page.locator('.jump input').fill('999999')
    page.locator('.jump button').click()
    page.get_by_text(re.compile('没有可回看的快照')).wait_for()
    assert ids()[0] == 40
    page.get_by_role('button',name='关闭',exact=True).click()
    box = page.locator('.canvas').bounding_box()
    page.mouse.click(box['x']+box['width']*.75, box['y']+box['height']*.45)
    page.wait_for_function('()=>Number(document.querySelector(".ledger-seq").textContent.split("#")[1])<40')
    assert clicks == [(40, ids()[0])] and not errors, (clicks, errors)
    print('synthetic monitor UI: stable history page, jump, missing record, bounded close', clicks)


def exercise(page, base, output, proc):
    errors = []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base) else route.abort())
    page.set_default_timeout(6000)
    req = page.request
    assert req.post(base + 'v1/snapshot').status == 405
    assert req.get(base + 'v1/snapshot', headers={'Origin': 'https://example.invalid'}).status == 403
    assert req.get(base + 'v1/history?limit=201').status == 400
    assert req.get(base + 'v1/candles?interval=5m').status == 400
    assert req.get(base + 'v1/candles?interval=1m').status == 404
    assert req.post(base + 'v1/candles?interval=1m').status == 405
    assert req.get(base + 'v1/snapshot?seq=100000000').status == 404
    old = req.get(base + 'v1/snapshot?seq=10').json()
    assert old['seq'] == 10 and len(old['timeline']) == 10
    assert all(b['T'] < old['signal']['closeMs'] for b in old['candles'])
    assert all(f['time'] <= old['signal']['closeMs'] for f in old['fills'])
    assert [v['seq'] for v in req.get(base+'v1/history?limit=3&before=11').json()] == [8,9,10]
    start = time.perf_counter()
    page.goto(base)
    page.locator('.canvas canvas').first.wait_for()
    page.get_by_text('推送已连接').wait_for()
    page.evaluate('document.fonts.ready')
    settle = lambda: page.evaluate('new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r(true))))')
    settle()
    print('first_chart_ms', round(1000*(time.perf_counter()-start)), 'canvases', page.locator('.canvas canvas').count())
    assert page.locator('.canvas svg').count() == 0
    assert page.locator('.canvas canvas').count() >= 2
    assert page.evaluate('''() => {
      const root = getComputedStyle(document.documentElement)
      const swatch = document.createElement('span')
      document.body.append(swatch)
      try {
        const colors = ['buy', 'sell'].map(name => {
          swatch.className = name
          return getComputedStyle(swatch).color
        })
        if (colors[0] === colors[1] || !root.getPropertyValue('--buy') || !root.getPropertyValue('--sell')) return false
        const missing = new Set(colors)
        for (const canvas of document.querySelectorAll('.canvas canvas')) {
          const pixels = canvas.getContext('2d').getImageData(0, 0, canvas.width, canvas.height).data
          for (let i = 0; i < pixels.length && missing.size; i += 4) {
            if (pixels[i+3] === 255) missing.delete(`rgb(${pixels[i]}, ${pixels[i+1]}, ${pixels[i+2]})`)
          }
          if (!missing.size) return true
        }
        return false
      } finally { swatch.remove() }
    }'''), 'semantic colors did not reach the terminal'
    def capture(name, full=False):
        settle()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if name in ('terminal', 'embed'):
            rows = page.locator('.ladder tbody tr')
            assert rows.count() == 4 and rows.last.evaluate('row => row.getBoundingClientRect().bottom <= innerHeight')
        credit = page.locator('.credit a')
        assert credit.is_visible() and credit.get_attribute('href') == 'https://www.tradingview.com/'
        page.screenshot(path=output / (name+'.png'), full_page=full)
    def seq():
        return int(page.locator('.ledger-seq').inner_text().split('#')[-1])
    capture('terminal')
    assert page.locator('.layers button').all_text_contents() == ['当前挂单', '网格区间', '持仓均价', '成交标记']
    assert 'USDC (' in page.locator('.pnl .pill').inner_text() and '跑赢死拿' in page.locator('.excess').inner_text()
    assert '资金缺口' not in page.locator('.funds').inner_text()
    initial = seq()
    box=page.locator('.canvas').bounding_box()
    x,y = box['x']+box['width']*.70,box['y']+box['height']*.45
    old_readout=page.locator('.readout').inner_text()
    page.mouse.move(x,y)
    settle()
    assert page.locator('.readout').inner_text()!=old_readout
    page.mouse.wheel(0,-250)
    settle()
    capture('crosshair')
    check_zoom(page, box, settle)
    start=time.perf_counter()
    page.mouse.click(x,y)
    page.locator('.follow').wait_for()
    page.get_by_text(re.compile('历史快照 #')).wait_for()
    print('history_click_ms',round(1000*(time.perf_counter()-start)), 'pinned',seq())
    pinned=seq()
    assert pinned < initial
    capture('history')
    check_timeframes(page, settle)
    page.wait_for_function('n=>Number(document.querySelector(".banner").textContent.match(/最新 #(\\d+)/)[1])>n',arg=initial,timeout=9000)
    assert seq()==pinned
    page.locator('.follow').click()
    page.wait_for_function('n=>Number(document.querySelector(".ledger-seq").textContent.split("#")[1])>n',arg=initial)
    for css in ['plan','orders','cost','events']:
        button=page.locator('.tools .'+css)
        button.click()
        assert button.get_attribute('aria-pressed')=='false'
        button.click()
        assert button.get_attribute('aria-pressed')=='true'
    page.get_by_role('button',name='复位').click()
    page.get_by_role('tab',name=re.compile('成交')).click()
    row=page.locator('[role=tabpanel] tbody tr').first
    row.wait_for()
    capture('fills')
    row.click()
    page.locator('.market.past').wait_for()
    assert seq() <= int(req.get(base+'v1/snapshot').json()['seq'])
    page.get_by_role('tab',name='决策').click()
    page.locator('.decisions tbody tr').nth(1).click()
    page.get_by_text(re.compile('历史快照 #')).wait_for()
    page.locator('.follow').click()
    port = base.split(':')[-1].rstrip('/')
    subprocess.run([sys.executable, '-B', ROOT/'examples/workbench/client.py', port], check=True, timeout=10)
    with subprocess.Popen([sys.executable, '-B', ROOT/'examples/workbench/embed.py', port],
                          stdout=subprocess.PIPE, encoding='utf-8') as host:
        try:
            origin = re.search(r'http://127\.0\.0\.1:\d+/', host.stdout.readline())[0]
            page.route(origin, lambda route: route.continue_())
            page.goto(origin)
            frame = page.frame_locator('iframe')
            frame.locator('main.embed .canvas canvas').first.wait_for()
            frame.get_by_text('推送已连接').wait_for()
            assert frame.locator('.canvas svg').count() == 0
            assert host.wait(5) == 0
        finally:
            if host.poll() is None:
                host.terminate()
    page.goto(base+'embed')
    page.locator('main.embed .canvas canvas').first.wait_for()
    page.set_viewport_size({'width':720,'height':900})
    check_timeframes(page, settle)
    capture('embed',True)
    page.set_viewport_size({'width':390,'height':844})
    check_timeframes(page, settle)
    capture('narrow',True)
    page.locator('.open-orders tr:has(td.sell) .id-reveal').first.click()
    page.locator('.id-detail').wait_for()
    detail = page.locator('.id-detail').inner_text()
    assert '订单编号 0x' in detail
    assert 'FIFO 分配' in detail and '最低卖价' in detail and '单位成本' in detail
    capture('allocation', True)
    page.locator('.open-orders tr:has(td.sell) .id-reveal').first.click()
    controls = page.context.new_page()
    try:
        monitor_controls(controls, base)
    finally:
        controls.close()
    assert not errors, errors
    proc.terminate()
    proc.wait(5)
    page.locator('[role=alert]').wait_for()
    assert page.locator('.quote strong').is_visible()
    page.locator('[role=alert]').scroll_into_view_if_needed()
    capture('offline')
    print('passed: read-only, history, SSE, zoom, crosshair, layer toggles, fill selection, embed, disconnect')


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--release',action='store_true')
    parser.add_argument('--shots', action='store_true', help='save the inspected product states under docs/screens')
    args=parser.parse_args()
    if not __debug__:
        parser.error('Python assertions must be enabled')
    exe=ROOT/'target'/('release' if args.release else 'debug')/('hype-grid.exe' if sys.platform=='win32' else 'hype-grid')
    output=ROOT/('docs/screens' if args.shots else 'target/browser')
    output.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT/'target') as tmp, sync_playwright() as p:
        browser=p.chromium.launch(headless=True, executable_path=os.getenv('HYPE_GRID_TEST_CHROMIUM'), args=['--mute-audio','--disable-background-networking'])
        print('Chromium',browser.version)
        context=browser.new_context(viewport={'width':1440,'height':900},locale='zh-CN',timezone_id='UTC',service_workers='block')
        page=context.new_page()
        cmd=[str(exe),'demo','--port','0','--data',tmp,'--interval-ms','3000']
        proc=subprocess.Popen(cmd,stdout=subprocess.PIPE,encoding='utf-8')
        try:
            line=proc.stdout.readline().strip()
            print(line)
            base=re.search(r'http://127\.0\.0\.1:\d+/',line)[0]
            conflict=subprocess.run(cmd+['--once'],capture_output=True,timeout=5)
            assert conflict.returncode and b'Locked' in conflict.stderr
            exercise(page,base,output,proc)
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(5)
            browser.close()

if __name__=='__main__':
    main()
