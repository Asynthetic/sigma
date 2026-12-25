# Visual Manager architecture

## Legacy desktop implementation

`src/App.tsx` mounts `InfiniteCanvas`, which coordinates interaction, presentation, and media loading. Zustand separates session, settings, interaction, playback, and diagnostics. The Tauri invoke registry lives in `src-tauri/src/lib.rs`. The table gives the migration-facing interfaces. See [Engineering audit](../engineering-audit.md), [native video](../native-video-playback.md), and [benchmark evidence](BENCHMARKS.md) for more detail.

| Domain and maturity | Source and ownership | Boundary, failure mode, and disposition |
| --- | --- | --- |
| Spatial math and queries · implemented, unit/benchmark verified | `src/utils/viewportMath.ts` (`applyPanDelta`, `applyZoomAtPoint`), `src/utils/spatial.ts` (`querySpatialGridIndex`, `projectItemToScreen`), `src/components/useCanvasViewport.ts` | Camera maps viewport pixels to world coordinates. The grid produces candidates for rectangle queries. Layout changes incur index maintenance. Port tested geometry and keep the linear reference as the correctness oracle. |
| Canvas state · implemented, unit verified | `useCanvasSessionStore`, `useInteractionStore`, `CanvasMediaItem` | Session owns media IDs, layout, viewport and save status. Components own gesture lifecycle and presentation. Reconcile equivalent records to preserve identity. Port data and invariants, rebuild event handling for native input. |
| File access · implemented, desktop qualification pending | `src/utils/drag.ts` (`useTauriDrop`), `src/components/CanvasActions.tsx` (`onDropMedia`), `validate_media_source_path` in `src-tauri/src/lib.rs`, `src-tauri/capabilities/` | Tauri dialogs, drag/drop and persisted grants mediate access. Rust validates requested locators against application scope. Keep the desktop enforcement. Define explicit user-selected discovery roots in native code. |
| Ingestion and export · implemented, mixed verification | `probe_media_blocking`, `probe_image_blocking`, `generate_image_preview_blocking`, `generate_video_thumbnail_blocking`, and `export_video_blocking` in `src-tauri/src/lib.rs` | Metadata and preview operations use real media and can fail on missing, corrupt, unsupported, or ungranted files. Image work uses Rust `image`. Video tooling invokes FFmpeg/ffprobe. Extract `&Path`-based probe/preview functions with explicit cache roots and cancellation. Keep transport-level scope checks in current wrappers. |
| Scheduling and cache · implemented, targeted Rust tests | `src/utils/media.tsx` (`useDecodeArbiterFeeder`), `src-tauri/src/decode_arbiter.rs` (`DecodeArbiter`, `record_generation`), media cache in `src-tauri/src/lib.rs` | Viewport generations stop stale requests from displacing newer requests. Preview work distinguishes visible, prefetch, and background priorities. The cache tracks age and bytes under the Tauri app cache directory. Extract scheduling policy after a measured workload establishes the native queue and eviction requirements. |
| Native image and video rendering · experimental | `NativeImageSurface`, `NativeVideoSurface`, `useNativeVideoManifest`, `src/workers/`, `src-tauri/src/native_video/{controller,worker,frame_packet,profile}.rs` | The frontend builds a visible-video manifest. The Rust controller allocates work, workers decode FFmpeg YUV420 frames, the broker dispatches pooled SVF1 packets, and the WebView worker composites them. Queue pressure can drop stale frames. Preserve the browser path for fallback. Extract frame ownership and policy first, then qualify platform-specific presentation without the WebView. |
| Persistence · implemented, unit verified | `src/utils/fs.ts` (`getCanvasConfigData`, `loadCanvasFromPath`, `resolveProjectPath`), `useCanvasSessionStore`, `src-tauri/src/canvas_persistence.rs` (`save_canvas_atomic`, `replace_canvas_file`) | The frontend normalizes paths and serializes a JSON session. A session queue orders persistence requests. Rust checks the destination and replaces it via a temporary sibling file. Recoverable I/O failures must preserve the original bytes. Reuse the atomic replacement pattern and build a read-only legacy importer. |
| External integrations · export implemented, ComfyUI proposed | `useVideoExportStore`, `configure_tauri_builder`, `export_video_blocking` | Export owns FFmpeg subprocesses, progress and destination validation. Retain existing export in Tauri and qualify native export after playback. The former README described ComfyUI, with no current implementation found under `src/` or `src-tauri/src/`. |
| Verification · implemented | `src/bench/`, `e2e/`, `desktop-tests/`, `src-tauri/tests/`, `scripts/media/`, `fixtures/`, `.github/workflows/` | Vitest checks state/math and benchmarks. Playwright covers browser interaction. Desktop WebDriver exercises the Tauri boundary. Corpus tests aggregate runtime, correctness, and performance diagnostics. Keep the commands as legacy qualification gates and add native workload fixtures before comparing runtimes. |

## Native workspace (VM-01)

