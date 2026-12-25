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
| RAW, network volumes | RAW is feasible but not implemented. Network volumes are not qualified. |

Left for later: previews on disk, tiles above 4,096 pixels, decoding in a separate process, and RAW with a test corpus.

### Before VM-04

VM-01 to VM-03 are merged into `feat/vm-01-native-discovery`, the primary native branch. PR #80 keeps it open against `main` and is not merged without a new decision. The baseline for comparisons is `be58bf5`.

VM-Q1 tested it with [real media](BENCHMARKS.md#real-media-vm-q1). Still images qualify: 4,258 files without a failure, and memory within its limits. The [operator's evaluation](NATIVE-SMOKE.md#evaluation-with-a-real-library) by eye, trackpad and keyboard is still open.

### Amendments after VM-Q1

Ordered by what they change for someone with a real library.

| Order | Change | Evidence | Where |
| --- | --- | --- | --- |
| 1 | **Store small previews on disk.** Load the overview from them, in sheets that draw many images at once. | With 5,557 files the overview shows no image at all. Lowering the limit of 16 pixels alone would decode every file each time a folder is opened. | New step before VM-05 |
| 2 | **Use embedded thumbnails for the smallest tiers** when their proportions match, then replace them. | HEIC: 2 ms instead of 45 ms. They made up 14% of the images and are the slowest format. | With order 1 |
| 3 | **RAW: show the embedded preview.** Developing RAW stays out of scope. | 1,024 to 1,920 pixels in 4 to 15 ms. The formats need a type hint from the extension. | Small step after order 2 |
| 4 | **Show a still frame for videos.** | 1,238 of 5,955 files are videos and look like unknown files today. | First step of VM-05 |
| 5 | **Pair Live Photos and RAW with JPEG** as one object. | 70 HEIC and MOV pairs, 2 RAW and JPEG pairs. The pairing has to be in the document format before version 1 is final. | VM-04 format, VM-06 behavior |
| 6 | **Sign the app and describe why it reads disks.** | macOS asks for each removable disk, and an ad-hoc signature may cause it to ask again. | VM-07, sooner for daily use |

VM-04 keeps its plan. Two additions: reserve a field that groups several files into one object, and treat a volume that does not answer as **unknown**, never as missing files.

### Linux

- **Core:** passes on Linux in CI with Rust 1.96.1, 65 unit and 15 ingestion tests. The additional one covers names that are not valid UTF-8.
- **Media:** `native/media` is macOS only. Its interface, `probe`, `decode` and `working_bytes`, has no Apple types, so a second implementation can stand beside it. Candidates are libheif, libjpeg-turbo and libraw, or libvips for all formats. Compare speed, memory limits, cancellation and licenses first.
- **App:** `main.rs` builds only a stub outside macOS. GPUI's Linux platform is untested here.
- **Test machine:** Ryzen 9 7900X, 62 GB, GeForce RTX 4070 Ti with Vulkan, Wayland, and the libraries above. It has Rust 1.96.1, and the app needs 1.100.1. No graphical session was running. Nothing was built or changed on it.

### VM-04 plan

Amended on 2026-12-24. The first version stored only objects that had been moved or resized. That does not restore a workspace:

- **Positions depend on arrival.** A slot is the number of files that arrived before. The order follows the filesystem's listing and is sorted only within a batch, which ends after 256 files or 50 ms. A pause in reading changes it, and so does every added, removed or renamed file.
- **Sizes depend on viewing.** An object takes on its image's proportions only when the image was on screen or read ahead. Two identical images can have different bounds.
- **Paint order** is that of arrival, followed by the objects that were raised by moving them.

**Decision.** Save every object of a workspace in one versioned JSON document, replaced atomically. The extension is `.vmanager`, provisionally. Import Tauri canvases read-only. Media files are only ever read. A database is not justified by 100,000 objects. Reconsider it for search and metadata in VM-06.

**Format, version 1**

| Field | Content |
| --- | --- |
| `version` | Integer. A newer one is refused with a reason and never overwritten. |
| `root` | Folder that was opened, relative to the document where possible, and its file key as evidence |
| `assets` | Persistent ID, path relative to the document where possible and absolute otherwise, last known fingerprint, and the image size once known. Paths that are not valid UTF-8 are stored as escaped bytes. |
| `objects` | **Every** object, in paint order from back to front: persistent ID, asset ID, and bounds. Also whether the bounds already follow the image's proportions. |
| `camera` | World position of the center, and zoom |
| Unknown fields | Kept and written back unchanged |

**Rules**

- **IDs** in the document are its own and never reused. Today's `ObjectId` and `AssetId` are counters of one session.
- **Proportions.** The first known size of an image may fit an object only if its bounds do not follow the proportions yet and the user has not resized it. Today the first probe also refits a resized object.
- **New files** found on opening go to free slots after the restored objects. `layout::slot(objects.len())` can land on a restored one.
- **Missing files** keep their object and are reported.
- **Several objects per asset** are allowed. `Workspace::object_of` relies on one object per asset in order of ID and needs a map instead.
- **Replaced files** (`Reconciled::Replaced`) must have their previews checked again. `Workspace::apply` ignores that result today.
- **Recovery files** are separate from the document, in `~/Library/Application Support`. Autosave writes only there, and saving the document removes them. The app writes nothing into the media folder unless the user saves a document there.

**Steps.** Each one is a reviewable change.

1. `core/src/document.rs`: types, reading with limits on size and count, and writing. Tests save and reopen random scenes, with files arriving in a different order, and require identical bounds, paint order and camera. Adds `serde_json`.
2. Atomic save: temporary file next to the target, sync, rename, sync the folder. Follow `replace_canvas_file`. Inject failures at each step and require the old file to be intact.
3. Restore and reconcile, with the rules above: match by path, then by file key and size. Use `Catalog::relocate` only when both match and the old path is gone.
4. Import of Tauri canvases: open read-only, show what cannot be translated (crop, video settings), and save only to a new file. Require the original to be byte-identical.
5. App: open, save, save as, an edited marker, asking before unsaved changes are lost, and recovery files.
6. Undo, which shares the edit records with step 5.

Measure file size and save time with 100,000 objects in step 1. The estimate is 15 to 25 MB.

**What the Tauri format holds** (`src/utils/fs.ts`): `items` with `id`, `type`, `filePath`, `x`, `y`, `width`, `height`, and optionally source size, crop, duration, frame rate and preview paths; `viewport` with `x`, `y`, `zoom`; `settings`; `devMode`. It has no version field. Paths are relative to the project folder where possible. Array order is paint order. A point is on screen at `(item + viewport) × zoom`, while the native camera's offset is in screen points.

**Open for the operator:** the final extension, and the default folder for new documents.

### VM-05 constraints from the image work

- GPUI's image path copies pixels on the main thread and keeps them in memory. At 60 frames per second a 4K stream would copy about 2 GB per second. Video needs a surface, not images.
- GPUI 0.3 offers `paint_surface` on macOS for `CVPixelBuffer` in bi-planar 4:2:0. That is the first candidate. Colors, HDR and pixel ownership are unverified.
- Frames reach the display about 32 ms after submission, because three are queued. Audio sync must account for it.
- Decoders must share a memory budget with previews, and their cancelled calls also count against a thread limit.
