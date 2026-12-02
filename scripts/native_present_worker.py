"""Attribute queued wall time for successful native presents to observed submission-worker activity."""
import argparse
from collections import Counter
import heapq
import json
from pathlib import Path
import runpy

# Resolve the checked-in parser beside this file even in Python isolated mode.
_phase_reader = runpy.run_path(str(Path(__file__).with_name("native_present_phases.py")))
LIMIT = _phase_reader["LIMIT"]
read_phases = _phase_reader["read_phases"]
split_gap = _phase_reader["split_gap"]

CATEGORIES = (
    "run_same", "joined_same", "run_other_queue", "selection", "unfold", "park_empty",
    "park_untranslated", "park_mixed_or_unknown", "host_fence_wait", "host_relay_wait", "other", "park_fence", "park_memory", "unknown",
)
KEYS = ("present", "return_qpc", "title_frame", "previous_return_qpc", "enqueue_qpc", "consume_qpc", "status")
HEADER = ",".join(KEYS + CATEGORIES)
PARKS = ("park_empty", "park_untranslated", "park_mixed_or_unknown", "park_fence", "park_memory")
PARK_FIELDS = tuple(name + "_count" for name in PARKS) + ("park_timeouts", "longest_park_ticks")
HEADER_WITH_PARKS = HEADER + "," + ",".join(PARK_FIELDS)



def read_worker(path):
    rows = {}
    footer = None
    with path.open(encoding="ascii") as stream:
        header = stream.readline().rstrip("\r\n")
        has_counts = header == HEADER_WITH_PARKS
        if not has_counts and header != HEADER:
            raise ValueError("Unexpected worker header")
        clock = stream.readline().rstrip("\r\n").split(",")
        if len(clock) != 2 or clock[0] != "#qpc_frequency" or int(clock[1]) <= 0:
            raise ValueError("Invalid worker QPC frequency")
        for line in stream:
            if not line.endswith("\n"):
                break
            values = line.rstrip("\r\n").split(",")
            if footer is not None:
                raise ValueError("Unexpected data after worker footer")
            if values[0] == "#end":
                if len(values) != 3 or values[2] not in ("0", "1") or int(values[1]) < next(reversed(rows), 0):
                    raise ValueError("Invalid worker footer")
                footer = {"native_id_at_close": int(values[1]), "native_sample_lost": values[2] == "1"}
                continue
            end_ticks = len(KEYS) + len(CATEGORIES)
            if len(values) != end_ticks + (len(PARK_FIELDS) if has_counts else 0):
                raise ValueError("Invalid worker row")
            row = dict(zip(KEYS, values))
            number = int(row["present"])
            if not next(reversed(rows), 0) < number <= LIMIT:
                raise ValueError("Unordered or out-of-bounds worker present ID")
            status = row["status"]
            if status not in {"ok", "incomplete_history", "no_owner", "invalid_bounds", "missing_predecessor"}:
                raise ValueError("Unknown worker status")
            data = values[len(KEYS):end_ticks]
            if status == "missing_predecessor":
                if any(data):
                    raise ValueError("Lost predecessor has attributed work")
                row["ticks"] = None
            else:
                ticks = dict(zip(CATEGORIES, map(int, data)))
                if min(ticks.values()) < 0 or (status == "ok" and ticks["unknown"] != 0):
                    raise ValueError("Invalid worker tick counts")
                row["ticks"] = ticks
            row["parks"] = None
            extra = values[end_ticks:]
            if has_counts and status in ("ok", "incomplete_history"):
                parks = dict(zip(PARK_FIELDS, map(int, extra)))
                calls = sum(parks[name + "_count"] for name in PARKS)
                timed_calls = calls - parks["park_empty_count"]
                longest = parks["longest_park_ticks"]
                durations = [ticks[name] for name in PARKS]
                if (min(parks.values()) < 0 or calls > 4097 or parks["park_timeouts"] > timed_calls
                        or any((duration == 0) != (parks[name + "_count"] == 0) for name, duration in zip(PARKS, durations))
                        or any(parks[name + "_count"] > duration or parks[name + "_count"] * longest < duration
                               for name, duration in zip(PARKS, durations))
                        or longest > max(durations)):
                    raise ValueError("Inconsistent worker park observations")
                row["parks"] = parks
            elif any(extra):
                raise ValueError("Unavailable worker interval has attributed parks")
            rows[number] = row
    return rows, footer, int(clock[1])


