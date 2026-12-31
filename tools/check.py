"""Local quality gate. Uses locked caches, no account or exchange requests."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from decimal import Decimal
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import threading
import time

import modules

ROOT = Path(__file__).resolve().parents[1]
EXE = 'hype-grid.exe' if sys.platform == 'win32' else 'hype-grid'
_TIMING_LOCK = threading.Lock()
_TIMINGS = []


def record(label, started):
    elapsed = time.perf_counter() - started
    with _TIMING_LOCK:
        _TIMINGS.append((label, elapsed))


def cargo_jobs(jobs):
    return ['-j', str(jobs)] if jobs else []


def run(*args, capture=False):
    started = time.perf_counter()
    label = ' '.join(str(a) for a in args)
    if not capture:
        print('+', label, flush=True)
    try:
        result = subprocess.run(
            args, cwd=ROOT, check=True, timeout=1200,
            capture_output=capture, text=capture, encoding='utf-8' if capture else None,
        )
        if capture:
            print('+', label, flush=True)
            if result.stdout:
                print(result.stdout, end='', flush=True)
            if result.stderr:
                print(result.stderr, end='', file=sys.stderr, flush=True)
    except subprocess.CalledProcessError as error:
        if capture:
            print('+', label, flush=True)
            if error.stdout:
                print(error.stdout, end='', flush=True)
            if error.stderr:
                print(error.stderr, end='', file=sys.stderr, flush=True)
        raise
    finally:
        record(label, started)


def timed(label, fn, *args, **kwargs):
    started = time.perf_counter()
    try:
        return fn(*args, **kwargs)
    finally:
        record(label, started)


def static_checks(docs_only=False):
    from package import inspect_file, sources
    from release import version
    version()
    files = sources()
    for path in files.values():
        inspect_file(path, files)
    docs = [files[name].read_text(encoding='utf-8') for name in ('README.md', 'README.zh-CN.md')]
    commands = [re.findall(r'^```sh\n(.*?)^```', text, re.M | re.S) for text in docs]
    assert commands[0] and commands[0] == commands[1], 'Keep runnable README examples in sync'
    sample = json.loads(files['examples/config.example.json'].read_bytes())
    assert sample['network'] == 'testnet' and sample['terms']['allow_restart'] is False
    assert sample['terms']['expires_ms'] < 86_400_000, 'Ship only an expired sample grant'
    refs = json.loads(files['examples/reference.json'].read_bytes())
    assert len(refs) == len({row['day'] for row in refs}) == 3
    for row in refs:
        assert datetime.fromtimestamp(row['start'] / 1000, UTC).isoformat() == row['day'] + 'T00:00:00+00:00'
        assert all(re.fullmatch('[a-f0-9]{64}', row[key]) for key in ('bars', 'oracle'))
    if docs_only:
        print(f'{len(files)} public files checked, README commands and package links verified', flush=True)
        return
    modules.check_workspace()
    print(f'{len(files)} public files checked, module boundaries verified', flush=True)
    client_smoke()


def run_module(module, action, jobs, capture=False):
    for command in modules.commands(module, action, jobs):
        run(*command, capture=capture)


def build_assets():
    # Cargo embeds these files with include_str!. Rewriting identical bytes
    # invalidates every downstream UI test binary, even on a backend-only edit.
    web = ROOT / 'web'
    with tempfile.TemporaryDirectory(dir=web) as folder:
        stage = Path(folder)
        command, = modules.commands('web', 'build', [])
        run(*command, '--', '--outDir', stage.name, capture=True)
        for name in ('index.html', 'assets/app.js', 'assets/app.css'):
            if not (stage / name).is_file():
                raise RuntimeError(f'frontend missing required output: {name}')
        for source in stage.rglob('*'):
            if not source.is_file():
                continue
            target = web / 'dist' / source.relative_to(stage)
            if target.is_file() and target.read_bytes() == source.read_bytes():
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            source.replace(target)


def phase1(include_bridge):
    tasks = [
        lambda: timed('static_checks + client_smoke', static_checks),
        lambda: run(sys.executable, '-B', 'tools/test_modules.py', capture=True),
        lambda: run(sys.executable, '-B', 'tools/test_release.py', capture=True),
        lambda: run('cargo', 'fmt', '--all', '--check', capture=True),
        build_assets,
        lambda: run_module('web', 'test', [], capture=True),
        lambda: run(shutil.which('npm') or 'npm', '--prefix', 'web', '--offline', 'run', 'typecheck', capture=True),
        lambda: run(shutil.which('npm') or 'npm', '--prefix', 'web', '--offline', 'run', 'lint', capture=True),
    ]
    if sys.platform == 'win32':
        tasks.append(lambda: run(sys.executable, '-B', 'tools/licenses.py', '--check', capture=True))
    else:
        print('Windows package license comparison not run. Audit your target separately.', flush=True)
    if include_bridge:
        tasks.append(lambda: run_module('bridge', 'test', [], capture=True))
    with ThreadPoolExecutor(max_workers=len(tasks)) as pool:
        futures = [pool.submit(fn) for fn in tasks]
        for future in futures:
            future.result()


def print_timings(total):
    print('\n--- check.py timings ---', flush=True)
    with _TIMING_LOCK:
        for label, elapsed in _TIMINGS:
            print(f'  {elapsed:6.2f}s  {label}', flush=True)
    print(f'  {total:6.2f}s  WALL TOTAL', flush=True)


def smoke(app):
    with tempfile.TemporaryDirectory(dir=ROOT / 'target') as work:
        for scenario in [[], ['--stress']]:
            command = [str(app), 'demo', '--once', '--data', work, *scenario]
            first, resumed = [subprocess.check_output(command, cwd=ROOT, timeout=30) for _ in range(2)]
            assert first == resumed, 'checkpoint differs from the first run'
            snapshot = json.loads(first)
            assert snapshot['seq'] == 144 and snapshot['mode'] == 'simulation'
            assert len(snapshot['candles']) == 160 and len(snapshot['timeline']) == 144
            end = snapshot['signal']['closeMs']
            assert snapshot['fills'] and all(f['time'] <= end for f in snapshot['fills'])
            assert snapshot['candles'][-1]['T'] + 1 == end
            assert all(bar['i'] == '30m' and bar['T'] + 1 - bar['t'] == 1_800_000 for bar in snapshot['candles'])
            assert all(isinstance(order['onBook'], bool) for order in snapshot['orders'])
            assert all(isinstance(v, str) for k, v in snapshot['funds'].items() if k != 'released')
            assert len(snapshot['signal']['bids']) == len(snapshot['signal']['asks']) == 4
            print('restart identical', scenario or 'normal', len(first), 'bytes', len(snapshot['fills']), 'fills')
        from history import FIELDS, page, project
        rows = page(Path(work) / 'demo-Normal-v3.sqlite', through=48, count=3)
        assert [r['record'] for r in rows] == [46, 47, 48]
        assert rows[-1]['status'] == '急跌保护' and rows[-1]['funds']['lockedHype'] == '5.49'
        funds = rows[-1]['funds']
        assert Decimal(funds['hype']) - Decimal(funds['base']) - Decimal(funds['lockedHype']) == Decimal(funds['freeHype'])
        assert Decimal(funds['freeHype']) == Decimal('0.0084')
        status = dict.fromkeys(FIELDS, None)
        status.update(intent='paused', pending=2, cancelQueue=3, account='private')
        item = project(101, status)
        assert 'account' not in item and item['pending'] == 2 and item['availableCash'] is None
        print('offline history', rows[-1]['record'], rows[-1]['status'])
        template = json.loads((ROOT / 'examples/config.example.json').read_bytes())
        if sys.platform != 'win32':
            template.update(python='/nonexistent/python', bridge='/nonexistent/bridge.py')
        config = Path(work) / 'preview.json'
        config.write_text(json.dumps(template), encoding='utf-8')
        isolated = shutil.copy2(app, work)
        preview = subprocess.check_output([isolated, 'live', 'preview', config], cwd=work, timeout=5)
        assert b'Offline preview' in preview
        for change in [{'agent': template['account']}, {'unexpected': True},
                       {'terms': {**template['terms'], 'cleanup_ms': 59_999}},
                       {'limits': {**template['limits'], 'fee': '0.00039'}},
                       {'limits': {**template['limits'], 'base': '0.99'}}]:
            config.write_text(json.dumps({**template, **change}), encoding='utf-8')
            rejected = subprocess.run([isolated, 'live', 'preview', config], cwd=work, capture_output=True, timeout=5)
            assert rejected.returncode and b'Offline preview' not in rejected.stdout, list(change)
        assert not (Path(work) / 'live-state').exists()
        print('offline preview: valid example and invalid authorization boundaries')


def client_smoke():
    adapter = runpy.run_path(str(ROOT / 'examples/workbench/client.py'))
    Client, LocalJSON = adapter['Client'], adapter['LocalJSON']
    calls = []
    responses = {
        '/v1/snapshot': {'seq': 8, 'mode': 'simulation', 'signal': {'closeMs': 9000}},
        '/v1/snapshot?seq=8&close=9000': {'seq': 8, 'mode': 'simulation', 'signal': {'closeMs': 9000}},
        '/v1/history?before=8&limit=3': [{'seq': 5}, {'seq': 6}, {'seq': 7}],
        '/v1/candles?interval=1h': [{'i': '1h'}],
    }

    def read_json(path):
        calls.append(path)
        return responses[path]

    client = Client(read_json)
    assert client.snapshot()['seq'] == 8
    assert client.snapshot(seq=8, close=9000)['seq'] == 8
    assert [row['seq'] for row in client.history(before=8, limit=3)] == [5, 6, 7]
    assert client.candles('1h') == [{'i': '1h'}]
    for operation in [lambda: client.snapshot(seq=True), lambda: client.history(limit=201),
                      lambda: client.candles('5m'), lambda: LocalJSON(0)]:
        before = len(calls)
        try:
            operation()
        except ValueError:
            pass
        else:
            raise AssertionError('invalid client request accepted')
        assert len(calls) == before, 'invalid input reached the transport'
    responses['/v1/snapshot']['mode'] = 'live'
    try:
        client.snapshot()
    except ValueError:
        pass
    else:
        raise AssertionError('live mode accepted by default')
    assert Client(read_json, modes=('live',)).snapshot()['mode'] == 'live'
    responses['/v1/history?before=8&limit=3'] = [{'seq': 7}, {'seq': 6}]
    try:
        client.history(before=8, limit=3)
    except ValueError:
        pass
    else:
        raise AssertionError('out-of-order history accepted')
    print('offline client: JSON adapter, explicit modes, request bounds and history ordering')


def core_checks(reference):
    run('cargo', 'run', '--offline', '--locked', '--no-default-features', '--example', 'core', capture=True)
    run(sys.executable, '-B', 'tools/test_range.py', *(['--reference'] if reference else []), capture=True)
    if reference:
        for example in ['parity', 'evaluate']:
            run('cargo', 'run', '--offline', '--locked', '--no-default-features', '--example', example, capture=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--module', choices=modules.MODULES, help='only run one component, without the full gate')
    parser.add_argument('--action', choices=modules.ACTIONS, help='module action (default: check). For JS/Python test-build checks syntax')
    parser.add_argument('--docs', action='store_true', help='check public files and documentation without building')
    parser.add_argument('--browser', action='store_true', help='run isolated Playwright tests')
    parser.add_argument('--reference', action='store_true', help='require local reference inputs')
    parser.add_argument('--lint', action='store_true', help='check source scope, core dependencies, frontend tests, build, fmt and Clippy only')
    parser.add_argument('--jobs', type=int, default=int(os.environ['HYPE_GRID_JOBS']) if os.environ.get('HYPE_GRID_JOBS') else None,
                        help='parallel jobs passed to cargo -j (default: Cargo auto)')
    args = parser.parse_args()
    if not __debug__:
        parser.error('Python assertions must be enabled')
    if args.docs:
        if args.module or args.action or args.browser or args.lint or args.reference:
            parser.error('--docs is a standalone check')
        static_checks(docs_only=True)
        return
    if args.lint and (args.reference or args.browser):
        parser.error('--lint cannot skip requested browser or reference tests')
    if args.jobs is not None and args.jobs < 1:
        parser.error('--jobs must be positive')
    started = time.perf_counter()
    jobs = cargo_jobs(args.jobs)
    if args.action and not args.module:
        parser.error('--action requires --module')
    if args.module:
        if args.browser or args.reference or args.lint:
            parser.error('full-workspace flags cannot be combined with --module')
        run_module(args.module, args.action or 'check', jobs)
        return
    phase1(include_bridge=not args.lint)
    run('cargo', 'clippy', '--workspace', '--offline', '--locked', '--all-targets', '--features', 'ui', *jobs, '--', '-D', 'warnings')
    if args.lint:
        print_timings(time.perf_counter() - started)
        return
    run('cargo', 'test', '--workspace', '--locked', '--offline', '--features', 'ui', '--all-targets', *jobs)
    run('cargo', 'build', '--locked', '--offline', '--features', 'ui', *jobs)
    app = ROOT / 'target' / 'debug' / EXE
    tasks = [
        lambda: timed('smoke()', smoke, app),
        lambda: run(sys.executable, '-B', 'examples/workbench/hosted.py', app, capture=True),
        lambda: core_checks(args.reference),
    ]
    if args.browser:
        tasks.append(lambda: run(sys.executable, '-B', 'tools/browser_test.py', capture=True))
    with ThreadPoolExecutor(max_workers=len(tasks)) as pool:
        futures = [pool.submit(fn) for fn in tasks]
        for future in futures:
            future.result()
    print_timings(time.perf_counter() - started)


if __name__ == '__main__':
    main()
