"""Partition the largest native present gaps using timestamps carried by the completed title presents."""

import argparse
import csv
import heapq
import json
from collections import Counter
from pathlib import Path

HEADER = "present,return_qpc,title_frame,path,guest_qpc,enqueue_qpc,consume_qpc,host_qpc,dxgi_qpc,fallbacks"
LIMIT = 65_536


def split_gap(previous_id, previous_tick, returned, previous, current):
    """Only the portion of each phase inside this native gap counts."""
    unknown = {"unknown": returned - previous_tick}
    if previous is None or current is None:
        return unknown
    if (int(previous["present"]) != previous_id or int(current["present"]) != previous_id + 1
            or int(previous["return_qpc"]) != previous_tick or int(current["return_qpc"]) != returned):
        return unknown
    title = int(current["title_frame"])
    if current["path"] not in ("direct", "queued") or int(previous["title_frame"]) <= 0 or title != int(previous["title_frame"]) + 1:
        return unknown

    fields = [("before_guest_entry", "guest_qpc")]
    if current["path"] == "queued":
        fields += [("guest_to_enqueue", "enqueue_qpc"), ("queue_residence", "consume_qpc"), ("worker_to_host", "host_qpc")]
    else:
        if current["enqueue_qpc"] != "-1" or current["consume_qpc"] != "-1":
            return unknown
        fields.append(("guest_to_host", "host_qpc"))
    fields += [("host_preparation", "dxgi_qpc"), ("dxgi_present", "return_qpc")]
    ticks = [int(current[key]) for _, key in fields]
    if min(ticks) < 0 or ticks != sorted(ticks):
        return unknown

    result = {}
    begin = previous_tick
    for (name, _), tick in zip(fields, ticks):
        end = max(begin, tick)
        result[name] = end - begin
        begin = end
    return result


def read_phases(path):
    rows = {}
    footer = None
    frequency = None
    with path.open(encoding="ascii") as stream:
        if stream.readline().rstrip("\r\n") != HEADER:
            raise ValueError("Unexpected phase header")
        for line in stream:
            if not line.endswith("\n"):
                break
            if footer is not None:
                raise ValueError("Unexpected data after phase footer")
            if line.startswith("#qpc_frequency,"):
                if rows or frequency is not None:
                    raise ValueError("Unexpected clock metadata")
                frequency = int(line.rstrip().split(",")[1])
                if frequency < 0:
                    raise ValueError("Invalid QPC frequency")
                continue
            if line.startswith("#end,"):
                _, number, lost = line.rstrip().split(",")
                if lost not in ("0", "1"):
                    raise ValueError("Invalid loss flag")
                footer = {"native_id_at_close": int(number), "native_sample_lost": lost == "1"}
                continue
            values = next(csv.reader([line]))
            if len(values) != 10:
                raise ValueError("Invalid phase row")
            row = dict(zip(HEADER.split(","), values))
            number = int(row["present"])
            if not 0 < number <= LIMIT or number <= next(reversed(rows), 0):
                raise ValueError("Unordered or out-of-bounds phase IDs")
            rows[number] = row
    return rows, footer, frequency


def report(native, companion, count=10, begin=None, end=None):
    if not 1 <= count <= 100:
        raise ValueError("Choose 1 to 100 gaps")
    if (begin is None) != (end is None) or (begin is not None and not 0 <= begin < end):
        raise ValueError("Supply a complete increasing QPC window")
    phases, footer, frequency = read_phases(companion)
    first = None
    gaps = []
    complete_gaps = 0
    phase_ticks = Counter()
    previous_id = previous_tick = 0
    missing = unknown = discontinuities = matched = 0
    with native.open(encoding="ascii") as stream:
        if stream.readline().rstrip("\r\n") != "present,qpc_ticks":
            raise ValueError("Unexpected native present header")
        for line in stream:
            if not line.endswith("\n"):
                break
            number, tick = map(int, line.rstrip().split(","))
            if number <= previous_id or tick <= previous_tick:
                raise ValueError("Nonmonotone native present sequence")
            if first is None:
                first = tick
            current = phases.get(number)
            if current is not None and int(current["return_qpc"]) != tick:
                raise ValueError("Native and phase timestamps disagree")
            matched += current is not None
            if number != previous_id + 1:
                missing += number - previous_id - 1
                discontinuities += 1
            elif previous_id and (begin is None or begin <= previous_tick < tick <= end):
                parts = split_gap(previous_id, previous_tick, tick, phases.get(previous_id), current)
                complete_gaps += 1
                phase_ticks.update(parts)
                unknown += "unknown" in parts
                # Use the native ID to break duration ties before comparing the dict.
                entry = (tick - previous_tick, number, previous_tick, parts)
                if len(gaps) < count:
                    heapq.heappush(gaps, entry)
                else:
                    heapq.heappushpop(gaps, entry)
            previous_id, previous_tick = number, tick
    if begin is not None and (first is None or begin < first or end > previous_tick):
        raise ValueError("Requested window extends outside the native trace")
    tail = sum(n > previous_id for n in phases)
    if matched + (tail if footer is None else 0) != len(phases):
        raise ValueError("Phase file includes a return absent from this native trace")
    if footer is not None and footer["native_id_at_close"] < previous_id:
        raise ValueError("Phase footer precedes the final native ID")
    return dict(qpc_frequency=frequency, requested_qpc_window=[begin, end] if begin is not None else None, last_native_id=previous_id, phase_rows=matched, unmatched_phase_tail=tail, native_ids_missing_before_last=missing,
                discontinuities=discontinuities, complete_gaps_in_window=complete_gaps,
                phase_ticks_in_window=dict(phase_ticks), unknown_complete_gaps=unknown, phase_limit=LIMIT, footer=footer,
                largest_gaps=[dict(end_present=num, begin_qpc=start, end_qpc=start+duration,
                                   fallbacks=int(phases[num]["fallbacks"]) if num in phases else None,
                                   duration_ticks=duration, phase_ticks=parts)
                              for duration, num, start, parts in sorted(gaps, reverse=True)])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("native", type=Path)
    parser.add_argument("companion", type=Path)
    parser.add_argument("--count", type=int, default=10)
    parser.add_argument("--begin-qpc", type=int)
    parser.add_argument("--end-qpc", type=int)
    args = parser.parse_args()
    print(json.dumps(report(args.native, args.companion, args.count, args.begin_qpc, args.end_qpc), indent=2))
