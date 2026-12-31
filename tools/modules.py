"""Build one component at a time. Enforce dependency direction in the full check."""
import json
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
# Allowed direct workspace edges, including optional, build and test dependencies.
EDGES = {
    'strategy': set(),
    'store': set(),
    'engine': {'strategy'},
    'exchange': {'engine'},
    'signer': {'engine'},
    'view': {'engine'},
    'api': {'engine', 'store', 'view'},
    'live': {'engine', 'exchange', 'signer', 'store', 'view', 'api'},
    'app': {'engine', 'exchange', 'signer', 'store', 'view', 'api', 'live'},
}
PACKAGES = {m: 'hype-grid' if m == 'app' else 'grid-' + m for m in EDGES}
MODULES = (*PACKAGES, 'web', 'bridge')
ACTIONS = ('build', 'test-build', 'test', 'check')
PURE = {'rust_decimal', 'serde', 'serde_json', 'sha2', 'thiserror'}


def check_graph(packages):
    names = {v: k for k, v in PACKAGES.items()}
    assert {p['name'] for p in packages} == names.keys(), 'Update the module ownership map'
    # EDGES is in topological order, including otherwise legal dev-only back edges.
    seen = set()
    for name, allowed in EDGES.items():
        assert allowed <= seen, f'cyclic or out-of-order dependency: {name}'
        seen.add(name)
    for package in packages:
        module = names[package['name']]
        for dep in package['dependencies']:
            name = dep['name']
            if 'path' in dep or name in names:
                assert names.get(name) in EDGES[module] and 'path' in dep, f'{module} -> {name}'
            elif module in ('strategy', 'engine', 'view'):
                assert name in PURE, f'{module} requires an I/O-free dependency: {name}'
            elif module == 'store':
                assert name in {'rusqlite', 'sha2', 'thiserror'}, f'store -> {name}'
            elif module == 'api':
                assert name != 'rusqlite' or dep['kind'] == 'dev', 'use SnapshotReader for queries'


def check_workspace():
    metadata = subprocess.check_output(
        ['cargo', 'metadata', '--no-deps', '--format-version', '1', '--offline', '--locked'],
        cwd=ROOT, timeout=60)
    check_graph(json.loads(metadata)['packages'])
    tree = subprocess.check_output(
        ['cargo', 'tree', '-p', PACKAGES['app'], '--locked', '--offline', '--no-default-features',
         '--edges', 'normal', '--prefix', 'none', '--depth', '1'], cwd=ROOT, timeout=60)
    deps = {line.split()[0] for line in tree.decode().splitlines()[1:]}
    extra = deps - PURE - {PACKAGES['engine']}
    assert not extra, f'Keep application dependencies behind the app feature: {sorted(extra)}'


def commands(module, action, jobs):
    if module == 'web':
        if action == 'test-build':
            for test in ('terminal', 'lint'):
                yield ['node', '--check', f'web/{test}.test.mjs']
        else:
            yield [shutil.which('npm') or 'npm', '--prefix', 'web', '--offline', 'run', action]
    elif module == 'bridge':
        python = [sys.executable, '-I', '-B', '-S']
        if action in ('build', 'test-build', 'check'):
            sources = ['signer/bridge.py']
            if action != 'build':
                sources.append('signer/test_bridge.py')
            compile_only = 'import sys, pathlib\nfor p in sys.argv[1:]: compile(pathlib.Path(p).read_bytes(), p, "exec")'
            yield [*python, '-c', compile_only, *sources]
        if action in ('test', 'check'):
            yield [*python, 'signer/test_bridge.py']
    else:
        flags = ['--offline', '--locked', '-p', PACKAGES[module], *jobs]
        if action == 'build':
            yield ['cargo', 'build', *flags]
        else:
            if action == 'check':
                yield ['cargo', 'clippy', *flags, '--all-targets', '--', '-D', 'warnings']
            yield ['cargo', 'test', *flags, '--all-targets', *(['--no-run'] if action == 'test-build' else [])]
