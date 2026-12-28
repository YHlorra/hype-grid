"""Local quality gate. Uses locked caches, no account or exchange requests."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
EXE = 'hype-grid.exe' if sys.platform == 'win32' else 'hype-grid'


def run(*args):
    print('+', *args, flush=True)
    subprocess.run(args, cwd=ROOT, check=True, timeout=1200)


def smoke(app):
    with tempfile.TemporaryDirectory(dir=ROOT / 'target') as work:
        for scenario in [[], ['--stress']]:
            command = [str(app), 'demo', '--once', '--data', work, *scenario]
            first, resumed = [subprocess.check_output(command, cwd=ROOT, timeout=30) for _ in range(2)]
            assert first == resumed, 'checkpoint differs from the first run'
            snapshot = json.loads(first)
            assert snapshot['seq'] == 144 and snapshot['mode'] == 'simulation'
            assert len(snapshot['candles']) == 160 and len(snapshot['timeline']) == 144
            assert snapshot['fills'] and all(f['time'] <= snapshot['signal']['closeMs'] for f in snapshot['fills'])
            print('restart identical', scenario or 'normal', len(first), 'bytes', len(snapshot['fills']), 'fills')
        from history import FIELDS, page, project
        rows = page(Path(work) / 'demo-Normal-v3.sqlite', through=48, count=3)
        assert [r['record'] for r in rows] == [46, 47, 48]
        assert rows[-1]['status'] == '急跌保护' and rows[-1]['funds']['lockedHype'] == '5.49'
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
        preview = subprocess.check_output([app, 'live', 'preview', config], cwd=ROOT, timeout=5)
        assert b'Offline preview' in preview


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--browser', action='store_true', help='run isolated Playwright tests')
    parser.add_argument('--reference', action='store_true', help='require local reference inputs')
    args = parser.parse_args()
    if not __debug__:
        parser.error('Python assertions must be enabled')
    run(shutil.which('npm') or 'npm', '--prefix', 'web', '--offline', 'run', 'build')
    run('cargo', 'fmt', '--check')
    run('cargo', 'clippy', '--offline', '--locked', '--all-targets', '--features', 'ui', '-j', '2', '--', '-D', 'warnings')
    run('cargo', 'test', '--locked', '--offline', '--features', 'ui', '--all-targets', '-j', '2')
    run('cargo', 'run', '--offline', '--locked', '--no-default-features', '--example', 'core')
    run(sys.executable, '-I', '-B', '-S', 'signer/test_bridge.py')
    if sys.platform == 'win32':
        run(sys.executable, '-B', 'tools/licenses.py', '--check')
    else:
        print('Windows package license comparison not run. Audit your target separately.')
    if args.reference:
        for example in ['parity', 'evaluate']:
            run('cargo', 'run', '--offline', '--locked', '--no-default-features', '--example', example)
    run('cargo', 'build', '--locked', '--offline', '--features', 'ui', '-j', '2')
    smoke(ROOT / 'target' / 'debug' / EXE)
    if args.browser:
        run(sys.executable, '-B', 'tools/browser_test.py')


if __name__ == '__main__':
    main()
