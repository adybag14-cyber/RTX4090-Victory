# VIctory RTX 4090

A Windows Xbox Series compatibility layer focused on the desktop GeForce RTX 4090. The project aims for stable rendering, responsive controls and sustained 60 and 120 rendered frames per second. Those rates are development targets. Bring your own compatible title files.

## Build and play

Install the Windows x64 MSVC tools, Windows SDK and Rust toolchain specified in `rust-toolchain.toml`. From PowerShell in the repository, build the release executable and launch your local title.

```powershell
cargo build --release --locked -p victory
.\target\release\victory.exe play 'D:\Games\MyDump\game_scarlett_master.exe' --rtx4090 --native-fps 60
```

Use `--native-fps 120` for a 120 FPS cap. Either native cap keeps frame generation off and sets both the emulator clock and the supported title's frame-rate and simulation-step settings. At 120 FPS the emulated display also offers a 120 Hz mode. The launch log reports how many title settings matched this build. A double-click on Windows starts the 4090 profile with a 60 FPS cap when the program can find the title. Available rendering throughput determines the delivered rate.

The 4090 profile selects the local hardware adapter for both D3D12 and NVIDIA Streamline. Its initial lighting setting uses the indirect-light estimate. Select `--lighting ray-traced` for the title's own BVH and traversal passes, or `--lighting estimate` to request the estimate explicitly. DLSS Super Resolution requires NVIDIA's runtime. `victory get-dlss` obtains the optional files from NVIDIA. The title's upscaler is available without them. [DLSS details](docs/dlss.md)

Inspect the effective launch settings without starting the game or loading a graphics device.

```powershell
.\target\release\victory.exe play --rtx4090 --native-fps 120 --print-settings
```

## Controls and rendering

- On the keyboard stand-in, **W/A/S/D** operate the left stick, **I/J/K/L** the right stick, and **R** or **H** clicks the right stick. **C** applies the right trigger and accelerates the boat. **A/D** steer it.
- The launcher keeps shader writeback to large write-combined buffers enabled so subsequent CPU reads and aliases can see the data. The 4090 profile runs decal-heap compaction. The heat-haze pass remains excluded by default because it can smear blocks of pixels.
- The renderer starts 23 character pipelines when the title creates them, including skinning, blend shapes, movement data and meshlet culling. The older cold path could drop their first dispatch while the host driver compiled them. Check the face, hair and collar in both the opening cinematic and the cell when testing a new profile.
- The renderer also prepares the BC7 texture compressor used by the opening diner scene. In five cold captures with a red checker pattern on the waitress's face, the compressor finished 26–30 seconds after first use. In a cold RTX 4090 trial of `084ef47`, it was ready 41.0 seconds before first use and her face rendered with normal skin. The trial began with zero learned keys and an empty native pipeline library. The protagonist's face was darker and patchier in the next close-up than in the comparison captures. That shading issue remains open.

  A subsequent pair of cold runs on the same executable toggled only BC7 prewarming. The first recorded compressor dispatch followed the compositor write by 250.1 ms with prewarming off and 0.53 ms with it on. Both dispatches reached the graphics queue and both runs rendered normally shaded faces. This confirms earlier command availability. The red checker and the dark cheek are intermittent, so these runs cannot guarantee either symptom is eliminated.
- You can export the pipeline keys from a completed run and use them to start compilation earlier in an empty cache. The full native cache and a list of keys seed different amounts of work. [Pipeline recipes](docs/pipeline-recipes.md)

## Performance evidence

At the A106 barred entrance, the title first requested 64 tiled-weathering pipelines in 31 ms. It had created all 64 during loading more than four minutes earlier. On the physical RTX 4090 the following Series S measurements cover one second before that first request through four seconds after it, at a 60 FPS cap with DLSS Quality and frame generation off. The observer captured the game window in each run. Pipeline caches in this table refer to VIctory's own files. The driver cache was uncontrolled.

| A106 transition | Ready before first use | Rendered FPS | P99 frame | Longest frame | Slowest full second |
| --- | ---: | ---: | ---: | ---: | ---: |
| Cold `7210c47` | 0 / 64 | 24.28 | 535.90 ms | 544.07 ms | 3 frames |
| Warm replay, same executable | 64 / 64 | 32.93 | 37.39 ms | 38.22 ms | 31 frames |
| Cold `0b48ce9`, creation-time weathering compilation | 64 / 64 | 33.23 | 39.16 ms | 41.85 ms | 31 frames |

Each measurement reached the same 64 first binds at the same corridor entrance. The new cold run removed the half-second stall there. Other scene entries still have first-use waits, and steady frame preparation remains above the 20 ms playability budget.

The payday-advance storefront test starts when the exterior walkway becomes fully visible and spans four seconds. These cold Series S runs used DLSS Quality on the physical RTX 4090 with frame generation off. FPS counts all native presents in the fixed window. P99 uses the complete frame intervals within it.

| Storefront build | Native presents | FPS | P99 frame | Slowest full second | Time overlapping pipeline waits ≥20 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| `6068ffa`, original observation | 13 | 3.25 | 420.83 ms | 2 frames | 3.88 s |
| `5a4d824`, repeat control | 16 | 4.00 | 493.32 ms | 3 frames | 3.73 s |
| `d2b9eaa`, storefront prewarming | 28 | 7.00 | 574.33 ms | 2 frames | 2.25 s |
| `6a581ad`, related vehicle materials prepared on first use | 46 | 11.50 | 329.95 ms | 8 frames | 0.88 s |
| `2fdaf8d`, five additional states prepared during loading | 48 | 12.00 | 452.81 ms | 4 frames | 0.86 s |

