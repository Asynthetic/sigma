# Visual Manager engineering roadmap

| Order | Objective and source anchors | Implementation and dependencies | Completion evidence and main risk | Priority and effort |
| --- | --- | --- | --- | --- |
| 1 · VM-01 · implemented | Stream read-only discovery and formalize identity. Start at `native/core/src/discovery.rs::scan`, `scene.rs::ObjectId` and `native/core/src/workspace.rs::Workspace`. | Extend the bounded scanner with a depth and entry budget, incremental batches and generation-tagged cancellation. Store logical asset IDs, native locators and optional platform file metadata independently. Treat same-file observations and moves as explicit reconciliation inputs. | Test permission failures, missing roots, cancellation, symlink cycles, hard links, case differences and non-UTF-8 names. Report 1K/10K/100K traversal, batch latency, peak memory and cancellation latency. Close when partial results remain usable and stale batches cannot update the workspace. Risks include unreliable file IDs and blocked network filesystem calls. | P0 · M |
| 2 · VM-02 · implemented | Qualify the spatial engine. Start at `native/core/src/{geometry,scene,canvas,density}.rs` and legacy `spatial.ts`, `viewportMath.ts`. | Use VM-01 batches plus deterministic synthetic scenes. Define resize and rectangle selection behavior. Port viewport and hit-test fixtures and compare a grid to the linear reference under lazy insert, move, and dense overlap. Adopt an index only after measuring benefits at target sizes. | Require parity with the linear oracle for boundaries and moves. Report query/update p50/p95/p99 and input-to-frame timing with concurrent scanning. Close when 100K synthetic objects can be navigated with a reproducible frame-time budget. Risk is dense overlap dominating element construction even when querying is fast. | P0 · M |
| 3 · VM-03 · implemented | Extract image ingestion and resource policy. Start at `src-tauri/src/lib.rs::{probe_image_blocking,generate_image_preview_blocking}`, `decode_arbiter.rs`, and `native/{core/src/previews.rs,media}`. | Keep compatibility wrappers in Tauri. Give extracted code explicit path/cache inputs, bounded concurrency and a source fingerprint. Replace the demo preview batch with viewport-prioritized reads and a byte-budgeted cache. Evaluate RAW behavior against an explicit camera/format corpus. | Use shared corrupt, missing, rotated, large and common-format fixtures. Measure discovery-to-first-preview, burst cancel behavior and stable RSS/texture usage while navigating. Require predictable error handling and eviction. Risks include decompression peaks, source changed in flight and ambiguous orientation support. | P1 · L |
| 4 · VM-04 | Save durable native workspaces and import legacy files. Start at `src/utils/fs.ts::{getCanvasConfigData,loadCanvasFromPath}` and `src-tauri/src/canvas_persistence.rs::replace_canvas_file`. | Extend VM-01 identity and VM-02 layout with a versioned format. Implement explicit relative locators, replace-by-temp, recovery and a read-only import preview. Preserve untranslated fields or report them before saving a new native file. | Verify reopen, old relative and absolute paths, renamed workspaces, inaccessible media, injected write/replace failures and schema evolution. Require byte-identical original files and actionable unresolved-asset reports. Risk is coupling I/O and presentation before the file contract stabilizes. | P1 · L |
| 5 · VM-05 | Establish video feasibility on macOS. Start at `native_video/{worker,controller,frame_packet,profile}.rs` and `nativeVideoCompositor.worker.ts`. | Use the resource rules from VM-03 and presentation hooks from VM-02. Separate decoder process ownership, clock, seeks, and pool from Tauri IPC. Compare a bounded BGRA/YUV upload with native video-surface interoperability on identical fixtures. | Measure first frame, seek, p50/p95/p99 frame delivery, drops, copy cost and RSS for 1 and multiple streams. Exercise missing codecs, cancellation and worker teardown. Require documented quality and measured latency and memory gates before selecting a decoder/surface. Risk is GPU interoperability and long-tail decoder lifetime. | P1 · L |
| 6 · VM-06 | Add everyday file operations and navigation. Start at the VM-01 domain, native workspace entity, and `src/utils/fs.ts::revealItem` as a behavior reference. | Build search, metadata and keyboard navigation over indexed assets. Model explicit copy, move and rename commands with conflict and recovery semantics after VM-04 stabilizes. | Exercise inaccessible paths, collision and cross-volume interruption. Close after operations produce reliable, reversible or recoverable outcomes. Validate focus and screen reader behavior. | P2 · L |
| 7 · VM-07 | Qualify replacement and distribution. Start at `.github/workflows/release.yml`, `src-tauri/tauri.conf.json` and [Migration](MIGRATION.md). | Agree on the required workflow matrix after VM-01 through VM-06. Package and sign platform builds, run install-over/rollback, verify real workspace migration and compare equivalent workloads. | Require native parity for the agreed workflows, preserved legacy data, stable upgrade identity, and measured performance. Keep a rollback build until qualification. Risk is platform-specific installer behavior and unsupported codecs. | P2 · L |

