"""Windows/CPython offline benchmark. Build with --features ui first. --raw keeps all samples on stdout."""
import argparse
import ctypes as c
import hashlib
import json
import math
import os
import platform
import re
import sqlite3
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import datetime
from http.client import HTTPConnection
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / 'target/release/hype-grid.exe'
BENCH = APP.parent / 'examples/bench.exe'
CLOCK = time.perf_counter


class Memory(c.Structure):  # PROCESS_MEMORY_COUNTERS_EX
    _fields_ = [('cb', c.c_uint32), ('faults', c.c_uint32)] + [
        (k, c.c_size_t) for k in ('peak', 'rss', 'peak_paged', 'paged', 'peak_nonpaged',
                                 'nonpaged', 'pagefile', 'peak_pagefile', 'private')]


def sample(proc):
    if proc.poll() is not None:
        raise RuntimeError(f'demo exited with {proc.returncode}')
    handle = c.c_void_p(int(proc._handle))
    mem = Memory(c.sizeof(Memory))
    ticks = [c.c_uint64() for _ in range(4)]
    kernel = c.windll.kernel32
    if not kernel.K32GetProcessMemoryInfo(handle, c.byref(mem), mem.cb):
        raise c.WinError()
    if not kernel.GetProcessTimes(handle, *(c.byref(t) for t in ticks)):
        raise c.WinError()
    return [CLOCK(), ticks[2].value + ticks[3].value, mem.rss, mem.private, mem.peak]


def get(conn, route, slow=False):
    conn.request('GET', route)
    with conn.getresponse() as response:
        if response.status != 200:
            raise RuntimeError(f'{route}: HTTP {response.status}')
        if not slow:
            return response.read()
        data = bytearray()
        while chunk := response.read(4096):
            data.extend(chunk)
            time.sleep(0.08)
        return data


def client(port, until, slow, start):
    rows = []
    with closing(HTTPConnection('127.0.0.1', port, timeout=8)) as feed, \
            closing(HTTPConnection('127.0.0.1', port, timeout=8)) as conn:
        feed.request('GET', '/v1/events')
        with feed.getresponse() as events:
            assert events.status == 200
            for line in events:
                if not line.startswith(b'data:'):
                    continue
                notified = json.loads(line[5:])['seq']
                if rows and notified <= rows[-1][0]:
                    continue
                t = CLOCK()
                payload = get(conn, '/v1/snapshot', slow)
                end = CLOCK()
                snap = json.loads(payload)
                assert snap['seq'] >= notified and snap['mode'] == 'simulation'
                assert snap['timeline'][-1]['seq'] == snap['seq']
                rows.append([snap['seq'], round((end-start)*1000, 3), len(payload), round((end-t)*1000, 3)])
                if snap['seq'] >= until:
                    return rows
    raise RuntimeError('event stream ended early')


