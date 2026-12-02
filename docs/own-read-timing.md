# Timing emulator file reads

On Windows, set `VICTORY_OWN_READ_TIMING=1` alongside `VICTORY_NATIVE_PRESENT_TIMES=1`
and include `victory_hle::own_read_timing=info` in `VICTORY_LOG`. A missing clock,
log target or observer thread leaves ordinary reads available. The observer uses
the existing log sink and the same QPC ticks as native presents.

| Kind | Measured call |
| --- | --- |
| 0 | DirectStorage positioned file read |
| 1 | DirectStorage overlapped read, including its existing completion wait |
| 2 | DirectStorage direct read, including sector alignment and any bounce-buffer copy |
| 3 | HLE Win32 `ReadFile` with a null overlapped argument |
| 4 | HLE Win32 `ReadFile` with a non-null overlapped argument, through return from issuance |

Rows contain numeric fields only. The DirectStorage end timestamp follows the read routine and precedes decompression. A partial success carries its actual byte count, and an EOF success can return zero. Win32 counts are unknown because the observer does not inspect the caller’s output pointer. A pending Win32 result measures issuance. It provides no asynchronous completion timestamp.

Each `own_read_timing` JSON record has a sequence number. The start record supplies QPC frequency and limits. Exact slow records describe calls lasting at least 20 ms. Periodic summaries count all accepted completions by kind, including shorter calls. Completion order can differ from start order. The reader submits fixed-size events to a 4,096-entry queue without waiting for capacity. A background thread formats and logs them. The session allows 900 seconds, 512 exact slow rows, 2,048 total records, and 2 MiB of structured payload before logging prefixes.

For a gap between two native presents, clip the slow call intervals to the gap and take their union. Concurrent waits must be counted once. This is overlap with an emulator read call. File-cache hits, scheduling, and some buffer copies can contribute to that wall time. CRT or mapped I/O, asynchronous Win32 completion, decompression, and time waiting to dequeue a DirectStorage request are outside these intervals.

Check the sequence, lost queue or clock counts, suppressed slow rows, and the stop record before interpreting missing evidence. An in-flight count at stop includes unresolved reads or queued events awaiting the writer. A forced process exit may leave no footer. Even a complete summary with no exact slow overlap leaves short overlapping reads possible.
