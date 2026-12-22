# Native macOS smoke test

Use an unlocked Apple Silicon desktop with Xcode selected. Record the commit, macOS build, CPU, RAM, display scale, and Rust version. Start from the repository root.

```sh
rustup toolchain install 1.100.1 --profile minimal
cargo +1.100.1 build --locked --release --manifest-path native/Cargo.toml
native/target/release/visual-manager-native public/fixtures
```

1. Check that the window shows six synthetic tiles, one file tile for `mock-image.png`, and a rendered preview after discovery. The footer should report one file and zero entry errors.
2. Start with the pointer over a visible tile corner and scroll to zoom in and out. The corner should stay near the pointer. Drag empty space to pan. Click a tile to select it, drag it, and check that geometry changes while the filename and selection stay with that tile. Click empty space to clear selection.
3. Inspect the same image tile near 50%, 100%, and 200% zoom. Record the tile size and visible image rectangle independently. At a projected tile width below 50 points, the current prototype hides the label and preview together. Record clipping, jumps, or direction changes separately for VM-02.
4. Select **Visual Manager → Quit Visual Manager**, then relaunch and press **Cmd+Q**. On separate launches, use **File → Close Window**, **Cmd+W**, and the red window control. In this single-window prototype, each action should return control to the foreground shell and leave no process for that launch. Check the exit code immediately with `echo $?`. With the app focused, the menus should display their keyboard shortcuts.
5. Launch against a missing directory and repeat zoom, movement, and Quit. The footer should report an unavailable directory while the synthetic tiles stay usable. A temporary directory with a broken `.png` and a valid PNG should still show both filename tiles and a preview for the valid PNG. Quit or close immediately after starting a directory with many supported images. Verify there is no hang or crash and that reopening starts fresh.

```sh
smoke_root="$(mktemp -d /tmp/vm-native-smoke.XXXXXX)"
cp public/fixtures/mock-image.png "$smoke_root/valid.png"
printf 'corrupt PNG\n' > "$smoke_root/broken.png"
native/target/release/visual-manager-native "$smoke_root/missing"
native/target/release/visual-manager-native "$smoke_root"
```

## Release startup and RSS

Compile the macOS observer once, then run workloads separately. It times process launch to the first on-screen normal window owned by that process and samples `ps` RSS five seconds later. It operates on its own child process and uses a temporary directory containing 24 copies of the tracked 640 × 360 PNG for the populated workload. Idle means the six synthetic tiles with no directory argument. Visually verify the populated scene in a separate interactive smoke run before interpreting RSS.

```sh
profile_dir="$(mktemp -d /tmp/vm-native-profile.XXXXXX)"
swiftc native/scripts/measure-macos.swift -o "$profile_dir/measure-macos"
stat -f '%z bytes' native/target/release/visual-manager-native
"$profile_dir/measure-macos" native/target/release/visual-manager-native idle public/fixtures/mock-image.png
"$profile_dir/measure-macos" native/target/release/visual-manager-native populated public/fixtures/mock-image.png
```

Each workload reports the first launch and five consecutive warm launches. For a cold-start proxy, run the workload first after reboot against a previously built executable. Report first-launch and warm results separately and document whether the machine was rebooted. The 10 ms window poll adds sampling uncertainty. A missing window or an exited process is an incomplete sample. The observer uses the macOS CoreGraphics API directly through Swift and terminates its child externally. Use the menu and keyboard smoke checks to qualify normal shutdown.
