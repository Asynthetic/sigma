# Visual Manager engineering roadmap

| Order | Objective and source anchors | Implementation and dependencies | Completion evidence and main risk | Priority and effort |
| --- | --- | --- | --- | --- |
| 1 · VM-01 · implemented | Stream read-only discovery and formalize identity. Start at `native/core/src/discovery.rs::scan`, `scene.rs::ObjectId` and `native/core/src/workspace.rs::Workspace`. | Extend the bounded scanner with a depth and entry budget, incremental batches and generation-tagged cancellation. Store logical asset IDs, native locators and optional platform file metadata independently. Treat same-file observations and moves as explicit reconciliation inputs. | Test permission failures, missing roots, cancellation, symlink cycles, hard links, case differences and non-UTF-8 names. Report 1K/10K/100K traversal, batch latency, peak memory and cancellation latency. Close when partial results remain usable and stale batches cannot update the workspace. Risks include unreliable file IDs and blocked network filesystem calls. | P0 · M |
| 2 · VM-02 · implemented | Qualify the spatial engine. Start at `native/core/src/{geometry,scene,canvas,density}.rs` and legacy `spatial.ts`, `viewportMath.ts`. | Use VM-01 batches plus deterministic synthetic scenes. Define resize and rectangle selection behavior. Port viewport and hit-test fixtures and compare a grid to the linear reference under lazy insert, move, and dense overlap. Adopt an index only after measuring benefits at target sizes. | Require parity with the linear oracle for boundaries and moves. Report query/update p50/p95/p99 and input-to-frame timing with concurrent scanning. Close when 100K synthetic objects can be navigated with a reproducible frame-time budget. Risk is dense overlap dominating element construction even when querying is fast. | P0 · M |
| 3 · VM-03 · implemented | Extract image ingestion and resource policy. Start at `src-tauri/src/lib.rs::{probe_image_blocking,generate_image_preview_blocking}`, `decode_arbiter.rs`, and `native/{core/src/previews.rs,media}`. | Keep compatibility wrappers in Tauri. Give extracted code explicit path/cache inputs, bounded concurrency and a source fingerprint. Replace the demo preview batch with viewport-prioritized reads and a byte-budgeted cache. Evaluate RAW behavior against an explicit camera/format corpus. | Use shared corrupt, missing, rotated, large and common-format fixtures. Measure discovery-to-first-preview, burst cancel behavior and stable RSS/texture usage while navigating. Require predictable error handling and eviction. Risks include decompression peaks, source changed in flight and ambiguous orientation support. | P1 · L |
| 4 · VM-04 · implemented | Save durable native workspaces and import legacy files. Start at `src/utils/fs.ts::{getCanvasConfigData,loadCanvasFromPath}` and `src-tauri/src/canvas_persistence.rs::replace_canvas_file`. | Extend VM-01 identity and VM-02 layout with a versioned format. Implement explicit relative locators, replace-by-temp, recovery and a read-only import preview. Preserve untranslated fields or report them before saving a new native file. | Verify reopen, old relative and absolute paths, renamed workspaces, inaccessible media, injected write/replace failures and schema evolution. Require byte-identical original files and actionable unresolved-asset reports. Risk is coupling I/O and presentation before the file contract stabilizes. | P1 · L |
| 5 · VM-05 · still frames and silent playback in the macOS app | Establish video feasibility on macOS. Start at `native_video/{worker,controller,frame_packet,profile}.rs` and `nativeVideoCompositor.worker.ts`. | Use the resource rules from VM-03 and presentation hooks from VM-02. Separate decoder process ownership, clock, seeks, and pool from Tauri IPC. Compare a bounded BGRA/YUV upload with native video-surface interoperability on identical fixtures. | Measure first frame, seek, p50/p95/p99 frame delivery, drops, copy cost and RSS for 1 and multiple streams. Exercise missing codecs, cancellation and worker teardown. Require documented quality and measured latency and memory gates before selecting a decoder/surface. Risk is GPU interoperability and long-tail decoder lifetime. | P1 · L |
| 6 · VM-06 · search by name, arrow keys and the information panel done | Add everyday file operations and navigation. Start at the VM-01 domain, native workspace entity, and `src/utils/fs.ts::revealItem` as a behavior reference. | Build search, metadata and keyboard navigation over indexed assets. Model explicit copy, move and rename commands with conflict and recovery semantics after VM-04 stabilizes. | Exercise inaccessible paths, collision and cross-volume interruption. Close after operations produce reliable, reversible or recoverable outcomes. Validate focus and screen reader behavior. | P2 · L |
| 7 · VM-07 · app bundle done, distribution open | Qualify replacement and distribution. Start at `.github/workflows/release.yml`, `src-tauri/tauri.conf.json` and [Migration](MIGRATION.md). | Agree on the required workflow matrix after VM-01 through VM-06. Package and sign platform builds, run install-over/rollback, verify real workspace migration and compare equivalent workloads. | Require native parity for the agreed workflows, preserved legacy data, stable upgrade identity, and measured performance. Keep a rollback build until qualification. Risk is platform-specific installer behavior and unsupported codecs. | P2 · L |

