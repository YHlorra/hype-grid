"""Compare the shipped program, never the ZIP container or its source listing."""
import ast
from contextlib import chdir
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile

import release
from release import require, run


def executable_digest(raw, sources):
    """Hash an in-memory view of the x64 MSVC image, preserving all machine code."""
    image = bytearray(raw)
    pe, = struct.unpack_from('<I', image, 60)
    magic, machine, count, stamp = struct.unpack_from('<4sHHI', image, pe)
    opt = pe + 24
    require(magic == b'PE\0\0' and machine == 0x8664 and image[opt:opt + 2] == b'\x0b\x02',
            'Expected a Windows x64 PE32+ executable')
    base, = struct.unpack_from('<Q', image, opt + 24)
    size, = struct.unpack_from('<H', image, pe + 20)
    for i in range(count):
        name, _, rva, length, start = struct.unpack_from('<8sIIII', image, opt + size + i * 40)
        if name.rstrip(b'\0') == b'.rdata':
            break
    else:
        raise RuntimeError('Missing read-only data section')
    end = start + length
    require(0 < start < end <= len(image), 'Invalid read-only data bounds')

    # MSVC /Brepro derives the timestamp and IMAGE_DEBUG_TYPE_REPRO record
    # from the entire image, including the diagnostic positions below.
    debug, n = struct.unpack_from('<II', image, opt + 112 + 6 * 8)
    debug += start - rva
    require(start <= debug and debug + n <= end and n % 28 == 0, 'Invalid PE debug directory')
    repro = False
    for entry in range(debug, debug + n, 28):
        ts, kind, length, _, offset = struct.unpack_from('<I4xIIII', image, entry + 4)
        if kind == 16:
            require(length == 36 and start <= offset and offset + length <= end
                    and image[offset:offset + 4] == b'\x20\0\0\0', 'Unexpected MSVC build ID')
            image[offset + 4:offset + length] = bytes(32)
            repro = True
        if ts == stamp:
            image[entry + 4:entry + 8] = bytes(4)
    require(repro, 'Missing /Brepro build metadata')
    image[pe + 8:pe + 12] = bytes(4)

    # The current Rust x64 static panic Location contains (&str, u32, u32).
    # Limit matches to exact paths of tracked Rust sources in this build.
    location = struct.Struct('<QQII')
    for pos in range(start, end - location.size + 1, 8):
        ptr, length, line, column = location.unpack_from(raw, pos)
        path = ptr - base - rva + start
        if not (start <= path < end and 0 < length <= 512 and path + length <= end):
            continue
        lines = sources.get(raw[path:path + length].replace(b'\\', b'/'))
        if lines and 0 < line <= len(lines) and 0 < column <= len(lines[line - 1]) + 1:
            image[pos + 16:pos + 24] = bytes(8)
    return hashlib.sha256(image).hexdigest()


def signer_digest(script, requirements):
    # Never import or execute the signer. Keep literals and docstrings.
    syntax = ast.dump(ast.parse(script, type_comments=False), include_attributes=False)
    pins = [re.sub(r'(^|\s+)#.*$', '', line).strip() for line in requirements.decode().splitlines()]
    return hashlib.sha256(json.dumps([syntax, list(filter(None, pins))]).encode()).hexdigest()


def fingerprint(binary):
    paths = set(subprocess.check_output(['git', 'ls-files', '-z', '*.rs']).strip(b'\0').split(b'\0'))
    return {
        'exe': executable_digest(binary.read_bytes(), {
            p: Path(p.decode()).read_bytes().splitlines() for p in paths
        }),
        'signer': signer_digest(Path('signer/bridge.py').read_bytes(),
                                Path('signer/requirements.txt').read_bytes()),
    }


def build(target, *, offline):
    subprocess.run(['cargo', 'build', '--release', '--locked', '--features', 'ui',
                    '--target-dir', str(target), *(['--offline'] if offline else [])], check=True)
    return fingerprint(target / 'release/hype-grid.exe')


def compare(tag):
    """Build both trees at the same path, with the same compiler and prospective version."""
    require(os.name == 'nt', 'Compare on the Windows packaging runner')
    require(tag.startswith('v') and release.VERSION.fullmatch(tag[1:]), 'Invalid release tag')
    subprocess.run(['git', 'merge-base', '--is-ancestor', 'refs/tags/' + tag, 'HEAD'], check=True)
    current = release.version()
    tree = run('git', 'write-tree')
    root = Path.cwd()
    target = root / 'target'
    npm = shutil.which('npm') or 'npm'
    # Vite and Rollup must see the same long path on Windows (8.3 TEMP aliases
    # can otherwise turn index.html into an out-of-tree relative asset).
    scratch = Path(os.environ.get('RUNNER_TEMP') or tempfile.gettempdir()).resolve(strict=True)
    with tempfile.TemporaryDirectory(dir=scratch) as work:
        # A local clone shares Git objects (including the staged version tree).
        # All file replacement stays in this disposable checkout.
        run('git', 'clone', '--no-checkout', '--shared', '--quiet', str(root), work)
        with chdir(work):
            run('git', 'checkout', '--quiet', '--detach', 'refs/tags/' + tag)
            require(release.version() == tag[1:], 'Version and baseline tag disagree')
            if current != tag[1:]:
                release.stamp(tag[1:], current)
            subprocess.run([npm, '--prefix', 'web', 'ci', '--prefer-offline'], check=True)
            subprocess.run([npm, '--prefix', 'web', '--offline', 'run', 'build'], check=True)
            baseline = build(target, offline=False)

            run('git', 'restore', '--source=' + tree, '--staged', '--worktree', '--', '.')
            require(run('git', 'write-tree') == tree, 'Unexpected candidate sources')
            run('git', 'diff', '--exit-code')
            # The dashboard was built before the baseline. A copied old mtime
            # can make Cargo reuse stale include_str! data.
            for src in (root / 'web/dist').rglob('*'):
                if src.is_file():
                    dest = src.relative_to(root)
                    if not dest.exists() or src.read_bytes() != dest.read_bytes():
                        dest.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copyfile(src, dest)
            candidate = build(target, offline=True)
    print('Latest rebuilt:', tag, baseline)
    print('Candidate:', tree, candidate)
    return baseline, candidate


if __name__ == '__main__':
    before, after = compare(os.environ['LATEST_TAG'])
    changed = [key for key in before if before[key] != after[key]]
    print('Changed runtime components:', ', '.join(changed) or 'none')
    if 'GITHUB_OUTPUT' in os.environ:
        with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
            print('changed=' + str(bool(changed)).lower(), file=output)
