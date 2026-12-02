# Where a storefront frame spends its time

These measurements are from two runs of `d2b9eaa` on a physical RTX 4090. Both used the same warm VIctory cache, Series S settings, DLSS Quality, a 60 FPS cap and frame generation off. One run used the normal eight-part submission batching setting. The other set `VICTORY_JOIN_PARTS=1`.

## After the transition

The same stationary storefront view lasted at least 30 seconds in each run. Seven pairs of screenshots matched the scene geometry. Native timings played no part in selecting the windows. The results cover 777 complete frame intervals with eight-part batching and 815 with single-part submission.

| Median wall time per frame, by stage | Eight parts | One part |
| --- | ---: | ---: |
| Preparing and sending submissions | 36.6 ms | 35.0 ms |
| ↳ Preparing command lists | 22.4 ms | 19.5 ms |
| ↳ ↳ Refreshing buffers and textures | 17.1 ms | 15.0 ms |
| ↳ ↳ Copies and fills | 1.8 ms | 1.2 ms |
| ↳ Preparing copies in graphics memory | 5.4 ms | 5.8 ms |
| ↳ Checking which memory pages changed | 3.1 ms | 3.3 ms |
| ↳ Handling CPU writes that overlap pending GPU writes | 2.1 ms | 1.5 ms |

Indented rows fall within the parent row. The renderer includes some refreshes in its copies-and-fills timer as well. Each entry is the median of 29 complete host reporting intervals, so adding the entries does not reconstruct an individual frame.

With eight-part batching, the renderer considered about 6,100 buffer refresh records per frame and found about 82% clean. Refresh time includes coordination with helper threads. Windows charged the submitting thread itself 25.4 ms of CPU time per present across this window. With single-part submission those figures were approximately 6,160 records, 82% clean and 24.3 ms of CPU. Both CPU values alone exceed the 20 ms frame budget. Per-stage CPU cycle collection can distinguish active work from time spent waiting for helpers.

## Crossing into the scene

| Native frame measurement | Eight parts | One part |
| --- | ---: | ---: |
| Stationary view, median | 37.19 ms | 35.97 ms |
| Stationary view, p99 | 58.26 ms | 45.71 ms |
| First four seconds at the storefront, p99 and maximum | 568.84 ms | 456.65 ms |
| Storefront presents in the slowest full second | 2 | 4 |
| Storefront median outside recorded pipeline waits of at least 20 ms | 55.72 ms | 64.70 ms |

The four-second windows start at the first automatically matched view of the exterior ramp. A visual review confirmed the ramp when intermediate frames missed the image matcher. The two windows contained 48 and 47 complete native intervals. At those sample sizes the nearest-rank p99 is the longest interval. Recorded pipeline waits covered 1.082 s and 0.750 s of the respective windows. The smaller worst stall in the one-part run coincided with less pipeline waiting and slower typical frames outside those waits. Repeated crossings are needed to establish the effect of batching. Every complete frame interval in both stationary windows and both transitions exceeded 20 ms.

## Reusing the buffer index and reducing refresh overhead

Build `9b37c82` reuses the buffer index when planning refreshes, uses a direct lookup for single-page freshness checks, and avoids worker-pool setup for empty or single-item dispatches. A paired RTX 4090 run compared it with `b7676c4` at identical settings. Both runs started with 2,225 portable pipeline keys, an empty native pipeline library and no translated shaders. Both enabled submission-cycle counters and sparse refresh sampling. The NVIDIA driver cache was uncontrolled.

| Matched scene | Baseline native p99 | Candidate native p99 |
| --- | ---: | ---: |
| Occupied common room, 15 seconds | 43.17 ms | 48.44 ms |
| A106 doorway, five seconds around the first weathering draw | 43.57 ms | 44.16 ms |
| Stationary storefront, 30 seconds | 50.04 ms | 46.48 ms |
| First four seconds at the storefront | 358.21 ms | 540.69 ms |

At the stationary storefront, seven camera checks matched and the median draw counts were 3,926 and 3,944. Native median frame time improved from 36.04 to 33.82 ms. Preparing the command lists took 19.55 and 17.10 ms per frame, respectively. The front-refresh planner used 2.84 and 1.94 million CPU cycles per frame. Refresh work within those lists took 14.55 and 12.60 ms of wall time. Every native frame in both stationary windows took more than 20 ms.

On entry, recorded pipeline waits covered 0.444 seconds of the baseline window and 1.472 seconds of the candidate window. Presents in the slowest full second fell from eight to one. Four guarded movement inputs reached the exterior in the baseline and five in the candidate. The camera and timing anchors align the recorded views. Each build has one run here, and the measurements do not establish a speedup across the route.

