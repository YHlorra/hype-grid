"""Replay the three local @107 samples with the sibling H model, offline."""

import hashlib
import json
import math
import sys
from collections import Counter
from datetime import UTC, datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CACHE = ROOT / '.research-cache'
SAMPLES = json.loads((ROOT / 'examples/reference.json').read_bytes())
if not sys.dont_write_bytecode or not __debug__:
    raise SystemExit('Run with python -B and assertions enabled')
sys.path.insert(0, str(ROOT.parent / 'quant-model'))

import nautilus_trader
from nautilus_bridge.strategies import hype_grid_h_live as live
from nautilus_bridge.strategies import hype_grid_h_public as public


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def probe(hours):
    # Check the installed indicators only. No oracle record is derived from these calculations.
    signals = live.BASE.RangeSignals(live.H)
    prices = []
    ema = atr = total = 0.0
    for i, bar in enumerate(hours, 1):
        signals.observe(bar)
        price = bar.close
        prev = prices[-1] if prices else price
        tr = max(bar.high, prev) - min(bar.low, prev)
        prices.append(price)
        ema = ema + price if i <= 12 else math.fma(2 / 13, price, (1 - 2 / 13) * ema)
        atr = atr + tr if i <= 14 else (13 * atr + tr) / 14
        if i == 12:
            ema /= 12
        if i == 14:
            atr /= 14
        assert signals.ema.value == (ema if i >= 12 else 0)
        assert signals.atr.value == (atr if i >= 14 else 0)
        assert signals.er.value == live.BASE.efficiency(prices[-13:])
        assert signals.er.initialized == (i >= 12)
        total = total - (prices[-21] if i > 20 else 0.0) + price
        if i % 320 == 0:
            total = 0.0
            for x in prices[-20:]:
                total += x
        assert signals.bb.initialized == (i >= 20)
        if i >= 20:
            mean = total / 20
            squares = 0.0
            for x in prices[-20:]:
                squares += (x - mean) * (x - mean)
            width = 2 * math.sqrt(squares / 20)
            assert (signals.bb.middle, signals.bb.lower, signals.bb.upper) == (
                mean, mean - width, mean + width)


def check_queues(grid, tail, state):
    close = state['closeMs']
    fresh = live._Grid(live.BASE.GridConfig(close + 1, close + live.BAR_MS))
    for bar in live.BASE.to_bars(tail):
        fresh.advance(bar)
    fresh.restore(state, tail)
    assert grid.history == fresh.history and grid.recent == fresh.recent
    assert grid.signals.centers == fresh.signals.centers
    if grid.guard.closes != fresh.guard.closes:
        assert not state['side'] and not fresh.guard.closes
        print('inactive guard queue', len(grid.guard.closes), '->', len(fresh.guard.closes))


def replay(sample):
    day = sample['day']
    source = CACHE / f'{day}.json'
    assert digest(source) == sample['bars'], day
    midnight = int(datetime.fromisoformat(day).replace(tzinfo=UTC).timestamp() * 1000)
    assert midnight == sample['start'], day
    warm, span = live.WARMUP, live.BAR_MS
    first, last = midnight - (warm - 1) * span, midnight + 48 * span
    raw = json.loads(source.read_bytes())
    rows = list(public.candles(raw, first, last).values())
    assert len(raw) == len(rows) == 732 and warm == 684
    assert [r['closeTime'] for r in rows] == list(range(first, last + 1, span))
    print(day, 'input', digest(source))

    grid = live._Grid(live.BASE.GridConfig(midnight + span, last + span))
    results, previous = [], None
    counts, maxima = Counter(), {}
    for i, bar in enumerate(live.BASE.to_bars(rows)):
        rebuilt = grid.advance(bar)
        if i < warm:
            continue
        n = i - warm + 1
        close = rows[i]['closeTime']
        # _evaluate expects exactly 684 bars preceding its anchor (previous or current).
        window = rows[i - warm - int(previous is not None):i + 1]
        result = live._evaluate(window, close, previous)
        results.append(result)
        previous = json.loads(json.dumps(result['state'], allow_nan=False))
        tail = rows[i - warm:i + 1]
        continuous = grid.result(tail, rebuilt)
        assert continuous.keys() == result.keys()
        for key, value in result.items():
            if value == continuous[key]:
                continue
            counts[key] += 1
            if key == 'state':
                counts.update('state.' + k for k in value if value[k] != continuous[key][k])
            elif type(value) is float:
                delta = abs(value - continuous[key])
                if key not in maxima or delta > maxima[key][0]:
                    maxima[key] = (delta, n, continuous[key], value)
            else:
                print('difference', n, key, continuous[key], value)
        if n in (24, 48):
            resumed = live._evaluate(tail, close, previous)
            assert resumed['state'] == result['state']
            check_queues(grid, tail, resumed['state'])
            print('resume', n, result['side'], result['stage'],
                  {k: (v, resumed[k]) for k, v in result.items() if v != resumed[k]})
            if n == 24:
                restored = resumed['state']
        if n == 25:
            assert live._evaluate(window, close, restored) == result
    assert len(results) == 48
    print('changes', dict(counts), 'max (abs, bar, continuous, rolling)', maxima)
    print('events', [(n, r['reason'], r['side'], r['rebuild'], r['dipRelease'])
                     for n, r in enumerate(results, 1) if r['rebuild'] or r['reason'] != 'none'])
    output = CACHE / f'oracle-{day}.json'
    encoded = (json.dumps(results, allow_nan=False, separators=(',', ':')) + '\n').encode()
    assert hashlib.sha256(encoded).hexdigest() == sample['oracle'], f'{day}: rolling output changed'
    if not output.exists():
        with output.open('xb') as target:
            target.write(encoded)
    assert output.read_bytes() == encoded and json.loads(encoded) == results, output.name
    print(output.name, digest(output))
    probe(live.BASE.hourly_bars_from_30m(rows))


if __name__ == '__main__':
    print(sys.version.split()[0], nautilus_trader.__version__, live.MODEL_VERSION)
    for module in (live, live.BASE, public):
        path = Path(module.__file__)
        print(path.name, digest(path))
    for sample in SAMPLES:
        replay(sample)
    probe(live.BASE.HourlyBar(0, p, p + 1.3, p - 0.3, p, 0)
          for i in range(1, 1301) for p in [100 + (i * 7 % 17) + i / 10])
    probe([live.BASE.HourlyBar(0, 10, 10, 10, 10, 0)] * 25)
    print('indicator probes passed')
