# Linux and macOS side by side (VM-Q2)

What the two campaigns of 2026-12-25 say together. The evidence is in [Linux](VM-Q2-LINUX.md) and [macOS](VM-Q2-MACOS.md). Linux was measured at the commits before the fixes from macOS, and **has to be tested again with them**.

## What holds on both

Same code, and the same tests pass on each system:

- A save never replaces a file that is not a workspace, or one that appeared in between. Of several saves that know one version, one succeeds.
- A killed process leaves whole files and a recovery copy.
- A workspace adopts files in another place only on proof, and says when files were replaced.
- Unknown fields survive. Hostile documents are refused within the memory limits.
- Damaged cache entries are never shown.
- No growth over repeated folder changes. Both allocators keep freed pages.
- The Matroska reader agrees with `ffprobe` and survives tens of millions of damaged files.

**Neither campaign tested** a power failure, a network volume, or a person's judgement of input and color.

## Comparable workloads

A window of 1,200 × 800 points with 100,000 objects and 64 images, 240 frames per phase. Draw times in ms, p50 / p99.

| Phase | Linux, Ryzen 9 7900X | macOS, M5 |
| --- | ---: | ---: |
| Pan at 100% | 0.7 / 1.0 | 2.7 / 3.8–4.2 |
| Zoom sweep | 0.8 / 1.9 | 2.9–3.2 / 4.7–4.9 |
| Pan with many objects drawn | 1.7 / 2.9 | 2.7 / 4.0–4.2 |
| Pan with everything in view | 3.2 / 3.6 | 2.8 / 2.9–3.3 |
| Rectangle selection | 3.7 / 5.3 | 2.7 / 3.0–3.3 |
| Move everything | 4.6 / 5.1 | 2.7 / 3.0 |
| Time available per frame | 16.7 | 8.3 |
| Missed frames, all sizes | 0 | 8 of 12,960 |

**These columns do not rank the systems.** The Mac drew four times the pixels at twice the rate, on another CPU and GPU. A busy desktop ran beside it. What they share is the cause of the cost: work on the main thread that grows with all objects.

| 1,000 generated files, overview | Linux | macOS |
| --- | ---: | ---: |
| No cache | 2.3 s | 5.4 s |
| Cache filled by earlier browsing | 0.2 s | 0.1 s |

The mix of files differs too: the Mac also decoded HEIC and TIFF, which Linux does not show. The real folders were different photos on different disks, so their times are not compared at all.

## Media

| | Linux | macOS |
| --- | --- | --- |
| JPEG, PNG | Yes | Yes |
| HEIC, AVIF, TIFF, GIF, WebP | No preview | Yes |
| RAW | No preview | The embedded JPEG only, 1,616 × 1,080 in the ARW files seen |
| Videos: length and size | MKV reader only, not used by the app | MP4, MOV, MKV |
| Videos: still frame | No | H.264, HEVC, AV1, ProRes, MPEG-4. Not VP9 or DNxHR. |
| Playback | No | Experiment outside the app, without sound |
| Checked against another decoder | 60 real JPEGs | 267 real pictures, 72 RAW files, 50 generated cases |

## Real files

| | Linux | macOS |
| --- | ---: | ---: |
| Images | 964 JPEGs | 694 in JPEG, PNG, HEIC and ARW |
| Videos | 4 through the Matroska reader | 94 |
| Failed | 0 | 0 images, 18 videos that macOS cannot decode |

Neither set has AVIF, TIFF, DNG or a real pair of a RAW and its JPEG, and all RAW files are of one maker.

## Differences to know

| Topic | Linux | macOS |
| --- | --- | --- |
| Renderer | Vulkan. Would take a software renderer without a word. | Metal, seen on the GPU |
| Quitting with unsaved work | The app draws the question | A sheet of the window. A minimized window now comes back first. |
| Leaving without the question | Not known | Logout and **Quit** in the Dock. A copy is kept. |
| Files that the system adds | | `._*` and `.DS_Store` are left out, on Linux too |
| Volumes without hard links | Unit tests | exFAT and FAT32 on disk images. A crash while a name is reserved leaves an empty file. |

## Before integration

- [ ] Run the suites on Linux again with this branch. The four fixes change shared code in `native/core` and `native/src`, and were not compiled there.
- [ ] Merge in order: Linux into `qual/campaign-ii`, then macOS.
- [ ] [The operator's checks on macOS](VM-Q2-MACOS.md#for-the-operator) and [on Linux](NATIVE-SMOKE.md#linux)
- [ ] Decide on the file extension, signing, how videos are played, and whether Linux is supported

Nothing found on macOS blocks the integration of Campaign II. A release needs the operator's checks.

## Priorities

Recommendations, none implemented.

| Order | Step | Reason |
| --- | --- | --- |
| 1 | Say in the app that a RAW picture is the camera's small JPEG | It looks like a bad preview, and nothing explains it |
| 2 | Sign the app | macOS asks again for each disk |
| 3 | Find the 0.8 ms that Campaign II added to panning over 100,000 objects | Small now, and it grows with the objects |
| 4 | Return memory while idle | 200 to 270 MiB of empty pages on macOS, more on Linux |
| 5 | Video playback in the app | The decoder is qualified. Sound, color and memory need decisions. |

**Separate product work,** noted and not started: a better choice of the nearest object for the arrow keys, which already select one, stars or bookmarks, setting selected photos apart, rotating by hand, notes, and lists of selected photos.
