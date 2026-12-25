# Visual Manager engineering roadmap

| Order | Objective and source anchors | Implementation and dependencies | Completion evidence and main risk | Priority and effort |
| --- | --- | --- | --- | --- |
| 1 · VM-01 · implemented | Stream read-only discovery and formalize identity. Start at `native/core/src/discovery.rs::scan`, `spatial.rs::ObjectId` and `native/src/desktop.rs::Workspace`. | Extend the bounded scanner with a depth and entry budget, incremental batches and generation-tagged cancellation. Store logical asset IDs, native locators and optional platform file metadata independently. Treat same-file observations and moves as explicit reconciliation inputs. | Test permission failures, missing roots, cancellation, symlink cycles, hard links, case differences and non-UTF-8 names. Report 1K/10K/100K traversal, batch latency, peak memory and cancellation latency. Close when partial results remain usable and stale batches cannot update the workspace. Risks include unreliable file IDs and blocked network filesystem calls. | P0 · M |
| 2 · VM-02 | Qualify the spatial engine. Start at `native/core/src/spatial.rs::{Camera,Scene}` and legacy `spatial.ts`, `viewportMath.ts`. | Use VM-01 batches plus deterministic synthetic scenes. Define resize and rectangle selection behavior. Port viewport and hit-test fixtures and compare a grid to the linear reference under lazy insert, move, and dense overlap. Adopt an index only after measuring benefits at target sizes. | Require parity with the linear oracle for boundaries and moves. Report query/update p50/p95/p99 and input-to-frame timing with concurrent scanning. Close when 100K synthetic objects can be navigated with a reproducible frame-time budget. Risk is dense overlap dominating element construction even when querying is fast. | P0 · M |
| 3 · VM-03 | Extract image ingestion and resource policy. Start at `src-tauri/src/lib.rs::{probe_image_blocking,generate_image_preview_blocking}`, `decode_arbiter.rs`, and `native/src/thumbnail.rs`. | Keep compatibility wrappers in Tauri. Give extracted code explicit path/cache inputs, bounded concurrency and a source fingerprint. Replace the demo preview batch with viewport-prioritized reads and a byte-budgeted cache. Evaluate RAW behavior against an explicit camera/format corpus. | Use shared corrupt, missing, rotated, large and common-format fixtures. Measure discovery-to-first-preview, burst cancel behavior and stable RSS/texture usage while navigating. Require predictable error handling and eviction. Risks include decompression peaks, source changed in flight and ambiguous orientation support. | P1 · L |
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

### Recommended VM-02 scope

1. **Measure frames first.** Record input-to-frame time while panning and zooming a populated scene. VM-01 measures main-thread availability, not presented frames.
2. **World-space tiles.** Define the image rectangle in world space, keep labels and handles at constant size, and replace the 50-point cutoff with explicit detail rules. Test landscape and portrait images on both sides of it.
3. **Layout for large folders.** Five fixed columns make 100,000 files a strip about 20,000 rows tall. Choose a layout, a fit-to-content command and a minimum zoom together.
4. **Index only on evidence.** The linear query takes about 0.1 ms at 100,000 objects, well inside a frame. Keep it as the oracle and add a grid only if dense overlap or larger scenes need one.
5. **Selection and resize.** Add rectangle selection and resize with parity tests against the linear reference.

Leave viewport-driven previews to VM-03 and rename evidence to VM-04.
