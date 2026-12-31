"""Generate or verify distribution notices offline, using Python 3.11+ and Cargo."""

import argparse
import hashlib
import json
import os
import re
import subprocess
import tarfile
import tomllib
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / 'web'
OUT = ROOT / 'THIRD_PARTY_NOTICES.txt'
TARGET = 'x86_64-pc-windows-msvc'
REGISTRY = 'registry+https://github.com/rust-lang/crates.io-index'
REVIEWED = {
    'MIT', 'MIT OR Apache-2.0', 'MIT/Apache-2.0', 'Apache-2.0 OR MIT',
    'Apache-2.0', 'Apache-2.0 OR ISC OR MIT', 'Apache-2.0 AND ISC',
    'Apache-2.0 OR BSL-1.0', 'MIT AND BSD-3-Clause', 'BSD-3-Clause',
    'ISC', 'Unicode-3.0', '(MIT OR Apache-2.0) AND Unicode-3.0',
    'Unlicense OR MIT', 'Zlib', 'CDLA-Permissive-2.0',
    'BSD-2-Clause OR Apache-2.0 OR MIT',
}
EXTRA = {
    'zerocopy': {'LICENSE-BSD', 'LICENSE-APACHE', 'LICENSE-MIT'},
    'rand': {'COPYRIGHT'}, 'rand_chacha': {'COPYRIGHT'}, 'rand_core': {'COPYRIGHT'},
    'ring': {'LICENSE-BoringSSL', 'LICENSE-other-bits', 'third_party/fiat/LICENSE'},
    'matchit': {'LICENSE.httprouter'}, 'unicode-ident': {'LICENSE-UNICODE'},
    'atomic-waker': {'LICENSE-THIRD-PARTY'}, 'tracing-core': {'src/spin/LICENSE'},
    'futures-channel': {'source headers'}, 'libsqlite3-sys': {'sqlite3/sqlite3.h'},
}
# Upstream files omitted from the npm archives. Recheck on every version change.
TV_SOURCE = 'https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/NOTICE'
TV_NOTICE = '''TradingView Lightweight Charts™
Copyright (с) 2025 TradingView, Inc. https://www.tradingview.com/'''
FANCY_SOURCE = 'https://raw.githubusercontent.com/tradingview/fancy-canvas/2.1.0/LICENSE'
FANCY_LICENSE = '''Copyright (c) 2019 TradingView, Inc

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.'''
TSLIB = '''tslib (0BSD) portions incorporated by Lightweight Charts
https://raw.githubusercontent.com/microsoft/tslib/main/LICENSE.txt
Copyright (c) Microsoft Corporation.

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH
REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY
AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT,
INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM
LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR
OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR
PERFORMANCE OF THIS SOFTWARE.'''


def require(ok, message):
    if not ok:
        raise ValueError(message)


def read(path):
    require(path.resolve().is_relative_to(ROOT), f'Outside project: {path}')
    return path.read_text(encoding='utf-8')


def cargo(*args):
    return subprocess.check_output(['cargo', *args, '--frozen'], cwd=ROOT, timeout=60,
                                   env={**os.environ, 'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never'}).decode()


def crate_texts(pkg, checksum):
    # Only open the exact cached archive for this metadata entry. Never extract to disk.
    src = Path(pkg['manifest_path']).parent
    name = pkg['name']
    require(pkg['source'] == REGISTRY and src.parent.parent.name == 'src' and
            src.name == f"{name}-{pkg['version']}", f'Unsupported crate source: {src}')
    path = src.parents[2] / 'cache' / src.parent.name / (src.name + '.crate')
    with path.open('rb') as file:
        require(hashlib.file_digest(file, 'sha256').hexdigest() == checksum, f'Checksum mismatch: {path}')
        file.seek(0)
        with tarfile.open(fileobj=file, mode='r:gz') as archive:
            for entry in archive:
                if not entry.isfile():
                    continue
                rel = entry.name.removeprefix(src.name + '/')
                if re.match(r'licen[cs]e|notice|copying|copyright|authors|unlicense', Path(rel).name, re.I):
                    yield rel, archive.extractfile(entry).read().decode()
                elif rel == 'sqlite3/sqlite3.h' and name == 'libsqlite3-sys':
                    header = archive.extractfile(entry).read(16384).decode()
                    version = re.search(r'#define SQLITE_VERSION +"([\d.]+)"', header)
                    require(version and 'disclaims copyright' in header, 'Recheck bundled SQLite')
                    yield 'sqlite3/sqlite3.h', (f'SQLite {version[1]} (public domain)\n'
                        'https://www.sqlite.org/copyright.html\n' + header.split('*****', 1)[0] + '*/')
                elif rel.endswith(('.rs', '.c', '.h', '.S', '.asm')):
                    header = archive.extractfile(entry).read(4096).decode(errors='ignore')
                    # Preserve file-level notices including ISC in ring and BSD in futures-channel.
                    for match in re.finditer(r'(?m)^// Copyright [^\n]*(?:\n//(?![/!])[^\n]*)*|/\*\s*\*? Copyright .*?\*/', header, re.S):
                        yield 'source headers', match[0]


