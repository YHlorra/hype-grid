"""Version a main build before testing it. Publish only the exact verified tree."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

REPO = 'YHlorra/hype-grid'
MANIFESTS = ('Cargo.toml', 'Cargo.lock', 'web/package.json', 'web/package-lock.json')
ARCHIVES = ('hype-grid-source.zip', 'hype-grid-windows-x64.zip')
ASSETS = (*ARCHIVES, 'SHA256SUMS.txt', 'THIRD_PARTY_NOTICES.txt')
VERSION = re.compile(r'(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}')


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def run(*args):
    return subprocess.check_output(args, text=True, encoding='utf-8').strip()


def change_kind(paths):
    """Classify the net push. Standalone tests and examples don't ship in the executable."""
    kind = 'docs'
    for path in paths:
        if (path.startswith(('docs/', '.github/ISSUE_TEMPLATE/'))
                or path == '.github/PULL_REQUEST_TEMPLATE.md'
                or ('/' not in path and path.endswith('.md'))):
            continue
        if path.startswith(('.github/workflows/', '.github/actions/')) or path in (
                'tools/package.py', 'tools/release.py', 'tools/check.py'):
            kind = 'pipeline'
            continue
        if kind != 'pipeline':
            kind = 'checks'
        if (re.match(r'^crates/[^/]+/(tests|examples|benches)/', path)
                or '/tests/' in path or path.endswith('/tests.rs')
                or path.startswith(('web/tests/', 'web/__tests__/', 'signer/test_'))
                or re.search(r'^web/.*\.(test|spec)\.[cm]?[jt]sx?$', path)
                or path.endswith('/.gitignore')):
            continue
        if (path in MANIFESTS or path in ('build.rs', 'rust-toolchain', 'rust-toolchain.toml',
                                         'THIRD_PARTY_NOTICES.txt')
                or path.startswith(('src/', 'crates/', 'web/', 'signer/', '.cargo/'))):
            return 'runtime'
    return kind


def scope():
    base = os.environ.get('BASE_SHA', '')
    if not base or base == '0' * 40:
        return 'checks'  # New branch, no comparable base.
    require(re.fullmatch('[a-f0-9]{40}', base), 'Invalid change base')
    # A rename out of the runtime tree must count as a deletion, too.
    paths = subprocess.check_output(['git', 'diff', '--name-only', '--no-renames', '-z',
                                     base, 'HEAD', '--']).decode().split('\0')
    return change_kind(p for p in paths if p)


def version():
    cargo, lock, web, npm = (Path(p).read_text(encoding='utf-8') for p in MANIFESTS)
    v = tomllib.loads(cargo)['workspace']['package']['version']
    require(VERSION.fullmatch(v), 'Use a stable major.minor.patch version')
    local = [p['version'] for p in tomllib.loads(lock)['package'] if 'source' not in p]
    tree = json.loads(npm)
    require(local and set(local) == {v} and v == json.loads(web)['version'] ==
            tree['version'] == tree['packages']['']['version'], 'Release versions disagree')
    return v


def next_version(current, tags):
    def parts(v):
        return tuple(map(int, v.split('.')))
    last = max((parts(t[1:]) for t in tags if t.startswith('v') and VERSION.fullmatch(t[1:])),
               default=None)
    if last is None or parts(current) > last:
        return current
    require(parts(current) == last, 'Refusing a version downgrade')
    return f'{last[0]}.{last[1]}.{last[2] + 1}'


def stamp(old, new):
    # Only edit workspace versions. Dependencies can have the same version.
    patterns = [rb'(\[workspace\.package\]\r?\nversion = ")',
                rb'(\[\[package\]\]\r?\nname = "(?:hype-grid|grid-[a-z]+)"\r?\nversion = ")',
                rb'("name": "hype-grid-terminal",\r?\n +"version": ")']
    for name, prefix in zip(MANIFESTS, [*patterns, patterns[-1]], strict=True):
        path = Path(name)
        data = re.sub(prefix + re.escape(old.encode()) + b'"',
                      lambda m: m[1] + new.encode() + b'"', path.read_bytes())
        path.write_bytes(data)
    require(version() == new, 'Check manifest formatting')


def prepare():
    current = version()
    # A retry at an existing release commit must reuse the same tag.
    tags = run('git', 'tag', '--merged', 'HEAD', '--list', 'v*').splitlines()
    tag = 'v' + current
    if tag not in tags or run('git', 'rev-parse', tag + '^{commit}') != run('git', 'rev-parse', 'HEAD'):
        new = next_version(current, tags)
        if new != current:
            stamp(current, new)
            run('git', 'add', '--', *MANIFESTS)
            tag = 'v' + new
    return tag, run('git', 'write-tree')


def verify_files(directory):
    sums = (directory / 'SHA256SUMS.txt').read_text(encoding='utf-8').splitlines()
    expected = [hashlib.sha256((directory / name).read_bytes()).hexdigest() + '  ' + name
                for name in ARCHIVES]
    require(sorted(sums) == sorted(expected), 'Archive checksums do not match')


