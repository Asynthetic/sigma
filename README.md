# Visual Manager

<img src="public/visual-manager-titlemark.svg" alt="" width="320" height="56">

Visual Manager is Asynthetic’s local-first spatial workspace for organizing, inspecting, and working with files and media. It continues the Sigma Canvas project and uses the same repository and Git history.

The working desktop preview uses Rust, Tauri, and React. Drop supported images and videos onto the canvas, arrange and crop them, loop or scrub videos, and save or load workspace JSON. Desktop media probing, previews, and export use Rust and, for video operations, FFmpeg. The experimental native video compositor has a browser-video fallback.

The experimental macOS prototype uses Rust and GPUI. It opens a folder as a zoomable canvas of up to 100,000 files that can be selected, moved and resized, with read-only folder discovery and PNG and JPEG previews for the first 24 images. It runs independently of the Tauri app and uses its own transient state. The native roadmap covers progressive media ingestion, persistent workspaces, and native video processing.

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

Scroll with two fingers to pan and pinch to zoom. Click or drag a rectangle to select, drag a selected image to move it, and drag a corner to resize it. **Cmd+1** fits everything in the window and **Escape** cancels a drag. The directory argument is optional, and **Cmd+O** opens another folder. Use the [macOS smoke procedure](docs/visual-manager/NATIVE-SMOKE.md) to verify menus, gestures, and image display. The core has no GPUI dependency and can be tested on its own with `cargo test --locked --manifest-path native/core/Cargo.toml`.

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
