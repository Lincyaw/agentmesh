"""Run from a Claude shell to check the configured native delivery socket."""
import json
import os
import subprocess

from test_interop import BINARY

if __name__ == '__main__':
    session = json.loads(subprocess.check_output([str(BINARY), 'whoami']))
    assert session['id'] == os.environ['CLAUDE_CODE_SESSION_ID']
    assert session['wake']
    print(json.dumps({'entry':session['harness'], 'native_socket':True}))
