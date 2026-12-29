"""Read-only JSON adapter and one-shot SSE example using Python's stdlib."""
import argparse
import json
from contextlib import closing, contextmanager
from http.client import HTTPConnection, HTTPException
from urllib.parse import urlencode


@contextmanager
def get(port, path, mime='application/json'):
    # A direct connection avoids environment proxies and never follows redirects.
    with closing(HTTPConnection('127.0.0.1', port, timeout=5)) as conn:
        conn.request('GET', path, headers={'Accept': mime})
        with conn.getresponse() as response:
            if response.status != 200 or response.headers.get_content_type() != mime:
                raise HTTPException(f'{path}: HTTP {response.status}, expected 200 {mime}')
            yield response


class LocalJSON:
    def __init__(self, port):
        if type(port) is not int or not 1 <= port <= 65535:
            raise ValueError('port must be in 1..65535')
        self.port = port

    def read_json(self, path):
        with get(self.port, path) as response:
            return json.load(response)


class Client:
    """Accept read_json(path) from a local transport or an application's proxy."""

    def __init__(self, read_json, modes=('simulation',)):
        self.read_json = read_json
        self.modes = frozenset(modes)
        if not self.modes or not self.modes <= {'simulation', 'paper', 'live'}:
            raise ValueError('invalid expected modes')

    @staticmethod
    def sequence(value):
        if type(value) is not int or not 1 <= value < 9223372036854775807:
            raise ValueError('invalid sequence')
        return value

    def snapshot(self, seq=None, close=None):
        query = {}
        if seq is not None:
            query['seq'] = self.sequence(seq)
        if close is not None:
            if type(close) is not int or close <= 0:
                raise ValueError('invalid close time')
            query['close'] = close
        path = '/v1/snapshot' + ('?' + urlencode(query) if query else '')
        frame = self.read_json(path)
        if not isinstance(frame, dict) or frame.get('mode') not in self.modes:
            raise ValueError('unexpected snapshot mode')
        self.sequence(frame.get('seq'))
        mismatch = seq is not None and (frame['seq'] != seq if close is None else frame['seq'] > seq)
        if mismatch:
            raise ValueError('snapshot sequence mismatch')
        if close is not None and frame.get('signal', {}).get('closeMs') != close:
            raise ValueError('snapshot close mismatch')
        return frame

    def history(self, before=None, limit=100):
        if type(limit) is not int or not 1 <= limit <= 200:
            raise ValueError('limit must be in 1..200')
        query = {}
        if before is not None:
            query['before'] = self.sequence(before)
        query['limit'] = limit
        rows = self.read_json('/v1/history?' + urlencode(query))
        if not isinstance(rows, list) or len(rows) > limit:
            raise ValueError('invalid history page')
        prior = 0
        for row in rows:
            if not isinstance(row, dict):
                raise ValueError('invalid history row')
            seq = self.sequence(row.get('seq'))
            if seq <= prior or (before is not None and seq >= before):
                raise ValueError('history sequence mismatch')
            prior = seq
        return rows

    def candles(self, interval='30m'):
        if interval not in {'1m', '30m', '1h', '1d'}:
            raise ValueError('unsupported interval')
        rows = self.read_json('/v1/candles?' + urlencode({'interval': interval}))
        if not isinstance(rows, list):
            raise ValueError('invalid candle response')
        return rows


def read_once(port):
    with get(port, '/v1/events', 'text/event-stream') as events:
        # This endpoint sends one JSON data line per notification. Skip id and heartbeat.
        for line in events:
            if line.startswith(b'data:'):
                seq = json.loads(line[5:])['seq']
                break
        else:
            raise SystemExit('SSE ended without a sequence')
    if type(seq) is not int or seq < 1:
        raise SystemExit('Invalid sequence')
    client = Client(LocalJSON(port).read_json)
    frame = client.snapshot(seq)
    previous = [row['seq'] for row in client.history(before=seq, limit=3)]
    print(f"simulation #{seq} close={frame['signal']['close']} "
          f"orders={len(frame['orders'])} previous={previous}")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('port', type=int, help='HYPE Grid HTTP port on 127.0.0.1')
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error('port must be in 1..65535')
    try:
        read_once(args.port)
    except (OSError, HTTPException, ValueError, KeyError, TypeError) as error:
        raise SystemExit(f'Cannot read local simulation: {error}') from error
