# Phase 0 repository reconnaissance

Live GitHub metadata identified `Asynthetic/sigma` as public and `main` as the default branch. Its tip matched the requested baseline, `88e1a60cb2db848c83bc4ef826d892c111c91b02`. The supplied checkout was clean on `visual-manager-foundation` at that commit. Work proceeded in a separate local clone on `feat/visual-manager-foundation` because the supplied checkout's Git metadata was read-only. SSH could not resolve GitHub in the shell. The GitHub connector verified the live tip and reported write permission.

## Branches and active work

Counts show commits on each side of the verified baseline. GitHub's compare endpoint confirmed the origin branches below. Local branch counts were checked in the supplied checkout.

| Ref | Base only | Ref only | Observation |
| --- | ---: | ---: | --- |
| `main`, `origin/main`, `visual-manager-foundation` | 0 | 0 | Common Phase 0 baseline |
| `origin/docs/architecture-graph-mvp` | 0 | 1 | Live draft [PR #77](https://github.com/Asynthetic/sigma/pull/77) |
| `impl-9` | 0 | 1 | Local README commit |
| `origin/impl-8` | 0 | 2 | Implementation branch |
| `origin/misc4` | 32 | 0 | Historical branch |
| `origin/pre-rel` | 21 | 3 | Pre-release branch |

The GitHub search returned PR #77 as the sole open PR at the baseline. Relevant open issues include [#76 architecture graph](https://github.com/Asynthetic/sigma/issues/76), [#66 Linux LOD culling](https://github.com/Asynthetic/sigma/issues/66), [#72 workspace save destination](https://github.com/Asynthetic/sigma/issues/72), [#5 folder import](https://github.com/Asynthetic/sigma/issues/5), and [#41 platform artifacts](https://github.com/Asynthetic/sigma/issues/41). The baseline push's Test and Build and Playwright runs both succeeded. PR #77 had no returned comments. Its description records a Claude Code Review failure caused by the missing GitHub App. The original clone had zero tags. Live tag and release inventory could not be confirmed. The tracked release workflow targets macOS, Windows, and Ubuntu and requests draft releases.

## Architecture graph disposition

PR #77 is one commit ahead of the verified baseline at `278847743f24cdff8a4fd83d40ad22764f18dee3`. Its triple-dot diff leaves application sources alone. The graph's pinned source anchors and native-video corrections therefore describe the same legacy implementation under evaluation. Its graph schema, rendering, deterministic validation, and distinction between observed edges and declared relationships could be reused. `scripts/architecture/extract.ts` uses the TypeScript compiler for imports, invokes, and worker entry points, plus patterns for Tauri commands. `model.ts` declares current subsystem names and anchors. Native Rust modules, Cargo dependencies, and GPUI wiring need their own extractor and model changes.

Treat [#76](https://github.com/Asynthetic/sigma/issues/76) as parallel documentation work. Review and land PR #77 independently if its maintainers accept its scope. Once both changes land, regenerate the graph for the integrated tree and add a native subtree as the architecture stabilizes. The existing graph is valuable because the Tauri app will remain supported during migration.

The neighboring `visualmanager` checkout had an unborn branch, no remote, and untracked `Cargo.toml`, `.gitignore`, and a Hello World `src/main.rs`. It contained zero GPUI dependencies and no reusable implementation. Phase 0 uses `native/` in this repository so native and legacy work share provenance.

## Toolchain, dependencies, and tracked files

| Area | Evidence and maturity |
| --- | --- |
| Frontend | Node 26, pnpm 10.32.1, React 19, Zustand 5, Vite 7, TypeScript, Biome, Tauri 2 APIs. Baseline Vitest and build verified locally. |
| Legacy Rust | Rust 1.96.1, Tauri 2, Tokio, Serde, the Rust `image` crate, Tauri filesystem/dialog/opener/persisted-scope plugins, and system FFmpeg/ffprobe. Scope approval precedes local file commands. Baseline all-target/all-feature compile verified on macOS. |
| Platform support | Legacy release matrix covers macOS, Windows, and Ubuntu. Browser CI runs on Linux, and the packaged WebDriver suite is macOS-only. Installation and upgrade behavior on all three systems still need direct qualification. |
| Test assets | 251 tracked files at baseline. Largest blobs are two generated 1080p fixtures (about 0.86 MB MP4 and 1.89 MB WebM). The external corpus is ignored and separately provisioned. Existing build, Playwright, and benchmark outputs were ignored. |
| Configuration | No common credential filenames appeared among tracked paths. CI uses repository-provided secrets by name. Tauri retains explicit capabilities and an asset scope confined to app cache. This was a tracked-path and configuration inspection. |
| Native prototype | GPUI and its macOS backend pinned to 0.3.0. Dependency-free domain package, macOS presentation, bounded directory listing, memory-only previews, and in-session layout. See [Benchmarks](BENCHMARKS.md) for verification and [Architecture](ARCHITECTURE.md) for boundaries. |
| Roadmap | Recursive streaming discovery, stable persisted IDs across sessions and moves, durable workspaces, arbitrary-size/RAW media handling, native video, and installer replacement are proposed. Commercial Studio/Render Lab packaging was superseded by the native transition. |

## VM-00.1 integration qualification

The supplied workspace and GitHub both started at PR #78 head `2dfccc09c1bb565bf73a028c80a37b36bf00db21` on `feat/visual-manager-foundation`. The workspace was clean. The user independently built and launched that revision on Apple Silicon and saw a rendered thumbnail. Their smoothness observation is qualitative, and they reported a missing Cmd+Q action and inconsistent thumbnail scaling.

The pinned GPUI 0.3.0 `examples/image/image.rs` and `examples/on_window_close_quit.rs` show an application Quit action and a focused Close Window action. VM-00.1 adopts those routes. The macOS backend dispatches AppKit termination asynchronously, and GPUI calls `on_app_quit` observers before clearing its windows. This prototype still exits upon closing its sole window. Its view owns the foreground coordinator and signals cancellation during teardown, with a separate signal on app quit.

The earlier Tauri failures both occurred in mock apps. Tauri's pinned `mock_context` initializes an empty identifier, and its desktop path resolver appends that identifier to the user's cache directory. The two test paths now assert an isolated temporary cache before invoking the real code. The tests pass locally with the new fixtures, including the sub-second thumbnail and stale-generation checks. A complete packaged desktop run still requires a terminal with loopback access. See [verification and measurements](BENCHMARKS.md) and [interactive smoke](NATIVE-SMOKE.md).

## VM-01 reconnaissance

Work started from `a55914ec20ebc9fa7fdf8e43c9db796ddadb02ee`, with `main` and `origin/main` equal and a clean tree. GitHub now serves `Asynthetic/sigma` as `Asynthetic/visual-manager`; the old remote URL redirects. [PR #79](https://github.com/Asynthetic/visual-manager/pull/79) was open and also edits `native/Cargo.toml` and `MIGRATION.md`.

Every baseline gate passed before changes: 5 core, 3 GPUI, 188 Vitest and 39 legacy Rust tests, plus Biome.

| Finding | Disposition |
| --- | --- |
| The native app drew no text. `gpui_platform_macos` was built without `font-kit`, so labels and footer messages described in earlier documents were invisible. | Enabled the feature. |
| `ObjectId` was a plain index, so replacing a scene would let an old selection point at a new tile. | IDs are no longer reused. |
| Previews were keyed by path and never released from GPUI's atlas. | Keyed by resource and dropped when the folder changes. |
| Discovery ran as one blocking task that published once, limited to 512 entries. | Replaced. |
| Playwright and window measurement were blocked in earlier environments. | Both ran on this host. |