def release_notes(tag, sha):
    body = run('git', 'log', '-1', '--format=%b', sha)
    details = (body.removeprefix('Release notes\n').strip() if body.startswith('Release notes\n')
               else run('git', 'log', '-1', '--format=%s', sha))
    url = f'https://github.com/{REPO}'
    return f"""{details}

**Windows x64** · Verify `hype-grid-windows-x64.zip` against `SHA256SUMS.txt`, extract it and run `hype-grid.exe demo --port 0`. The demo needs no wallet. Source archives require a build.

**升级** · 请保留账本，配套更新程序和签名桥。先用离线演示验证。实盘功能仍属实验阶段，分离进程不会撤单。

[Upgrade guide / 升级指南]({url}/blob/{tag}/docs/operations.md) · [Source / 源码]({url}/tree/{tag})
""".strip()


def publish():
    require(os.environ.get('GITHUB_REPOSITORY') == REPO and os.environ.get('GITHUB_REF') == 'refs/heads/main'
            and os.environ.get('GITHUB_EVENT_NAME') == 'push' and os.environ.get('GITHUB_ACTIONS') == 'true',
            'Only a push to the public main branch can publish')
    sha = os.environ['GITHUB_SHA']
    require(run('git', 'rev-parse', 'HEAD') == sha, 'Wrong checkout')
    require(scope() == 'runtime', 'No runtime changes to publish')
    tag, tree = prepare()
    require(all(os.environ[name] == tree for name in ('WINDOWS_TREE', 'LINUX_TREE', 'MODULES_TREE', 'PACKAGE_TREE')),
            'Builds verified different source trees')
    dist = Path('release-assets')
    verify_files(dist)
    head = run('gh', 'api', f'repos/{REPO}/commits/main', '--jq', '.sha')
    if head != sha:
        # A retry may observe our own version-only fast-forward.
        if (tag not in run('git', 'tag', '--list', tag).splitlines()
                or run('git', 'rev-parse', tag + '^{commit}') != head
                or run('git', 'show', '-s', '--format=%T %P', head) != f'{tree} {sha}'):
            print('Superseded main push. Leaving Latest unchanged.')
            return
    elif run('git', 'rev-parse', 'HEAD^{tree}') != tree:
        run('git', '-c', 'user.name=github-actions[bot]', '-c',
            'user.email=41898282+github-actions[bot]@users.noreply.github.com',
            'commit', '-m', f'Bump release version to {tag}')
        head = run('git', 'rev-parse', 'HEAD')
    require(run('git', 'rev-parse', head + '^{tree}') == tree, 'Unexpected release tree')

    releases = json.loads(run('gh', 'api', '--paginate', '--slurp',
                              f'repos/{REPO}/releases?per_page=100'))
    matches = [r for page in releases for r in page if r['tag_name'] == tag]
    require(len(matches) <= 1, 'Conflicting releases')
    if tag in run('git', 'tag', '--list', tag).splitlines():
        require(run('git', 'rev-parse', tag + '^{commit}') == head, 'Tag already used elsewhere')
    else:
        require(not matches, 'Existing release without a matching tag')
        # No force pushes. A concurrent main change or tag collision aborts both updates.
        run('git', '-c', 'credential.helper=', '-c', 'credential.helper=!gh auth git-credential',
            'push', '--atomic', 'origin', f'{head}:refs/heads/main', f'{head}:refs/tags/{tag}')
    if matches and not matches[0]['draft']:
        print(f'{tag} is already public. Nothing to overwrite.')
        return
    if matches:
        require(matches[0]['target_commitish'] == head, 'Unrelated release draft')
    else:
        run('gh', 'release', 'create', tag, '--repo', REPO, '--verify-tag', '--target', head,
            '--draft', '--title', f'HYPE Grid {tag}', '--notes', release_notes(tag, sha),
            *[str(dist / name) for name in ASSETS])
    with tempfile.TemporaryDirectory() as tmp:
        run('gh', 'release', 'download', tag, '--repo', REPO, '--dir', tmp)
        downloaded = Path(tmp)
        require({p.name for p in downloaded.iterdir()} == set(ASSETS), 'Unexpected draft assets')
        for name in ASSETS:
            require((downloaded / name).read_bytes() == (dist / name).read_bytes(), f'Mismatch: {name}')
    require(run('gh', 'api', f'repos/{REPO}/commits/main', '--jq', '.sha') == head, 'Main changed')
    require(run('gh', 'api', f'repos/{REPO}/commits/{tag}', '--jq', '.sha') == head, 'Tag changed')
    run('gh', 'release', 'edit', tag, '--repo', REPO, '--draft=false', '--latest')
    require(run('gh', 'api', f'repos/{REPO}/releases/latest', '--jq', '.tag_name') == tag,
            'Latest does not match the verified release')
    print(f'Published {tag} at {head}')


if __name__ == '__main__':
    if sys.argv[1:] == ['scope']:
        kind = scope()
        print(f'Change scope: {kind}')
        if 'GITHUB_OUTPUT' in os.environ:
            with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as outputs:
                print(f'kind={kind}', file=outputs)
    elif sys.argv[1:] == ['prepare']:
        release, source = prepare()
        print(release, source)
        if 'GITHUB_OUTPUT' in os.environ:
            with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as outputs:
                print(f"tree_{os.environ['RUNNER_OS']}={source}", file=outputs)
    elif sys.argv[1:] == ['publish']:
        publish()
    else:
        sys.exit('Usage: release.py scope | prepare | publish')