`native/core` has no dependencies and no GPUI types. `native/src` turns its state into pixels and input into calls.

| Module | Owns |
| --- | --- |
| `core/src/discovery.rs` | Traversal, limits, batching, backpressure, cancellation and reader threads |
| `core/src/identity.rs` | Locators, file keys, logical assets, resource identity and reconciliation |
| `core/src/spatial.rs` | Geometry, camera, scene objects and the linear visibility reference |
| `core/src/workspace.rs` | Applying batches to the catalog and scene, and rejecting stale ones |
| `src/desktop.rs` | GPUI view, gestures, folder picker, ingestion timer, preview scheduling and status text |
| `src/thumbnail.rs` | Bounded PNG/JPEG preview decoding |
| `src/trace.rs` | Opt-in main-thread timing for qualification runs |

```mermaid
flowchart LR
  root["Argument or folder picker"] --> slot["Latest request"]
  slot --> readers["At most 2 reader threads"]
  readers -->|"queue of 4 batches"| tick["16 ms UI tick"]
  tick --> workspace["Catalog and scene"]
  tick -->|"first 24 images"| previews["One preview batch at a time"]
  previews --> viewport["Culled GPUI viewport"]
  workspace --> viewport
```

### Discovery

`Discovery` owns at most one active traversal. `start` cancels the previous one and returns a `Generation`; `poll` never blocks.

| Concern | Behavior |
| --- | --- |
| Limits | The app reads at most 100,000 entries and 16 levels below the root. Every entry counts, including folders, links and errors, so the limit also bounds the folders waiting to be visited. |
| Batches | At most 256 observations, or whatever is ready at the first entry after 50 ms. Each batch carries running totals, and the last carries the outcome. |
| Backpressure | Four batches may wait. The reader then blocks until the UI takes one, or until its receiver is dropped. |
| Threads | At most two readers exist per window. If both are stuck, one request waits and a newer one replaces it. A panic ends its traversal as interrupted, and the thread returns to the pool. |
| Order | Breadth first, one folder open at a time. Batches are sorted internally; order across batches follows the filesystem. |
| Symlinks | Counted and never followed, whether they point to files or folders. A root that is itself a link is rejected with a reason. |
| Errors | An unreadable folder or entry is counted, the first one is named, and traversal continues. An unusable root ends the traversal with a reason. |
| Writes | None. Discovery only lists directories and reads metadata. |

**Stale results.** The queue belongs to the active traversal, so replacing it discards every undelivered batch. `Workspace::apply` also rejects a batch from any other generation, or one that arrives after the end.

**Cancellation limits.** Cancellation is checked between entries and while the queue is full. It cannot interrupt a system call. A `readdir` or `lstat` blocked on an unreachable network volume keeps its reader thread until the kernel returns. The UI, window close and quit never wait for it, but two such calls hold back later folders, and the footer stays at zero files meanwhile. Up to 255 files already found can also wait behind a stalled call, because age is checked only when an entry arrives.

**Remaining race.** Discovery checks that a folder is not a link and then opens it by path. Something that swaps the folder for a link between those calls can redirect that one read. Preview decoding has the same gap: it reopens the file by path and refuses a link only in the last component, so a swapped parent folder can redirect it. Both only read. Closing the gap needs descriptor-relative access. Discovery is not a sandbox.

### Identity

| Identity | Type | Meaning and lifetime |
| --- | --- | --- |
| Logical asset | `AssetId` | One per locator. Never reused within a catalog, including after another folder opens. |
| Spatial object | `ObjectId` | One placement on the canvas. Several can refer to one asset. Never reused within a scene. |
| Locator | `Locator` | The native path as observed. Never canonicalized, case-folded or converted to UTF-8. Text for display is a separate, lossy conversion. |
| Platform file | `Option<FileKey>` | Device and inode on Unix, otherwise absent. Evidence only: numbers can be reused, and some network filesystems invent them. |
| Media resource | `MediaResourceId` | An asset plus a revision. Previews are keyed by it, and replacing the file behind a locator makes the old key obsolete. |

The locator decides identity. A shared file key is reported and never merges assets.

| Observation | Result |
| --- | --- |
| Same locator again, with or without a key | Same asset, nothing added |
| Same locator, different file key | Same asset, new resource revision |
| New locator, known file key (hard link or rename) | New asset that names the earliest match |
| Names that differ only by case | Separate locators. A case-insensitive volume lists one of them; two spellings of one file share a key. |
| Non-UTF-8 names | Separate locators even when they display identically. Tested end to end on Linux, since macOS volumes reject such names. |
| Rename known to the caller | `Catalog::relocate` keeps the asset and refuses a locator that another asset owns |

A scan cannot tell a rename from a hard link, because the old name may still exist. Persistence and watching (VM-04 and later) can supply that evidence. The app does not call `relocate` yet.

### Workspace integration

