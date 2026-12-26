# Native macOS smoke test

This uses the plain executable. [Packaging](NATIVE-PACKAGING.md) covers the app bundle, the Finder and the Dock.

Use an unlocked Apple Silicon desktop with Xcode selected. Record the commit, macOS build, CPU, RAM, display scale, and Rust version. Start from the repository root.

```sh
rustup toolchain install 1.100.1 --profile minimal
cargo +1.100.1 build --locked --release --manifest-path native/Cargo.toml
native/target/release/visual-manager-native public/fixtures
```

1. The window should show `mock-image.png` with its name below it and `fixtures · 1 file in 1 folder` in the status bar. Missing text means the `font-kit` feature is off.
2. Scroll with two fingers to pan and pinch to zoom. **Cmd**+scroll and a mouse wheel also zoom. The point under the pointer should stay there. Check 50%, 100% and 200%: the image keeps its proportions, and its name keeps its size.
3. Open a folder with several images. Click one, **Shift**-click another, then drag from the background to select a rectangle. Drag the selection to move it and drag a corner to resize it. Press **Escape** during each drag: everything should return to where it was.
4. Drag with the space bar, the middle button and the right button. Each should pan, also over an image. Try **Cmd+A**, **Cmd+0**, **Cmd+1**, **Cmd+2**, **Cmd+plus** and **Cmd+minus**, and the toolbar buttons.
5. During a drag, switch to another app with **Cmd+Tab** and come back. The dragged images should stay where they were, and moving the pointer should not move them.
6. Switch macOS between light and dark appearance. The app should follow.
7. Quit with **Visual Manager → Quit Visual Manager**, then relaunch and press **Cmd+Q**. On separate launches, use **File → Close Window**, **Cmd+W** and the red window control. Each should end the process. Check the exit code immediately with `echo $?`.
8. Launch with no directory: the window should invite you to open a folder. Launch against a missing directory: it should say why the folder could not be read. A folder with a broken `.png` and a valid one should show both names and one image.

```sh
smoke_root="$(mktemp -d /tmp/vm-native-smoke.XXXXXX)"
cp public/fixtures/mock-image.png "$smoke_root/valid.png"
printf 'corrupt PNG\n' > "$smoke_root/broken.png"
native/target/release/visual-manager-native "$smoke_root/missing"
native/target/release/visual-manager-native "$smoke_root"
```

## Image browsing

Generate a folder of 1,000 mixed images. The copies are APFS clones, so they take about 100 MB.

```sh
library="$(mktemp -d /tmp/vm-library.XXXXXX)/images"
cargo +1.100.1 run --release --locked --manifest-path native/media/Cargo.toml --example library -- "$library" 1000
native/target/release/visual-manager-native "$library"
```

1. Images should appear within half a second, nearest to the center first. Scroll steadily: new images should already be there. Scroll fast: placeholders fill in shortly after you stop.
2. Press **Cmd+1**. All images should fill in within a few seconds while panning and zooming stay smooth. Quit and repeat: they should appear at once.
3. Zoom into one image. It should become sharp in steps, without going blank.
4. Press **Shift+Cmd+D**, select an image and compare what it has with what it wants.
5. Files that cannot be shown name the reason, such as `JPG · damaged`.
6. Edit an image in another app and return. The new version should replace the old one without a gap.
7. Quit while images are loading. The process should exit at once with status 0.

Remove the folder with `rm -rf "$(dirname "$library")"`.

## Workspaces

Use a copy of some images, because a few steps rename files. Save workspaces to another folder.

1. Open the folder, move and resize some images, and press **Cmd+Z** and **Shift+Cmd+Z**. The title shows the edited marker, and undoing everything clears it.
2. Press **Cmd+S** and choose a name. Quit, start the app with the path of the workspace, and compare: positions, overlap, zoom and place should be the same. Repeat with a window of another size.
3. Quit, then rename one image in the Finder, delete another and add a third. Open the workspace. The renamed one is in its place, the deleted one says **missing**, and the new one covers nothing.
4. Select the missing one and use **File → Locate Missing File…**.
5. Edit, then try **Cmd+W**, **Cmd+Q**, **Cmd+N** and the red window control. Each should ask. Try all three answers, and cancel the save panel once.
6. Edit, wait ten seconds, and end the process with `kill -9`. Start the app without a path. It should offer the work, marked as edited.
7. Edit and log out of macOS. After logging in, the app should offer the work.
8. Save a workspace of an external disk, disconnect it, and open the workspace. The images should say **disk not connected**. Connect the disk and press **Cmd+R**.
9. Open a canvas of the Tauri app and compare. Its file should be unchanged.

## Evaluation with a real library

Everything so far used generated images. This is the operator's check. The app opens media read-only. Results stay on your machine: do not add names or screenshots of private photos to the repository.