def run_app(work, env, name, interval, steps, raw):
    data = work / name
    cmd = [APP, 'demo', '--port', '0', '--data', data, '--interval-ms', str(interval)]
    started = CLOCK()
    with subprocess.Popen(cmd, cwd=work, env=env, stdout=subprocess.PIPE,
                          creationflags=subprocess.CREATE_NO_WINDOW) as proc:
        timer = threading.Timer(48, proc.kill)
        timer.start()
        try:
            line = proc.stdout.readline()
            match = re.search(rb'simulation \| http://127\.0\.0\.1:(\d+)/ \| seq=48 \| ready_ms=([\d.]+)', line)
            if not match:
                raise RuntimeError(f'unexpected demo startup: {line!r}')
            port = int(match[1])
            with closing(HTTPConnection('127.0.0.1', port, timeout=4)) as conn:
                first = json.loads(get(conn, '/v1/snapshot'))
                cold = (CLOCK() - started) * 1000
                assert first['seq'] == 48 and first['mode'] == 'simulation'
                out = dict(cold_ms=round(cold, 3), ready_ms=float(match[2]))
                if name == 'cold1':
                    for url in ('/index.html', '/assets/app.js', '/assets/app.css'):
                        assert get(conn, '/' if url == '/index.html' else url) == (ROOT / 'web/dist' / url[1:]).read_bytes()
                if name.startswith('cold'):
                    return out
            samples = [sample(proc)]
            begin = samples[0][0]
            with ThreadPoolExecutor(max_workers=2) as pool:
                clients = [pool.submit(client, port, 48 + steps, slow, begin)
                           for slow in (False, name == 'fast')] if steps else []
                while (any(not f.done() for f in clients) if clients else CLOCK() - begin < 12):
                    time.sleep(0.1)
                    samples.append(sample(proc))
                results = [f.result() for f in clients]
            elapsed = samples[-1][0] - begin
            cpu_ms = (samples[-1][1] - samples[0][1]) / 10000
            out.update(interval_ms=interval, elapsed_s=round(elapsed, 4), cpu_ms=cpu_ms,
                       cpu_pct_one_core=round(cpu_ms / (elapsed * 10), 5), samples=len(samples),
                       rss_bytes=[samples[0][2], samples[-1][2], max(s[2] for s in samples)],
                       private_peak_sampled=max(s[3] for s in samples), peak_working_set=samples[-1][4],
                       readers=[dict(count=len(r), first=r[0][0], last=r[-1][0], bytes=sum(x[2] for x in r),
                                     max_get_ms=max(x[3] for x in r), last_ms=r[-1][1]) for r in results])
            if raw:
                out.update(reads=results, counters=samples)
        finally:
            timer.cancel()
            proc.kill()
            proc.wait(timeout=4)
    path, = data.glob('*.sqlite')
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
        assert db.execute('PRAGMA integrity_check').fetchone() == ('ok',)
        head, = db.execute('SELECT seq FROM head').fetchone()
        assert head >= 48 + steps and (steps or head == 48)
        prefix = hashlib.sha256()
        count = 0
        for seq, frame in db.execute('SELECT seq,snapshot FROM snapshots ORDER BY seq'):
            count += 1
            assert seq == count == json.loads(frame)['summary']['seq']
            if seq <= 54:
                prefix.update(frame)
        assert count == head
        out.update(head=head, prefix_sha256=prefix.hexdigest())
    return out


def stats(ns):
    ordered = sorted(ns)
    return [len(ns), *(ordered[math.ceil(len(ns)*p/100)-1] for p in (50, 95, 99, 100))]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--raw', action='store_true')
    raw = parser.parse_args().raw
    if not __debug__ or os.name != 'nt':
        parser.error('use Windows CPython with assertions enabled')
    before = APP.stat()
    out = dict(start=datetime.now().astimezone().isoformat(), os=platform.platform(),
               python=platform.python_version(), cpus=os.cpu_count(), bytes=before.st_size)
    with tempfile.TemporaryDirectory(prefix='bench-', dir=ROOT / 'target') as tmp:
        work = Path(tmp)
        env = dict(SystemRoot=os.environ['SystemRoot'], TEMP=tmp, TMP=tmp)
        for name, interval, steps in [('cold1', 3600000, 0), ('cold2', 3600000, 0),
                                      ('idle', 3600000, 0), ('normal', 5000, 6), ('fast', 500, 60)]:
            out[name] = run_app(work, env, name, interval, steps, raw)
        assert out['normal']['prefix_sha256'] == out['fast']['prefix_sha256']
        bench = json.loads(subprocess.check_output([BENCH], cwd=work, env=env, timeout=30))
        risk = bench['protection']
        timing = dict(push=stats(bench['push_ns']), advance=stats(bench['advance_ns']))
        timing.update({key: stats(values) for key, values in zip(risk['fields'], zip(*risk['ns']), strict=True)})
        out.update(ns_count_p50_p95_p99_max=timing, seed_close=risk['seed_close'], last_bytes=risk['last_bytes'])
        if raw:
            out['components'] = bench
    assert not work.exists() and APP.stat().st_mtime_ns == before.st_mtime_ns
    out['sha256'] = hashlib.sha256(APP.read_bytes()).hexdigest()
    print(json.dumps(out, indent=None if raw else 2))


if __name__ == '__main__':
    main()
