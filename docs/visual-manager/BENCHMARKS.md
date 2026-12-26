# Phase 0 verification and performance

The pre-change baseline was `88e1a60cb2db848c83bc4ef826d892c111c91b02`. Local observations are from macOS 27.3 (26C62), arm64, Apple M5 (10 cores), 16 GB memory, Xcode 27.3, Node 26.13.0, pnpm 10.32.1, Vitest 4.1.11, Vite 7.3.6, Tauri 2.11.6 and FFmpeg 9.1. The legacy suite used Rust 1.96.1, the GPUI build used stable Rust 1.100.1, and the standalone core ran on both via its library and app builds.

| Check | Baseline | Phase 0 |
| --- | --- | --- |
| `pnpm install --offline --frozen-lockfile` | Existing modules and a populated offline store were available. | Clean isolated install passed for all 898 packages using the pnpm 10 cache. The frozen lockfile was unchanged. |
| `pnpm lint`, `pnpm lint:apply` | 182 files, passed | 182 files, passed. No automatic fixes. |
| `pnpm test` | 188 passed across 24 files | 188 passed across 24 files |
| `pnpm run build` | Passed, existing Vite chunk-size warning | Passed with the same warning |
| `pnpm test:e2e` | Vite bind to `127.0.0.1:1420` denied before tests | Same local blocker. Draft CI must verify the changed assertions. |
| `pnpm bench:check` | Passed the stable benchmark gate | Passed the same gate, with committed baselines unchanged |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --all-targets --all-features` | Passed | Passed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml` | 34 Rust library tests passed, 1 failed on sub-second thumbnail generation. The media smoke also hit an IPC preview-save denial. | With `--no-fail-fast`, 37 test cases passed and 2 failed. The failures were the sub-second thumbnail and IPC stale-generation preview save. The latter explicitly reported cache-write `EPERM`. |
| `pnpm test:desktop` | Built the macOS Tauri test binary. Vite bind denied before desktop tests. | Requires a host with loopback access and a normal desktop session. |
| `pnpm test:media:smoke` | 19 gates passed, 4 failed and 4 were not run. IPC failed on the cache-save denial. The tracked clips and synthetic fault fixtures were used. | Media IPC and failure-injection logic were outside the product rename. Repeat the smoke suite with writable application cache and run the larger corpus when available. |
| `cargo test --locked --manifest-path native/core/Cargo.toml` | New suite | 5 macOS tests passed. A Linux-only test covers non-UTF-8 names. |
| `cargo +stable test --locked --manifest-path native/Cargo.toml` | New suite | 2 macOS thumbnail tests passed. |
| Native fmt, Clippy and debug build | New targets | Formatting and Clippy with `-D warnings` passed for both manifests. GPUI debug build passed. |
| GPUI launch | New binary | Process stayed alive with a fixture directory and with a missing directory. The sandbox emitted AppKit service connection errors, and a CoreGraphics probe could not see an onscreen window. The GPUI window-open callback was also unobserved in a diagnostic launch. Visual rendering and input still require interactive smoke verification. |

The legacy bench gate checks stable cases against committed thresholds. For scale context the baseline's 20K-object spatial-index benchmark averaged 131.7 µs for a linear rectangle query, 3.8 µs for the grid query, and 3.80 ms for grid construction. The result illustrates the maintenance/query trade-off. Some exploratory frontend benchmarks were noisy. The gate result alone gives no performance comparison between Tauri and GPUI.

The baseline `pnpm bench:ipc:rust -- --quick` Criterion run estimated 12.29 µs for the profile command and 326.09 µs for a 32-asset manifest (intervals 11.77–12.42 µs and 315.53–328.73 µs). This exercises Rust command dispatch and serialization in Tauri’s MockRuntime. It excludes a real WebView round trip and media decode.

## Native core microbenchmarks