Run the packaged Tauri suite with loopback access before changing desktop behavior. Native CI covers compile and test qualification.

### VM-01 status

Implementation is complete. [Architecture](ARCHITECTURE.md) describes the design and [Benchmarks](BENCHMARKS.md) holds the evidence.

| Criterion | State |
| --- | --- |
| Partial results stay usable and stale batches cannot update the workspace | Met. Covered by core and headless GPUI tests. |
| Permission failures, missing roots, cancellation, link cycles, hard links, case differences | Met on macOS |
| Non-UTF-8 names | Covered by a Linux-only test, which also runs in CI for stacked pull requests |
| 1K/10K/100K traversal, batch and cancellation latency, peak memory | Measured on one host |
| Interactive use | Partly verified. See [the smoke record](NATIVE-SMOKE.md#vm-01-record). |

Open qualification: a real unreachable network volume, a true cold disk, and input-to-frame latency.

The closure review left these concerns to later phases:

| Phase | Concern |
| --- | --- |
| VM-02 | Presented frame time and input-to-frame latency. Replacing a 100,000-file folder holds the main thread for up to about 11 ms while the old scene is freed. A spatial index, only on evidence. |
| VM-03 | Source fingerprints, so a preview matches the file revision it is keyed by. Containing decoder panics. Viewport-driven previews. |
| VM-04 | Persistent identity and rename evidence |
| VM-06 | Filesystem watching, which no phase owned before. Descriptor-relative access, which matters more once the app writes files. |

### VM-02 status

Implementation is complete. [Architecture](ARCHITECTURE.md#spatial-engine-vm-02) describes the design and [Benchmarks](BENCHMARKS.md#vm-02-spatial-engine) holds the evidence.

| Criterion | State |
| --- | --- |
| Navigation, selection, moving, resizing, defined cancellation | Met. Covered by randomized core tests and headless GPUI tests. |
| Proportional images and stable layout at 100,000 objects | Met |
| Domain queries under 1 ms at 100,000 objects | Met, except the drawing plan when every object overlaps: p99 1.15 ms |
| 60 Hz | Met with 100,000 objects |
| 120 Hz | Met apart from isolated missed frames, about 0.5% |
| Trackpad and keyboard feel | Needs an operator. Only synthetic input was tested. |

Left to VM-06: keyboard movement between objects and VoiceOver.

### VM-03 status

Implementation is complete for still images. [Architecture](ARCHITECTURE.md#image-system-vm-03) describes the design and [Benchmarks](BENCHMARKS.md#vm-03-image-system) holds the evidence.

| Criterion | State |
| --- | --- |
| Demand-driven loading, bounded jobs, memory and uploads, stale rejection | Met. Covered by a randomized test of every limit, and measured with 1,000 files. |
| Resolution by size on screen without going blank | Met up to 4,096 pixels |
| Damaged, truncated, unsupported, replaced and deleted files | Met |
| No growth over repeated folder changes | Met over the cycles in Benchmarks. No run of several hours. |
| Compatibility wrappers in Tauri | Not done. The Tauri app keeps its own code, so nothing there can regress. |
| Real photos | Met with [4,258 files](BENCHMARKS.md#real-media-vm-q1). Color was not judged by eye. |
| Network volumes | Not qualified |

Previews on disk, embedded thumbnails and RAW previews followed in [VM-03.1 and VM-03.2](#vm-031-and-vm-032-status). Left for later: tiles above 4,096 pixels and decoding in a separate process.

### VM-03.1 and VM-03.2 status

[Architecture](ARCHITECTURE.md#preview-cache) describes the cache and [the formats](ARCHITECTURE.md#formats), and [Benchmarks](BENCHMARKS.md#preview-cache-raw-and-video) holds the evidence.

| Criterion | State |
| --- | --- |
| An overview shows pictures | Met for 5,387 real files. At VM-Q1 it showed none. |
| A known folder opens without decoding | Met. The same overview takes 0.29 s after a restart. |
| Damaged, outdated and foreign cache files | Met. Covered by tests with damage at any place and with several processes. |
| Limits on size, waiting writes and memory | Met. Memory is 40 to 130 MiB higher than before in one workload, without growth. The cause is not known. |
| Embedded HEIC thumbnails | Met for 37 files of one phone |
| ARW and DNG previews | Met for 192 and 58 files, one camera model each. Other cameras are unknown. |
| Live Photo and RAW with JPEG pairs | The rules exist and are tested with generated files. No real pair was available, also not in 427 ARW files at VM-Q2, and the app does not use them. |

### VM-04 status

Implementation is complete. [Architecture](ARCHITECTURE.md#workspace-documents-vm-04) describes the format and the rules, and [Benchmarks](BENCHMARKS.md#workspaces-vm-04) holds the evidence.

| Criterion | State |
| --- | --- |
| Reopening gives identical bounds, paint order and view, in whatever order files arrive | Met. Covered by randomized tests. |
| Files added, renamed, moved, deleted, disconnected or denied | Met on macOS. Disconnecting was simulated, no real disk was unplugged. |
| A failed or interrupted save keeps the previous file | Met. Every step was made to fail, and the process was killed at random moments. A power failure was not tested. |
| Recovery after a crash | Met. Also seen in the running app after a kill. |
| Undo and redo | Met for everything that changes a document |
| Tauri canvases stay untouched | Met. Compared byte by byte. |
| 100,000 objects | Met |
| The running app | Seen with generated files: moving, cancelling the save panel, the question before closing, recovery, saving in place, reopening, and a file that went missing and came back. |
| Choosing a new file name in the panel, logging out, a real disk | Needs an operator. See [Workspaces](NATIVE-SMOKE.md#workspaces). |

An independent review found 19 defects before delivery. Those that lose or change work are fixed, each with a test. The others are listed under [known limits](ARCHITECTURE.md#known-limits).

**Open for the operator:** the final extension (`.vmanager` now), and the default folder for new documents.

### VM-05 status

Every video in the app shows a frame. [One selected video plays](ARCHITECTURE.md#video-vm-05) in its place on the canvas, without sound.

| Criterion | State |
| --- | --- |
| Still frames | Met for 48 of 48 files |
| First frame, seeking, delivery, copies, memory, several streams | [Measured](BENCHMARKS.md#video) on one Apple M5 |
| Decoder and surface | Selected: AVFoundation or the own MKV reader, VideoToolbox, `paint_surface` after one conversion per frame |
| Playback in the app | [Built, reviewed and measured](CAMPAIGN-III-MACOS.md) |
| Sound, HDR | Open. [What they would take](ARCHITECTURE.md#what-sound-hdr-and-tiles-would-take) |
| Defects found by the independent review | All 15 fixed, each with a generated clip. They were wrong frames after a seek or at a cut, still frames of hidden or cropped parts, and damaged recordings. [Known limits](ARCHITECTURE.md#video-vm-05) remain. |

### CUR status

[Campaign III-A](CAMPAIGN-III-MACOS.md) records the evidence and the open points.

| Package | State |
| --- | --- |
| CUR-01, CUR-02 · flags and filtering | Implemented and reviewed |
| CUR-03 · contact sheets | Implemented and reviewed |
| CUR-04 · quarter turns | Implemented and reviewed. Free angles are not planned. |
| CUR-05 · information panel | Implemented and reviewed. No editing of metadata, and no filter by it. |
| CUR-06 · comparison | Implemented and reviewed, for two photos at a time |
| CUR-07 · full resolution | [Researched only](CAMPAIGN-III-MACOS.md#deep-zoom) |
| CUR-08 · export | Not started |

### macOS

[Qualified](VM-Q2-MACOS.md) on one Apple M5 at 120 Hz with 788 real files. Four defects were found and fixed. [Side by side](VM-Q2-CROSS-PLATFORM.md) compares it with Linux and lists what is left before integration.

### Linux

[Qualified](VM-Q2-LINUX.md) for images on one NVIDIA GPU with X11: rendering, editing, saving and browsing real photos. CI builds and tests the app on Linux without a GPU. Videos have no frame, RAW files no preview, and Wayland was not tried.

### Next steps

Ordered by what they change for someone with a real library.

| Order | Step | Reason |
| --- | --- | --- |
| 1 | The [operator's evaluation](NATIVE-SMOKE.md#evaluation-with-a-real-library) and a review of the stacked pull requests | Trackpad, colors, panels and real disks were never judged by a person |
| 2 | Sign with a Developer ID and notarize the [app bundle](NATIVE-PACKAGING.md#before-giving-it-to-others) | It is signed for this Mac only. The operator has to provide the identity. |
| 3 | Sound for the selected video | Playback is silent. [What it takes](ARCHITECTURE.md#what-sound-hdr-and-tiles-would-take) is known. |
| 4 | Pair Live Photos and RAW with JPEG as one object | Unknown fields survive in the document, so version 1 can be extended. Needs real pairs. |
| 5 | Watch open folders for changes | Changes appear only when the window becomes active or the folder is read again |
| 6 | [Embedded previews of RAW files and still frames of videos on Linux](VM-Q2-LINUX.md#linux-media) | Decide only after someone needs it |

Moving, renaming and deleting media stays out of scope until the operator asks for it.
