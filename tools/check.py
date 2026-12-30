"""Local quality gate. Uses locked caches, no account or exchange requests."""
import argparse
from datetime import UTC, datetime
from decimal import Decimal
import json
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
EXE = 'hype-grid.exe' if sys.platform == 'win32' else 'hype-grid'


def run(*args):
    print('+', *args, flush=True)
    subprocess.run(args, cwd=ROOT, check=True, timeout=1200)


def lint():
    from package import inspect_file, sources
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
    tree = subprocess.check_output(['cargo', 'tree', '--locked', '--offline', '--no-default-features',
                                    '--edges', 'normal', '--prefix', 'none', '--depth', '1'], cwd=ROOT, timeout=60)
    deps = {line.split()[0] for line in tree.decode().splitlines()[1:]}
    extra = deps - {'rust_decimal', 'serde', 'serde_json', 'sha2', 'thiserror'}
    assert not extra, f'Keep application dependencies behind the app feature: {sorted(extra)}'
    print(f'{len(files)} public files checked, core dependencies: {sorted(deps)}')
    run('cargo', 'fmt', '--check')
    run(shutil.which('npm') or 'npm', '--prefix', 'web', '--offline', 'run', 'build')
    run('cargo', 'clippy', '--offline', '--locked', '--all-targets', '--features', 'ui', '-j', '2', '--', '-D', 'warnings')
    if sys.platform == 'win32':
        run(sys.executable, '-B', 'tools/licenses.py', '--check')
    else:
        print('Windows package license comparison not run. Audit your target separately.')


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--browser', action='store_true', help='run isolated Playwright tests')
    parser.add_argument('--reference', action='store_true', help='require local reference inputs')
    parser.add_argument('--lint', action='store_true', help='check source scope, core dependencies, frontend tests, build, fmt and Clippy only')
    args = parser.parse_args()
    if not __debug__:
        parser.error('Python assertions must be enabled')
    if args.lint and (args.reference or args.browser):
        parser.error('--lint cannot skip requested browser or reference tests')
    lint()
    client_smoke()
    if args.lint:
        return
    run('cargo', 'test', '--locked', '--offline', '--features', 'ui', '--all-targets', '-j', '2')
    run('cargo', 'run', '--offline', '--locked', '--no-default-features', '--example', 'core')
    run(sys.executable, '-I', '-B', '-S', 'signer/test_bridge.py')
    if args.reference:
        for example in ['parity', 'evaluate']:
            run('cargo', 'run', '--offline', '--locked', '--no-default-features', '--example', example)
    run('cargo', 'build', '--locked', '--offline', '--features', 'ui', '-j', '2')
    smoke(ROOT / 'target' / 'debug' / EXE)
    run(sys.executable, '-B', 'examples/workbench/hosted.py', ROOT / 'target' / 'debug' / EXE)
    if args.browser:
        run(sys.executable, '-B', 'tools/browser_test.py')


if __name__ == '__main__':
    main()
