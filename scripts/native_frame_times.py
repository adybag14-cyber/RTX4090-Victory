"""Measure rendered frame times from VIctory's native present recorder."""

import argparse
from bisect import bisect_left, bisect_right
import json
from pathlib import Path


def read_window(path, start, end):
    if start is not None and end is not None and start >= end:
        raise ValueError("start must precede end")
    ticks = []
    previous = None
    first_tick = None
    with path.open(encoding="ascii") as stream:
        if stream.readline().rstrip("\r\n") != "present,qpc_ticks":
            raise ValueError("expected present,qpc_ticks header")
        for line in stream:
            if not line.endswith("\n"):
                break  # The recorder may still be writing its last row.
            fields = line.rstrip("\r\n").split(",")
            if len(fields) != 2 or not all(field.isdecimal() for field in fields):
                raise ValueError("invalid native present row")
            number, tick = map(int, fields)
            if previous and (number <= previous[0] or tick <= previous[1]):
                raise ValueError("present numbers and QPC ticks must increase")
            if first_tick is None:
                first_tick = tick
                if start is not None and start < first_tick:
                    raise ValueError("recording does not cover the requested QPC window")
            if (start is None or start <= tick) and (end is None or tick <= end):
                if ticks and number != previous[0] + 1:
                    raise ValueError("missing native present sample inside the requested window")
                ticks.append(tick)
            previous = number, tick
            if end is not None and tick >= end:
                break
    if (start is not None and (first_tick is None or first_tick > start)
            or end is not None and (previous is None or previous[1] < end)):
        raise ValueError("recording does not cover the requested QPC window")
    if len(ticks) < 2:
        raise ValueError("at least two native presents are required")
    return ticks


def slowest_second(ticks, frequency):
    # A half-open window [start, start+frequency) can lose a present only
    # just after its timestamp. Also test the first complete window.
    last_start = ticks[-1] - frequency
    if last_start < ticks[0]:
        return None
    fewest = bisect_left(ticks, ticks[0] + frequency)
    worst_start = ticks[0]
    right = fewest
    for index, tick in enumerate(ticks):
        start = tick + 1
        if start > last_start:
            break
        while right < len(ticks) and ticks[right] < start + frequency:
            right += 1
        count = right - (index + 1)
        if count < fewest:
            fewest, worst_start = count, start
    return {"presents": fewest, "start_qpc": worst_start, "end_qpc_exclusive": worst_start + frequency}


def summarize(ticks, frequency, target):
    if frequency <= 0 or target <= 0:
        raise ValueError("QPC frequency and target FPS must be positive")
    deltas = [b - a for a, b in zip(ticks, ticks[1:])]
    ordered = sorted(deltas)
    count = len(deltas)
    percentile = ordered[(99 * count + 99) // 100 - 1]
    worst_index = deltas.index(ordered[-1])
    return {
        "intervals": count, "seconds": (ticks[-1] - ticks[0]) / frequency,
        "rendered_fps": count * frequency / (ticks[-1] - ticks[0]),
        "p99_frame_ms": 1000 * percentile / frequency, "fps_at_p99": frequency / percentile,
        "target_fps": target, "target_frame_ms": 1000 / target,
        "frames_over_budget": count - bisect_right(ordered, frequency // target),
        "p99_meets_target": percentile * target <= frequency,
        "worst_frame": {"ms": 1000 * ordered[-1] / frequency,
                        "start_qpc": ticks[worst_index], "end_qpc": ticks[worst_index + 1]},
        "slowest_full_second": slowest_second(ticks, frequency),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recording", type=Path)
    parser.add_argument("--qpc-frequency", type=int, required=True, help="counter ticks per second on the recording PC")
    parser.add_argument("--start-qpc", type=int, help="first eligible timestamp in the scene")
    parser.add_argument("--end-qpc", type=int, help="last eligible timestamp in the scene")
    parser.add_argument("--target-fps", type=int, default=50)
    args = parser.parse_args()
    try:
        ticks = read_window(args.recording, args.start_qpc, args.end_qpc)
        result = summarize(ticks, args.qpc_frequency, args.target_fps)
    except (ValueError, OSError) as error:
        parser.exit(1, f"native frame times: {error}\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
