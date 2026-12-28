"""Package inspected sources and a local Windows release. Never upload anything."""
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'dist'
BIN = ROOT / 'target/release/hype-grid.exe'
FILES = ['.gitignore', 'AGENTS.md', 'Cargo.toml', 'Cargo.lock', 'LICENSE', 'THIRD_PARTY_NOTICES.txt',
         'README.md', 'README.zh-CN.md', 'BLOCKED.md', 'PROGRESS.md', 'web/index.html', 'web/package.json',
         'web/package-lock.json', 'web/vite.config.ts', 'web/tsconfig.json', 'signer/.gitignore',
         'signer/requirements.txt', 'signer/bridge.py', 'signer/test_bridge.py', 'examples/config.example.json']
PATTERNS = ['src/**/*.rs', 'tests/*.rs', 'examples/*.rs', 'examples/workbench/*.py', 'web/src/*.tsx',
            'web/src/*.css', 'web/src/*.ts', 'tools/*.py', 'tools/*.ps1', 'docs/*.md', 'docs/build-in-public/*.md',
            'docs/screens/*.png', 'docs/screens/walkthrough.mp4']


def digest(data):
    return hashlib.sha256(data).hexdigest()


def package(name, files):
    archive = OUT / ('hype-grid-' + name + '.zip')
    with zipfile.ZipFile(archive, 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for filename, path in sorted(files.items()):
            assert path.resolve().is_relative_to(ROOT) and path.is_file() and not path.is_symlink(), path
            assert not set(path.parts) & {'.research-cache', 'live-state', '.env', 'runtime', 'node_modules', 'grant.json', 'live.json'}
            data = path.read_bytes()
            if path.suffix not in {'.png', '.mp4', '.exe'}:
                text = data.decode('utf-8')
                assert not re.search(r'(?i)(?:[a-z]:[\\/](?:Users|Desktop)[\\/]|BEGIN [A-Z ]*PRIVATE KEY|0x[0-9a-f]{64}\b)',text), filename
                if path.suffix == '.md':
                    for target in re.findall(r'\]\(([^)\s]+)\)', text):
                        if ':' in target or target.startswith('#'):
                            continue
                        other = (path.parent / target.split('#')[0]).resolve()
                        assert other.is_relative_to(ROOT) and other.exists(), (filename, target)
            z.writestr('hype-grid/' + filename, data)
    with zipfile.ZipFile(archive) as z:
        assert z.testzip() is None and len(z.namelist()) == len(files)
        for filename, path in files.items():
            assert z.read('hype-grid/' + filename) == path.read_bytes()
    print(archive.name, len(files), archive.stat().st_size, digest(archive.read_bytes()))
    return archive


def main():
    if not __debug__ or sys.platform != 'win32':
        raise SystemExit('Run on Windows x64 with assertions enabled')
    OUT.mkdir(exist_ok=True)
    subprocess.run([sys.executable, '-B', 'tools/licenses.py', '--check'], cwd=ROOT, check=True)
    sources = {name: ROOT / name for name in FILES}
    for pattern in PATTERNS:
        paths = sorted(ROOT.glob(pattern))
        assert paths, pattern
        sources.update((p.relative_to(ROOT).as_posix(), p) for p in paths)
    exe = BIN.read_bytes()
    for item in ['web/dist/assets/app.js', 'web/dist/assets/app.css', 'web/dist/index.html','THIRD_PARTY_NOTICES.txt']:
        assert (ROOT / item).read_bytes() in exe, 'Rebuild the executable with --features ui'
    source = package('source', sources)
    # Keep the referenced examples, reports and source links navigable offline.
    bundle = sources.copy()
    bundle['hype-grid.exe'] = BIN
    windows = package('windows-x64', bundle)
    with tempfile.TemporaryDirectory(dir=ROOT / 'target') as d:
        with zipfile.ZipFile(windows) as z:
            z.extractall(d)
        folder = Path(d) / 'hype-grid'
        output = subprocess.check_output([folder / 'hype-grid.exe', 'demo', '--once'], cwd=folder, timeout=20)
        snap = json.loads(output)
        assert snap['seq'] == 144 and snap['mode'] == 'simulation' and snap['fills']
        print('extracted demo', snap['seq'], len(snap['fills']))
    (OUT / 'SHA256SUMS.txt').write_text(''.join(f'{digest(z.read_bytes())}  {z.name}\n' for z in (source, windows)), encoding='utf-8')


if __name__ == '__main__':
    main()
