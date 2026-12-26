# Migration and compatibility

## Phase 0 identity decisions

| Surface | Phase 0 action | Compatibility and qualification |
| --- | --- | --- |
| README, HTML title and favicon, About, Tauri window title, future GitHub release text | Present Visual Manager and link to `Asynthetic/visual-manager`. The original symbol remains the favicon and the basis of the Visual Manager titlemark. | Playwright asserts the visible product name, source link, and invalid-workspace feedback. |
| Tauri `productName`, installer icons, and historical assets | Keep `SIGMA Canvas Studio` in the installer configuration. Retain archived release filenames and the original `public/sigma.svg` titlemark. | Tauri uses this field for macOS bundle names and Windows installer directories, registry paths, and default WiX upgrade codes. Before a rename, use `pnpm tauri inspect wix-upgrade-code` on the original configuration and verify install-over and uninstall behavior. [Tauri configuration reference](https://v2.tauri.app/reference/config/#productname) |
| `com.asynthetic.sigmacanvas`, desktop test suffix, app data/cache/config | Keep identifiers and path derivation. | Existing Tauri data, WebView storage, permission grants, caches, and playback profiles remain discoverable by the same identity. Source verifies path derivation. An installed upgrade with a seeded profile still needs a platform qualification run. |
| Cargo package `sigma`, executable `sigma`, `tauri_app_lib`, pnpm package `sigma` | Keep internal names, binary references, versions, and release triggers. Update Cargo homepage, repository, and description. | Desktop driver uses the build binary. Future packaging can change names with a documented upgrade path. No custom file association or updater configuration was found in `tauri.conf.json`. |
| Workspace JSON, `canvas.json`, app-local keys | Preserve serialization, relative path rules and atomic replacement. Keep `sigma:canvas-session`, `sigma:screenshot-directory`, `sigma:canvas-background-pattern`, and image/video tuning keys. | Existing unit tests cover legacy relative and absolute locators. Future import needs a corpus of those files plus moved-workspace examples. Copy fixtures into an isolated profile for qualification. |
| IPC commands, SVF1, media schemas, test environment | Keep wire names and packet format, `sigma.media-*.v1` schemas, and `SIGMA_*` test inputs. Retain test bridge names, fixture paths, and diagnostic identifiers used by the existing suites. | Old corpus manifests and machine summaries remain valid. Historical documents and old issue/action links retain their provenance. |
| GPUI app state | Use a separate development binary with its own files. | It writes workspaces where the user saves them, recovery copies to its own folder in Application Support, and previews to its own folder in Caches. It never writes a legacy canvas, preference, cache, or database, and never into a media folder by itself. Rollback consists of running the Tauri app. |

`sigma-final` marks the pre-transition baseline at `88e1a60cb2db848c83bc4ef826d892c111c91b02`. Benchmark output, earlier integration notes, and old issue and run links are historical records.

## Replacement by subsystem

| Subsystem | Disposition | Replacement gate |
| --- | --- | --- |
| Camera transforms, culling, selection | Port behavior and tests from `viewportMath.ts`, `spatial.ts`, and interaction tests. | Linear and indexed queries agree for overlap, boundaries and moves. Native gestures and selection remain correct during background I/O. |
| Workspace, asset and filesystem state | Model logical IDs independently of paths. Add native lookup and indexing in the core. | Validate rename/relink policies, aliases, non-UTF-8 names, case differences, and missing media. |
| Probe, previews, and cache | Extract pure `Path`/bytes-based media functions from Tauri wrappers. Retain scope checks and legacy service behavior. | Shared fixture contracts agree on metadata and corruption. Queue, cache and memory bounds hold under large collections. |
| Scheduling, decode, playback | Retain legacy browser and native-video paths, then reuse scheduling and packet ownership policies where appropriate. | Measure on the same codecs, media, and playback operations. Verify seek correctness, teardown, hardware cost, and dropped-frame recovery. |
| Persistence | Add a versioned format and a read-only importer. Reuse atomic-write experience from `canvas_persistence.rs`. | Restart and recovery preserve native data. Imported old files stay byte-for-byte intact, with unresolved paths reported. |
| Export, launchers and distribution | Retain working Tauri behavior until requirements are qualified for the initial native workflows. | Signed install/upgrade/rollback, launch and supported file paths pass on each supported platform. |

## Importing Tauri canvases

**Open** in the native app reads a canvas JSON file and turns it into a new workspace without a file. The original is only read, and saving always asks for a new name.

| Tauri field | In the workspace |
| --- | --- |
| `items` order, `x`, `y`, `width`, `height` | Paint order and bounds, unchanged. Never refitted. |
| `filePath` | Resolved like in the Tauri app: relative to the canvas file, with `/` or `\`. Windows paths stay unresolved and can be located. Items with the same path share an asset. A link is replaced by the file it leads to, because this app does not follow links. |
| `viewport` | The same content in the top left corner at the same zoom, since the format does not record the window size |
| `sourceWidth`, `sourceHeight` | Size in pixels |
| `crop` | Kept, reported and **not applied**: the object grows by the hidden part, so the visible part stays where it was |
| Videos | Placed and kept, shown as a still frame, reported as not playing |
| `settings`, `devMode`, other fields | Kept under `legacy` and not used |
| Preview paths, `url` | Dropped. They point into the cache of the Tauri app. |

An invalid item refuses the whole file, as in the Tauri app.

## Rollback

Before merge, close the draft or check out the original branch to use the baseline. After merge, revert Phase 0 commits on a branch and rebuild Tauri from the restored configuration. The phase introduces no data migration and leaves existing workspace and settings formats readable by the previous desktop build. Keep the earlier installers and original workspaces during later replacement trials. Archive copies of both build outputs and pin the installer identities before testing any rename.

VM-01 changes only `native/` and documentation. To roll it back, revert its merge commit and rebuild the native binary. The app writes no files, so there is no data to restore, and the Tauri app is unaffected. The same applies to VM-02 and VM-03. VM-02 also lets the native CI workflow run for pull requests that target `feat/**` branches.

VM-04 lets the native app write. To roll it back, revert its merge commit. Earlier builds cannot open `.vmanager` files, so keep them. Recovery copies in `~/Library/Application Support/com.asynthetic.visual-manager.native` are workspaces too: move one elsewhere to keep it, or delete the folder. Media and Tauri canvases were never changed.

From VM-04 on, the app writes files. To roll back, revert the merge commit of the phase and rebuild:

- **Workspaces** (`.vmanager`) stay where they were saved. They are readable JSON, and older builds ignore them. Nothing else depends on them.
- **Unsaved work** may be in `~/Library/Application Support/com.asynthetic.visual-manager.native`. Open the app once and save or delete it before removing the folder.
- **Previews** can be deleted at any time with `rm -rf ~/Library/Caches/com.asynthetic.visual-manager.native`.
- **Media and Tauri canvases** are never written, so there is nothing to restore.