In the repeat control, waits on three of the eleven targeted states covered 2.14 seconds. The candidate recorded zero long waits on those eleven. A vehicle-livery pipeline accounted for 500 ms of its longest frame. Over five minutes of camera movement and mission progression, the control and candidate averaged 29.99 and 30.34 FPS, with p99 frame times of 52.07 and 57.15 ms. Both remain above the 20 ms playability budget.

In the next cold run, an earlier vehicle draw triggered compilation of seven sibling states. The title used the previously blocking vehicle-livery state at the storefront with no recorded wait of 20 ms or more. Seven waits on five other states still overlapped the four-second crossing. The five-minute route averaged 29.54 FPS with a 53.22 ms p99 and one present in the slowest full second. The automated route omitted its final forward input because the character had already passed the expected doorway.

Build `2fdaf8d` prepared those five additional states during loading. The title requested all five in each run. Their seven waits in the earlier crossing became zero recorded waits of 20 ms or more in the new run. Four different states then accounted for the recorded waits, led by a particle pipeline that blocked for 418 ms of the longest frame. The five-minute route averaged 30.28 FPS, with a 54.97 ms p99 and one present in the slowest full second. Both cold tests reached the exterior. The first-use ledger confirms that the vehicle-livery state was requested only in the earlier of these two runs.

In a warm, stationary view of the same storefront, preparing command lists took 22.4 ms per frame with the usual batching settings. Refreshing buffers and textures accounted for 17.1 ms of that time. [Frame-time breakdown and batching comparison](docs/rtx4090-frame-times.md)

At `7210c47`, the opening gray-hoodie close-up rendered with intact facial skin, eyes, mouth and neck on the RTX 4090 with a 120 FPS cap and an empty VIctory cache. The cell character rendered correctly too. All 23 prioritized pipelines were ready 30 to 77 seconds before their first requests. The NVIDIA driver cache was uncontrolled.

That Series X run delivered **28.52 rendered FPS over 69.10 seconds** in the cell with Yolanda, with a 34.40 ms median and 39.73 ms 95th percentile. It used DLSS Quality, estimated lighting and no frame generation. Window capture was active and the camera and HUD changed during the interval. The run subsequently entered the hallway and reached the common-room doorway before the 3 GiB Windows commit reserve closed it.

On this fork at `79e89e9`, a warm Series X cell on the physical RTX 4090 delivered **25.80 rendered FPS over 71.98 seconds**, with 1,857 native frame intervals, a 38.19 ms median and a 43.68 ms 95th percentile. The run used estimated lighting, DLSS Quality at 1706×960 to 2560×1440, and frame generation off. A camera turn showed the character's head and neck attached. A forward step hit a 493 ms frame-time spike. The run subsequently closed when system commit headroom fell below 3 GiB.

The same executable on a cold cache still showed detached eyes and teeth, although the three prioritized skinning pipelines were ready before first use. That cell sample delivered 23.78 FPS over 71.95 seconds. The camera framing changed during the measurement, so the two rates cannot isolate a cache speedup. Native 60 and 120 FPS remain open targets.

These are baseline results from this fork's NVIDIA-based predecessor on a Ryzen 9 7950X3D and RTX 4090. Each figure counts rendered title presents with frame generation disabled. Scene, console profile and lighting affect the result.

| Gameplay sample | Rendered FPS | 95th-percentile frame |
| --- | ---: | ---: |
| Warm Series X cell with complete character, DLSS Quality and estimated lighting | 22.21 | 53.75 ms |
| Series S boat afloat for 216.5 seconds | 33.48 | 37.26 ms |
| Series S boat under throttle and steering for 85.5 seconds | 27.42 | 43.48 ms |

The boat reached the package marker and responded to steering. Sustained 30 FPS through the complete route is the first performance milestone. Character geometry, water lighting, streaming hitches and host memory use remain under investigation. An optional per-title-present timing log can be enabled with `VICTORY_NATIVE_PRESENT_TIMES=1` from a fresh writable working directory.

The playability target is a **99th-percentile rendered frame time of 20 ms or less** through scene changes, equivalent to 50 FPS at that percentile. Record the worst frame and slowest full one-second window alongside it. A single long stall can fall outside the percentile on a long run. Use gameplay timestamps from the native present recording and the QPC frequency of the recording PC.

```powershell
python scripts/native_frame_times.py nvidia-native-presents.txt --qpc-frequency $frequency --start-qpc $sceneStart --end-qpc $sceneEnd
```

With native timing enabled, the renderer also logs pipeline waits of at least 20 ms at the `victory_gpu::pipeline::make=info` level. Each record identifies the full pipeline key, its final status and the wait's start and end on the native present clock. Waits on different threads can overlap.

To profile CPU work on the thread that submits command lists, set `VICTORY_SUBMIT_CYCLES=1` and enable `victory_gpu::host=info` logging. Each frame-report interval includes million CPU cycles per rendered frame for planning, list preparation, snapshots, copies and submission. The three fields starting with `within_list_` break down work already counted in `list_steps`. The counters exclude helper threads, time acquiring the submission lock and work after sending. Use the adjacent wall-time report to identify waiting. CPU cycles depend on processor frequency. Collection is off by default.

## Credits and license

This fork starts from fxceless's NVIDIA-based revision. The loader, Xbox runtime, shader translator, D3D12 backend and NVIDIA integration derive from the work of Marvisak, trustno1-coder, fxceless and their contributors. The source is GPL-3.0-or-later. Game files and NVIDIA's proprietary runtime are distributed separately by their respective owners. [Inherited project documentation and credits](README-fxceless.md) · [License](LICENSE) · [Asset policy](docs/asset-policy.md)
