# Visual Manager

<img src="public/visual-manager-titlemark.svg" alt="" width="320" height="56">

Visual Manager is Asynthetic’s local-first spatial workspace for organizing, inspecting, and working with files and media. It continues the Sigma Canvas project and uses the same repository and Git history.

The working desktop preview uses Rust, Tauri, and React. Drop supported images and videos onto the canvas, arrange and crop them, loop or scrub videos, and save or load workspace JSON. Desktop media probing, previews, and export use Rust and, for video operations, FFmpeg. The experimental native video compositor has a browser-video fallback.

The experimental macOS prototype uses Rust and GPUI. It opens a folder as a zoomable canvas of up to 100,000 files that can be selected, moved and resized, with read-only folder discovery and previews of images, RAW files and videos that load as they come into view and are kept for the next start. Files can be found by name. Arrangements are saved as workspaces, which can be undone, recovered after a crash, and imported from the Tauri app. It runs independently of the Tauri app. Video playback is a separate experiment, and Linux is [feasible but not supported](docs/visual-manager/ARCHITECTURE.md#linux-vm-l01).

[Product page](https://asynthetic.io/products/visual-manager/) · [GitHub Releases](https://github.com/Asynthetic/visual-manager/releases)

## Run the desktop app

Install Node 26 (at least 26.12.1), pnpm 10.32.1, and the Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml). Install [Tauri's platform prerequisites](https://v2.tauri.app/start/prerequisites/) and have `ffmpeg` and `ffprobe` on your PATH for video tooling.

```sh
git clone https://github.com/Asynthetic/visual-manager.git
cd visual-manager
pnpm install --frozen-lockfile
pnpm tauri dev
```

Use `pnpm dev` for browser development and `pnpm tauri build` to build the desktop bundle. During the transition, installer packages use the Sigma Canvas Studio name. See [Migration](docs/visual-manager/MIGRATION.md) for compatibility details.

## Run the native prototype on macOS

Use Xcode with its command-line tools selected and Rust 1.100.1 or a compatible newer stable toolchain. The prototype compiles its Metal shaders at launch.

```sh
rustup toolchain install 1.100.1 --profile minimal
cargo +1.100.1 build --locked --manifest-path native/Cargo.toml
cargo +1.100.1 run --locked --manifest-path native/Cargo.toml -- public/fixtures
```

Scroll with two fingers to pan and pinch to zoom. Click or drag a rectangle to select, drag a selected image to move it, and drag a corner to resize it. **Cmd+1** fits everything in the window and **Escape** cancels a drag. The argument is optional and can be a folder or a workspace. **Cmd+O** opens another one, and **Cmd+S** saves the arrangement. **F** flags what is selected, **R** turns it, **C** compares photos, and the space bar plays a selected video. [Packaging](docs/visual-manager/NATIVE-PACKAGING.md) explains how to build an app bundle. Use the [macOS smoke procedure](docs/visual-manager/NATIVE-SMOKE.md) to verify menus, gestures, and image display. The core has no GPUI dependency and can be tested on its own with `cargo test --locked --manifest-path native/core/Cargo.toml`.

## Verification and architecture

```sh
pnpm lint
pnpm test
pnpm pw:install
pnpm test:e2e
pnpm bench:check
cargo test --locked --manifest-path src-tauri/Cargo.toml
```

See [Development](DEVELOPMENT.md) for media corpus and desktop tests, [Benchmarks](docs/visual-manager/BENCHMARKS.md) for reproducible measurements, and the [architecture map](docs/visual-manager/ARCHITECTURE.md) and [roadmap](docs/visual-manager/ROADMAP.md) for the native transition.

[Apache License 2.0](LICENSE)
