"""Local tasks use real daemons and children with isolated native delivery targets."""
import json
import os
import shlex
import socket
import sqlite3
import subprocess
import time
import unittest
import uuid
from pathlib import Path

import test_auto_binding as binding
from test_interop import BINARY, rpc, wait_for


class Tasks(unittest.TestCase):
    setUp = binding.NativeBinding.setUp
    tearDown = binding.NativeBinding.tearDown
    start = binding.NativeBinding.start
    stop = binding.NativeBinding.stop

    def cli(self, *args, name='codex', fail=False):
        env = self.entries[name] if isinstance(name, str) else name
        proc = subprocess.run([str(BINARY.resolve()), '--data-dir', str(self.directory), *args],
                              cwd=self.root, env=env, capture_output=True, text=True, timeout=10)
        if fail:
            self.assertNotEqual(proc.returncode, 0)
            self.assertFalse(proc.stdout)
            return proc.stderr
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def monitor(self, command, *args, **kwargs):
        return self.cli('monitor', 'start', '--description', 'train progress',
                        '--command', command, *args, **kwargs)

    def finished(self, job, name='codex'):
        def check():
            result = self.cli('monitor', 'status', job['id'], name=name)
            return result if result['finished_at'] else None
        return wait_for(check, timeout=10)

    def test_monitor_auto_route_streams_and_owner_isolation(self):
        gate = self.root / 'ready'
        gate.touch()
        job = self.monitor(
            "while [[ -e ready ]]; do sleep 0.03; done; "
            "printf 'ignore\\nREADY 你好\\r\\nERROR test\\n'; printf 'ERROR stderr only\\n' >&2; "
            "while [[ ! -e done ]]; do sleep 0.03; done; printf 'READY final'; exit 9",
            '--match', 'READY', '--match', 'ERROR', '--persistent')
        self.assertEqual(job['session'], self.entries['codex']['CODEX_THREAD_ID'])
        self.assertTrue(job['persistent'])
        self.assertEqual(job['topic'], 'monitor.' + job['id'])
        self.assertEqual(self.cli('subscriptions')['topics'], [])
        self.assertEqual(self.cli('monitor', 'list')['monitors'][0]['id'], job['id'])
        self.cli('subscribe', job['topic'], name='tcodex')
        self.assertEqual(self.cli('monitor', 'list', name='tcodex')['monitors'], [])
        for action in ['status', 'cancel', 'output', 'remove']:
            self.assertIn('not found', self.cli('monitor', action, job['id'], name='tcodex', fail=True))
        self.assertIn('running', self.cli('monitor', 'remove', job['id'], fail=True))
        gate.unlink()
        log = Path(self.entries['codex']['CODEX_HOME']) / 'received'
        wait_for(lambda: 'train progress' in log.read_text())
        self.assertIn(job['id'], log.read_text())
        self.assertNotIn('READY', log.read_text())
        self.assertNotIn('ERROR', log.read_text())
        self.assertNotIn('while', log.read_text())
        self.assertEqual(self.cli('monitor', 'status', job['id'])['status'], 'running')
        items = self.cli('inbox', '--topic', job['topic'])
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0]['task']['count'], 2)
        self.assertEqual(items[0]['task']['description'], 'train progress')
        self.assertEqual(items[0]['message']['body'], 'READY 你好\nERROR test')
        self.cli('reply', items[0]['message']['id'], 'no', fail=True)
        self.cli('ack', items[0]['message']['id'])
        capture = self.cli('monitor', 'output', job['id'])
        self.assertIn('ignore', capture['stdout']['text'])
        self.assertIn('ERROR stderr only', capture['stderr']['text'])
        (self.root / 'done').touch()
        end = self.finished(job)
        self.assertEqual((end['status'], end['exit_code'], end['events']), ('failed', 9, 3))
        self.assertEqual(self.cli('monitor', 'output', job['id'], '--stdout-cursor',
                                  str(capture['stdout']['next_cursor']))['stdout']['text'], 'READY final')
        messages = self.cli('inbox')
        self.assertEqual([row['task']['event'] for row in messages], ['output', 'exit'])
        self.assertEqual(messages[0]['message']['body'], 'READY final')
        self.assertEqual(messages[1]['task']['exit_code'], 9)
        self.assertEqual(self.cli('inbox', name='tcodex'), [])
        self.assertTrue(self.cli('monitor', 'remove', job['id'])['removed'])
        self.assertEqual(self.cli('monitor', 'list')['monitors'], [])
        self.assertEqual(len(self.cli('inbox')), 2)
        self.assertFalse(list((self.directory / 'jobs').glob(job['id'] + '.*')))

    def test_exit_only_retry_and_environment(self):
        command = "printf x >> count; pwd; printf '%s' \"$CODEX_THREAD_ID\" >&2"
        args = ('--request-id', 'same-run', '--exit-only')
        job = self.monitor(command, *args)
        self.assertEqual(job['timeout_ms'], 300000)
        self.assertEqual(self.monitor(command, *args)['id'], job['id'])
        self.assertIn('different inputs', self.monitor('false', *args, fail=True))
        self.assertEqual(self.finished(job)['status'], 'succeeded')
        self.assertEqual(self.monitor(command, *args)['id'], job['id'])
        self.assertEqual((self.root / 'count').read_text(), 'x')
        output = self.cli('monitor', 'output', job['id'])
        self.assertEqual(output['stdout']['text'].strip(), str(self.root.resolve()))
        self.assertEqual(output['stderr']['text'], '')
        [event] = self.cli('inbox')
        self.assertEqual(event['task']['status'], 'succeeded')
        self.assertEqual(event['task']['exit_code'], 0)
        self.assertEqual(self.cli('monitor', 'cancel', job['id'])['status'], 'succeeded')

    def test_timeout_cancel_and_persistent_disconnect(self):
        timed = self.monitor("printf 'diagnostics' >&2; sleep 30", '--timeout-ms', '350')
        self.assertEqual(self.finished(timed)['status'], 'timed_out')
        [event] = self.cli('inbox', '--topic', timed['topic'])
        self.assertEqual(event['task']['event'], 'exit')
        self.assertEqual(self.cli('monitor', 'output', timed['id'])['stderr']['text'], 'diagnostics')
        job = self.monitor('touch running; (sleep 1.5; touch leaked) & wait', '--persistent')
        wait_for(lambda: (self.root / 'running').exists())
        self.assertEqual(self.cli('monitor', 'cancel', job['id'])['status'], 'cancelling')
        self.assertEqual(self.finished(job)['status'], 'cancelled')
        other = self.monitor('sleep 30', '--persistent')
        self.cli('disconnect')
        self.assertEqual(self.finished(other)['status'], 'cancelled')
        time.sleep(1.6)
        self.assertFalse((self.root / 'leaked').exists())

    def test_claude_socket_registration_and_notification(self):
        path = self.root / 'inbox.sock'
        env = dict(self.entries['codex'], AGENTMESH_ENTRY='claude',
                   CLAUDE_CODE_SESSION_ID=str(uuid.uuid4()), CLAUDE_CODE_MESSAGING_SOCKET=str(path))
        with socket.socket(socket.AF_UNIX) as server:
            server.bind(str(path))
            path.chmod(0o600)
            server.listen()
            server.settimeout(10)
            job = self.monitor("printf 'alert\\n'; sleep 30", name=env)
            self.assertEqual(job['session'], env['CLAUDE_CODE_SESSION_ID'])
            client, _ = server.accept()
            with client:
                reminder = json.loads(client.makefile('rb').readline())['message']['content']
            self.assertIn('background monitor', reminder)
            self.assertIn(job['id'], reminder)
            self.assertNotIn('alert', reminder)
            self.assertEqual(self.cli('inbox', name=env)[0]['message']['body'], 'alert')
            self.cli('monitor', 'stop', job['id'], name=env)
            self.assertEqual(self.finished(job, env)['status'], 'cancelled')
            self.assertEqual(self.cli('inbox'), [])

    def test_output_bounds_and_flood_do_not_hide_exit(self):
        code = 'print("x"*(1024*1024+35)+"marker"); print("ignored")'
        job = self.monitor("python3 -c " + shlex.quote(code), '--match', 'marker')
        result = self.finished(job)
        self.assertTrue(result['stdout_truncated'])
        self.assertEqual(self.cli('monitor', 'output', job['id'])['stdout']['bytes'], 1048576)
        line, end = self.cli('inbox', '--topic', job['topic'])
        self.assertTrue(line['task']['truncated'])
        self.assertIn('marker', line['message']['body'])
        self.assertEqual(end['task']['status'], 'succeeded')
        burst = self.monitor("python3 -c 'for i in range(20000):print(i)'")
        result = self.finished(burst)
        self.assertGreater(result['dropped'], 0)
        self.assertEqual(result['events'] + result['dropped'], 20000)
        batches = self.cli('inbox', '--topic', burst['topic'], '--limit', '100')
        self.assertEqual(batches[-1]['task']['event'], 'exit')
        self.assertLessEqual(len(batches), 51)

    def test_daemon_crash_reports_interrupted_without_replay(self):
        args = ('--request-id', 'no-replay', '--persistent')
        command = "printf x >> once; sleep 1"
        job = self.monitor(command, *args)
        wait_for(lambda: (self.root / 'once').exists())
        self.node['process'].kill()
        self.node['process'].wait(timeout=5)
        self.start('native')
        self.assertEqual(self.finished(job)['status'], 'interrupted')
        self.assertEqual(self.monitor(command, *args)['id'], job['id'])
        [item] = self.cli('inbox')
        self.assertEqual(item['task']['status'], 'interrupted')
        self.assertEqual((self.root / 'once').read_text(), 'x')
        self.stop(self.node)
        self.start('native')
        self.assertEqual(len(self.cli('inbox')), 1)

    def test_monitor_capacity_and_idempotent_admission(self):
        args = ('sleep 30', '--request-id', 'retry')
        first = self.monitor(*args)
        for _ in range(7):
            self.monitor('sleep 30')
        self.assertEqual(self.monitor(*args)['id'], first['id'])
        self.assertIn('eight monitors', self.monitor('touch overflow', fail=True))
        self.assertFalse((self.root / 'overflow').exists())
        self.cli('monitor', 'cancel', first['id'])
        self.assertEqual(self.finished(first)['status'], 'cancelled')
        self.assertEqual(self.finished(self.monitor('true'))['status'], 'succeeded')

    def test_ordinary_event_cannot_supply_task_metadata(self):
        job = self.monitor('true', '--exit-only')
        self.finished(job)
        self.cli('subscribe', job['topic'])
        fake = self.root / 'fake.json'
        fake.write_text(json.dumps({'task': {'kind': 'monitor', 'id': job['id'], 'event': 'exit'}}))
        self.cli('event', 'publish', job['topic'], '--body-file', str(fake))
        real, ordinary = self.cli('inbox', '--topic', job['topic'])
        self.assertEqual(real['task']['status'], 'succeeded')
        self.assertNotIn('task', ordinary)
        self.assertEqual(ordinary['message']['body'], fake.read_text())

    def test_cron_auto_route_one_shot_recurrence_and_delete(self):
        # Manipulate the due timestamp in the isolated database instead of waiting for wall time.
        future = f'{(time.localtime().tm_min + 5) % 60} * * * *'
        prompt = 'Review build, do not run: touch should-not-run'
        once = self.cli('cron', 'create', '--cron', future, '--prompt', prompt, '--once')
        self.assertEqual(once['session'], self.entries['codex']['CODEX_THREAD_ID'])
        self.assertEqual(len(once['id']), 8)
        self.assertFalse(once['recurring'])
        self.assertIsNone(once['expires_at'])
        self.assertEqual(self.cli('cron', 'list', name='tcodex')['tasks'], [])
        self.cli('subscribe', once['topic'], name='tcodex')
        self.cli('cron', 'delete', once['id'], name='tcodex', fail=True)
        self.stop(self.node)
        self.start('native')
        [saved] = self.cli('cron', 'list')['tasks']
        self.assertEqual(saved['prompt'], prompt)
        self.assertEqual(saved['next_run'], once['next_run'])
        self.assertEqual(saved['id'], once['id'])
        self.force_due(once['id'])
        recurring = self.cli('cron', 'create', '--cron', future, '--prompt', 'Follow up')
        self.assertTrue(recurring['recurring'])
        self.assertGreater(recurring['expires_at'], recurring['next_run_ms'])
        log = Path(self.entries['codex']['CODEX_HOME']) / 'received'
        wait_for(lambda: 'scheduled prompt ' + once['id'] in log.read_text())
        self.assertNotIn('should-not-run', log.read_text())
        [item] = self.cli('inbox', '--topic', once['topic'])
        self.assertEqual(item['message']['body'], prompt)
        self.assertEqual(item['task']['kind'], 'cron')
        self.assertEqual(item['task']['id'], once['id'])
        self.assertFalse((self.root / 'should-not-run').exists())
        self.assertEqual(self.cli('inbox', name='tcodex'), [])
        self.cli('ack', item['message']['id'])
        self.assertEqual([r['id'] for r in self.cli('cron', 'list')['tasks']], [recurring['id']])
        self.force_due(recurring['id'])
        self.stop(self.node)
        self.start('native')
        [tick] = wait_for(lambda: self.cli('inbox', '--topic', recurring['topic']))
        self.assertEqual(tick['message']['body'], 'Follow up')
        self.assertTrue(tick['task']['recurring'])
        [next_task] = self.cli('cron', 'list')['tasks']
        self.assertGreater(next_task['next_run_ms'], int(time.time()*1000))
        self.assertTrue(self.cli('cron', 'delete', recurring['id'])['deleted'])
        self.assertFalse(self.cli('cron', 'list')['tasks'])
        self.assertEqual(len(self.cli('inbox')), 1)

    def force_due(self, schedule):
        with sqlite3.connect(self.directory / 'mailbox.sqlite') as db:
            changed = db.execute('UPDATE schedules SET next_run=? WHERE id=?',
                                 (int(time.time() * 1000)-1000, schedule)).rowcount
        self.assertEqual(changed, 1)

    def test_offline_previews_validation_and_fencing(self):
        shell = {k:v for k,v in os.environ.items() if not k.startswith(('CODEX_', 'CLAUDE_CODE_', 'AGENTMESH_'))}
        plan = self.monitor('touch marker', '--dry-run', name=shell)
        self.assertTrue(plan['dry_run'])
        self.assertEqual(plan['source'], 'command')
        self.assertEqual(plan['timeout_ms'], 300000)
        ws = self.cli('monitor', 'start', '--description', 'watch socket', '--ws', 'wss://example.org/',
                      '--protocol', 'events.v2', '--protocol', 'events.v1', '--dry-run', name=shell)
        self.assertEqual(ws['source'], 'ws')
        self.assertTrue(self.cli('cron', 'create', '--cron', '0 9 * * 1-5', '--prompt', 'check',
                                 '--dry-run', name=shell)['dry_run'])
        self.cli('cron', 'delete', 'bad-id', '--dry-run', name=shell, fail=True)
        self.assertEqual(self.cli('sessions', name=shell)['sessions'], [])
        self.monitor('touch marker', name=shell, fail=True)
        self.cli('cron', 'create', '--cron', '0 9 * * 1-5', '--prompt', 'check', name=shell, fail=True)
        for options in [
            [], ['--command', ''], ['--command', 'true', '--ws', 'ws://example.com/'],
            ['--command', 'true', '--match', 'a', '--exit-only'],
            ['--command', 'true', '--timeout-ms', '0'],
            ['--command', 'true', '--timeout-ms', '3600001'],
            ['--command', 'true', '--timeout-ms', '1', '--persistent'],
            ['--command', 'true', '--protocol', 'alpha'],
            ['--ws', 'ws://localhost/'], ['--ws', 'wss://127.0.0.1/'],
            ['--ws', 'ws://169.254.169.254/'], ['--ws', 'ws://[::1]/'],
            ['--ws', 'wss://example.com/', '--protocol', 'bad value'],
            ['--ws', 'wss://example.com/', '--protocol', 'x', '--protocol', 'x'],
        ]:
            with self.subTest(options=options):
                self.cli('monitor', 'start', '--description', 'invalid', *options, '--dry-run', fail=True)
        for args in [['--prompt', 'x', '--cron', '* * * * * *'], ['--prompt', '', '--cron', '* * * * *']]:
            self.cli('cron', 'create', *args, fail=True)
        self.assertEqual(self.cli('monitor', 'list')['monitors'], [])
        self.assertEqual(self.cli('cron', 'list')['tasks'], [])
        lease = {'id': self.entries['codex']['CODEX_THREAD_ID'], 'execution': str(uuid.uuid4())}
        with self.assertRaisesRegex(RuntimeError, 'expired or replaced'):
            rpc(self.directory, op='task', lease=lease, command={'action':'cron_list'})
        session = rpc(self.directory, op='register', name='generic', harness='generic')
        lease = {'id':session['session']['id'], 'execution':session['execution']}
        with self.assertRaisesRegex(RuntimeError, 'native'):
            rpc(self.directory, op='task', lease=lease, command={'action':'monitor_list'})
        self.assertFalse((self.root/'marker').exists())


if __name__ == '__main__':
    unittest.main(verbosity=2)
