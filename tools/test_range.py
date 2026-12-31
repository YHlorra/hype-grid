"""Check Rust range rebuilds against an independent decimal model, without fills."""
import hashlib
import json
import subprocess
import sys
from decimal import Decimal as D, ROUND_CEILING
from pathlib import Path

BAR = 1_800_000
DATA = Path('.research-cache/grid-v2-30m.json')
DIGEST = 'b6fa153f77b991194c2cb342365c7289d0605364fbea1be9d8ef353385e41ce5'


def data():
    raw = DATA.read_bytes()
    assert hashlib.sha256(raw).hexdigest() == DIGEST, 'Unexpected market capture'
    bars = json.loads(raw)
    assert len(bars) == 5000
    for i, b in enumerate(bars):
        assert b['t'] == bars[0]['t'] + i * BAR and b['T'] + 1 == b['t'] + BAR
        assert (b['s'], b['i']) == ('@107', '30m')
    return bars


def reference(bars, start):
    assert start >= 335
    for i in range(start, len(bars)):
        if i != start:
            if i - built < 12:
                continue
            closes = [D(b['c']) for b in bars[i-11:i+1]]
            checks = [sum(closes) / 12, *closes[-2:]]
            if min(checks) < center * step**4 and max(checks) > center / step**4:
                continue
        channel = bars[i-335:i+1]
        high = max(D(b['h']) for b in channel)
        mid = (high + min(D(b['l']) for b in channel)) / 2
        step = min(D('1.020'), max(D('1.006'), (high / mid).sqrt().sqrt()))
        close = D(bars[i]['c'])
        center = min(close * step, max(close / step, mid))
        hole = min(range(-1, 2), key=lambda j: abs(close - center * step**j))
        built = i
        yield i, hole, center, step


def compare(bars, start):
    command = ['cargo', 'run', '--quiet', '--locked', '--offline', '-p', 'grid-strategy',
               '--example', 'range_trace']
    trace = json.loads(subprocess.check_output(
        command, input=json.dumps([start, bars]).encode(), timeout=300))
    expected = list(reference(bars, start))
    assert [i for i, *_ in trace] == [i for i, *_ in expected], 'rebuild times differ'
    for (i, state, prices), (_, hole, center, step) in zip(trace, expected, strict=True):
        assert state['built'] == bars[i]['T'] + 1 and state['hole'] == hole, (i, state)
        # Decimal square roots may differ below venue precision.
        assert abs(D(state['center']) - center) < D('1e-10'), (i, center, state)
        assert abs(D(state['ratio']) - step) < D('1e-12'), (i, step, state)
        levels = [*range(hole - 1, -5, -1), *range(hole + 1, 5)]
        assert [n for n, _ in prices] == levels, (i, levels)
        for level, raw in prices:
            assert abs(D(raw) - center * step**level) < D('1e-10'), (i, level, raw)
    print(f'V3 parity: {len(bars) - start} closes, {len(trace)} builds including initial')
    return trace


def synthetic():
    bars = []
    for price, count in [(65, 348), (72, 24), (56, 24), (65, 24)]:
        for _ in range(count):
            start = (len(bars) + 1) * BAR
            bars.append(dict(s='@107', i='30m', t=start, T=start + BAR - 1,
                             o=str(price), c=str(price), l=str(price-1), h=str(price+1), v='1', n=1))
    return bars


if __name__ == '__main__':
    assert len(compare(synthetic(), 335)) >= 4
    if '--reference' in sys.argv:
        if DATA.is_file():
            bars = data()
            trace = compare(bars[:4969], 697)
            assert [i for i, *_ in trace] == [
                697, 885, 971, 1020, 1449, 2021, 2358, 2521, 2770, 2804, 2905, 3083,
                3583, 3691, 3796, 3993, 4633]
            assert round(D(trace[-1][1]['center']), 10) == D('66.4530465978')
            _, shock, levels = compare(bars[:4958], 4957)[0]
            assert shock['hole'] == -1
            asks = [(D(raw) * 1000).to_integral_value(rounding=ROUND_CEILING)
                    for n, raw in levels if n >= 0]
            assert asks == [65381, 66224, 67077, 67942, 68817]
        else:
            print(f'Optional V3 archive absent: {DATA}. Synthetic comparison only.')
