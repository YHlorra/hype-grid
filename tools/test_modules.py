"""Negative cases for the workspace boundaries and single-component runner."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import check
import modules
import package


class Modules(unittest.TestCase):
    def test_only_public_instructions_ship(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(package, 'ROOT', Path(folder).resolve()):
            guide = package.ROOT / 'AGENTS.md'
            guide.write_bytes(b'# Public build instructions')
            self.assertEqual(package.inspect_file(guide, {}), guide.read_bytes())
            guide.write_bytes(b'<!-- HYPE-GRID-PRIVATE-ONLY -->')
            with self.assertRaisesRegex(AssertionError, 'local instructions'):
                package.inspect_file(guide, {})

    def test_forbidden_dependencies(self):
        for owner, dep in [('strategy', 'grid-engine'), ('engine', 'tokio'), ('store', 'grid-view'),
                           ('api', 'grid-signer'), ('exchange', 'grid-signer'), ('view', 'reqwest'),
                           ('api', 'rusqlite'), ('app', 'external-path')]:
            packages = {key: {'name': name, 'dependencies': []} for key, name in modules.PACKAGES.items()}
            edge = dict(name=dep, kind='normal')
            if dep in modules.PACKAGES.values() or dep == 'external-path':
                edge['path'] = '../other'
            packages[owner]['dependencies'].append(edge)
            with self.subTest(owner=owner, dep=dep), self.assertRaises(AssertionError):
                modules.check_graph(list(packages.values()))

    def test_embedded_assets_only_change_when_bytes_change(self):
        with tempfile.TemporaryDirectory() as folder:
            web = Path(folder) / 'web'
            web.mkdir()
            def emit(*args, capture):
                stage = web / args[-1]
                (stage / 'assets').mkdir()
                (stage / 'index.html').write_bytes(b'index')
                (stage / 'assets/app.css').write_bytes(b'css')
                (stage / 'assets/app.js').write_bytes(script)

            with patch.object(check, 'ROOT', Path(folder)), patch.object(check, 'run', emit):
                script = b'first'
                check.build_assets()
                target = web / 'dist/assets/app.js'
                stamp = target.stat().st_mtime_ns
                with patch.object(Path, 'replace', side_effect=AssertionError('unexpected rewrite')):
                    check.build_assets()
                self.assertEqual(target.stat().st_mtime_ns, stamp)
                script = b'other'
                check.build_assets()
                self.assertEqual(target.read_bytes(), script)

    def test_standalone_commands(self):
        for key, package in modules.PACKAGES.items():
            for action in modules.ACTIONS:
                commands = list(modules.commands(key, action, []))
                self.assertEqual([c[1] for c in commands], {
                    'build': ['build'], 'test-build': ['test'], 'test': ['test'],
                    'check': ['clippy', 'test'],
                }[action])
                for cmd in commands:
                    self.assertEqual(cmd[0], 'cargo')
                    self.assertEqual(cmd[cmd.index('-p') + 1], package)
                    self.assertNotIn('--workspace', cmd)
                    self.assertNotIn('ui', cmd)
                    self.assertEqual('--no-run' in cmd, action == 'test-build')
        for key in ['web', 'bridge']:
            for action in modules.ACTIONS:
                commands = list(modules.commands(key, action, []))
                self.assertTrue(commands, f'{key} {action} has no command')
                for cmd in commands:
                    self.assertNotIn('cargo', cmd)


if __name__ == '__main__':
    unittest.main()