def report(native, companion, worker, count=10, begin=None, end=None):
    if not 1 <= count <= 100 or (begin is None) != (end is None) or (begin is not None and not 0 <= begin < end):
        raise ValueError("Choose 1 to 100 gaps and a complete increasing QPC window")
    phases, phase_footer, phase_frequency = read_phases(companion)
    rows, footer, frequency = read_worker(worker)
    if phase_frequency != frequency or (footer is not None and phase_footer is not None and footer != phase_footer):
        raise ValueError("Phase and worker clocks or final native identities differ")
    totals = Counter({key: 0 for key in CATEGORIES})
    statuses = Counter()
    park_totals = Counter()
    longest_park_ticks = park_rows = 0
    worst = []
    previous_id = previous_tick = missing_native = invalid_gaps = queued = total_queue = 0
    first = None
    with native.open(encoding="ascii") as stream:
        if stream.readline().rstrip("\r\n") != "present,qpc_ticks":
            raise ValueError("Unexpected native present header")
        for line in stream:
            if not line.endswith("\n"):
                break
            number, tick = map(int, line.rstrip().split(","))
            if number <= previous_id or tick <= previous_tick:
                raise ValueError("Non-increasing native IDs or timestamps")
            if first is None:
                first = tick
            scope = previous_id != 0 and (begin is None or begin <= previous_tick < tick <= end)
            if number != previous_id + 1:
                missing_native += number - previous_id - 1
                invalid_gaps += int(scope)
            elif scope:
                current = phases.get(number)
                split = split_gap(previous_id, previous_tick, tick, phases.get(previous_id), current)
                if "unknown" in split:
                    invalid_gaps += 1
                elif "queue_residence" in split:
                    residence = split["queue_residence"]
                    queued += 1
                    total_queue += residence
                    row = rows.get(number)
                    status = row["status"] if row else "missing_worker_row"
                    if row and any(int(row[k]) != int(current[k]) for k in ("return_qpc", "title_frame", "enqueue_qpc", "consume_qpc")):
                        raise ValueError(f"Worker and phase timestamps differ for native present {number}")
                    if row and status not in ("missing_predecessor", "invalid_bounds") and int(row["previous_return_qpc"]) != previous_tick:
                        raise ValueError(f"Worker row identifies the wrong previous return at {number}")
                    if row is None or status in ("missing_predecessor", "invalid_bounds"):
                        ticks = {"unknown": residence}
                    else:
                        ticks = row["ticks"]
                        if sum(ticks.values()) != residence or (status == "no_owner" and ticks["unknown"] != residence):
                            raise ValueError(f"Worker durations do not partition queue residence at {number}")
                    totals.update(ticks)
                    statuses[status] += 1
                    parks = row["parks"] if row is not None else None
                    if parks is not None:
                        park_rows += 1
                        park_totals.update({key: parks[key] for key in PARK_FIELDS[:-1]})
                        longest_park_ticks = max(longest_park_ticks, parks["longest_park_ticks"])
                    item = (tick - previous_tick, number, residence, status, ticks, parks)
                    if len(worst) < count:
                        heapq.heappush(worst, item)
                    elif item[:2] > worst[0][:2]:
                        heapq.heapreplace(worst, item)
            previous_id, previous_tick = number, tick
    if begin is not None and (first is None or begin < first or end > previous_tick):
        raise ValueError("Native returns do not bracket the requested QPC window")
    if footer and footer["native_id_at_close"] < previous_id:
        raise ValueError("Worker footer precedes the final native ID")
    marked_ticks = total_queue - totals["unknown"]
    return {
        "qpc_frequency": frequency,
        "requested_window": [begin, end] if begin is not None else None,
        "queued_intervals": queued,
        "queue_residence_ticks": total_queue,
        "attributed_fraction_of_queue": marked_ticks / total_queue if total_queue else None,
        "worker_ticks": dict(totals),
        "worker_share_of_queue_pct": {
            key: round(100 * value / total_queue, 4) for key, value in totals.items()
        } if total_queue else {},
        "statuses": dict(statuses),
        "queued_rows_with_park_counts": park_rows,
        "observed_parks": (dict(park_totals) | {"longest_park_ticks": longest_park_ticks}) if park_rows else None,
        "unjoinable_native_gaps_in_window": invalid_gaps,
        "missing_native_ids_before_last": missing_native,
        "worker_footer": footer,
        "phase_footer": phase_footer,
        "worst_queued_native_gaps": [
            {
                "present": number,
                "native_gap_ms": duration * 1000 / frequency,
                "queue_residence_ms": residence * 1000 / frequency,
                "status": status,
                "observed_parks": parks,
                "worker_ms": {key: value * 1000 / frequency for key, value in ticks.items() if value},
            }
            for duration, number, residence, status, ticks, parks in sorted(worst, reverse=True)
        ],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("native", type=Path)
    parser.add_argument("phases", type=Path)
    parser.add_argument("worker", type=Path)
    parser.add_argument("--begin-qpc", type=int)
    parser.add_argument("--end-qpc", type=int)
    parser.add_argument("--count", type=int, default=10)
    args = parser.parse_args()
    print(json.dumps(report(args.native, args.phases, args.worker, args.count, args.begin_qpc, args.end_qpc), indent=2))
