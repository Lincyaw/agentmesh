import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from test_interop import BINARY


class CliContract(unittest.TestCase):
    def test_relay_token_rejects_public_or_multiline_files_without_disclosure(self):
        with tempfile.TemporaryDirectory(prefix='am-cli-',dir='/tmp') as root:
            root=Path(root)
            token=root/'token';secret='fixture-relay-credential'
            token.write_text(secret);token.chmod(0o644)
            command=[str(BINARY),'--data-dir',str(root/'node'),'daemon','run','--name','test','--relay-url','https://relay.invalid','--relay-token-file',str(token)]
            for content,permissions in [(secret,0o644),(secret+'\nsecond-line',0o600)]:
                token.write_text(content);token.chmod(permissions)
                result=subprocess.run(command,capture_output=True,text=True,timeout=5)
                self.assertNotEqual(result.returncode,0)
                self.assertNotIn(secret,result.stdout+result.stderr)
    def test_all_help_paths_complete_without_starting_a_daemon(self):
        commands = [[], ['invite'], ['invite', 'create'], ['join'], ['setup'], ['daemon'], ['daemon', 'run'], ['daemon', 'stop'], ['peer'], ['peer', 'ticket'], ['peer', 'add'], ['peer', 'list'], ['session'], ['session', 'list'], ['message'], ['message', 'send'], ['message', 'inbox'], ['message', 'ack'], ['message', 'deliveries'], ['group'], ['group', 'set'], ['group', 'list'], ['status'], ['relay'], ['relay', 'check']]
        commands += [[name] for name in ('whoami','send','inbox','reply','ack','subscribe','unsubscribe','subscriptions','disconnect')]
        commands += [['event']] + [['event', action] for action in ['subscribe', 'unsubscribe', 'list', 'publish', 'move']]
        commands += [['monitor']] + [['monitor', action] for action in ['start', 'list', 'status', 'output', 'cancel', 'remove']]
        commands += [['cron']] + [['cron', action] for action in ['create', 'list', 'delete']]
        commands += [['skill'], ['skill', 'show'], ['skill', 'install']]
        commands += [['session', action] for action in ['inspect', 'pause', 'resume']]
        commands += [['workspace'], ['remote']]
        commands += [['workspace', action] for action in ['add', 'list', 'grant', 'revoke', 'remove', 'prune']]
        commands += [['remote', action] for action in ['list', 'files', 'read', 'write', 'search', 'execute', 'job', 'jobs', 'cancel']]
        with tempfile.TemporaryDirectory(prefix='am-cli-', dir='/tmp') as root:
            directory = Path(root) / 'uncreated'
            for command in commands:
                with self.subTest(command=command):
                    result = subprocess.run([str(BINARY), '--data-dir', str(directory), *command, '--help'], capture_output=True, text=True, timeout=5)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn('Usage:', result.stdout)
                    examples = {
                        (): 'agentmesh session inspect',
                        ('event',): 'agentmesh event subscribe build.done',
                        ('monitor',): 'agentmesh monitor start --description',
                        ('cron',): 'agentmesh cron create --cron',
                        ('skill',): 'agentmesh skill install --global',
                        ('skill', 'install'): 'agentmesh skill install --dir',
                        ('session',): 'agentmesh session inspect UUID',
                        ('message',): 'agentmesh message ack',
                        ('message', 'inbox'): '--subscription-id',
                    }
                    if tuple(command) in examples:
                        self.assertIn(examples[tuple(command)], result.stdout)
            self.assertFalse(directory.exists())

    def test_configuration_is_readonly_and_errors_stay_on_stderr(self):
        with tempfile.TemporaryDirectory(prefix='am-cli-', dir='/tmp') as root:
            directory = Path(root) / 'uncreated'
            for command in ['mcp','config']:
                result = subprocess.run([str(BINARY), '--data-dir', str(directory), command], capture_output=True, timeout=5)
                self.assertEqual(result.returncode, 2)
            self.assertFalse(directory.exists())
            error = subprocess.run([str(BINARY), '--data-dir', str(directory), 'status'], capture_output=True, text=True, timeout=5)
            self.assertNotEqual(error.returncode, 0)
            self.assertEqual(error.stdout, '')
            self.assertFalse(json.loads(error.stderr)['ok'])
            invalid = subprocess.run([str(BINARY), '--data-dir', str(directory), 'daemon', 'run', '--name', 'test', '--relay-only'], capture_output=True, text=True, timeout=5)
            self.assertEqual(invalid.returncode, 2)
            self.assertIn('--relay-url', invalid.stderr)
            self.assertFalse(directory.exists())


if __name__ == '__main__':
    unittest.main(verbosity=2)
