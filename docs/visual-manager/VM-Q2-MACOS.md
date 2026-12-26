# macOS qualification (VM-Q2)

Measured on 2026-12-25 on `qual/vm-q2-macos-hardware`, which starts at `ff3cdc1`, the head of the [Linux qualification](VM-Q2-LINUX.md). An agent ran everything on a physical Mac. Clicks and menu commands were **synthetic** and went to the app in the background. Nobody has judged the feel of input or color by eye: the [checklist](#for-the-operator) is for that.

| Part | State |
| --- | --- |
| All suites, including the playback tests that had never run | PASS |
| Hardware rendering through Metal, frame times at 120 Hz | PASS |
| Browsing 694 real images and 94 real videos | PASS. 18 DNxHR videos have no preview, because macOS has no decoder. |
| Size, orientation and color of previews against other decoders | PASS |
| Saving, recovery and questions before quitting, on APFS and external HFS+ | PASS after one fix |
| The same on exFAT and FAT32, on disk images | PASS after two fixes, with [limits](#file-systems) |
| Memory, threads and open files over 760 folder changes | PASS |
| Video playback | PASS as an experiment. **The app itself plays nothing.** |
| SMB | BLOCKED. Needs a server and its password. |
| Trackpad, physical keyboard, colors by eye, unplugging a real disk, logout | OPERATOR REQUIRED |
| Power loss, external APFS disk, other Macs, battery | NOT RUN |

## Machine

MacBook Pro (Mac17,2), Apple M5 with 4 + 6 CPU cores and 10 GPU cores, 16 GB, macOS 27.3.1 (26C91), Xcode 27.3, Rust 1.100.1, Node 26.13.0, GPUI 0.3.0. Built-in display with 1,800 × 1,169 points at scale 2 and 120 Hz. AC power, no thermal warning. Ordinary apps were open and 2.4 GB of swap was in use throughout.

**Renderer.** The app has Apple's `AGXMetalG17G` driver mapped and is a client of the GPU's accelerator. A Metal System Trace contains GPU work for its frames.

The release executable has 13.4 MB. A window appears 174 to 186 ms after a warm start, with 83 MiB of RSS when idle and 113 to 140 MiB with 24 pictures. No start was cold.

## Media used

Eleven folders that the operator named, on the internal APFS disk and an external USB disk with HFS+, opened read-only: 793 files, 13 GB. Sizes, times and SHA-256 of all of them were the same afterwards.

| Kind | Files | Kind | Files |
| --- | ---: | --- | ---: |
| ARW | 427 | MOV (HEVC, H.264, DNxHR) | 58 |
| JPEG | 201 | MP4 (HEVC, H.264) | 27 |
| HEIC | 63 | MKV (H.264, AV1) | 9 |
| PNG | 3 | Other files | 5 |

**Only generated files** covered AVIF, TIFF, grayscale, CMYK, mirrored orientations, VP9, ProRes and 4K video. DNG was converted from copies of six ARW files. RAW came from cameras of one maker.

## Tests

| Suite | Passed | Failed | Not run |
| --- | ---: | ---: | --- |
| Core, with Rust 1.100.1 and 1.96.1 | 175 each | 0 | 2 need a full disk. They pass on one of 4 MiB. |
| Media, Matroska, video, playback, app | 53, 14, 40, 3, 51 | 0 | |
| Vitest, Playwright | 188, 29 | 0 | 7 that Playwright skips by design |
| Tauri: Rust tests, media smoke, desktop | 39, 24, all | 0 | 4 media checks report NOT_RUN |

Formatting, Clippy with `-D warnings`, Biome, the locked release and workload builds, and the benchmark comparison pass. No test, limit or lint was relaxed.

## Performance

### Canvas

A window of 1,200 × 800 points, 64 images, 240 frames per phase, three runs. **8 of 12,960 frames were missed.** Draw times in ms, p50 / p99, as the range over the runs.

| Phase | 1,000 objects | 10,000 | 100,000 |
| --- | ---: | ---: | ---: |
| Pan at 100% | 0.4–0.6 / 1.9–2.3 | 0.6–0.8 / 2.1–2.7 | 2.7 / 3.8–4.2 |
| Zoom sweep | 0.8–1.0 / 1.9–2.9 | 1.1–1.5 / 3.3–4.4 | 2.9–3.2 / 4.7–4.9 |
| Pan with many objects drawn | 0.8–1.3 / 1.7–3.0 | 2.9–3.6 / 4.4–4.9 | 2.7 / 4.0–4.2 |
| Pan with everything in view | 1.2–2.1 / 1.6–3.1 | 2.9–3.5 / 4.4–4.9 | 2.8 / 2.9–3.3 |
| Rectangle selection | 1.6–2.7 / 2.7–4.1 | 3.0 / 4.1–4.7 | 2.7 / 3.0–3.3 |
| Move everything | 1.0–1.6 / 1.4–2.1 | 2.2–2.4 / 2.7 | 2.7 / 3.0 |

The longest draw at 100,000 objects took 5.4 ms of the 8.3 available. The process peaked at 242, 285 and 310 MiB.

**On screen**, from a Metal System Trace at 100,000 objects: each frame was shown for 8.33 ms at p50 and p99 and 16.67 at most, 32 ms after its work began. The GPU took 0.43 ms at p50 and 1.52 at p99.

**A small regression.** Panning at 100% over 100,000 objects takes 2.7 ms, and VM-02 had recorded 0.7. Older builds run in turn on the same day, two runs each, separate the causes:

| Build | Pan p50 | p99 |
| --- | ---: | ---: |
| VM-02, `be58bf5` | 1.6–1.8 | 2.7–2.9 |
| VM-03, `123710a` | 1.6–1.7 | 3.2–3.3 |
| Campaign II, `61d903e` | 2.5 | 3.5–4.5 |
| This branch | 2.3–2.8 | 3.5–3.8 |

About 1 ms is the state of the machine, probably lower clocks. About 0.8 ms came with Campaign II before either qualification. The commit was not searched for, because frames still take less than half the time they have.

### Browsing

Three runs per state with generated folders. Times are until everything in view is shown. "Empty" is a new cache that fills during the run.

| Step | Files | No cache | Empty cache | Filled cache |
| --- | ---: | ---: | ---: | ---: |
| First picture | 1,000 | 104–106 ms | 89–100 ms | 65–99 ms |
| First screen | 1,000 | 320–339 ms | 289–310 ms | 140–158 ms |
| Overview | 24 | 0.1 s | 0.1 s | 0.1 s |
| Overview | 100 | 0.5 s | 0.1 s | 0.1 s |
| Overview | 1,000 | 5.4 s | 4.0–4.1 s | 0.1 s |

One run per state with each of the eleven real folders, always with the window active: 130 of 22,019 frames were missed, and the longest draw was 11 ms.

| Real folder | Files | First screen, no cache | First screen, filled | Overview, no cache |
| --- | ---: | ---: | ---: | ---: |
| ARW with small JPEGs | 352 | 0.14 s | 0.13 s | 0.18 s |
| ARW and HEIC, external disk | 211 | 0.59 s, probably while the disk woke up | 0.14 s | 0.16 s |
| ARW, external disk | 59 | 0.14 s | 0.13 s | 0.10 s |
| HEIC and videos of a phone | 39 | 0.52 s | 0.14 s | 0.09 s |
| Large JPEGs | 26 | 0.20 s | 0.14 s | 0.09 s |

The system may have had these files in memory, so none of this is a cold disk. A workspace of 1,000 pictures reopens within one frame and finds its files in 42 ms.

### Endurance

| Measure | One process over 185 s |
| --- | --- |
| Folder changes | 600. A run before it had 160. |
| Missed frames | 88 of 21,257 |
| Footprint at the end of each of 30 rounds | 480–631 MiB, without a trend. Peak 867. |
| Live allocations after 15 and 90 s | 65,935 and 66,697 |
| Open files, threads | 47 to 58, and 15 to 27 |
| CPU when idle | 0.0% |

`leaks` finds 272 bytes. About 200 to 270 MiB of the footprint are empty pages that the allocator of macOS keeps, similar to [glibc on Linux](VM-Q2-LINUX.md#performance).

## Pictures

- **Generated, 50 cases against ImageMagick at 512 pixels.** All eight orientations of JPEG and HEIC, two of TIFF and the rotations of AVIF, Display P3, Adobe RGB, CMYK, grayscale, 16 bits, transparency and panoramas. No picture was turned, mirrored or stretched. PSNR is 41 dB or more, and 32 to 33 for two extreme shapes that shrink very far. The mean color shifts by at most 1.5 of 255.
- **Real, 267 pictures at 512 pixels.** None turned or stretched, mean shift at most 1.2. PSNR is 26 dB at worst with medians of 34 to 42. The worst one reaches 49 dB at full size, so only the filter for shrinking differs.
- **RAW.** The app shows the JPEG that the camera embedded and never develops the file. 72 sampled ones match what `exiftool` extracts with 45 dB or more. In these ARW files it has **1,616 × 1,080 pixels, 7% of the 24 megapixels**, so it is soft at 100%, and the app does not say so.
- **Speed.** 694 real images were decoded in 4.7 s without a failure.

| p50 in ms | ARW | HEIC | JPEG | PNG |
| --- | ---: | ---: | ---: | ---: |
| 512 pixels | 6–7 | 109 | 6 | 23 |
| 2,048 pixels | 10–12 | 100 | 10 | |

## Video

| Capability | State |
| --- | --- |
| Length, size, rotation and color of MP4, MOV and MKV | Supported |
| Still frame in the app: H.264, HEVC, AV1, ProRes, MPEG-4 | Supported. 76 of 94 real videos, 70 to 85 ms for the first of a process. |
| DNxHR, VP9 | Unsupported, and the tile says **no preview** |
| Playback in the app, sound | Not available |
| Playback in the [experiment](ARCHITECTURE.md#video-vm-05) | Works, without sound. HDR is converted to SDR. |

In the experiment, VideoToolbox reported a hardware decoder for each of ten clips, four generated and six real. No frame was dropped.

| Clip | First frame | CPU, app + decoder | Seek p50 / max |
| --- | ---: | ---: | ---: |
| H.264 4K60 | 94 ms | 14% + 5% | 70 / 96 ms |
| HEVC 4K60 HLG, 10 bits | 42 ms | 12% + 5% | 71 / 94 ms |
| AV1 4K60 in MKV | 23 ms | 13% + 5% | 71 / 95 ms |
| ProRes 1080p60 | 65 ms | 14% + 7% | 12 / 19 ms |
| Six real clips, 720p to 1080p, 25 to 60 fps | 18–84 ms | 6–18% + 2–6% | 13–48 / 19–104 ms |

Percentages are of one core. Seeks take longer than [recorded before](BENCHMARKS.md#video), because these clips have only one keyframe per second at 60 fps. Two seconds after ten openings the memory is back at about 105 MB.

**Matroska.** Packets, keyframes and seek targets equal those of `ffprobe` in 14 generated and 9 real files with up to 17,597 packets. 42 million damaged files caused no panic, endless loop or excessive reading.

## File systems

| Volume | Core tests | What does not hold there |
| --- | --- | --- |
| Internal APFS | All pass | |
| APFS and case-sensitive APFS, disk images | All pass | |
| HFS+, real USB disk | All pass | |
| exFAT and FAT32, disk images | 164 pass, 11 fail on each | See below |
| SMB | BLOCKED | |

Before the fixes, 39 tests failed on each of the two. Of the 11 that still do, four need hard links or Unix permissions, which these systems lack. Six fail because macOS writes a `._` file beside each file, which these tests count. The app keeps its cache in the home folder, so that does not affect it. The last one is a known limit: a crash in the instant after a name was reserved leaves an empty file.

Locks and `F_FULLFSYNC` work on exFAT and FAT32. The interruption tests kill the process. **They say nothing about a power failure.**

**The cache's reserve of 2 GiB** uses `statvfs`, which counts no purgeable space on APFS: 22.0 GiB where the system could free 26.3. It errs on the careful side. On a disk with 1 GiB free, the app stored nothing and worked on.

## Checked in the running app

| Situation | Result |
| --- | --- |
| **Quit**, **Close Window** and the red button with unsaved work: save, discard, cancel, a cancelled save panel, **Quit** again during the question | PASS |
| **Quit** while 1,000 pictures or 225 videos load | Status 0, no unfinished file |
| `SIGTERM` and `SIGKILL` at six moments while loading | Ends within 41 ms |
| `kill -9` with unsaved work, then a restart | Offered and restored. The saved file was untouched. |
| Unreadable files and folders, then permission given | Named, then shown after **Look for Files Again** |
| A disk image removed by force at ten moments while it was read | The app stayed, idle and with no file open on it |
| A workspace moved together with its pictures | They were found at the new place, and the file did not change |
| Volume absent, back, and replaced by another | Reported in each case, after a fix |
| **Clear Preview Cache** and `--clear-preview-cache` | Removes only its own files |
| 148 of 184 cache entries truncated, changed, emptied or replaced by noise | None was shown. All were made again. |
| Two apps on one cache | No conflict |

## Defects found and fixed

Each was reproduced first and has a test.

| Defect | Where | Now |
| --- | --- | --- |
| **Quit** with a minimized window and unsaved work did nothing visible: the question was inside the window | macOS | The window comes back and asks |
| `._IMG_1.JPG` and `.DS_Store`, which macOS writes itself, were shown as damaged pictures and counted as evidence for the identity of files | All systems, seen on exFAT | Left out |
| Of several first saves at the same moment on a volume without hard links, some failed | All systems | All succeed or report the conflict |
| Another disk whose files have the same numbers went unnoticed. Small volumes number alike: two APFS images both used 17, 18, 19. | All systems | Noticed if size and time differ for more than half of the files |

**Still possible:** another card whose files have the same names, numbers and sizes is not noticed.

## Linux corrections, checked here

Their tests pass on this Mac. These were also seen in the running app or on real volumes: saving without replacing anything, simultaneous saves, a new place accepted only on proof, the count of replaced files, clearing the cache, and MKV files through the reader in its own crate. The playback tests, which had never run, pass.

## Limits

- One Mac, one display, AC power. Nothing here holds for older chips or a 60 Hz display.
- RAW is only as large as the embedded JPEG, and the app does not say that.
- No real pair of a RAW and its JPEG was available: the 176 of equal name carry no metadata, so the app rightly calls them unrelated.
- HDR pictures and videos appear as SDR.
- Logout and **Quit** in the Dock can skip the question. A recovery copy is kept.

## For the operator

None of this has been done. Use copies of photos.

- [ ] **Trackpad and keyboard:** pan, pinch at a pointer position, drag, resize, and the shortcuts, each for a few minutes with a real folder
- [ ] **During a drag,** press **Cmd+Tab**, then return: nothing jumps
- [ ] **Colors:** compare a wide-gamut, an HDR and a RAW photo with Preview
- [ ] **A real disk:** unplug it while pictures load, connect it, and press **Cmd+R**
- [ ] **A camera card** (exFAT): open it, save a workspace on it, then insert another card
- [ ] **Logout** with unsaved work: the app offers it afterwards
- [ ] **An external APFS disk and SMB:** connect them in the Finder and run the command below on each, with 5 GB free. On SMB, tests about hard links and permissions may fail as on exFAT. A test that fails can leave a folder named `vm-…` behind.

```sh
TMPDIR=/Volumes/NAME cargo +1.100.1 test --locked --manifest-path native/core/Cargo.toml
```

## Reproduce

```sh
cargo +1.100.1 build --locked --release --manifest-path native/Cargo.toml --features workloads --target-dir native/target/workloads
app="$PWD/native/target/workloads/release/visual-manager-native"

# Frames, then the same with a trace
VISUAL_MANAGER_OBJECTS=100000 VISUAL_MANAGER_IMAGES=64 caffeinate -diu "$app"
xcrun xctrace record --template 'Metal System Trace' --time-limit 14s --output app.trace \
  --env VISUAL_MANAGER_OBJECTS=100000 --env VISUAL_MANAGER_IMAGES=64 --launch -- "$app"
native/scripts/display-trace.py app.trace visual-manager-native

# Browsing without a cache, with one in FOLDER, and many folder changes
VISUAL_MANAGER_CACHE=off caffeinate -diu "$app" MEDIA
VISUAL_MANAGER_CACHE=FOLDER caffeinate -diu "$app" MEDIA
VISUAL_MANAGER_PHASES=Open,Browse,Overview,ZoomIn,Reopen,Rest caffeinate -diu "$app" MEDIA

# Previews against ImageMagick
native/scripts/compare-pictures.py --help
```

Only rows whose `active` is `true` count: an inactive window draws less often.