def rust(target, texts):
    meta = json.loads(cargo('metadata', '--format-version', '1', '--filter-platform', target))
    root = meta['resolve']['root']
    packages = {p['id']: p for p in meta['packages']}
    require(packages[root]['license'] == 'MIT', 'Check Cargo.toml license')
    # Count dependencies of any first-party package once. Never skip external
    # crates just because the application reaches them via an adapter.
    local = set(meta['workspace_members'])
    require(all(packages[k]['license'] == 'MIT' and packages[k]['source'] is None for k in local),
            'Unexpected workspace member')
    direct = {dep for n in meta['resolve']['nodes'] if n['id'] in local for dep in n['dependencies']}
    locked = {(p['name'], p['version']): p['checksum'] for p in
              tomllib.loads(read(ROOT / 'Cargo.lock'))['package'] if p.get('source') == REGISTRY}

    def tree(edges):
        rows = cargo('tree', '--target', target, '--edges', edges, '--prefix', 'none', '--format', '{p}')
        ids = {tuple(row.split()[:2]) for row in rows.splitlines()}
        ids -= {(packages[k]['name'], 'v' + packages[k]['version']) for k in local}
        return ids

    active = tree('normal,build')
    normal = tree('normal,no-proc-macro')
    require(normal <= active, 'Inconsistent Cargo trees')
    rows = []
    for key, pkg in packages.items():
        name, ver, license_id = pkg['name'], pkg['version'], pkg['license']
        pair = (name, 'v' + ver)
        if pair not in active:
            continue
        label = f'{name} {ver}'
        require(license_id in REVIEWED, f'Review {label}: {license_id}')
        kind = 'normal' if pair in normal else 'build/proc-macro'
        link = 'direct' if key in direct else 'transitive'
        rows.append(f'{label} | {kind}, {link} | {license_id} | https://crates.io/crates/{name}/{ver}')
        found = set()
        for source, text in crate_texts(pkg, locked[name, ver]):
            found.add(source)
            texts[text.replace('\r\n', '\n').strip()].add(f'{label} / {source}')
        require(any(f.lower().startswith(('license', 'licence', 'copying')) for f in found),
                f'Missing license file: {label}')
        require(EXTRA.get(name, set()) <= found, f'Recheck additional notices: {label}')
    require(len(rows) == len(active), 'Unmatched Cargo tree entries')
    print(f'Rust {target}: {len(locked)} locked, {len(rows)} active, {len(normal)} normal, '
          f'{len(active - normal)} build/proc-macro, {sum(" direct |" in row for row in rows)} direct')
    return sorted(rows)


