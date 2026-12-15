import json
import os
from pathlib import Path
import shutil
import subprocess

from test_interop import BINARY


def prepare_profile(binary, directory, node_directory):
    environment = os.environ.copy()
    directory.mkdir(mode=0o700)
    home=directory/('.tcodex' if 'tcodex' in Path(binary).name else '.codex')
    home.mkdir(mode=0o700)
    auth = Path.home() / '.codex/auth.json'
    if auth.exists():
        shutil.copy2(auth, home / 'auth.json')
    environment.update(CODEX_HOME=str(home), AGENTMESH_DATA_DIR=str(node_directory),
                       PATH=str(BINARY.resolve().parent)+os.pathsep+environment['PATH'])
    return environment


def main():
    results={}
    for name in ['codex','tcodex','codex-proxy','codex-proxy2']:
        path=shutil.which(name)
        if path:
            output=subprocess.check_output([path,'queue','--help'],text=True,timeout=15)
            assert '--thread' in output and '--message' in output
            results[name]='queue supported'
    if not results:
        raise RuntimeError('No Codex entry found')
    print(json.dumps(results))


if __name__=='__main__':
    main()
