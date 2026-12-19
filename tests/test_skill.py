"""Exercise the bundled skill with a clean home, no credentials and no daemon."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from test_interop import BINARY, ROOT


class SkillInstall(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='am-skill-')
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.cwd = self.home / 'project'
        self.cwd.mkdir()
        self.data = self.home / 'unused-daemon'
        self.env = dict(HOME=str(self.home), AGENTMESH_DATA_DIR=str(self.data),
                        PATH=os.environ['PATH'])
        self.source = (ROOT / 'skills/agentmesh/SKILL.md').read_bytes()

    def tearDown(self):
        self.assertFalse(self.data.exists())

    def call(self, *args, fail=False):
        result = subprocess.run([str(BINARY.resolve()), 'skill', *args],
                                cwd=self.cwd, env=self.env, capture_output=True,
                                stdin=subprocess.DEVNULL, timeout=6)
        if fail:
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(result.stdout)
            return result.stderr.decode()
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout if args == ('show',) else json.loads(result.stdout)

    def check_install(self, root, *args):
        target = root / 'agentmesh/SKILL.md'
        plan = self.call('install', *args, '--dry-run')
        self.assertEqual(Path(plan['path']), target)
        self.assertTrue(plan['dry_run'])
        self.assertFalse(plan['changed'])
        self.assertEqual(plan['action'], 'install')
        self.assertFalse(root.exists())
        installed = self.call('install', *args)
        self.assertTrue(installed['changed'])
        self.assertEqual(Path(installed['path']), target)
        self.assertEqual(target.read_bytes(), self.source)
        before = target.stat()
        again = self.call('install', *args)
        self.assertEqual(again['action'], 'unchanged')
        self.assertFalse(again['changed'])
        self.assertEqual(target.stat().st_ino, before.st_ino)
        self.assertEqual(target.stat().st_mtime_ns, before.st_mtime_ns)
        self.assertEqual(list(target.parent.iterdir()), [target])
        return target

    def test_standalone_show_and_global_install(self):
        self.assertEqual(self.call('show'), self.source)
        self.check_install(self.home / '.codex/skills')
        self.check_install(self.home / '.claude/skills', '--global', '--agent', 'claude')
        self.assertFalse((self.home / '.codex/config.toml').exists())
        self.assertFalse((self.home / '.claude/settings.json').exists())

    def test_profile_selection_and_project_roots(self):
        self.env.update(CODEX_HOME=str(self.home / 'code profile'),
                        CLAUDE_CONFIG_DIR=str(self.home / 'claude profile'),
                        CODEX_THREAD_ID='present')
        self.check_install(self.home / 'code profile/skills', '--global')
        self.check_install(self.cwd / '.agents/skills', '--project')
        self.env['CLAUDE_CODE_SESSION_ID'] = 'also-present'
        self.assertIn('--agent', self.call('install', '--global', fail=True))
        self.check_install(self.cwd / '.claude/skills', '--project', '--agent', 'claude')
        del self.env['CODEX_THREAD_ID']
        self.check_install(self.home / 'claude profile/skills', '--global')
        del self.env['CODEX_HOME']
        self.env['AGENTMESH_ENTRY'] = 'tcodex'
        self.check_install(self.home / '.tcodex/skills', '--global')

    def test_custom_destination_and_conflict_backup(self):
        args = ('--dir', '自定义目录/my skills')
        target = self.check_install(self.cwd / args[1], *args)
        target.write_text('local edits')
        sibling = target.with_name('keep.txt')
        sibling.write_text('independent')
        self.assertEqual(self.call('install', *args, '--dry-run')['action'], 'conflict')
        self.assertIn('--force', self.call('install', *args, fail=True))
        self.assertEqual(self.call('install', *args, '--force', '--dry-run')['action'], 'update')
        self.assertEqual(target.read_text(), 'local edits')
        self.assertEqual(len(list(target.parent.iterdir())), 2)
        updated = self.call('install', *args, '--force')
        self.assertEqual(updated['action'], 'update')
        self.assertEqual(Path(updated['backup']).read_text(), 'local edits')
        self.assertEqual(sibling.read_text(), 'independent')
        self.assertEqual(target.read_bytes(), self.source)
        self.assertIsNone(self.call('install', *args, '--force')['backup'])

    def test_refuses_ambiguous_destinations_and_symlinks(self):
        for args in [('--global', '--project'), ('--global', '--dir', 'x'),
                     ('--project', '--dir', 'x'), ('--agent', 'claude', '--dir', 'x')]:
            with self.subTest(args=args):
                self.call('install', *args, fail=True)
        self.assertFalse(list(self.cwd.iterdir()))
        outside = self.home / 'outside'
        outside.mkdir()
        for relative in ('.agents', '.agents/skills', '.agents/skills/agentmesh',
                         '.agents/skills/agentmesh/SKILL.md'):
            link = self.cwd / relative
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(outside if link.name != 'SKILL.md' else outside / 'absent')
            self.assertIn('symlink', self.call('install', '--project', '--force', fail=True))
            self.assertTrue(link.is_symlink())
            self.assertFalse(list(outside.iterdir()))
            link.unlink()


if __name__ == '__main__':
    unittest.main(verbosity=2)
