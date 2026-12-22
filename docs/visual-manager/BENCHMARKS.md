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