Opening a folder replaces the scene and catalog, resets the camera and selection, and releases the previous previews from GPUI's atlas. While a folder is being read, new tiles are only appended: camera, selection, positions and object IDs do not change. The six sample tiles remain.

The view polls every 16 ms while a traversal is active and takes at most one queue (1,024 files) per tick. This bounds the work added to a frame and limits ingestion to about 60,000 files per second. A stalled traversal costs an empty poll per tick. Paths are hashed on the reader thread; hashing them on the UI thread caused an 18 ms stall when the catalog grew.

Previews keep their VM-00 bounds: the first 24 supported files, decoded serially. One decoder runs per window. A request for a newer folder waits for the current image to finish, and only the latest request is kept.

**Preview staleness.** Previews are published together, and only if their folder is still open. Each is keyed by the asset's revision when it was found, so a preview of an older revision is never drawn and its tile stays blank. The app observes each path once per folder, which leaves two gaps. A file replaced or edited between discovery and decoding shows its newer content under the older revision. A change after decoding stays invisible until the folder is reopened.

**Decoder panics.** GPUI runs the decoder on a system dispatch queue, where a panic aborts the app. The corrupt files tested return errors and are skipped, but the decoders have not been fuzzed. VM-03 owns containment.

## GPUI selection and open questions

The evaluated dependencies are the standalone, Apache-2.0 GPUI 0.3.0 and its macOS backend, with a committed lockfile. The [upstream repository](https://github.com/zed-industries/gpui) documents Metal on Apple, DirectX 11 on Windows, and wgpu-backed Linux/FreeBSD paths. This slice directly selects the macOS backend. The umbrella platform package's Linux accessibility dependency could not resolve against the local offline cache. Validate Linux and Windows separately when they are in scope. The legacy Rust pin remains 1.96.1. GPUI's macro build used unstable `trim_prefix` on that pin and compiled with stable Rust 1.100.1. Runtime Metal shader compilation uses the backend's published `runtime_shaders` feature. The `font-kit` feature is also required: without it the backend selects a no-op text system and draws no text. VM-00 omitted it, so its labels and footer were never visible.

GPUI provides native event dispatch, window lifecycle, drawing and retained elements, text shaping, background tasks, application state updates, and AccessKit hooks. The slice exercises pointer and scroll input at the API boundary and uses GPUI elements for the visible tiles. Keyboard navigation, drop targets, roles/announcements, focus, VoiceOver, and release signing remain qualification tasks. Upstream also provides custom drawing, input, drag/drop and image examples. Clip large collections before constructing elements and measure submission, UI responsiveness and memory before deciding whether a custom canvas renderer is needed.

Keep GPUI for the macOS slice because it provides a native interaction loop with a small application boundary. Keep Tauri as the qualified feature reference and fallback during the transition. GPUI's image and texture facilities do not establish native video throughput. Compare a Metal/CoreVideo shared surface with a bounded CPU upload against identical legacy decode workloads. Require measured pixel ownership, upload/copy cost, seek behavior, clock synchronization, and dropped-frame recovery before selecting an approach. Evaluate a separate platform video surface if GPUI texture handoff or synchronization cannot meet that gate.

### VM-00.1 thumbnail scaling and task lifetime

`Camera::project` treats tile position and dimensions as world-space values. `Workspace::viewport` then assigns the image a width of 100% of its padded parent and a height of `max(88 × zoom − 26, 0)` points. The 26-point reserve, border, label text, and padding are screen-space quantities. Before flex allocation, the image-height allowance occupies about 41% of the tile at 50% zoom, 70% at 100%, and 85% at 200%. GPUI's `ImageStyle::default` uses `ObjectFit::Contain`, so aspect ratio and the smaller fit dimension determine the visible image inside that allowance. Below 50 projected points in tile width, both the label and image are removed. These mixed coordinates explain non-proportional scaling. They do not establish that absolute image dimensions reverse direction under a specific gesture.

VM-02 should define a world-space image rectangle that tracks the tile, separate constant-size labels or handles from that rectangle, and make zoom-dependent detail and thresholds explicit. The cached preview is a fixed 128 × 56 maximum BGRA raster. Zoom changes its displayed size and can magnify it, while decode resolution and preview residency are independent. Measure thresholds and aspect-ratio fixtures at each zoom before choosing any LOD or hysteresis policy.

The workspace retains the foreground GPUI task handle so dropping the view cancels its coordinator and drops any awaited background task handle. App quit and view drop stop discovery and set the preview cancellation flag. The serial thumbnail loop checks that flag before each decode, and the foreground task checks it again before publishing. A synchronous filesystem call or decoder already in flight may finish its current operation. Teardown never waits for that work. At most 24 previews are requested. Those downscaled previews retain at most 672 KiB of BGRA pixel payload before GPUI atlas allocation and bookkeeping. Each decode reads at most 8 MiB plus one overflow byte, rejects dimensions above 4,096 on either axis, and requests a 64 MiB decoder allocation limit. Decoder overhead and GPU memory are outside the preview payload bound.
