"""Record the offline terminal. Requires Python Playwright, Chromium, ffmpeg and ffprobe."""
import argparse
import base64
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
OUTPUT = ROOT / 'docs/screens/walkthrough.mp4'
SIZE = {'width': 1440, 'height': 900}
FPS = 30


def walkthrough(page):
    wait = page.wait_for_timeout
    chart = page.locator('.canvas')
    seq = page.locator('.ledger-seq')
    banner = page.locator('.banner')
    box = chart.bounding_box()

    def number():
        return int(seq.inner_text().split('#')[-1])

    def tab(name):
        page.get_by_role('tab', name=re.compile(name)).click()

    def point(x, y, steps=1):
        page.mouse.move(box['x'] + x * box['width'], box['y'] + y * box['height'], steps=steps)

    wait(1650)
    point(.45, .27)
    wait(550)
    point(.60, .36, 65)
    point(.69, .46, 42)
    page.get_by_text(re.compile('光标 ')).wait_for()
    wait(850)
    page.mouse.wheel(0, -240)
    wait(700)
    initial = number()
    page.mouse.down()
    page.mouse.up()
    banner.filter(has_text='历史快照').wait_for()
    pinned = number()
    assert pinned < initial
    wait(850)
    tab('决策')
    wait(1750)
    row = page.locator('.decisions tbody tr').nth(2)
    target = int(row.locator('td').last.inner_text()[1:])
    row.hover()
    wait(500)
    row.click()
    banner.filter(has_text=f'历史快照 #{target} ·').wait_for()
    before = banner.inner_text()
    wait(3100)
    assert number() == target < pinned and banner.inner_text() != before
    print(f'#{initial} -> #{pinned} -> {before} -> {banner.inner_text()}')
    page.locator('.follow').click()
    page.get_by_text('跟随最新').wait_for()
    assert number() > initial
    print('following', number())
    wait(1650)
    tab('挂单')
    wait(900)
    order = page.locator('.open-orders tr:has(td.sell) .id-reveal').first
    order.click()
    detail = page.locator('.id-detail').filter(has_text='订单编号 0x')
    detail.wait_for()
    assert all(label in detail.inner_text() for label in ('FIFO 分配', '最低卖价', '单位成本'))
    detail.evaluate("el => el.scrollIntoView({block: 'center'})")
    wait(2350)
    if order.get_attribute('aria-expanded') == 'true':
        order.click()
        wait(500)
    tab('成交')
    page.locator('[role=tabpanel] tbody tr').first.wait_for()
    wait(2500)
    tab('挂单')
    wait(1400)


def record(browser, base):
    context = browser.new_context(viewport=SIZE, locale='zh-CN', timezone_id='UTC', service_workers='block')
    context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base) and
                  route.request.method == 'GET' else route.abort())
    page = context.new_page()
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.set_default_timeout(5000)
    response = page.goto(base)
    if not response.ok or 'text/html' not in response.headers.get('content-type', ''):
        raise RuntimeError('Expected an embedded terminal. Use a binary built with --features ui.')
    page.get_by_text('离线模拟').wait_for()
    page.get_by_text('推送已连接').wait_for()
    page.locator('.canvas canvas').first.wait_for()
    page.evaluate('document.fonts.ready')
    page.wait_for_timeout(550)  # The event stream stays open throughout the recording.
    assert page.locator('.canvas canvas').count() >= 2
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')

    # Chromium supplies lossless frames on change. Hold each until the next real update.
    session = context.new_cdp_session(page)
    frames = []

    def capture(event):
        frames.append((time.monotonic(), base64.b64decode(event['data'])))
        session.send('Page.screencastFrameAck', {'sessionId': event['sessionId']})

    session.on('Page.screencastFrame', capture)
    session.send('Page.startScreencast', {'format': 'png'})
    walkthrough(page)
    end = time.monotonic()
    session.send('Page.stopScreencast')
    assert not errors and not page.get_by_role('alert').count(), errors
    context.close()
    return frames, end


def encode(frames, end, path):
    start = frames[0][0]
    assert 15 <= end - start <= 30 and len(frames) > 30
    print(f'{len(frames)} browser frames, {end-start:.2f}s')
    samples = []
    for (_, image), (until, _) in zip(frames, frames[1:] + [(end, None)]):
        samples.extend([image] * (round((until - start) * FPS) - len(samples)))
    subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-f', 'image2pipe', '-framerate', str(FPS),
                    '-threads', '2', '-c:v', 'png', '-i', 'pipe:0', '-an', '-c:v', 'libx264', '-threads', '3',
                    '-preset', 'veryfast', '-crf', '13', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', path],
                   input=b''.join(samples), timeout=60, check=True)
    info = subprocess.check_output(['ffprobe', '-v', 'error', '-threads', '2', '-count_frames', '-show_entries',
                                    'stream=codec_type,width,height,duration,nb_read_frames', '-of', 'json', path],
                                   timeout=20)
    stream, = json.loads(info)['streams']
    print(stream)
    assert stream['codec_type'] == 'video' and int(stream['nb_read_frames']) == len(samples)
    assert 15 <= float(stream['duration']) <= 30 and all(stream[k] == v for k, v in SIZE.items())
    path.replace(OUTPUT)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--release', action='store_true', help='use the release binary instead of debug')
    args = parser.parse_args()
    if not __debug__:
        parser.error('Python assertions must be enabled')
    exe = ROOT / 'target' / ('release' if args.release else 'debug') / ('hype-grid.exe' if sys.platform == 'win32' else 'hype-grid')
    with tempfile.TemporaryDirectory(dir=ROOT / 'target', prefix='record-') as tmp:
        os.environ.update(TMP=tmp, TEMP=tmp, TMPDIR=tmp)
        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True, timeout=10000, args=[
                '--mute-audio', '--disable-background-networking', '--no-proxy-server',
                '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
            ])
            cmd = [exe, 'demo', '--port', '0', '--data', tmp, '--interval-ms', '2400']
            log = Path(tmp) / 'demo.log'
            try:
                with log.open('wb') as stdout, subprocess.Popen(cmd, cwd=tmp, stdout=stdout) as proc:
                    try:
                        for _ in range(100):
                            match = re.search(r'simulation \| (http://127\.0\.0\.1:\d+/)', log.read_text('utf-8'))
                            if match:
                                break
                            if proc.poll() is not None:
                                raise RuntimeError('Demo exited before startup')
                            time.sleep(.1)
                        else:
                            raise TimeoutError('No loopback demo URL after 10s')
                        print(exe, match[1], 'Chromium', browser.version)
                        frames, end = record(browser, match[1])
                    finally:
                        proc.terminate()
                        proc.wait(5)
            finally:
                browser.close()
        encode(frames, end, Path(tmp) / OUTPUT.name)


if __name__ == '__main__':
    main()
