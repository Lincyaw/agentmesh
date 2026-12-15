"""End-to-end CLI tests with a separate queue recorder for each entry."""
import json
import os
import shlex
import socket
import sqlite3
import subprocess
import unittest
import uuid
from pathlib import Path

import test_interop as interop
from test_interop import BINARY, wait_for


class NativeBinding(unittest.TestCase):
    tearDown = interop.Interoperability.tearDown
    start = interop.Interoperability.start
    stop = interop.Interoperability.stop

    def setUp(self):
        interop.Interoperability.setUp(self)
        self.node = self.start('native')
        self.directory = self.node['dir']
        self.entries = {}
        for name in ['codex', 'tcodex', 'codex-proxy', 'codex-proxy2']:
            home = self.root / ('.' + name)
            home.mkdir()
            binary = self.root / name
            binary.write_text('#!/bin/sh\nprintf "%s\\n" "$0" "$CODEX_HOME" "$@" >> ' +
                              shlex.quote(str(home / 'received')) + '\n')
            binary.chmod(0o700)
            env = {k:v for k,v in os.environ.items() if not k.startswith(('AGENTMESH_', 'CLAUDE_CODE_'))}
            env.update(CODEX_THREAD_ID=str(uuid.uuid4()), CODEX_HOME=str(home), PATH=str(self.root)+':'+env['PATH'])
            self.entries[name] = env

    def cli(self, name, *args, body=None, fail=False):
        env = self.entries[name] if isinstance(name, str) else name
        result = subprocess.run([str(BINARY), '--data-dir', str(self.directory), *args],
                                env=env, input=body, capture_output=True, text=True, timeout=15)
        if fail:
            self.assertNotEqual(result.returncode, 0)
            return result.stderr
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_upgrade_preserves_subscription_and_pending_message(self):
        name = 'codex-proxy2'
        sid = self.entries[name]['CODEX_THREAD_ID']
        sub = self.cli(name, 'subscribe', 'build.done')['subscription_id']
        self.cli(name, 'session', 'pause', sid)
        self.cli(name, 'event', 'publish', 'build.done', body='before upgrade')
        self.stop(self.node)
        old = str(uuid.uuid4())
        with sqlite3.connect(self.directory / 'mailbox.sqlite') as db:
            db.execute('DROP TABLE native_sessions')
            for table, column in [('sessions', 'id'), ('reminders', 'session'),
                                  ('event_subscriptions', 'session'), ('inbox', 'recipient')]:
                db.execute(f'UPDATE {table} SET {column}=? WHERE {column}=?', (old, sid))
        self.start('native')
        self.assertEqual(self.cli(name, 'whoami')['id'], sid)
        self.assertEqual(self.cli(name, 'subscriptions')['subscription_ids']['build.done'], sub)
        items = self.cli(name, 'inbox', '--subscription-id', sub)
        self.assertEqual([item['message']['body'] for item in items], ['before upgrade'])

    def test_native_session_ids_and_queue_routing(self):
        ids = {}
        for name, env in self.entries.items():
            reg = self.cli(name, 'whoami')
            self.assertEqual(reg['harness'], name)
            self.assertEqual(reg['id'], env['CODEX_THREAD_ID'])
            self.assertNotIn('execution', reg)
            ids[name] = reg['id']
        routes = self.cli('codex', 'sessions')['sessions']
        self.assertEqual({row['entry']: row['id'] for row in routes}, ids)
        self.assertIn('pinned', self.cli(dict(self.entries['codex-proxy2'],
                      CODEX_THREAD_ID=ids['codex-proxy']), 'inbox', fail=True))
        self.stop(self.node)
        with sqlite3.connect(self.directory / 'mailbox.sqlite') as db:
            db.execute('UPDATE sessions SET seen=1')
        self.start('native')
        for i, (name, sid) in enumerate(ids.items()):
            sender = list(ids)[i-1]
            sent = self.cli(sender, 'send', sid, 'hi '+name)
            home = Path(self.entries[name]['CODEX_HOME'])
            args = wait_for(lambda: (home / 'received').read_text().splitlines())
            self.assertEqual(args[:5], [str(self.root/name),str(home),'queue','--thread',sid])
            self.assertIn(sent['id'], args[6])
            self.assertIn('hi '+name,args[7])
            self.assertIn(ids[sender],args[7])
            item = self.cli(name, 'inbox')[0]['message']
            self.assertEqual(item['body'], 'hi '+name)
            self.assertEqual(item['from'].split('/')[1], ids[sender])
            self.assertEqual(self.cli(name, 'ack', item['id'])['acknowledged'], 1)
            self.assertEqual(self.cli(name, 'inbox'), [])
        reply = self.cli(name, 'reply', sent['id'], 'confirmed')
        self.assertEqual(reply['conversation'], sent['conversation'])
        self.assertEqual(self.cli(sender,'inbox')[0]['message']['reply_to'],sent['id'])
        self.cli('codex','reply',sent['id'],'wrong recipient',fail=True)

    def test_one_notification_for_backlog_until_read(self):
        name = 'tcodex'
        sid = self.cli(name, 'whoami')['id']
        log = Path(self.entries[name]['CODEX_HOME']) / 'received'
        self.cli(name, 'subscribe', 'build.done')
        self.cli(name, 'subscribe', 'build.failed')
        self.cli(name, 'session', 'pause', sid)

        def publish(topic='build.done'):
            return interop.rpc(self.directory, op='event', command={
                'action': 'publish', 'topic': topic, 'body': 'private event body'
            })['id']

        def status():
            return self.cli(name, 'session', 'inspect', sid)['sessions'][0]

        for _ in range(50):
            publish()
        self.cli(name, 'session', 'resume', sid)
        wait_for(lambda: status()['awaiting_read'])
        self.assertIn('50 new messages', log.read_text())
        self.assertNotIn('private event body', log.read_text())
        self.stop(self.node)
        self.start('native')
        self.assertEqual(self.cli(name, 'inbox', '--topic', 'build.failed'), [])
        other = publish('build.failed')
        self.assertIsNone(status()['next_eligible_ms'])
        items = self.cli(name, 'inbox', '--topic', 'build.failed')
        self.assertEqual([m['message']['id'] for m in items], [other])
        self.assertIsNone(status()['next_eligible_ms'])
        fresh = publish()
        wait_for(lambda: fresh in log.read_text())
        self.assertEqual(log.read_text().count('--thread'), 2)
        self.assertEqual(status()['pending'], 52)

    def test_claude_native(self):
        path=self.root/'claude.sock'
        env=dict(os.environ,CLAUDE_CODE_SESSION_ID=str(uuid.uuid4()),CLAUDE_CODE_MESSAGING_SOCKET=str(path),
                 AGENTMESH_ENTRY='claude')
        env.pop('CLAUDE_CODE_MESSAGING_TOKEN',None)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(path))
            path.chmod(0o600)
            listener.listen()
            listener.settimeout(8)
            sid=self.cli(env,'whoami')['id']
            self.assertEqual(sid,env['CLAUDE_CODE_SESSION_ID'])
            sent=self.cli('codex','send',sid,'hello')
            conn,_=listener.accept()
            with conn:
                self.assertIn(sent['id'],conn.recv(8192).decode())
            self.assertEqual(self.cli(env,'inbox')[0]['message']['body'],'hello')

    def test_disconnect_and_subscriptions(self):
        name='codex-proxy'
        sid=self.entries[name]['CODEX_THREAD_ID']
        sub=self.cli(name,'subscribe','build.done')['subscription_id']
        self.assertEqual(self.cli(name,'subscribe','build.done')['subscription_id'],sub)
        self.cli(name,'event','publish','build.done',body='old')
        self.cli(name,'unsubscribe','build.done')
        new=self.cli(name,'subscribe','build.done')['subscription_id']
        self.assertNotEqual(sub,new)
        self.cli(name,'subscribe','build.failed')
        self.cli(name,'session','pause',sid)
        self.cli(name,'disconnect')
        self.assertEqual(self.cli(name, 'sessions')['sessions'], [])
        self.cli('tcodex','event','publish','build.failed',body='offline')
        self.assertTrue(self.cli(name,'session','inspect',sid)['sessions'][0]['stale_subscription'])
        self.assertEqual(self.cli(name,'whoami')['id'],sid)
        self.assertEqual(self.cli(name,'subscriptions')['subscription_ids']['build.done'],new)
        self.cli(name,'event','publish','build.done',body='new')
        self.assertEqual([i['message']['body'] for i in self.cli(name,'inbox','--topic','build.done')],['old','new'])
        items=self.cli(name,'inbox','--subscription-id',new)
        self.assertEqual([i['message']['body'] for i in items],['new'])
        self.assertEqual(self.cli(name,'inbox','--subscription-id',new,'--topic','build.failed'),[])
        self.cli(name,'reply',items[0]['message']['id'],'bad',fail=True)
        self.cli(name,'ack',items[0]['message']['id'])
        dest=self.cli('tcodex','whoami')['id']
        self.cli(name,'event','move','build.done','--from',sid,'--to',dest)
        self.cli(name,'event','publish','build.done',body='moved')
        self.assertEqual(self.cli('tcodex','inbox')[0]['subscription_id'],new)
        self.assertEqual(len(self.cli(name,'inbox')),2)
        self.assertFalse(self.cli(name,'session','resume',sid)['paused'])


if __name__=='__main__':
    unittest.main(verbosity=2)
