"""Exercise the release path with local Git objects and a simulated GitHub CLI."""
from contextlib import chdir, redirect_stdout
import io
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import tempfile
import unittest
from unittest.mock import patch

import payload
import release


class RuntimePayload(unittest.TestCase):
    """Minimal in-memory PE32+ fixture. Only the diagnostic records may vary."""
    def image(self, *, line=2, stamp=9, code=10, value=17):
        raw = bytearray(2048)
        pe, opt, start = 128, 152, 1024
        struct.pack_into('<I', raw, 60, pe)
        struct.pack_into('<4sHHI', raw, pe, b'PE\0\0', 0x8664, 1, stamp)
        struct.pack_into('<H', raw, pe + 20, 240)
        struct.pack_into('<H', raw, opt, 0x20b)
        struct.pack_into('<Q', raw, opt + 24, 0x140000000)
        struct.pack_into('<8sIIII', raw, opt + 240, b'.rdata', 1024, 4096, 1024, start)
        struct.pack_into('<II', raw, opt + 112 + 48, 4096, 28)
        struct.pack_into('<I4xIIII', raw, start + 4, stamp, 16, 36, 4160, start + 64)
        struct.pack_into('<I32s', raw, start + 64, 32, bytes([stamp]) * 32)
        struct.pack_into('<11s', raw, start + 128, b'src\\main.rs')
        struct.pack_into('<QQII', raw, start + 160, 0x140001080, 11, line, 4)
        raw[600], raw[start + 300] = code, value
        return bytes(raw)

    def test_only_location_and_linker_metadata_are_ignored(self):
        def digest(**values):
            return payload.executable_digest(self.image(**values), {b'src/main.rs': [b'let x = 7;'] * 50})
        self.assertEqual(digest(), digest(line=44, stamp=33))
        self.assertNotEqual(digest(), digest(code=11))
        self.assertNotEqual(digest(), digest(value=18))
        self.assertNotEqual(digest(), digest(line=1000))
        self.assertNotEqual(payload.executable_digest(self.image(), {}),
                            payload.executable_digest(self.image(line=44), {}))
        with self.assertRaisesRegex(RuntimeError, 'PE32'):
            payload.executable_digest(bytes(2048), {})

    def test_signer_is_analyzed_without_running_it(self):
        script = b'raise RuntimeError("a # literal")'
        deps = b'foo==2\n'
        original = payload.signer_digest(script, deps)
        self.assertEqual(original, payload.signer_digest(b'# docs\n' + script, deps + b'# comment'))
        self.assertNotEqual(original, payload.signer_digest(script.replace(b'literal', b'new'), deps))
        self.assertNotEqual(original, payload.signer_digest(script, b'foo==3\n'))
        with self.assertRaises(SyntaxError):
            payload.signer_digest(b'def broken', deps)