Run the packaged Tauri suite with loopback access before changing desktop behavior. Native CI covers compile and test qualification.

### VM-01 status

Implementation is complete. [Architecture](ARCHITECTURE.md) describes the design and [Benchmarks](BENCHMARKS.md) holds the evidence.

| Criterion | State |
| --- | --- |
| Partial results stay usable and stale batches cannot update the workspace | Met. Covered by core and headless GPUI tests. |
| Permission failures, missing roots, cancellation, link cycles, hard links, case differences | Met on macOS |
| Non-UTF-8 names | Covered by a Linux-only test that runs in CI |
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
| Real photo libraries, RAW, network volumes, wide-gamut color | Not qualified. Fixtures are generated. |

Left for later: previews on disk, tiles above 4,096 pixels, decoding in a separate process, and RAW with a test corpus.

### VM-04 plan

**Decision.** Save a workspace as one versioned JSON file, replaced atomically, and import Tauri canvases read-only. A database is not justified: 100,000 objects are roughly 15 MB of JSON, and a save rewrites the whole layout anyway. Reconsider it for search and metadata in VM-06.

**What the Tauri format holds** (`src/utils/fs.ts`): `items` with `id`, `type`, `filePath`, `x`, `y`, `width`, `height`, and optionally source size, crop, duration, frame rate and preview paths; `viewport` with `x`, `y`, `zoom`; `settings`; `devMode`. It has no version field. Paths are relative to the project folder where possible. Array order is paint order. A point is on screen at `(item + viewport) × zoom`, while the native camera's offset is in screen points.

**Native format, version 1**

| Field | Content |
| --- | --- |
| `version` | Integer. A newer one opens read-only or is refused with a reason. |
| `root` | Folder that was opened, and the platform file key as evidence |
| `objects` | Asset, bounds and paint position. Only objects that were moved or resized, since the layout can be recomputed. |
| `assets` | Locator relative to the workspace file, plus fingerprint. Paths that are not valid UTF-8 are stored as escaped bytes. |
| `camera` | World position of the center, and zoom |
| `unknown` | Fields that this version does not understand, written back unchanged |

**Steps.** Each one is a reviewable change.

1. `core/src/document.rs`: types, reading with limits on size and count, writing, and round-trip tests with random scenes. Adds `serde_json`.
2. Atomic save: temporary file next to the target, sync, rename, sync the folder. Follow `replace_canvas_file`. Inject failures at each step and require the old file to be intact.
3. Reconcile on open: match by locator, then by file key and size. Use `Catalog::relocate` only when both match and the old path is gone. Report missing files and keep their objects.
4. Import of Tauri canvases: open read-only, show what cannot be translated (crop, video settings), and save only to a new file. Require the original to be byte-identical.
5. App: save, save as, an edited marker, and asking before unsaved changes are lost. Autosave to a recovery file, not to the user's file.
6. Undo, which shares the edit records with step 5.

**Open decision for the owner:** file extension and whether a workspace lives next to the media or in a library folder.

### VM-05 constraints from the image work

- GPUI's image path copies pixels on the main thread and keeps them in memory. At 60 frames per second a 4K stream would copy about 2 GB per second. Video needs a surface, not images.
- GPUI 0.3 offers `paint_surface` on macOS for `CVPixelBuffer` in bi-planar 4:2:0. That is the first candidate. Colors, HDR and pixel ownership are unverified.
- Frames reach the display about 32 ms after submission, because three are queued. Audio sync must account for it.
- Decoders must share a memory budget with previews, and their cancelled calls also count against a thread limit.