def npm(texts):
    root = json.loads(read(WEB / 'package.json'))
    lock = json.loads(read(WEB / 'package-lock.json'))['packages']
    for field in ('dependencies', 'devDependencies'):
        require(root[field] == lock[''][field], f'Stale npm lock: {field}')
    helpers = {'vite', 'esbuild', 'rollup'}
    types = {'@types/react', '@types/react-dom', 'csstype'}
    for name, ver in [('fancy-canvas', '2.1.0'), ('lightweight-charts', '5.4.0')]:
        require(lock['node_modules/' + name]['version'] == ver, f'Recheck upstream notices: {name}')
    rows, build = [], Counter()
    for key, rec in sorted(lock.items()):
        if not key:
            continue
        name = key.rsplit('node_modules/', 1)[-1]
        ver, license_id = rec['version'], rec.get('license')
        label = f'{name} {ver}'
        require(license_id in REVIEWED, f'Review {label}: {license_id}')
        folder = WEB / key
        dev = rec.get('dev') or name in types
        if dev:
            build[license_id] += 1
            if rec.get('optional') and not (folder / 'package.json').is_file():
                continue
        actual = json.loads(read(folder / 'package.json'))
        require((actual['name'], actual['version'], actual.get('license')) == (name, ver, license_id),
                f'Installed npm package differs from lock: {key}')
        if dev and name not in helpers:
            continue
        kind = 'build helper' if dev else ('direct' if name in root['dependencies'] else 'transitive')
        rows.append(f'{label} | {kind} | {license_id} | https://www.npmjs.com/package/{name}/v/{ver}')
        if name == 'fancy-canvas':
            texts[FANCY_LICENSE].add(f'{label} / {FANCY_SOURCE}')
            continue
        if name == 'lightweight-charts':
            module = read(folder / actual['module'])
            require(module.startswith('/*!') and '*/' in module and 'tslib' in read(folder / 'README.md'),
                    'Recheck TradingView distribution header and tslib')
            texts[module.split('*/', 1)[0] + '*/'].add(f'{label} / module')
            texts[TSLIB].add(f'{label} / README.md')
        license_file = 'LICENSE.md' if name in helpers else 'LICENSE'
        text = read(folder / license_file)
        if name in ('vite', 'rollup'):
            text, sep, _ = text.partition('# Licenses of bundled dependencies')
            require(sep and 'THE SOFTWARE IS PROVIDED' in text, f'Review helper: {label}')
        texts[text.strip()].add(f'{label} / {license_file}')
        for notice in ('NOTICE', 'NOTICE.md', 'NOTICE.txt'):
            if (folder / notice).is_file():
                texts[read(folder / notice).strip()].add(f'{label} / {notice}')
    direct = sum(' direct |' in row for row in rows)
    require(direct == len(root['dependencies']) and all('node_modules/' + h in lock for h in helpers),
            'Review npm direct dependencies and generated helpers')
    print(f'npm: {len(lock)-1} locked, {len(lock)-1-build.total()} production, {direct} direct, '
          f'{build.total()} build/types/platform {dict(build)}, including {len(helpers)} helper notices')
    return rows


def generate(target):
    require(hashlib.sha256(read(ROOT / 'LICENSE').encode()).hexdigest() ==
            '3beef74cb126413e0bbaa3c6d884ce06aa988351a0f4a10f89ca1706445271e3', 'Check project MIT license')
    texts = defaultdict(set)
    crates = rust(target, texts)
    web = npm(texts)
    require('' not in texts, 'Empty license or notice')
    blocks = ['HYPE Grid | Third-party notices',
              'Project code is licensed separately. See LICENSE.\n'
              'This inventory includes build-time components for completeness.\n'
              'Identical texts are shared by all packages listed above each text.',
              'TradingView NOTICE\n' + TV_SOURCE + '\n\n' + TV_NOTICE,
              'npm | production dependencies and generated helpers\n' + '\n'.join(web),
              f'Rust | {target} | default features\n' + '\n'.join(crates),
              'Licenses and notices']
    for text, labels in sorted(texts.items(), key=lambda item: (min(item[1]), item[0])):
        blocks.append('=' * 72 + '\n' + '\n'.join(sorted(labels)) + '\n\n' + text)
    print(f'{len(texts)} distinct text blocks plus TradingView NOTICE')
    return '\n\n'.join(blocks) + '\n'


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--target', default=TARGET)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--check', action='store_true', help='compare only (default)')
    mode.add_argument('--write', action='store_true', help='regenerate THIRD_PARTY_NOTICES.txt')
    args = parser.parse_args()
    try:
        result = generate(args.target)
        require(OUT.resolve() == OUT, 'Refusing redirected notices file')
        if args.write:
            OUT.write_text(result, encoding='utf-8', newline='\n')
            print(f'Wrote {OUT.name}')
        else:
            require(OUT.exists() and read(OUT) == result, f'{OUT.name} missing or stale. Run with --write')
            print(f'{OUT.name} matches')
    except (KeyError, ValueError, OSError, tarfile.TarError, subprocess.SubprocessError) as error:
        raise SystemExit(f'License check failed: {error}') from error
