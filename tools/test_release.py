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
                        WINDOWS_TREE=tree, MODULES_TREE=tree):
            release.publish()

    def test_next_version(self):
        self.assertEqual(release.next_version('0.4.0', ['v0.3.2']), '0.4.0')
        self.assertEqual(release.next_version('0.4.9', ['v0.4.9', 'v0.4.10-rc']), '0.4.10')
        with self.assertRaises(RuntimeError):
            release.next_version('0.4.0', ['v0.5.0'])

    def test_push_and_retry(self):
        self.assertEqual(release.prepare()[0], self.tag)
        self.git('commit', '--allow-empty', '-qm', 'New main tip')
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
