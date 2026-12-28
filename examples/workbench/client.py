"""Read one SSE notification and its matching snapshot using only Python's stdlib."""
import argparse
import json
from contextlib import closing, contextmanager
from http.client import HTTPConnection, HTTPException


@contextmanager
def get(port, path, mime='application/json'):
    # A direct connection avoids environment proxies and never follows redirects.
    with closing(HTTPConnection('127.0.0.1', port, timeout=5)) as conn:
        conn.request('GET', path, headers={'Accept': mime})
        with conn.getresponse() as response:
            if response.status != 200 or response.headers.get_content_type() != mime:
                raise SystemExit(f'{path}: HTTP {response.status}, expected 200 {mime}')
            yield response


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
    with get(port, f'/v1/snapshot?seq={seq}') as response:
        frame = json.load(response)
    if frame['seq'] != seq or frame['mode'] != 'simulation':
        raise SystemExit('Unexpected snapshot or mode')
    with get(port, f'/v1/history?before={seq}&limit=3') as response:
        previous = [row['seq'] for row in json.load(response)]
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
