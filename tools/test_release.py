"""Exercise the release path with local Git objects and a simulated GitHub CLI."""
from contextlib import chdir, redirect_stdout
import io
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

import release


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
                self.assertFalse(self.releases[0]['draft'])
                return self.releases[0]['tag_name']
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

    def workflow(self, sha, tree):
        with patch.dict(os.environ, GITHUB_SHA=sha, LINUX_TREE=tree,
                        WINDOWS_TREE=tree, MODULES_TREE=tree, PACKAGE_TREE=tree):
            release.publish()

    def test_runtime_changes_only(self):
        groups = {
            'docs': ['README.md', 'docs/operations.md', 'docs/screens/demo.png',
                     'AGENTS.md', '.github/ISSUE_TEMPLATE/bug.yml'],
            'checks': ['examples/core.rs', 'tests/hosted.rs', 'crates/engine/tests/funds.rs',
                       'crates/live/src/tests/batch.rs', 'crates/live/src/tests.rs',
                       'signer/test_bridge.py', 'web/terminal.test.mjs', 'tools/test_release.py'],
            'pipeline': ['.github/workflows/check.yml', '.github/actions/prepare/action.yml',
                         'tools/release.py', 'tools/package.py', 'tools/check.py'],
            'runtime': [*release.MANIFESTS, 'src/main.rs', 'crates/engine/src/carry.rs',
                        'crates/strategy/Cargo.toml', 'crates/api/build.rs', 'web/src/app.css',
                        'web/design.ts', 'web/vite.config.ts', 'web/index.html', 'web/src/feed.ts',
                        'signer/bridge.py', 'signer/requirements.txt', 'THIRD_PARTY_NOTICES.txt'],
        }
        for kind, paths in groups.items():
            for path in paths:
                with self.subTest(path=path):
                    self.assertEqual(release.change_kind([path]), kind)
        self.assertEqual(release.change_kind(['README.md', 'tools/release.py', 'src/main.rs']), 'runtime')
        self.assertEqual(release.change_kind(['tests/foo.rs', 'docs/api.md']), 'checks')

    def test_documentation_cannot_publish_or_bump(self):
        os.environ['BASE_SHA'] = self.remote
        Path('README.md').write_text('docs', encoding='utf-8')
        self.git('add', 'README.md')
        self.git('commit', '-qm', 'Edit a guide')
        self.remote = self.git('rev-parse', 'HEAD')
        self.assertEqual(release.scope(), 'docs')
        with self.assertRaisesRegex(RuntimeError, 'No runtime changes'):
            self.workflow(self.remote, self.git('write-tree'))
        self.assertEqual(release.version(), self.first)
        self.assertFalse(self.events)

    def test_compare_the_whole_push_including_removals(self):
        os.environ['BASE_SHA'] = self.remote
        self.git('mv', 'Cargo.toml', 'README.md')
        self.git('commit', '-qm', 'Move an input out of the build')
        self.git('commit', '--allow-empty', '-qm', 'No changes in final commit')
        self.assertEqual(release.scope(), 'runtime')
        self.git('mv', 'README.md', 'Cargo.toml')
        self.git('commit', '-qm', 'Undo the move')
        self.assertNotEqual(release.scope(), 'runtime')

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
