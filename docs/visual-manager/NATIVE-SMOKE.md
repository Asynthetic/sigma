# Native macOS smoke test

Use an unlocked Apple Silicon desktop with Xcode selected. Record the commit, macOS build, CPU, RAM, display scale, and Rust version. Start from the repository root.

```sh
rustup toolchain install 1.100.1 --profile minimal
cargo +1.100.1 build --locked --release --manifest-path native/Cargo.toml
native/target/release/visual-manager-native public/fixtures
```

1. Check that the window shows six synthetic tiles, one file tile for `mock-image.png`, and a rendered preview after discovery. The footer should read `fixtures · 1 files in 1 folders`, and every tile should show its name. Missing text means the `font-kit` feature is off.
2. Start with the pointer over a visible tile corner and scroll to zoom in and out. The corner should stay near the pointer. Drag empty space to pan. Click a tile to select it, drag it, and check that geometry changes while the filename and selection stay with that tile. Click empty space to clear selection.
3. Inspect the same image tile near 50%, 100%, and 200% zoom. Record the tile size and visible image rectangle independently. At a projected tile width below 50 points, the current prototype hides the label and preview together. Record clipping, jumps, or direction changes separately for VM-02.
4. Select **Visual Manager → Quit Visual Manager**, then relaunch and press **Cmd+Q**. On separate launches, use **File → Close Window**, **Cmd+W**, and the red window control. In this single-window prototype, each action should return control to the foreground shell and leave no process for that launch. Check the exit code immediately with `echo $?`. With the app focused, the menus should display their keyboard shortcuts.
5. Launch against a missing directory and repeat zoom, movement, and Quit. The footer should say the folder is unavailable and why, while the synthetic tiles stay usable. A temporary directory with a broken `.png` and a valid PNG should still show both filename tiles and a preview for the valid PNG. Quit or close immediately after starting a directory with many supported images. Verify there is no hang or crash and that reopening starts fresh.

```sh
smoke_root="$(mktemp -d /tmp/vm-native-smoke.XXXXXX)"
cp public/fixtures/mock-image.png "$smoke_root/valid.png"
printf 'corrupt PNG\n' > "$smoke_root/broken.png"
native/target/release/visual-manager-native "$smoke_root/missing"
native/target/release/visual-manager-native "$smoke_root"
```

## Folder ingestion

Create a mixed folder and a large one, then open the large one.

```sh
smoke_root="$(cd "$(mktemp -d /tmp/vm-ingest.XXXXXX)" && pwd -P)"
mkdir -p "$smoke_root/mixed/nested/deeper" "$smoke_root/mixed/locked"
cp public/fixtures/mock-image.png "$smoke_root/mixed/valid.png"
cp public/fixtures/mock-image.png "$smoke_root/mixed/nested/deeper/inner.png"
printf 'corrupt PNG\n' > "$smoke_root/mixed/broken.png"
ln -s nowhere "$smoke_root/mixed/link"
chmod 000 "$smoke_root/mixed/locked"
cargo +1.100.1 run --release --locked --manifest-path native/core/Cargo.toml \
  --example discovery -- create "$smoke_root/large" tree 100000
VISUAL_MANAGER_TRACE=1 native/target/release/visual-manager-native "$smoke_root/large"
```

1. During the first two seconds the footer should count up from `Reading large`. Pan, zoom and drag a sample tile while it does. Nothing should jump, and the tile should stay where it was dropped.
2. Press **Cmd+O**, or use **File → Open Folder…**, and choose `mixed`. The large folder's tiles should disappear. The footer should end at `mixed · 3 files in 3 folders · 1 links skipped · 1 unreadable (locked: permission denied)`, with previews on `inner.png` and `valid.png` only.
3. Open the picker again and cancel. Nothing should change.
4. Open `large` and choose another folder before it finishes. No tile from `large` may appear afterwards.
5. Relaunch on `large` and quit within a second. The process should exit at once with status 0.

Remove the fixture with `chmod 700 "$smoke_root/mixed/locked" && rm -rf "$smoke_root"`.

With `VISUAL_MANAGER_TRACE=1`, each opened folder prints one report to stderr about two seconds after it finishes. `active_gap` is the time between 16 ms ticks during ingestion and `idle_gap` is the same afterwards. `apply` is the work done in each tick.

## Discovery benchmark

Run the sizes one after another on an otherwise idle machine. The script removes its own fixtures and disk image. The largest size takes about two minutes.

```sh
native/scripts/measure-discovery.sh 1000
native/scripts/measure-discovery.sh 10000
native/scripts/measure-discovery.sh 100000
```

## VM-01 record

2026-12-24, macOS 27.3.1 (26C91), Apple M5, 16 GB. An agent drove the release binary in a temporary app bundle through background window control. Key chords were synthetic events sent to the app's window, not presses on a physical keyboard.

A full read takes under two seconds, too short to act in. Steps marked † used the same binary with a preloaded shim that delays each metadata read or image open, which imitates a slow volume.

| Step | Result |
| --- | --- |
| Labels, footer, recursion, skipped link, unreadable folder, corrupt image, previews | Seen as described |
| **Cmd+O** and **File → Open Folder…** | Native panel opened |
| Cancel in the panel | Panel closed, nothing changed |
| Open in the panel | Folder opened |
| Select and drag a tile, pan, zoom while the footer said `Reading` † | All worked, and the moved tile kept its place |
| Replace a 100,000-entry folder while it was being read † | Only tiles from the new folder remained, with previews |
| **Cmd+Q** and **Cmd+W** while reading † | Exited with status 0 |
| **Cmd+Q** and **Cmd+W** while previews were decoding † | Exited with status 0 |
| Red window control while reading † | Exited with status 0 |
| **File → Close Window**, with the panel still open | Process exited |
| Quit by Apple event about 0.9 s into reading 100,000 files | Three of three runs exited with status 0 within 20 ms |

Rapid replacement was driven by a [self-cycling build](BENCHMARKS.md#repeated-folder-changes), because the panel is too slow to operate. An operator should still repeat the shortcuts on a physical keyboard and the gestures on a trackpad.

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