## The persistent player's cache

Two runs used the executables, settings and starting caches of the old and new local Series S players, each with a private checkpoint. The older player mapped a 19,229,388-byte native library and the newer one mapped a 19,669,506-byte library. Both loaded the same 2,300 pipeline keys. The timing probes and frame generation were off. The waitress and protagonist both rendered with normal facial skin in the opening of each run.

| Window | Native FPS, old → new | Native p99, old → new | Longest frame, old → new | Slowest full second, old → new |
| --- | ---: | ---: | ---: | ---: |
| First four seconds at the storefront | 14.50 → 16.75 | 358.23 → 143.34 ms | 358.23 → 143.34 ms | 9 → 13 presents |
| Stationary storefront, 30 seconds | 26.61 → 27.89 | 49.18 → 47.90 ms | 55.29 → 55.65 ms | 22 → 23 presents |
| Five minutes from the backward step in the cell | 25.99 → 29.70 | 60.81 → 52.00 ms | 99.76 → 196.08 ms | 15 → 17 presents |

The first row counts 58 and 67 presents in the four-second windows. Computing FPS from complete intervals inside the windows gives 14.42 and 16.61, respectively. Three logged pipeline waits of at least 20 ms covered 441.28 ms in the old run. The new run recorded zero such waits during the crossing. Its 143.34 ms worst frame still exceeded the 20 ms target.

The local shortcut was switched from `6a581ad` to `34d31af` after these measurements. All five movement inputs completed in the new run. In the old run the guard detected player activity after the third input, and later images showed the character beyond the doorway. These figures compare the two player configurations. Input history and native cache contents differed, and the 196 ms frame in the newer run remains a regression for this comparison.

## Contention during buffer refresh

On the RTX 4090, `f9bc458` and `ce2d109` ran the same five inputs with the same native cache, driver and timing settings. When a buffer range contained no unknown holes, `ce2d109` kept the write-watch mutex between two metadata checks. Although it approximately halved the number of acquisitions on the stationary storefront, the remaining acquisitions took longer there. The default gives other threads an opportunity to acquire the mutex between checks. Set `VICTORY_REUSE_GUARD_LOCK=1` to repeat the alternative.

| Matched window | Baseline p99 | Retained-lock p99 | What changed |
| --- | ---: | ---: | --- |
| A106 doorway | 47.39 ms | 49.67 ms | Both runs reached the same 64-pipeline event. |
| First four seconds of the storefront | 232.61 ms | 183.40 ms | Both runs completed 12 frames in their slowest second. Pipeline waits covered 79 and 156 ms of the windows. |
| Stationary storefront, 30 seconds | 52.95 ms | 61.89 ms | Sampled large refreshes fell from 2.03 to 1.02 acquisitions per guard request. Time spent acquiring the mutex rose from 108 to 119 µs per request. |
| Five-minute route | 50.85 ms | 49.62 ms | Average native FPS rose from 29.31 to 29.69. The slowest full second fell from 19 to 17 presents. |

The acquisition count measures a change in work. It does not determine how long an individual frame waited. The measurements describe one paired RTX 4090 trial and both runs missed the 20 ms target.

## Following one native present

On Windows, set both `VICTORY_NATIVE_PRESENT_TIMES=1` and `VICTORY_NATIVE_PRESENT_PHASES=1` in a fresh recording directory. The existing native return trace keeps its two columns. Its optional companion, `nvidia-native-present-phases.csv`, covers successful native present IDs 1 through 65,536. Both use the existing writer and the same QPC sample taken under the presenter lock immediately after a successful DXGI return.

Each companion row follows that call from guest entry, through queue insertion and consumption when queued, to host preparation and the actual DXGI call. A two-plane fallback carries its original timestamps through the retry. Host-only calls have title frame zero. Unavailable timestamps and inapplicable queue phases have value `-1`. A guest request that never produces a successful native present receives no native ID. The optional footer reports the last native ID at shutdown and whether a native timestamp was lost. A forced exit can leave an incomplete tail.

Run `python scripts/native_present_phases.py nvidia-native-presents.txt nvidia-native-present-phases.csv`. For a separately verified scene, supply both `--begin-qpc` and `--end-qpc`. The report partitions complete gaps in ticks, clipping work that started before the previous return. The time before guest entry can contain unrelated work. The queue interval includes time spent waiting for preceding work. The timestamps measure wall time; they do not identify which thread was running or prove a GPU stall. Missing native IDs, skipped or reordered title frames, and missing phases preclude a complete phase attribution.

On the physical RTX 4090, `92888c1` placed a timestamp on the same present at guest entry, insertion in the emulator queue, removal from the queue, host preparation, and the DXGI call and return. The configuration used Series S, a 60 FPS cap, DLSS Quality, 2,300 warm-start keys and no frame generation.

