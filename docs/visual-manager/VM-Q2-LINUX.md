# Linux qualification (VM-Q2)

Measured on 2026-12-25 on `qual/campaign-ii` at `61d903e` with the changes of `qual/vm-q2-linux-hardware`. Everything here was run by an agent with generated input. No person has judged the app on Linux yet: the [checklist](NATIVE-SMOKE.md#linux) is for that.

| Part | State |
| --- | --- |
| Core, saving, recovery, preview cache, Matroska reader | Unit and integration tested on Linux |
| Window, text, canvas, JPEG, PNG | Hardware-rendered on one GPU |
| Selecting, moving, resizing, duplicating, removing, undo, search, pan, zoom, saving, reopening, quitting | Tested in the optimized app with synthetic X11 input, and checked in the saved file |
| Frame times, browsing, reopening | Performance-qualified on this machine at 60 Hz |
| Application in CI | Compiled and tested on Ubuntu 24.04 without a GPU, in a local container with the commands of the job |
| Feel of input, colors, streaming | Needs an operator |
| Wayland, high density, other GPUs, power loss | Not tested |

## Machine

Ryzen 9 7900X, 62 GiB, GeForce RTX 4070 Ti with driver 620.85.02, Vulkan 1.4, CachyOS with kernel 7.3, X11 with Openbox on a display of 1,920 × 1,080 at 60 Hz and scale 1. The app and its cache were on NVMe with btrfs, and the real photos on a hard disk with ext4.

The Vulkan loader reports the NVIDIA GPU and its driver, `nvidia-smi` lists the process, and no software renderer is mapped into it. On X11, GPUI presents in FIFO mode, so frames follow the display. GPUI logs which adapter it takes, but the app has no logger. It would run on a software renderer without a word.

The locked release executable has 42.2 MB (macOS: 11.5 MB). A window is there 220 to 240 ms after the start, with 197 MiB of RSS.

## Performance

A window of 1,200 × 800, 240 frames per phase, 64 images. Draw times are p50 / p99 in ms. **No frame was missed.**

| Phase | 1,000 objects | 10,000 | 100,000 | M5, 100,000 (p99) |
| --- | ---: | ---: | ---: | ---: |
| Pan at 100% | 0.16 / 0.31 | 0.20 / 0.41 | 0.65 / 1.04 | 1.7–2.9 |
| Zoom sweep | 0.25 / 0.72 | 0.34 / 1.56 | 0.78 / 1.89 | 3.7–5.7 |
| Pan with many objects drawn | 0.34 / 0.66 | 1.26 / 1.62 | 1.73 / 2.86 | 4.4–5.7 |
| Pan with everything in view | 0.58 / 0.91 | 1.45 / 1.95 | 3.15 / 3.63 | 3.7–4.1 |
| Rectangle selection | 0.72 / 1.11 | 2.19 / 4.46 | 3.69 / 5.26 | 3.7 |
| Move everything | 0.40 / 0.56 | 0.72 / 0.99 | 4.64 / 5.12 | 3.4–3.5 |

The [M5](BENCHMARKS.md#frames-in-the-real-app) drew four times the pixels at 120 Hz. CPU, GPU, renderer, density and refresh rate all differ, so the columns do not say which system is faster. What limits both is the same: work on the main thread that grows with all objects, in selecting and moving 100,000. That would not fit into 120 Hz with much more.

**Browsing**, time until an overview is complete:

| Files | No cache | Cold cache | Warm cache | Failed |
| --- | ---: | ---: | ---: | ---: |
| 1,000 generated, 12 to 24 MP, NVMe | 2.3 s | 0.6 s after browsing | 0.2 s | 0 |
| 745 real JPEGs, 24 MP, hard disk | | 37 s | 0.2 s | 0 |
| 219 real JPEGs among 377 files, hard disk | | 2.4 s with the files partly in memory | 0.2 s | 0 |

Files without a preview (RAW, videos, sidecars) are named on their tiles and not tried again: the queue is empty and the process idle. Reopening a workspace of 1,490 objects shows all of them in the next frame, and looks for the files in 67 ms.

**Appearance.** 60 of the real JPEGs were decoded to 512 pixels and compared with Pillow: all had the same size and orientation, a PSNR of at least 35.8 dB (median 46), and no mean color shift above 0.3 of 255. None had an embedded profile.

**Memory.** With 1,000 images, the process grows to 470 MiB and stays there after the pictures are closed, while the app holds 12 MiB. This is not a leak: with `GLIBC_TUNABLES=glibc.malloc.mmap_threshold=131072:glibc.malloc.trim_threshold=131072` it falls back to 77 MiB. glibc keeps freed blocks of 128 KiB to 1 MiB, which are previews of 256 and 512 pixels. The setting makes the longest draw 7 ms instead of 2 to 3, so the app does not set it. Returning memory while the app is idle would be the better way. The GPU has its own copy of each texture: 38 MiB when idle, up to 210 MiB here. No limit in the app counts that.

## Defects found and fixed

Each was reproduced first, and has a test.

| Defect | Now |
| --- | --- |
| Saving under a free name replaced any file that appeared just before the rename, even a photo | Never replaced |
| Of eight simultaneous saves that knew one version, several reported success | Exactly one |
| Without its disk, a workspace adopted other photos with the same names | Sizes and times have to prove a new place |
| Another disk at the old place went unnoticed | The status bar counts replaced files |
| A hostile workspace took up to 140 times its size, measured with 32 MiB. The limit of 256 MiB would have allowed about 35 GB. | Refused in 0.3 s without extra memory. Honest ones of 100,000 objects take 104 instead of 75 ms to read, in the background. |
| Unknown fields in `root` and `view` were lost | Kept |
| **Ctrl+Q** twice ended the app on Linux while it asked about unsaved work | The question stays |
| Questions on Linux were cut off and ignored the keyboard | They wrap. Enter and Escape answer. |
| Saving did nothing visible when the desktop portal could not show a panel | The status bar says so |
| The tests of video playback were linted in CI and never run | They run on macOS. **Not yet seen to pass**, because this machine cannot run them. |
| The measured workloads did not compile on Linux | They do |

The [guarantees](ARCHITECTURE.md#saving) differ: apps of this kind take turns through a lock, and any other program can still lose what it writes to an existing workspace in the instant before the rename. Interruption was tested by killing the process, not by cutting the power.

## Matroska reader

60 million damaged files, made from five small valid ones by changing, removing, repeating and truncating parts, caused no panic, no endless loop and no excessive reading, with 2 GiB of address space. A file made of nothing but false cluster marks is read fewer than 40 times over. Against `ffprobe`, the packets, keyframes and 11 seek targets agree in 14 of 14 generated files and 4 of 4 real AV1 files with up to 10,150 packets. VP9 is refused as unsupported.

```sh
cd native/matroska
VM_FUZZ_ROUNDS=6000000 VM_FUZZ_SEED=1 cargo +1.100.1 test --release --locked damage
cargo +1.100.1 build --release --locked --example packets
python3 ../scripts/compare-matroska.py ../video/tests/fixtures/*.mkv
```

## Linux media

Recommendations only. Nothing here is implemented.

- **RAW.** 12 of 12 sampled ARW files contain a JPEG of 1,616 × 1,080 that takes 2.5% of the file. Reading it needs a small bounded TIFF reader and the present JPEG decoder, as on macOS. Developing a file with LibRaw takes 0.3 s and does not match what the camera shows. No RAF file was available, so Fujifilm RAW is **not evaluated**.
- **HEIC.** libheif is the candidate. It is a large native dependency with a history of security fixes, so it belongs in a separate process or behind strict limits. No real file was available.
- **Videos.** NVDEC decoded every codec found: H.264, AV1 and VP9 up to 4K, and HEVC up to 1440p, with the decoder seen at up to 100% and 240 to 600 MiB of GPU memory per stream. Eight CPU threads were faster for most of the samples, so one still frame per file needs no GPU decoder. Playback does: GPUI 0.3.0 has no way to draw a decoded surface on Linux, and copying every frame through its images was already too expensive on macOS.

| Decoded by | H.264 1080p | H.264 4K | HEVC 1440p | AV1 4K | VP9 4K |
| --- | ---: | ---: | ---: | ---: | ---: |
| NVDEC, frames/s | 688 | 259 | 1,093 | 470 | 434 |
| 8 threads, frames/s | 1,373 | 429 | 797 | 543 | 1,167 |

Up to 15 s of one file each, read from a hard disk, so these are orders of magnitude.

- **Many large recordings.** 728 MP4 files of 127 GB are listed in under 1 ms once the folder is in memory. All sampled ones have their index at the end. Finding and reading it takes 68 KiB and 17 ms per file, and 0.35 s for 32 files at once with 16 readers. The same with one `ffprobe` process each takes 79 ms per file, or 0.57 s. Two of 40 files in a first sample could not be read by `ffprobe`, and later samples of 32 had none or one. More than eight readers gain little on a hard disk.

The contract of `native/media-linux` is that of `native/media`: same errors, limits, orientation and cancellation. The cache stores the same pixels for both. Different formats are supported, so `REPRESENTATION` has to be raised when a platform gains one that changes existing entries.

## Still to verify on macOS

- [ ] All suites, including the playback tests that CI now runs for the first time
- [ ] Saving to APFS, exFAT and SMB: hard links, the fallback without them, and locks
- [ ] Reopening a workspace that was moved with its media, and one whose disk is absent
- [ ] **File → Clear Preview Cache**, and the 2 GiB reserve, where APFS reports purgeable space differently
- [ ] MKV files in the app after the reader moved to its own crate. It compiles and passes Clippy for macOS here, and did not run.
