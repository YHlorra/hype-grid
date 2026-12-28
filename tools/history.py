"""Read a page of durable status records from a clean, stopped HYPE Grid database copy."""
import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3


FIELDS = ('time', 'close', 'intent', 'halted', 'alarm', 'auditMs', 'bookAgeMs',
          'openOrPending', 'pending', 'cancelQueue', 'cash', 'hype',
          'availableCash', 'availableHype', 'reserveGap')


def project(seq, data):
    if data.get('intent') in ('paused', 'running', 'stopped'):
        return {'record': seq, **{k: data[k] for k in FIELDS}}
    # Simulation/replay snapshots contain a public Frame, not a live status.
    summary = data['summary']
    if summary['seq'] != seq or data['mode'] not in ('paper', 'simulation'):
        raise ValueError('unexpected frame')
    return {'record': seq, 'time': summary['time'], 'status': data['status'],
            'reason': summary['reason'], 'funds': data['funds']}


def page(path, through=None, count=10):
    path = path.resolve(strict=True)
    if any(Path(str(path) + s).exists() for s in ('-wal', '-shm', '-journal')):
        raise ValueError('requires a clean offline copy')
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro&immutable=1', uri=True)) as db:
        db.execute('PRAGMA trusted_schema=OFF')
        if db.execute('PRAGMA user_version').fetchone() != (1,):
            raise ValueError('unexpected store version')
        scope, head = db.execute('SELECT scope, seq FROM head WHERE id=1').fetchone()
        end = head if through is None else through
        if not (1 <= end <= head and 1 <= count <= 200):
            raise ValueError('invalid range')
        start = max(1, end - count + 1)
        rows = db.execute('SELECT seq,snapshot,digest FROM snapshots WHERE seq BETWEEN ? AND ? ORDER BY seq',
                          (start, end))
        output = []
        for seq, payload, checksum in rows:
            digest = hashlib.sha256()
            for part in (b'snapshot/1', scope.encode(), seq.to_bytes(8, 'big'), payload):
                digest.update(len(part).to_bytes(8, 'big'))
                digest.update(part)
            if seq != start + len(output) or digest.digest() != checksum:
                raise ValueError('invalid snapshot')
            output.append(project(seq, json.loads(payload)))
        if len(output) != end - start + 1:
            raise ValueError('incomplete history')
        return output


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('database', type=Path)
    parser.add_argument('--through', type=int, help='inclusive database sequence, default latest')
    parser.add_argument('--count', type=int, default=10)
    args = parser.parse_args()
    try:
        for item in page(args.database, args.through, args.count):
            print(json.dumps(item, ensure_ascii=False))
    except (OSError, ValueError, TypeError, KeyError, AttributeError, sqlite3.Error):
        raise SystemExit('Cannot verify history. Check the offline copy, its version and the requested range.') from None
