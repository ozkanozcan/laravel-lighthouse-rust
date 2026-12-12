#!/usr/bin/env python3
"""Synchronized, test-owned subprocesses; never a production service."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


def identity():
    fields = Path('/proc/self/stat').read_text().rsplit(')', 1)[1].split()
    return {'pid': os.getpid(), 'start': fields[19]}


def record(directory, role, **extra):
    item = dict(identity(), role=role, **extra)
    (directory / (role + '.json')).write_text(json.dumps(item))


def main():
    role = sys.argv[1]
    if role == 'reverb:start':
        directory = Path(os.environ['LIGHTHOUSE_PROCESS_TEST_DIR'])
        record(directory, 'server', app_directory=os.environ['APP_BASE_PATH'])
        print('ws://127.0.0.1:12345', flush=True)
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            time.sleep(.1)
        raise TimeoutError('Fixture server safety deadline')
    directory = Path(sys.argv[2])
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, signal.SIG_IGN)
    record(directory, role)
    if role == 'grandchild':
        print('grandchild holds inherited stdout', flush=True)
        (directory / 'ready').touch()
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            time.sleep(.1)
        raise TimeoutError('Fixture grandchild safety deadline')
    next_role = 'child' if role == 'root' else 'grandchild'
    child = subprocess.Popen([sys.executable, __file__, next_role, str(directory)],
                             stdin=subprocess.DEVNULL, shell=False)
    if role == 'root' and sys.argv[3] == 'orphan':
        deadline = time.monotonic() + 5
        while not (directory / 'ready').exists():
            if time.monotonic() >= deadline:
                raise TimeoutError('Fixture did not synchronize')
            time.sleep(.01)
        os._exit(0)
    child.wait()


if __name__ == '__main__':
    main()
