"""Start a disposable offline HYPE Grid child, read its API, then detach."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import queue
import re
import subprocess
import tempfile
import threading

if __package__:
    from .client import read_once
else:
    from client import read_once


@contextmanager
def hosted_demo(executable, data):
    with subprocess.Popen(
        [Path(executable).resolve(strict=True), 'hosted', 'demo', '--data', data],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0),
    ) as child:
        try:
            lines = queue.Queue()
            threading.Thread(target=lambda: lines.put(child.stdout.readline(4097)), daemon=True).start()
            line = lines.get(timeout=30)
            if len(line) > 4096 or not line.endswith(b'\n'):
                raise RuntimeError('Missing or invalid ready line')
            ready = json.loads(line)
            match = re.fullmatch(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})', ready['origin'])
            if (not match or int(match[1]) > 65535 or ready['pid'] != child.pid
                    or ready['event'] != 'ready' or ready['protocol'] != 1
                    or ready['mode'] != 'simulation' or ready['api'] != '/v1/'
                    or ready['auth'] is not False or ready['ui'] is not False
                    or type(ready['seq']) is not int or ready['seq'] < 1):
                raise RuntimeError('Unexpected hosted demo endpoint')
            yield int(match[1])
        finally:
            child.stdin.close()
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()  # This example owns only a disposable offline demo.
                raise
        if child.returncode:
            raise RuntimeError('Demo failed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('executable', type=Path)
    with tempfile.TemporaryDirectory() as folder:
        with hosted_demo(parser.parse_args().executable, folder) as port:
            read_once(port)