class Publishing(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[1]
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.enterContext(chdir(temp.name))
        self.enterContext(redirect_stdout(io.StringIO()))
        env = dict(GITHUB_ACTIONS='true', GITHUB_REPOSITORY=release.REPO,
                   GITHUB_REF='refs/heads/main', GITHUB_EVENT_NAME='push')
        self.enterContext(patch.dict(os.environ, env))
        for key in ('GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR'):
            os.environ.pop(key, None)
        self.git = lambda *args: release.run('git', *args)
        self.git('init', '-q', '-b', 'main')
        self.git('config', 'user.name', 'Test')
        self.git('config', 'user.email', 'test@example.invalid')
        self.git('config', 'commit.gpgSign', 'false')
        self.git('config', 'core.autocrlf', 'false')
        for file in release.MANIFESTS:
            Path(file).parent.mkdir(exist_ok=True)
            shutil.copyfile(root / file, file)
        self.git('commit', '--allow-empty', '-qm', 'Initial tree')
        os.environ['BASE_SHA'] = self.git('rev-parse', 'HEAD')
        self.git('add', '--', *release.MANIFESTS)
        self.git('commit', '-qm', 'First release')
        self.first = release.version()
        self.tag = 'v' + self.first
        self.git('tag', self.tag)
        self.dist = Path('release-assets')
        self.dist.mkdir()
        for name in release.ASSETS:
            (self.dist / name).write_text(name, encoding='utf-8')
        sums = [hashlib.sha256(name.encode()).hexdigest() + '  ' + name for name in release.ARCHIVES]
        (self.dist / 'SHA256SUMS.txt').write_text('\n'.join(sums), encoding='utf-8')
        self.events = []
        self.damaged = False
        self.remote = self.git('rev-parse', 'HEAD')
        self.releases = []
        self.latest = 'v0.0.1'
        self.original = release.run
        self.enterContext(patch.object(release, 'run', self.simulate))

    def simulate(self, *args):
        if args[0] == 'git':
            if 'push' not in args:
                return self.original(*args)
            self.assertIn('--atomic', args)
            self.remote = self.git('rev-parse', 'HEAD')
            self.assertEqual(args[-2], self.remote + ':refs/heads/main')
            self.git('tag', args[-1].split('refs/tags/')[1], self.remote)
            self.events.append('push')
        elif args[:2] == ('gh', 'api'):
            if args[2].endswith('/releases/latest'):
                if self.releases and not self.releases[0]['draft']:
                    return self.releases[0]['tag_name']
                return self.latest
            if '--slurp' in args:
                return json.dumps([self.releases])
            return self.remote
        else:
            self.assertEqual(args[:2], ('gh', 'release'))
            self.events.append(args[2])
            if args[2] == 'create':
                self.assertIn('--draft', args)
                self.releases.append(dict(tag_name=args[3], target_commitish=self.remote, draft=True))
            if args[2] == 'download':
                folder = Path(args[-1])
                shutil.copytree(self.dist, folder, dirs_exist_ok=True)
                if self.damaged:
                    (folder / release.ARCHIVES[0]).write_bytes(b'corrupted')
            if args[2] == 'edit':
                self.assertIn('--latest', args)
                self.releases[0]['draft'] = False
        return ''

    def workflow(self, sha, tree, changed='true'):
        with patch.dict(os.environ, GITHUB_SHA=sha, LINUX_TREE=tree,
                        LATEST_TAG='v0.0.1', PAYLOAD_CHANGED=changed,
                        WINDOWS_TREE=tree, MODULES_TREE=tree, PACKAGE_TREE=tree):
            release.publish()

    def test_paths_only_control_the_documentation_shortcut(self):
        self.assertEqual(release.change_kind(['README.md', 'docs/screens/demo.png',
                                              'AGENTS.md', '.github/ISSUE_TEMPLATE/bug.yml']), 'docs')
        for path in ('src/main.rs', 'web/design.ts', 'new/input', 'signer/bridge.py',
                     'crates/engine/tests/funds.rs', '.github/workflows/check.yml'):
            self.assertEqual(release.change_kind(['README.md', path]), 'build')

    def test_unchanged_program_cannot_publish_or_bump(self):
        os.environ['BASE_SHA'] = self.remote
        Path('src').mkdir()
        Path('src/main.rs').write_text('// no code', encoding='utf-8')
        self.git('add', 'src/main.rs')
        self.git('commit', '-qm', 'Comment only')
        self.remote = self.git('rev-parse', 'HEAD')
        self.assertEqual(release.scope(), 'build')
        for flag in ('false', ''):
            with self.assertRaisesRegex(RuntimeError, 'No changed runtime payload'):
                self.workflow(self.remote, self.git('write-tree'), flag)
        self.assertEqual(release.version(), self.first)
        self.assertFalse(self.events)

    def test_newer_release_during_comparison_blocks_publish(self):
        self.latest = 'v0.0.2'
        with self.assertRaisesRegex(RuntimeError, 'baseline'):
            self.workflow(self.remote, self.git('write-tree'))
        self.assertFalse(self.events)

    def test_compare_the_whole_push_including_removals(self):
        os.environ['BASE_SHA'] = self.remote
        self.git('mv', 'Cargo.toml', 'README.md')
        self.git('commit', '-qm', 'Move an input out of the build')
        self.git('commit', '--allow-empty', '-qm', 'No changes in final commit')
        self.assertEqual(release.scope(), 'build')
        self.git('mv', 'README.md', 'Cargo.toml')
        self.git('commit', '-qm', 'Undo the move')
        self.assertEqual(release.scope(), 'docs')

    def test_next_version(self):
        self.assertEqual(release.next_version('0.4.0', ['v0.3.2']), '0.4.0')
        self.assertEqual(release.next_version('0.4.9', ['v0.4.9', 'v0.4.10-rc']), '0.4.10')
        with self.assertRaises(RuntimeError):
            release.next_version('0.4.0', ['v0.5.0'])

    def test_push_and_retry(self):
        self.assertEqual(release.prepare()[0], self.tag)
        os.environ['BASE_SHA'] = self.remote
        Path('src').mkdir()
        Path('src/main.rs').write_text('fn main() {}', encoding='utf-8')
        self.git('add', 'src/main.rs')
        self.git('commit', '-qm', 'New main tip')
        self.remote = self.git('rev-parse', 'HEAD')
        tag, tree = release.prepare()
        self.assertNotEqual(tag, self.tag)
        self.assertEqual(tag, 'v' + release.version())
        self.git('restore', '--staged', '--worktree', '--', *release.MANIFESTS)
        self.workflow(self.remote, tree)
        self.assertEqual(self.events, ['push', 'create', 'download', 'edit'])
        self.assertEqual(self.git('rev-parse', tag), self.remote)
        self.assertEqual(self.git('rev-parse', 'HEAD^{tree}'), tree)
        self.workflow(self.remote, tree)
        self.assertEqual(self.events.count('edit'), 1)

    def test_untrusted_or_mismatched_input(self):
        for event, ref in [('pull_request', 'refs/heads/main'), ('push', 'refs/heads/feature')]:
            with patch.dict(os.environ, GITHUB_EVENT_NAME=event, GITHUB_REF=ref):
                with self.assertRaisesRegex(RuntimeError, 'public main'):
                    self.workflow(self.remote, '')
        with self.assertRaisesRegex(RuntimeError, 'different source'):
            self.workflow(self.remote, 'wrong')
        self.assertFalse(self.events)

    def test_superseded_main_cannot_publish(self):
        old = self.remote
        self.git('commit', '--allow-empty', '-qm', 'Later push')
        self.remote = self.git('rev-parse', 'HEAD')
        self.git('checkout', '--detach', '-q', old)
        self.workflow(old, self.git('write-tree'))
        self.assertFalse(self.events)

    def test_corrupt_archive_never_tags(self):
        (self.dist / release.ARCHIVES[1]).write_bytes(b'bad')
        with self.assertRaisesRegex(RuntimeError, 'checksums'):
            self.workflow(self.remote, self.git('write-tree'))
        self.assertFalse(self.events)

    def test_corrupt_download_never_publishes(self):
        self.damaged = True
        with self.assertRaisesRegex(RuntimeError, 'Mismatch'):
            self.workflow(self.remote, self.git('write-tree'))
        self.assertEqual(self.events, ['create', 'download'])

    def test_conflicting_tag(self):
        self.git('commit', '--allow-empty', '-qm', 'Next')
        self.remote = self.git('rev-parse', 'HEAD')
        tag, tree = release.prepare()
        self.git('restore', '--staged', '--worktree', '--', *release.MANIFESTS)
        self.git('tag', tag, 'HEAD~1')
        with self.assertRaisesRegex(RuntimeError, 'downgrade'):
            self.workflow(self.remote, tree)
        self.assertFalse(self.events)


if __name__ == '__main__':
    unittest.main()