1. Open a folder you know with a few hundred photos, then your largest one. Note the number of files and how long the first screen takes.
2. Scroll and zoom with the trackpad for a few minutes, as you would when choosing photos. Look for stutter, blank images that stay, and pictures that are too soft for their size.
3. Check portrait photos from a phone, wide-gamut photos, panoramas and screenshots. Compare rotation, proportions and color with Preview. Colors are converted to sRGB, so very saturated ones may look duller.
4. Look for files labelled **no preview** or **damaged** that other apps open.
   - **RAW:** compare rotation and color of ARW and DNG files with Preview. They show the camera's own JPEG, so they may differ from a developed photo and are limited to its size.
   - **Videos:** each should show a frame and a ▶ badge. HDR videos look duller than in QuickTime Player.
5. Press **Cmd+1** to see everything. The first time, about 300 files per second fill in. Quit, start again and repeat: it should take less than a second.
6. Watch **Memory** in Activity Monitor. Up to about 700 MB was measured with generated files. Note anything above 1.5 GB, or growth when you open folders repeatedly.
7. The first time, macOS asks whether the app may read an external disk. Until you answer, the window says that it is waiting. If you use an external or network volume, open a folder there and disconnect it while images load. The app should stay responsive.
8. Edit a photo elsewhere and return to the window. It should update.
9. Press **Cmd+F** and type part of a file name. Go through the matches with Enter, close the search with Escape, and walk with the arrow keys.
10. Press **Shift+Cmd+D** and try the other shortcuts, dragging, resizing and **Escape**.

