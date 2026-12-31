"""Inspect the public file set and build local archives without publishing them."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from urllib.parse import unquote, urlsplit
import zipfile

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'dist'
BIN = ROOT / 'target/release/hype-grid.exe'
FILES = ['.gitignore', '.github/workflows/check.yml', '.github/workflows/release.yml', '.github/actions/prepare/action.yml',
         '.github/ISSUE_TEMPLATE/bug.yml', '.github/ISSUE_TEMPLATE/config.yml', '.github/PULL_REQUEST_TEMPLATE.md',
         'AGENTS.md', 'CONTRIBUTING.md', 'SECURITY.md', 'docs/architecture.md', 'Cargo.toml', 'Cargo.lock',
         'LICENSE', 'THIRD_PARTY_NOTICES.txt', 'README.md', 'README.zh-CN.md', 'docs/api.md',
         'docs/operations.md', 'docs/run-log.md', 'docs/build-in-public.md', 'docs/screens/walkthrough.mp4',
         'web/index.html', 'web/package.json', 'web/package-lock.json', 'web/vite.config.ts',
         'web/tsconfig.json', 'web/design.ts', 'web/lint.test.mjs', 'web/terminal.test.mjs', 'signer/.gitignore',
         'signer/requirements.txt', 'signer/bridge.py', 'signer/test_bridge.py', 'examples/config.example.json',
         'examples/reference.json', 'examples/reference/mod.rs']
PATTERNS = ['crates/*/Cargo.toml', 'crates/*/src/**/*.rs', 'crates/*/tests/**/*.rs', 'crates/*/examples/*.rs', 'src/**/*.rs', 'tests/*.rs', 'examples/*.rs', 'examples/workbench/*.py', 'web/src/**/*.tsx',
            'web/src/**/*.css', 'web/src/**/*.ts', 'tools/*.py', 'tools/*.ps1', 'docs/screens/*.png']


def digest(data):
    return hashlib.sha256(data).hexdigest()


def inspect_file(path, files):
    name = path.relative_to(ROOT).as_posix()
    assert path.resolve() == path and path.is_file() and not path.is_symlink(), name
    assert not set(path.parts) & {'.research-cache', 'live-state', '.env', 'runtime', 'node_modules', 'grant.json', 'live.json'}, name
    data = path.read_bytes()
    if path.suffix in {'.png', '.mp4', '.exe'}:
        return data
    text = data.decode('utf-8')
    assert not re.search(r'(?i)(?:[a-z]:[\\/](?:Users|Desktop)[\\/]|BEGIN [A-Z ]*PRIVATE KEY|0x[0-9a-f]{64}\b)', text), f'{name}: check private material'
    if path.suffix == '.py':
        compile(data, name, 'exec')
    if path.suffix == '.md':
        assert 'HYPE-GRID-PRIVATE-ONLY' not in text, f'{name}: local instructions'
        for target in re.findall(r'(?:\]\(|^\[[^\]]+\]:\s+)([^)\s]+)', text, re.M):
            url = urlsplit(target)
            if url.scheme in {'http', 'https', 'mailto'} or target.startswith('#'):
                continue
            assert not url.scheme and not url.netloc, (name, target)
            other = (path.parent / unquote(url.path)).resolve()
            assert other.is_relative_to(ROOT) and other.relative_to(ROOT).as_posix() in files, f'{name}: missing package link {target}'
    return data


def sources():
    if not __debug__:
        raise RuntimeError('Python assertions must be enabled')
    files = {name: ROOT / name for name in FILES}
    for pattern in PATTERNS:
        paths = sorted(ROOT.glob(pattern))
        assert paths, pattern
        files.update((p.relative_to(ROOT).as_posix(), p) for p in paths)
    if (ROOT / '.git').exists():
        paths = subprocess.check_output(['git', 'ls-files', '-z', '--cached'], cwd=ROOT, timeout=15)
        tracked = {name for name in paths.decode().split('\0') if name and (ROOT / name).exists()}
        unexpected = tracked ^ files.keys()
        assert not unexpected, f'Check untracked sources or package scope: {sorted(unexpected)}'
    return files


def package(name, files):
    archive = OUT / ('hype-grid-' + name + '.zip')
    with zipfile.ZipFile(archive, 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for filename, path in sorted(files.items()):
            z.writestr('hype-grid/' + filename, inspect_file(path, files))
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
    files = sources()
    exe = BIN.read_bytes()
    for item in ['web/dist/assets/app.js', 'web/dist/assets/app.css', 'web/dist/index.html', 'THIRD_PARTY_NOTICES.txt']:
        assert (ROOT / item).read_bytes() in exe, 'Rebuild the executable with --features ui'
    source = package('source', files)
    windows = package('windows-x64', {**files, 'hype-grid.exe': BIN})
    with tempfile.TemporaryDirectory(dir=ROOT / 'target') as d:
        with zipfile.ZipFile(windows) as z:
            z.extractall(d)
        folder = Path(d) / 'hype-grid'
        output = subprocess.check_output([folder / 'hype-grid.exe', 'demo', '--once'], cwd=folder, timeout=20)
        snap = json.loads(output)
        assert snap['seq'] == 144 and snap['mode'] == 'simulation' and snap['fills']
        print('extracted demo', snap['seq'], len(snap['fills']))
        subprocess.run([sys.executable, '-B', 'examples/workbench/hosted.py', folder / 'hype-grid.exe'],
                       cwd=folder, check=True, timeout=45)
    (OUT / 'SHA256SUMS.txt').write_text(''.join(f'{digest(z.read_bytes())}  {z.name}\n' for z in (source, windows)),
                                        encoding='utf-8', newline='\n')


if __name__ == '__main__':
    main()