| Focused window | Complete native intervals | Native p99 | Share of interval time between enqueue and dequeue | Longest native interval | DXGI call within that interval |
| --- | ---: | ---: | ---: | ---: | ---: |
| Five minutes from the cell movement | 8,814 | 48.71 ms | 98.97% | 105.56 ms | 0.22 ms |
| First four seconds at the storefront | 61 | 136.69 ms | 99.04% | 136.69 ms | 0.18 ms |
| Matched stationary storefront, 30 seconds | 831 | 53.45 ms | 98.41% | 67.57 ms | 0.20 ms |

The five-minute route averaged 29.38 native FPS and the slowest full second had 17 presents. Four movement inputs were sent. The fifth was skipped after the character passed the doorway. At the storefront, 136.41 ms of the longest interval elapsed while that present was in the emulator's submission queue. Earlier command-list preparation, dependency waits, scheduling delays and GPU work can all overlap this span. The phase totals locate where frame delivery fell behind and leave those contributors to be measured separately.

### Time occupied by the submission worker

With both native timing switches on, `VICTORY_NATIVE_PRESENT_WORKER=1` writes `nvidia-native-present-worker.csv` beside the existing files. The submission worker keeps the last 4,096 activity transitions in memory. The existing asynchronous writer emits one summary per successfully returned queued present, up to the same 65,536 native-ID limit. It records no per-command events on disk.

For each queued present, the accounting starts at the later of its enqueue and the previous successful native return. It ends when the worker removes that present. A queue interval that already ended before the previous return contributes zero ticks. `run_same` and `joined_same` cover the worker's wall time inside the host submission calls for that queue. `run_other_queue` records submissions from another queue on the same worker. The recorded fence-event and relay-condition wait calls have their own columns. Other synchronization inside a host submission remains in its inclusive wall time. These measurements include preemption and do not establish GPU execution time or a data dependency.

`selection` includes looking for ready work, checking gates and deciding which submissions can join. `unfold` covers expanding translated lists into queue jobs. Parked time is the duration of a real wait on the lane's condition variable. The recorded reason is the last observed set of unmet queue heads (fence, memory value, untranslated lists, or mixed/unknown), or an empty queue when the wait began. A fence check that already succeeded records no parked time. Notifications, scheduler wake-up and reacquisition of the mutex can contribute to the wait duration.

A later present whose only restriction is staying behind older work supplies no fence, memory value or untranslated-list condition. The worker classifies a stalled poll using the actual unmet conditions, counting repeated heads of one kind as that kind. Distinct kinds, an uninspectable condition or no observed condition remain mixed/unknown. A ready or forced job that runs without parking contributes no parked time.

New worker rows append five counts (one per park reason), the number of timed waits that actually returned a timeout by the end of the interval, and the longest clipped park in QPC ticks. Only observed parks with positive overlap count. A park already underway at the lower bound counts once; its duration is clipped to the same bounds as before. With partial history these statistics describe only the retained spans. The reader accepts older duration-only files and reports their park counts as unavailable. Their mixed/unknown time retains the classification made at capture.

Run `python scripts/native_present_worker.py nvidia-native-presents.txt nvidia-native-present-phases.csv nvidia-native-present-worker.csv`, optionally with `--begin-qpc` and `--end-qpc`. The reader cross-checks native IDs, title-frame continuity and QPC marks before summing queued time. Lost or overwritten history is unknown. Gaps with incomplete native or phase records are counted separately. A missing footer leaves the recording tail unverified.

On the physical RTX 4090, an instrumented run on `b041f0c` accounted for the full queue interval of all 8,311 consecutive native gaps on the five-minute route. The worker spent 72.82% of that queued time executing joined submissions from the present's queue, 21.80% executing submissions from other queues, and 5.17% selecting and unfolding work. The native p99 was 51.79 ms. These are inclusive submission times, so helper work and scheduling delays can be part of them.

The first four seconds on the storefront ramp had a different mix. The worker spent 44.35% of queued time executing joined submissions on the same queue, 13.74% executing other-queue work, and 38.99% in an observed wait with mixed or unidentified conditions. That wait contributed 40.03 ms of the 100.00 ms longest frame. Neither a recorded pipeline wait nor an emulator read of at least 20 ms overlapped that frame. Across a matched stationary 30-second view, mixed or unidentified parked time returned to 0.66% of queued time. Its single longest native frame still spent 165.32 ms parked. An independently logged shadow-pipeline wait overlapped 198.29 ms of that 210.30 ms frame. The park and the pipeline wait were concurrent.