Report what is wrong, slow or missing, with the file type and size. The [macOS qualification](VM-Q2-MACOS.md#for-the-operator) lists what only a person can still check.

## Choosing photos and playing videos

This is the operator's check of [Campaign III-A](CAMPAIGN-III-MACOS.md). Nobody has done it yet: synthetic input and tests cover the logic, but not how it feels. Use the [app bundle](NATIVE-PACKAGING.md) and a folder of photos that you know. The app never writes to it.

**Choosing**

- [ ] Select a few photos and press **F**. Each gets a mark that is visible on light and dark pictures. Press **Shift+F**: only those remain. Press it again: everything is back, with the same view.
- [ ] Save, quit and open the workspace from the Finder. The flags are there.
- [ ] Turn a portrait photo with **R** and **Shift+R**. It is sharp a moment later. Undo it.
- [ ] Select twenty photos and press **Cmd+L**, then undo. Try **Shift+Cmd+L** for copies.
- [ ] Press **I** and walk through photos with the arrow keys. Compare camera, lens and exposure with Preview. For a RAW file, the panel names the size of the embedded preview.
- [ ] Select several similar photos and press **C**. Zoom into a detail: both sides show the same one. Go through the candidates with the arrow keys, change the side with **Tab**, flag the better one with **F**, and leave with **Escape**.
- [ ] Try **F**, **R**, **I**, **C**, **J**, **K** and **L** while typing in the search field. They must be letters there.

**Playing**

- [ ] Select a video and tap the space bar, or press **K**. Motion should look like in QuickTime Player, on battery too. There is no sound.
- [ ] Drag along the track, press **Escape** during a drag, and step with **J** and **L**.
- [ ] Hold the space bar and drag: that pans and must not play or pause.
- [ ] While it plays: zoom, turn it, move it, flag it, cover the window, minimize it, and let the Mac sleep and wake.
- [ ] Play an HDR video. The status bar says that it is shown as SDR. Judge whether that is acceptable.
- [ ] Unplug the disk of a playing video. It should stop with a reason, and the app should stay responsive.

## Video playback experiment

It is separate from the app and plays without sound. Space pauses, the arrow keys seek, and **Q** quits.

```sh
cd native/video/playback
cargo +1.100.1 run --release --locked -- /path/to/a/video.mp4
```

Compare motion and color with QuickTime Player, on battery too. Try a long MKV, a portrait video from a phone and an HDR video.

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

1. During the first two seconds the status bar should count up from `Reading large`. Pan, zoom and drag an object while it does. Nothing should jump, and the object should stay where it was dropped.
2. Press **Cmd+O**, or use **File → Open Folder…**, and choose `mixed`. The large folder's objects should disappear. The status bar should end at `mixed · 3 files in 3 folders · 1 skipped link · 1 unreadable (locked: permission denied)`, with previews on `inner.png` and `valid.png` only, and `PNG · no preview` on `broken.png`.
3. Open the picker again and cancel. Nothing should change.
4. Open `large` and choose another folder before it finishes. No object from `large` may appear afterwards.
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

## VM-03 record

2026-12-24, same machine, release binary in a temporary app bundle, generated images only. Input was synthetic.

| Step | Result |
| --- | --- |
| 1,000 files opened: JPEG, PNG, TIFF, HEIC, one with a rotation tag | Shown with correct proportions |
| **Fit All** | Everything filled in |
| Damaged, empty and unsupported files | Placeholders name the reason |
| Quit about 0.4 s after launch, while loading | Exited with status 0 within 0.3 s |
| **View > Show Diagnostics** with an image selected | Named the preview it had and the one it wanted. The shortcut did not work: it was **Option+Cmd+D**, which macOS uses to hide the Dock. It is now **Shift+Cmd+D**. |
| Dark and light appearance | Both readable |
| Replacing, editing and deleting files | Covered by headless tests with real files |

## VM-02 record

2026-12-24, same machine as the VM-01 record below, release binary in a temporary app bundle, generated images only. An agent sent pointer events to the window in the background. They are not physical input.

| Step | Result |
| --- | --- |
| Proportions of landscape, portrait, square and panorama images, names, placeholders for other files | Seen as described |
| Rectangle selection of six objects, moving them together, **Fit All** | Worked |
| Dragging one image over others | It stayed on top |
| Light and dark appearance | Both readable |
| Pinch, two-finger scrolling, **Cmd+Tab** during a drag, all shortcuts | Covered by headless tests only. An operator should try them. |

## VM-01 record

This record describes the prototype before VM-02, with its sample tiles and older gestures.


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

Compile the macOS observer once, then run workloads separately. It times process launch to the first on-screen normal window owned by that process and samples `ps` RSS five seconds later. It operates on its own child process and uses a temporary directory containing 24 copies of the tracked 640 × 360 PNG for the populated workload. Idle means no directory argument. Visually verify the populated scene in a separate interactive smoke run before interpreting RSS.

```sh
profile_dir="$(mktemp -d /tmp/vm-native-profile.XXXXXX)"
swiftc native/scripts/measure-macos.swift -o "$profile_dir/measure-macos"
stat -f '%z bytes' native/target/release/visual-manager-native
"$profile_dir/measure-macos" native/target/release/visual-manager-native idle public/fixtures/mock-image.png
"$profile_dir/measure-macos" native/target/release/visual-manager-native populated public/fixtures/mock-image.png
```

Each workload reports the first launch and five consecutive warm launches. For a cold-start proxy, run the workload first after reboot against a previously built executable. Report first-launch and warm results separately and document whether the machine was rebooted. The 10 ms window poll adds sampling uncertainty. A missing window or an exited process is an incomplete sample. The observer uses the macOS CoreGraphics API directly through Swift and terminates its child externally. Use the menu and keyboard smoke checks to qualify normal shutdown.

## Linux

```sh
sudo apt-get install cmake nasm pkg-config libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig-dev
cargo +1.100.1 build --release --locked --manifest-path native/Cargo.toml
native/target/release/visual-manager-native <folder or workspace>
```

With `TURBOJPEG_SOURCE=pkg-config` an installed libjpeg-turbo 3 is linked, and `nasm` is not needed. Name the toolchain, because the repository pins an older one for the old app.

**Which renderer.** Start it with `VK_LOADER_DEBUG=driver` to see the device that Vulkan opens. `nvidia-smi` has to list the process. This must print nothing:

```sh
grep -E 'llvmpipe|lvp|swrast' /proc/"$(pgrep -n visual-manager)"/maps
```

**File panels** come from the desktop portal, which runs in the user session and has to know the display. If the status bar says that no panel appeared, this tells it, until the next logout:

```sh
systemctl --user import-environment DISPLAY XAUTHORITY
systemctl --user reset-failed xdg-desktop-portal-gtk
```

### Over Moonlight

For a person, on a machine whose display is streamed by Sunshine. **Nothing here has been done yet.** Start the app from a terminal in that session, or from elsewhere with its display:

```sh
DISPLAY=:1 XAUTHORITY=<authority file of that display> native/target/release/visual-manager-native <folder>
```

What you see passes six stages. Judge each by its own numbers, and never take the sum for the app:

| Stage | Look at |
| --- | --- |
| Drawing on the host | **Ctrl+Shift+D** in the app. `plan` and `paint` are its own work. |
| Capture and encoding | The Sunshine log, and *host processing latency* in Moonlight |
| Network | *Network latency* and dropped frames in Moonlight |
| Decoding | *Decoding time* in Moonlight |
| Client display | Its refresh rate, V-Sync and frame pacing |

A delay in the stream is not the delay of the app at a display of its own. To tell them apart, repeat a step that feels slow while the host overlay is visible.

- [ ] Text is sharp at the resolution of the stream, and gradients have no bands that the host does not have
- [ ] Panning with the middle button or the space bar follows the pointer without tearing
- [ ] The wheel zooms at the pointer, and a trackpad scrolls and pinches
- [ ] Select, drag a rectangle, move, resize at a corner, **Escape** in the middle of each
- [ ] **Ctrl+Z**, **Ctrl+Shift+Z**, **Ctrl+D**, **Delete**
- [ ] **Ctrl+F**, type part of a name, **Enter**, **Shift+Enter**, **Escape**
- [ ] **Ctrl+S** shows a panel. Save, quit, and open the file again: same places, same view.
- [ ] Edit something and press **Ctrl+Q**: the question appears, **Escape** keeps the window, **Enter** saves
- [ ] Shortcuts reach the app and are not taken by the client
- [ ] Colors of a known photo against another viewer in the same stream
- [ ] A folder of real photos: first overview, then the same after a restart
- [ ] Resize the window, and change the resolution of the stream while the app is open