These are the Phase 0 results. Since VM-01 the `baseline` example covers linear visibility only, and [discovery has its own harness](#vm-01-discovery).

```sh
cargo run --release --locked --manifest-path native/core/Cargo.toml --example baseline
```

The harness takes 101 measured samples after five warm-up calls. Visible counts come from a linear rectangle query on deterministic 24 px objects with a moving 640 × 400 rectangle. Directory discovery measures repeated read/sort passes on one warm, flat directory of empty files on local temporary APFS storage. Set-up and cleanup are outside the timing. The real UI scan cap is 512 entries. Neither benchmark includes UI rendering or image decode.

| Workload | Objects or entries | p50 | p95 | p99 |
| --- | ---: | ---: | ---: | ---: |
| Linear visibility | 1,000 | 0.71 µs | 0.83 µs | 9.29 µs |
| Linear visibility | 10,000 | 6.04 µs | 6.08 µs | 6.13 µs |
| Linear visibility | 100,000 | 59.21 µs | 63.79 µs | 71.92 µs |
| Directory discovery | 1,000 | 0.97 ms | 1.59 ms | 1.81 ms |
| Directory discovery | 10,000 | 12.03 ms | 14.98 ms | 17.75 ms |
| Directory discovery | 100,000 | 197.13 ms | 240.92 ms | 273.99 ms |

The 100K-directory tail supports incremental delivery before raising the prototype cap. These are single-host measurements on warm synthetic fixtures while other builds were active. GPU frame timing, cold/warm startup, release binary size, idle/populated RSS, thumbnail delivery tails, repeated navigation behavior and side-by-side workload parity remain unmeasured. The arm64 unstripped GPUI debug executable was about 64 MiB. Release size is unmeasured.

## Reproduce remaining qualification

Use a macOS desktop session with loopback and writable Tauri cache. Run the desktop suite against an isolated profile, then launch the GPUI app on `public/fixtures` and a missing directory. Verify the PNG appears with its filename, the missing-directory status keeps synthetic tiles usable, the pointer anchor stays fixed during zoom, and dragging a file tile changes scene position without touching its file. Follow [Development](../../DEVELOPMENT.md) for the larger media corpus. Profile rendering and resource usage at equivalent viewport size, fixture count, codec, operation trace and warm/cold cache state before comparing the two apps.

## VM-00.1 native integration

Measured on Apple M5 with 16 GB RAM, macOS 27.3 (26C62), Xcode 27.3 (27C47), and Rust 1.100.1. The locked, unstripped arm64 native release executable is **14,452,880 bytes (13.78 MiB)**. This is the standalone executable, without an app bundle.

| Check | VM-00.1 result |
| --- | --- |
| Native core and GPUI target | 5 core tests and 3 GPUI target tests passed on macOS, plus formatting, Clippy and the locked release build. The macOS CI workflow checks the same targets using Rust 1.100.1. |
| Node 26.13.0 and pnpm 10.32.1 | Biome lint and lint:apply passed. Vitest passed 188 tests across 24 files. Local Playwright stopped before executing tests because the sandbox denied binding `127.0.0.1:1420`. |
| Legacy Rust on macOS | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --no-fail-fast` reported 39 passing cases. The two Phase 0 failures passed when test-only mocks used temporary cache directories. The corpus plan case needs the separate smoke command to execute its workload. |
| Tauri media smoke | `pnpm test:media:smoke` reported 24 gates passed, 0 failed and 4 not run. The native IPC workload executed against the tracked clips and synthetic faults. Browser playback, desktop media and two external corpus gates were not run in this configuration. |
| Packaged desktop | `pnpm test:desktop` built the macOS test binary and stopped before WebDriver scenarios at the same denied loopback bind. |
| Cold/warm first-window time and idle/populated RSS | Both workloads launched the release process, emitted AppKit service errors and timed out after 15 seconds without an observable window. No time or RSS sample was accepted. The populated fixture consists of 24 copies of the tracked PNG. |
| Interactive evidence | On the reviewed Phase 0 head, the user built and launched the app and saw a rendered thumbnail. The updated Quit and Close Window paths still need interactive verification. |

See [macOS smoke and measurement commands](NATIVE-SMOKE.md). Startup and RSS from an unlocked desktop can qualify this native workload. A comparison with Tauri requires matched fixtures and equivalent viewport and operation traces.

## VM-01 discovery

Measured on 2026-12-24: Apple M5 (10 cores), 16 GB, macOS 27.3.1 (26C91), internal APFS, Rust 1.100.1 release build, on battery with ordinary desktop apps open. Commands are in [the smoke document](NATIVE-SMOKE.md#discovery-benchmark).

**Fixtures.** Deterministic empty files. `flat` is one folder. `tree` spends one entry in every hundred on a folder, holding up to 99 files and ten subfolders. A dash marks a percentile the sample count cannot support.

### Warm, 101 traversals

| Workload | Entries | First batch p50 / p95 / p99 | Traversal p50 / p95 / p99 |
| --- | ---: | ---: | ---: |
| flat | 1,000 | 0.40 / 0.43 / 0.46 ms | 1.38 / 1.46 / 1.60 ms |
| tree | 1,000 | 0.41 / 0.44 / 0.44 ms | 1.47 / 1.53 / 1.55 ms |
| flat | 10,000 | 0.51 / 0.65 / 0.88 ms | 16.7 / 20.3 / 27.6 ms |
| tree | 10,000 | 0.46 / 0.53 / 0.56 ms | 16.1 / 17.6 / 18.1 ms |
| flat | 100,000 | 0.69 / 0.88 / 1.20 ms | 221 / 260 / 279 ms |
| tree | 100,000 | 0.56 / 0.67 / 0.77 ms | 204 / 239 / 268 ms |

On the same day the old scanner took 0.72, 8.30 and 135 ms at p50 for the flat sizes. The new traversal is 1.6 to 2 times slower because it reads metadata for each file key and hands over batches. The first files arrive in under 1.3 ms at p99 instead of after the whole scan, and none of it runs on the UI thread.

### Cancellation, 101 mid-traversal stops

| Measure | p50 | p99, worst workload | Max |
| --- | ---: | ---: | ---: |
| Time the caller is held | 0.2 µs | 5.0 µs | 8.3 µs |
| Time until the reader is free | 1.9–2.6 µs | 11.4 µs | 16.2 µs |

This is a local volume. A blocked system call has no upper bound.

### Ingestion at the UI's pace

Core only: one queue at most every 16 ms, then the visibility query a frame needs. Five runs per workload, with ticks pooled. The 1,000-entry runs finish in one tick each, so they are omitted.

| Workload | Total p50 | Batch delivery p50 / p95 / p99 | Tick work p50 / p95 / p99 / max | Query p50 / p95 / p99 |
| --- | ---: | ---: | ---: | ---: |
| flat 10,000 | 198 ms | 18.3 / 35.9 / 37.9 ms | 0.61 / 1.59 / – / 1.70 ms | 12 / 34 / – µs |
| tree 10,000 | 198 ms | 18.3 / 36.9 / 38.3 ms | 0.51 / 1.13 / – / 1.51 ms | 10 / 31 / – µs |
| flat 100,000 | 1.99 s | 18.3 / 36.2 / 37.5 ms | 0.98 / 1.93 / 3.68 / 7.52 ms | 109 / 344 / 592 µs |
| tree 100,000 | 1.93 s | 17.6 / 35.1 / 37.0 ms | 0.95 / 1.47 / 2.84 / 5.73 ms | 123 / 337 / 457 µs |

Delivery includes the wait for queue space, so it reflects the pacing. A consumer that never waits receives a batch in 0.2 µs at p50. Totals are bounded by pacing, not by the disk.

An earlier build hashed paths on the UI thread, and its worst 100,000-entry tick took 18.5 ms. Hashing them on the reader thread removed that stall.

### Peak memory

One paced ingestion per process, measured with `/usr/bin/time -l`.

| Workload | Peak footprint |
| --- | ---: |
| Empty folder | 1.2 MB |
| 1,000 flat / tree | 2.0 / 2.0 MB |
| 10,000 flat / tree | 6.0 / 6.6 MB |
| 100,000 flat / tree | 38.9 / 46.0 MB |

That is about 380 to 450 bytes per file for its path, asset, indexes and scene object. Longer paths cost more.

### Cold mount, tree, 11 samples

Each sample detaches and reattaches a disk image, then scans once cold and once more on the same mount.

| Entries | First batch, cold p50 / max | Traversal, cold p50 / max | Traversal again, p50 |
| ---: | ---: | ---: | ---: |
| 1,000 | 4.5 / 5.2 ms | 13.4 / 19.6 ms | 2.5 ms |
| 10,000 | 4.9 / 5.4 ms | 104 / 106 ms | 17.7 ms |
| 100,000 | 3.6 / 5.6 ms | 981 / 1,109 ms | 257 ms |

Remounting drops the volume's caches, but the image file may still be cached by the host. Treat this as a cold filesystem and not a cold disk.

### Main thread in the real app

The release GPUI app read 100,000 entries with `VISUAL_MANAGER_TRACE=1`, three runs per workload. The gap is the time between 16 ms timer ticks on the main thread. The control is 120 ticks after reading ends.

| Workload | First file applied | All applied | Apply p95 / max | Gap while reading p95 / max | Gap when idle p95 / max | RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| flat | 50–66 ms | 1.70–1.72 s | 1.08 / 2.48 ms | 18.1 / 19.6 ms | 17.1 / 18.0 ms | 118 MiB |
| tree | 62–68 ms | 1.68–1.69 s | 0.72 / 2.17 ms | 17.8 / 21.3 ms | 17.1 / 17.4 ms | 122 MiB |

Figures are the worst of three runs. Reading added at most about 4 ms to a tick. First-file time includes opening the window. This shows that the main thread stayed available. It does not measure presented frames or input latency, and nobody was interacting during these runs.

### Startup and size

| Build | Release binary | First window, warm launches | RSS after 5 s, 24 previews |
| --- | ---: | ---: | ---: |
| Baseline `a55914e` | 14,436,368 bytes | 162–182 ms | 86–87 MiB |
| VM-01 | 14,744,352 bytes | 177–202 ms | 88–90 MiB |

VM-01 also loads fonts, which the baseline did not. Five launches each on a busy desktop cannot separate that from noise.

The closure review measured the final native code again with the same harness. No reboot preceded it, so the first launch is not a cold start.

| Workload | First launch | Warm launches | RSS after 5 s, six launches |
| --- | ---: | ---: | ---: |
| Idle, six samples | 495 ms | 201–239 ms | 78–86 MiB |
| Populated, 24 previews | 257 ms | 194–222 ms | 76–100 MiB |

The release binary was 14,743,920 bytes. The ranges overlap, so the harness does not resolve the cost of 24 previews.

### Repeated folder changes

Measured for the closure review on 2026-12-24, one run each. Folders alternate between a 100,000-entry tree and 24 or more images.

| Run | Changes | Threads | Open files | Memory |
| --- | ---: | ---: | ---: | --- |
| Core only, replaced after 0–6 polls | 5,000 | 3 | 8 | RSS 5.4–5.7 MiB, flat |
| Core only, read to the end | 40 | 3 | 8 | RSS 72–110 MiB, no growth after the 16th |
| GPUI app, every 300 ms, so the tree never finishes | 180 | 10–15 | 46–47 | Footprint 154–170 MB, flat |
| GPUI app, every 2.5 s, so everything finishes | 21 | 8–13 | 44–45 | Footprint 68–178 MB, rising and falling with the open folder |

The core figures include the main thread. In the app, never more than one reader was busy right after a change, and all 24 previews were released each time they had been shown. Opening a folder held the main thread for at most 2.2 ms in the fast run and 10.6 ms after a full read, when the old scene is freed. The app runs used a scratch build that opens the next folder on a timer and is otherwise the same code.

### Linear visibility

Run alternately with the baseline, the unchanged linear query took 57.6 µs before and 58.7 µs after at 100,000 objects. Samples taken straight after heavy work were up to twice as slow in both builds. No spatial index was added.

### Gates

| Check | Result |
| --- | --- |
| Native core, Rust 1.100.1 and 1.96.1 | 32 tests passed on macOS. A further non-UTF-8 test runs on Linux only. |
| GPUI target | 10 tests passed, 7 of them driving the real view headlessly |
| Repeat runs | Both native suites passed 25 consecutive times |
| Native formatting, Clippy with `-D warnings`, locked release build | Passed |
| Biome, Vitest, production build | Passed, 188 tests |
| Playwright | 29 passed, 7 skipped |
| Legacy Rust formatting and tests | Passed, 39 tests |
| `pnpm bench:check` | Passed with committed thresholds unchanged |
| `pnpm test:media:smoke` | 24 passed, 0 failed, 4 not run (external corpus and desktop) |
| `pnpm test:desktop` | Not run. No legacy source changed. |

## VM-02 spatial engine

Measured on 2026-12-24: Apple M5 (10 cores), 16 GB, macOS 27.3.1 (26C91), Rust 1.100.1 release build. Ordinary desktop apps were open. Input was generated inside the process, so hardware and system input delay are excluded.

### Domain queries at 100,000 objects

p50 / p99 in µs for a 1,680 × 945 viewport. `laid out` is the app's own layout. `overlapping` stacks every object in one place.

| Query | Laid out | Overlapping |
| --- | ---: | ---: |
| Visible, linear | 67 / 71 | 160 / 341 |
| Visible, grid | 0.8 | 1,564 / 1,690 |
| Drawing plan, at 100% | 140 / 149 | 869 / 1,145 |
| Drawing plan, everything in view | 627 / 659 | |
| Hit test that finds nothing | 32 / 37 | |
| Rectangle selection | 206 / 226 | |
| Moving all objects | 91 / 100 | |

Building the grid takes 2.8 ms. The 1 ms target is missed by the plan for fully overlapping objects, with a maximum of 1.25 ms. One earlier run on a busy machine had single samples of 1.1 ms for the overview plan and 3.2 ms for a linear query.

```sh
cargo +1.100.1 run --release --locked --manifest-path native/core/Cargo.toml --example baseline
```

### Frames in the real app

100,000 objects in a 1,200 × 800 window at 2× scale on a 120 Hz display, 240 frames per phase. `Draw` is main-thread time for layout and paint. The interval budget is 8.33 ms.

| Phase, 64 images | Draw p50 | Draw p99 | Draw max | Missed of 240 |
| --- | ---: | ---: | ---: | ---: |
| Pan at 100%, 32 objects drawn | 0.7 ms | 1.7 ms | 1.8 ms | 0 |
| Zoom sweep | 1.1 ms | 5.7 ms | 8.4 ms | 1 |
| Pan with 11,088 objects drawn | 3.7 ms | 5.7 ms | 7.1 ms | 1 |
| Pan with everything in view | 2.0 ms | 4.1 ms | 4.2 ms | 1 |
| Rectangle selection | 2.7 ms | 3.7 ms | 3.9 ms | 1 |
| Move everything | 2.7 ms | 3.4 ms | 3.5 ms | 0 |

An earlier run with 1,000 different images gave the same results except for the zoom sweep, where uploading them all in one frame took 64 ms.

```sh
cargo +1.100.1 build --release --locked --manifest-path native/Cargo.toml --features workloads
VISUAL_MANAGER_OBJECTS=100000 VISUAL_MANAGER_IMAGES=64 native/target/release/visual-manager-native
```

**One element per object against direct painting**, two interleaved runs each with 11,088 objects drawn:

| Version | Draw p50 | Missed of 240 |
| --- | ---: | ---: |
| GPUI elements | 18.1 ms | 239 |
| Direct painting | 3.5 ms | 1 |

### Frames on screen

From one Metal System Trace of the 64-image workload, 1,504 frames, recorded before the review fixes.

| Measure | p50 | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: |
| Time each frame stayed on screen | 8.33 ms | 8.33 ms | 8.33 ms | 25 ms, at startup |
| CPU work to display | 32.0 ms | | 32.5 ms | 44 ms |
| GPU time | 0.42 ms | 4.98 ms | 5.99 ms | 8.16 ms |

After startup, about 0.5% of frames stayed for two intervals. Time from a physical touch to the display was not measured.

```sh
xcrun xctrace record --template 'Metal System Trace' --time-limit 14s --output app.trace \
  --env VISUAL_MANAGER_OBJECTS=100000 --env VISUAL_MANAGER_IMAGES=64 \
  --launch -- native/target/release/visual-manager-native
native/scripts/display-trace.py app.trace visual-manager-native
```

### Startup and memory

Same harness as VM-01, no reboot before it. The release binary is 13,361,904 bytes. Launches were timed on the build before the review fixes, which only touch input and text.

| Workload | First launch | Warm launches | RSS after 5 s, six launches |
| --- | ---: | ---: | ---: |
| Idle | 714 ms | 187–251 ms | 77–86 MiB |
| Populated, 24 previews | 195 ms | 191–233 ms | 78–94 MiB |

These ranges overlap with VM-01.

### Gates

| Check | Result |
| --- | --- |
| Native core, Rust 1.100.1 and 1.96.1 | 46 unit and 14 ingestion tests passed |
| GPUI target | 16 tests passed, 13 of them driving the real view headlessly |
| Native formatting, Clippy with `-D warnings`, locked release build | Passed, also with `workloads` |
| Biome, Vitest, production build | Passed, 188 tests |
| Playwright | 29 passed, 7 skipped |
| Legacy Rust, media smoke and desktop suites | Not run. No legacy source changed. |

## VM-03 image system

Measured on 2026-12-24 at `123710a`: Apple M5 (10 cores), 16 GB, macOS 27.3.1 (26C91), Rust 1.100.1 release build. The window was 1,200 × 800 at 2× scale on a 120 Hz display. Ordinary desktop apps were open, and no build or other measurement ran at the same time. Input was generated inside the process. The runs with 24 and 100 files used a later fix to how the measurement ends a phase; the app was the same.

The folders hold generated JPEG, PNG, TIFF and HEIC files of 12 to 24 megapixels, and one in 50 files of the largest is damaged. The files were in the system's file cache, so these are warm numbers. Photos with more detail decode more slowly than these generated images.

### Browsing

Ranges are the lowest and highest of three alternating runs. A **gap** is the time an image was on screen without any preview, in steps of one frame.

| Phase | 24 files | 100 files | 1,000 files |
| --- | ---: | ---: | ---: |
| Open until everything on screen is sharp | 254–279 ms | 289–340 ms | 360–432 ms |
| Steady scrolling, 1.5 screens per second: images ready in time | 23 of 24 | 51–54 of 59 | 54–56 of 60 |
| Steady scrolling: longest gap | 25–33 ms | 50–67 ms | 33 ms |
| Fast scrolling, 15 screens per second: longest gap | 0 | 25–41 ms | 125 ms |
| All files on screen until sharp | 97–99 ms | 550–557 ms | 5.5–5.6 s |
| Missed frames in any phase | 0–2 | 0–2 | 0–3 |

- **A full overview is the slow case.** ImageIO has to read each large file once, and a preview on disk would avoid that. The app stays responsive meanwhile, with a longest draw of 3 ms.
- **Reopening the folder every 100 ms** for two seconds cancelled about 114 jobs per run and missed at most one frame. The last cancelled job returned within 75 ms.
- **At most four results per run** were discarded because they arrived too late.

```sh
cargo +1.100.1 run --release --locked --manifest-path native/media/Cargo.toml --example library -- /tmp/vm-library 1000
cargo +1.100.1 build --release --locked --manifest-path native/Cargo.toml --features workloads
native/target/release/visual-manager-native /tmp/vm-library
```

**Number of jobs**, one run each with 1,000 files before the review fixes:

| Jobs | Open | Overview |
| ---: | ---: | ---: |
| 4 | 531 ms | 7.8 s |
| 6, chosen | 393 ms | 6.9 s |
| 8 | 369 ms | 5.7 s |

### Memory

| Measure, 1,000 files | Value |
| --- | ---: |
| Preview pixels held, highest | 245 MiB of 256 MiB |
| Footprint after opening | 271–274 MiB |
| Footprint while scrolling | 377–543 MiB |
| Footprint with everything on screen, then zoomed in | 564–678 MiB |
| Footprint after reopening, at rest | 432–485 MiB |

Footprint includes GPU memory, RSS does not. Four rounds of opening, scrolling, overview and reopening ended at 462, 422, 400 and 434 MiB, so nothing accumulates. At rest, the heap held 67 MiB and the GPU 36 MiB. The rest is memory that the system allocator and graphics frameworks keep for reuse. The footprint therefore does not return to its initial value until the app quits.

### Decoders

p50 time and peak memory of one decode, against the `image` crate that the app used before:

| File | Longest side | ImageIO | `image` crate |
| --- | ---: | ---: | ---: |
| JPEG, 12 MP | 512 | 26 ms, 11 MB | 64 ms, 47 MB |
| JPEG, 12 MP | 2,048 | 71 ms, 117 MB | 88 ms, 68 MB |
| JPEG, 24 MP | 512 | 40 ms, 14 MB | 108 ms, 92 MB |
| JPEG, 24 MP | 2,048 | 56 ms, 72 MB | 215 ms, 102 MB |
| PNG, 24 MP | 512 | 197 ms, 44 MB | 150 ms, 106 MB |
| PNG, 24 MP | 2,048 | 204 ms, 89 MB | 183 ms, 124 MB |
| HEIC, 24 MP | 2,048 | 41 ms, 65 MB | Not supported |
| TIFF, 24 MP | 2,048 | 66 ms, 125 MB | Not enabled |

```sh
cargo +1.100.1 run --release --locked --manifest-path native/media/Cargo.toml --example compare
```

### Scheduler

Main-thread cost, p50 / p99 in µs:

| Operation | 1,000 images on screen | 12,000 images on screen |
| --- | ---: | ---: |
| Frame, everything loaded | 54 / 168 | 773 / 838 |
| Choosing what to paint | 10 / 13 | 146 / 161 |
| Each job, average | 2.4 | 3.2 |

A frame with 30 images on screen after 100,000 have been seen takes 131 / 310 µs.

```sh
cargo +1.100.1 run --release --locked --manifest-path native/core/Cargo.toml --example previews
```

### Regression against VM-02

The [VM-02 frame workload](#frames-in-the-real-app) with 100,000 objects, 240 frames per phase. The p99 columns are draw times.

| Phase | VM-02, 64 images | VM-03, 64 images | VM-03, 1,000 images |
| --- | ---: | ---: | ---: |
| Pan at 100% | 1.7 ms | 2.9 ms | 4.6 ms |
| Zoom sweep | 5.7 ms | 3.7 ms | 4.1 ms |
| Pan with 11,088 objects drawn | 5.7 ms | 4.4 ms | 4.5 ms |
| Pan with everything in view | 4.1 ms | 3.7 ms | 4.1 ms |
| Rectangle selection | 3.7 ms | 3.7 ms | 4.4 ms |
| Move everything | 3.4 ms | 3.5 ms | 3.3 ms |

The longest draw was 8.0 ms, and 0 to 2 of 240 frames were missed. The zoom sweep with 1,000 different images took up to 64 ms for one frame in VM-02 and now takes at most 6.9 ms, because uploads are spread over frames.

Startup, both builds measured one after the other:

| Build | Release binary | Warm launch, idle | RSS, idle | RSS, 24 previews |
| --- | ---: | ---: | ---: | ---: |
| VM-02 | 13,361,904 bytes | 170–197 ms | 87 MiB | 99–100 MiB |
| VM-03 | 11,486,336 bytes | 174–196 ms | 87 MiB | 132–133 MiB |

The additional 33 MiB with previews come with sharper previews and Apple's image frameworks. How much each contributes was not measured.

### Gates

| Check | Result |
| --- | --- |
| Native core, Rust 1.100.1 and 1.96.1 | 64 unit and 14 ingestion tests passed |
| Media crate | 28 tests passed |
| GPUI target | 14 tests passed |
| Native formatting, Clippy with `-D warnings`, locked release build | Passed, also with `workloads` |
| Biome, Vitest, production build | Passed, 188 tests |
| Playwright | 29 passed, 7 skipped |

## Qualification of the native stack

Measured on 2026-12-24 with the consolidated build, on the machine and with the generated folders of [VM-03](#vm-03-image-system). The sections above are unchanged.

### Memory of concurrent probes

Finding the size of some files means reading them whole. `native/media/tests/probing.rs` measures how much the process grows, with 12 threads, the limit for running jobs. Six runs:

| Probes | Growth |
| --- | ---: |
| 12 small files | 42–43 MB |
| 1 file of 96 MiB | 143–144 MB, including what the previous step retained |
| 12 files of 96 MiB | 144–146 MB |
| Small and large mixed | 145–146 MB |

Without taking turns, 12 large files reached 1,214 MB and the test fails. Files had to take turns only above 16 MiB before, which let 12 smaller ones add up to 192 MiB. The threshold is now 4 MiB.

### Browsing

Five runs per folder. A phase counts only while the window was active, which left 3 to 5 runs per phase. Synthetic input.

| | 100 files | 1,000 files |
| --- | ---: | ---: |
| Folder opened until everything on screen is sharp | 346–450 ms | 323–424 ms |
| Steady scrolling: longest time without a preview | 67–75 ms | 25–42 ms |
| Fast scrolling: longest time without a preview | 25–33 ms | 100–125 ms |
| All files on screen at once | 557–585 ms | 5.6–6.2 s |
| Missed frames per phase | 0–2 | 0–5 |
| Preview pixels held, highest | 160 MiB | 247 MiB |
| Process footprint, highest | 507 MiB | 681 MiB |

The longest draw was 17.1 ms, in one phase that opened a folder.

The [100,000-object frame workload](#regression-against-vm-02), one run per number of images: draw times at p99 were 2.7 to 4.2 ms with 64 images, with 0 to 2 frames missed. With 1,000 images they were 4.1 to 7.1 ms, with 1 to 4 missed. The longest draw was 13.7 ms, in the zoom sweep with 1,000 images, against 6.9 ms in VM-03. One run does not show whether that is a change. Another app came to the front during rectangle selection and moving everything with 1,000 images, so those two are left out.

**Runs with another app in front.** Some runs missed 100 to 360 frames in a phase. The build before these changes did the same when the two were run alternately. Each time, another app had become active. macOS then draws the covered window less often. The workload now prints an `active` column, and phases with `false` say nothing about speed.

### Gates

| Check | Result |
| --- | --- |
| Native core, Rust 1.100.1 and 1.96.1 | 65 unit and 14 ingestion tests passed |
| Media crate | 29 tests passed |
| GPUI target | 17 tests passed, five times in a row, and with `workloads` |
| Native formatting, Clippy with `-D warnings`, locked release build | Passed, 11,462,864 bytes |
| Biome, Vitest, production build | Passed, 188 tests |
| Playwright | 29 passed, 7 skipped |
| Tauri Rust 1.96.1 | 39 tests, formatting and Clippy passed |
| `pnpm bench:check` | No stable benchmark regressed by more than 15% |
| `pnpm test:media:smoke` | 24 passed, 0 failed, 4 not run (external corpus and desktop) |
| `pnpm test:desktop` | Passed |

Not run: a real photo library, a network volume, and a physical trackpad and keyboard. They are part of the [operator's evaluation](NATIVE-SMOKE.md#evaluation-with-a-real-library).

## Real media (VM-Q1)

Measured on 2026-12-24 at the integrated baseline `be58bf5`, on the machine described in [VM-03](#vm-03-image-system). The operator named four folders: two on an external USB disk (HFS+) and two on the internal one. Files were only read. The tables hold no names.

| Folders | Files | Of these |
| --- | ---: | --- |
| External | 5,599 | 2,198 JPG, 1,057 PNG, 537 HEIC, 347 MOV, 309 RAW (ARW, DNG) |
| Internal | 356 | 106 JPG, 72 HEIC, 41 PNG, 30 MOV, 5 RAW (ARW, RAF) |

The Photos library was not opened, because the operator did not include it.

### Every image

The `corpus` example finds the size of each supported image and decodes it at 512 and 2,048 pixels, six at a time. **4,258 images, no failures, no crash.** The contents of 392 files did not match their extension, mostly JPEG named `.png`. They worked. Times are p50 / p95 in ms, on the external disk:

| Format | Images | Largest | 512 px | 2,048 px |
| --- | ---: | ---: | ---: | ---: |
| JPEG named `.jpg` | 2,197 | 24 MP | 7 / 19 | 13 / 41 |
| PNG | 682 | 17 MP | 31 / 53 | 29 / 79 |
| HEIC | 537 | 24 MP | 113 / 136 | 106 / 121 |
| AVIF | 6 | 6 MP | 42 / 63 | 36 / 44 |

HEIC is the slow format. One at a time, a sample of 26 took 45 / 56 ms at 512 pixels, so six at once more than double the time of each. Their embedded thumbnail, 320 or 416 pixels, took 2 ms.

Peak memory of single decodes, 16 images at three sizes, was 0.42 to 1.03 times the estimate that the scheduler uses.

```sh
cargo +1.100.1 run --release --locked --manifest-path native/media/Cargo.toml --example corpus -- 6 - FOLDER...
```

### Browsing

The `workloads` build, with the window active. Two runs each, and one first read of the external folder.

| | Internal, 329 files | External, 5,557 files | External, first read |
| --- | ---: | ---: | ---: |
| Folder opened until everything on screen is sharp | 130–165 ms | 204–254 ms | 352 ms |
| Steady scrolling: longest time without a preview | 0 | 17–25 ms | 25 ms |
| Fast scrolling: longest time without a preview | 67 ms | 83–108 ms | 141 ms |
| All files on screen at once | 1.4 s | **No previews** | Not valid |
| Missed frames per phase | 0–3 | 0–4 | 0–4 |
| Preview pixels held, highest | 115 MiB | 185 MiB | Not valid |
| Process footprint, highest | 612 MiB | 595 MiB | Not valid |

Another app came to the front during the overview of the first read, so its later phases are left out. With 5,557 files in view each image is smaller than 16 pixels, and the app draws plain tiles.

### A disk that does not answer

Started as an app bundle, macOS asks whether the app may read a removable disk. Until someone answers, the system call that opens the folder does not return. A sample of the process showed the reader in `opendir`. The window kept drawing for more than two minutes, with 0 to 2 missed frames per phase in the run where it stayed active. It said only `Reading…`, which is now explained after two seconds.

### RAW

Apple's ImageIO, one file at a time, p50:

| | Embedded preview | Developed at 512 px | Developed at 2,048 px |
| --- | ---: | ---: | ---: |
| DNG, 29 of 58 files | 1,024 px, 4 ms | 73 ms | 170 ms |
| RAF, 2 files | 1,920 px, 8 ms | 183 ms | 111 ms |
| ARW, 5 of 254 files | 1,616 px, 8–15 ms | 55–117 ms | 189–249 ms |

- Proportions and rotation of the preview matched the developed image in every DNG and RAF.
- ImageIO takes ARW **bytes** for an empty TIFF. It needs the type `com.sony.arw-raw-image` as a hint, or the file's URL. The app reads bytes.

### Benchmark gate

`pnpm bench:check` compared nothing. It matched benchmarks by absolute path, and the baseline comes from another folder. **Earlier results of this gate in this document therefore say nothing.** It now compares all 12 benchmarks, fails when one is missing or slower by more than 15%, and passes. The largest increase was 6%. Hosted runners have other processors, so there it only fails for missing benchmarks.

### Not covered

TIFF and BMP, which the folders did not contain. A network volume, a disk unplugged while reading, a physical trackpad and keyboard, and color or sharpness as judged by eye.

## Workspaces (VM-04)

Measured on 2026-12-24 on the machine described in [VM-03](#vm-03-image-system), on power, with nothing else measured at the same time. All files were generated.

### Saving and opening

Median of 15 rounds in ms. Each object has its own file with a 26-character path. Only the first row runs on the main thread.

| | 1,000 | 10,000 | 100,000 |
| --- | ---: | ---: | ---: |
| Copy the contents for saving | 0.01 | 0.06 | 0.85 |
| Turn them into JSON | 0.27 | 1.5 | 15.5 |
| Save, with both syncs | 8.1 | 11.0 | 41.7 |
| Save, slowest | 8.5 | 12.0 | 52.5 |
| Read the file | 0.07 | 0.21 | 2.4 |
| Parse and check it | 1.2 | 6.9 | 74.6 |
| Build the workspace | 0.17 | 1.1 | 12.5 |
| Size | 0.23 MiB | 2.4 MiB | 24 MiB |
| Peak memory of one save and one opening | 3 MiB | 16 MiB | 139 MiB |

A sync asks the disk to empty its cache, which takes most of the time of a small save. Records are written one at a time. Building the whole file in memory first had raised the peak of 15 saves in a row from 131 to 716 MiB, because the allocator keeps large blocks.

```sh
cargo +1.100.1 run --release --locked --manifest-path native/core/Cargo.toml --example documents
```

### Reopening in the app

Seven rounds each with folders of empty files, after the system had read them once. The window was active.

| Files | First frame with everything in place | All files looked for | Longest gap between frames |
| ---: | ---: | ---: | ---: |
| 1,000 | 8 ms | 42 ms | 8 ms, 48 ms in the first round |
| 10,000 | 17–25 ms | 358–367 ms | 9 ms |
| 99,800 | 100–125 ms | 3.5–4.6 s | 9–30 ms |

The display refreshes every 8.3 ms, so the first column is that coarse. Files on a disk that sleeps or was not read before take longer to look for, but the arrangement does not wait for them.

```sh
cargo +1.100.1 build --release --locked --manifest-path native/Cargo.toml --features workloads
VISUAL_MANAGER_REOPEN=1 native/target/release/visual-manager-native FOLDER
```

### Interrupted saves

`core/tests/interruption.rs` kills a process with `SIGKILL` at 40 different moments while it saves and writes recovery copies. The file and the copy were whole every time. The test found that eight kills before the first write blocked saving to that name, which is fixed. A power failure was not tested.

## Preview cache, RAW and video

Measured on 2026-12-24 and 25 on the machine described in [VM-03](#vm-03-image-system), on power. "Restart" is a new process with a filled preview cache. The system still had the files in memory unless stated, and the external disk was not cold.

### The whole app with real folders

The combined build with every change of this phase and an empty preview cache, one run each, with the window active. The external folder was measured again after the review fixes. Two earlier runs with an empty cache took 15.4 s, right after the disk had been reconnected and with an inactive window, and 18.5 s. Compare with [VM-Q1](#browsing-1), where the same external folder showed no pictures.

| | Internal, 26 pictures | External, 5,394 pictures |
| --- | ---: | ---: |
| First opening until the screen is filled | 294 ms | 428 ms |
| After a restart | 159 ms | 190 ms |
| Everything on screen at once, first time | — | **17.2 s** |
| The same after a restart | — | **0.29 s** |
| Missed frames in the overview, first time and restart | 0 and 1 | 9 of 2,059 and 0 of 35 |
| Longest drawing time in the overview | 1.4 ms | 5.8 ms |
| Footprint at the end, first time and restart | 225 and 163 MiB | 385 and 196 MiB |
| Cache on disk | 13 MiB | 245 MiB |

Since VM-Q1 the external folder also counts 1,110 videos and 309 RAW files, which showed nothing before. Thirty files have no picture and say why.

```sh
cargo +1.100.1 build --release --locked --manifest-path native/Cargo.toml --features workloads
VISUAL_MANAGER_CACHE="$(mktemp -d)" VISUAL_MANAGER_PHASES=Open,Overview native/target/release/visual-manager-native FOLDER
```

### Overviews of generated images

| 5,500 JPEG files of 12 MP | Complete | Longest drawing time | Missed frames |
| --- | ---: | ---: | ---: |
| Before | No pictures | 2.1 ms | 0 |
| Empty cache | 9.4–9.7 s | 4.3–5.7 ms | 4 |
| Restart, three runs | 320–382 ms | 4.2–5.8 ms | 1–2 |
| Restart, contents of the cache dropped from memory | 479–539 ms | 4.3–4.7 ms | 1–8 |

The run with 9.4 s had an inactive window, whose missed frames mean nothing. Two of the three last runs were inactive as well. With 1,000 files the overview took 1.5–1.6 s before, 0.57 s with an empty cache and 0.10 s after a restart.

After changing 100 of 1,000 sources, exactly those were read again. After damaging 200 entries, exactly those were replaced. With a limit of 64 MiB for 5,500 files the folder stayed at 58 MiB, but the next start found only 9% of the entries.

**Cost.** In the sequence with 1,000 files the footprint is 40 to 130 MiB higher than before. It did not grow over four rounds. The cause was not found.

### Embedded pictures

Every file of three folders on the external disk: 192 ARW, 58 DNG and 37 HEIC, without a failure. Each comes from one camera model. p50 in ms, and median per file:

| | Before | Now | Before, six at once | Now, six at once | Read | Peak memory |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| HEIC, 256 px | 65 | 2.3 | 176 | 3.1 | 3.4 → 0.26 MB | 17 → 6 MB |
| ARW, 512 px | 100 | 5.7 | 162 | 6.4 | 11 → 1.0 MB | 368 → 5.8 MB |
| DNG, 512 px | 87 | 1.4 | 241 | 1.9 | 24 → 0.13 MB | 655 → 3.6 MB |

"Before" is a developed RAW file, which the app never offered, and a full HEIC decode. All 824 comparisons with the developed or full image had the same proportions and rotation.

```sh
cargo +1.100.1 run --release --locked --manifest-path native/media/Cargo.toml --example embedded
```

### Video

**Still frames.** 48 of 48 real files in three folders and all generated clips, checked again after the review fixes. 11.5 ms median once the process has decoded its first video, which takes about 75 ms. At most 2.4 MB were read, also from a file of 5.4 GB.

**Playback**, one run of 6.3 s each in the experiment, at 60 frames per second in a 120 Hz window:

| | First frame | Seek p50 / max | Dropped | CPU, of one core | Footprint |
| --- | ---: | ---: | ---: | ---: | ---: |
| H.264, 1080p | 73 ms | 14 / 24 ms | 0 | 15% and 5% in the decoder | 126 MB |
| HEVC, 4K | 107 ms | 15 / 130 ms | 0 | 14% and 5% | 202 MB |
| HEVC, 4K, 10 bit HLG | 128 ms | 13 / 71 ms | 0 | 15% and 5% | 202 MB |
| 1080p drawn as images | 87 ms | 19 / 29 ms | 0 | 36%, 23% on the main thread | 193 MB |
| 4K drawn as images | 102 ms | 29 / 79 ms | 1 | 50%, 38% on the main thread | 469 MB |

An empty window has 80 MB. Frames stayed on the display for 16.67 ms at p50 and p95. Four 4K videos at once dropped nothing, with 33% of a core and 507 MB. Of 14 real files played, one dropped one frame. Their first frame took 16 to 93 ms, and 1.57 s for the very first file. Seeking in a film of 5.4 GB took 61 ms, at most 120 ms.

After the review fixes, only the three generated clips were played again: nothing was dropped, and seeking took 12.5 to 13.8 ms at p50. Finding a place in a Matroska file without an index fell from 1.08 s to 2.5 ms.

Not covered: sound, playing for longer than 17 seconds, battery, Intel Macs and a cold disk.

### Qualification of both systems (VM-Q2)

See [macOS](VM-Q2-MACOS.md#performance), [Linux](VM-Q2-LINUX.md#performance), and [both side by side](VM-Q2-CROSS-PLATFORM.md#comparable-workloads).

## Campaign III-A

Release builds of `bd53a68` and of the campaign on the same Mac as [VM-Q2](VM-Q2-MACOS.md#machine), on AC power, without builds or agents running. See [the campaign](CAMPAIGN-III-MACOS.md) for what was built.

### Canvas

100,000 objects, 64 images, 240 frames per phase at 120 Hz. Two runs of each build. `Draw` is the work on the main thread in milliseconds.

| Phase | p50 before | p50 after | p99 before | p99 after | Missed before | Missed after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pan at 100% | 1.6, 1.9 | 1.7, 2.0 | 3.3, 4.1 | 3.8, 4.2 | 0, 1 | 1, 2 |
| Zoom sweep | 2.0, 2.1 | 2.4, 2.5 | 4.7, 5.0 | 4.3, 4.8 | 0, 0 | 0, 2 |
| Pan with 11,088 objects drawn | 2.3, 2.8 | 2.6, 2.7 | 4.6, 4.7 | 4.2, 4.3 | 0, 1 | 0, 0 |
| Pan with everything in view | 2.8, 3.1 | 2.7, 3.0 | 4.0, 4.0 | 3.7, 3.8 | 0, 1 | 0, 0 |
| Rectangle selection | 2.7, 2.8 | 2.7, 2.8 | 4.1, 4.3 | 3.6, 4.7 | 0, 0 | 0, 3 |
| Move everything | 2.7, 2.8 | 2.9, 2.9 | 3.2, 4.3 | 3.2, 3.3 | 0, 1 | 0, 3 |

With 1,000 objects, both builds took 0.4 to 1.9 ms at p50 and missed at most three frames of a phase. Two runs were left out, one with each number of objects: another app was in front, and GPUI draws 30 frames per second then.

**Expected of later changes:** p99 below 6 ms in every phase, and at most three missed frames of 240 while the window is active.

### Editing

Median of nine, in a release build of the core.

| | 1,000 objects | 10,000 | 100,000 |
| --- | ---: | ---: | ---: |
| Turn | 0.03 ms | 0.2 ms | 1.2 ms |
| Undo and redo a turn | 0.009 ms | 0.08 ms | 0.5 ms |
| Lay out copies, and undo | 0.3 ms | 2.3 ms | 21 ms |
| Show only flagged, or all | below 0.001 ms | 0.01 ms | 0.12 ms |
| Flag the selection | 0.008 ms | 0.07 ms | 0.7 ms |

```sh
cargo +1.100.1 test --release --locked --manifest-path native/core/Cargo.toml -- --ignored --nocapture what_
```

The command covers the first three rows. The last two came from a script that was not kept.

### Information panel

788 real files on two disks: at most 5 ms at p50 for each kind of file, and 56 ms for the slowest one.

### Start

Six starts of each, in milliseconds until the window is visible. The Mac was in use.

| | Before | After |
| --- | ---: | ---: |
| Empty, first | 538 | 222 |
| Empty, then | 200 to 229 | 205 to 225 |
| 24 pictures | 207 to 228 | 192 to 249, and once 1,563 |

RSS after five seconds is 78 to 87 MiB before and 75 to 97 MiB after without files, and 85 to 166 MiB with 24 pictures in both. The executable grew from 13.4 to 13.9 MB.

### Playback

Ten real videos with 21 to 60 fps for 30 minutes, 325 plays. The Mac was in use: the window was in front only at the beginning, was covered at times, and may have been clicked.

| | |
| --- | ---: |
| First frame, p50 | 19 ms |
| Jump on the track, p50, p95, max | 25, 67, 100 ms |
| Draw, p50, p99, max | 0.40, 0.85, 5.5 ms |
| Frames dropped in front, with a second short run | 1 of 2,101 |
| Memory | 214 to 353 MiB |

[What these numbers say and do not say](CAMPAIGN-III-MACOS.md#playing-for-a-long-time) is in the record.

```sh
VISUAL_MANAGER_CACHE=off VISUAL_MANAGER_WATCH=/videos VISUAL_MANAGER_SECONDS=1800 \
    native/target/release/visual-manager-native
```
