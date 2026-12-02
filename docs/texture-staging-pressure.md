# Measuring texture staging under Windows commit pressure

The 2026-11-27 16:37, 17:17 and 17:33 RTX 4090 runs logged 99, 191 and
58 MiB of live texture upload footprints, respectively, when host pressure
first triggered. The 16:37 process later reached 36,935,729,152 private bytes
with 2,774,454,272 bytes of system commit available. Those samples occurred
at different times. They leave the contribution of retained texture upload
storage at the reserve crossing unresolved.

The normal build logs `texture staging at host memory pressure` on the
first available sweep after pressure begins, then at most every five seconds.
The sweep skips a busy pool. Byte counts are sampled before that sweep frees
empty blocks.

| Log field | Interpretation |
| --- | --- |
| `pool_bytes` | Capacity of allocated 64 MiB upload blocks. |
| `leased_bytes` | Aligned ranges still held by their owners. |
| `resting_bytes` | Returned ranges awaiting the pool's reuse delay. |
| `free_bytes` | Reusable ranges, including every fully empty block. Leased, resting and free sum to capacity. |
| `empty_block_bytes` | Subset of free bytes in wholly empty blocks. |
| `released_by_sweep_bytes` | Block capacity released by this sweep, including pieces whose delay just expired. |
| `standalone_footprint_bytes` | Requested bytes for live standalone staging objects, outside the pool. Driver alignment and residency require separate measurement. |
| `cache_only_footprint_bytes` | Footprints with a single reuse-table owner across pooled and standalone staging. This overlaps the fields above. A missing field indicates a busy table. |
| `cpu_read_scratch_capacity_bytes` | Capacity of per-thread CPU buffers used to read texture data before detiling. |

For a matched hardware run, build this revision and its parent using the
same profile. Record both Git revisions, executable hashes, driver version
and starting OS commit headroom. Use the same save manifest, guest console
profile, DLSS mode, resolution, frame generation setting and cache state.
Keep the Windows memory settings and 3 GiB commit reserve in place.

Repeat the same route and throttle input for each binary. Record stationary
afloat and driving intervals independently using native present timestamps.
Match the capture state between builds. Join staging samples to external
private-byte and system-commit samples by PID and UTC. Report peak private
bytes, minimum available commit, seconds from driver control to reserve or
route end, and native frame count, FPS and p95 frame time per interval.
Compare memory at the same route landmarks. Report failure to reach driver
control or an early reserve crossing explicitly. Series S and Series X each
need their own baseline.

Sustained empty capacity or table-only footprints can identify candidates
for retention changes. Partial free space shares blocks with live or
resting ranges. The counters establish neither per-range GPU completion nor
relay completion and cannot authorize reuse. The optional upload-ahead
worker publishes its batch only after a successful copy and a fence
observation at or beyond the requested value. Device removal or an
unconfirmed copy goes to the host GPU failure reporter with the batch
still held.
