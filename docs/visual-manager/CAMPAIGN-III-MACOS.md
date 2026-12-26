# Campaign III-A: choosing photos and playing videos on macOS

Built and measured on 2026-12-25 on `qual/campaign-iii-macos`, which starts at `bd53a68` on `main`. An agent did all of it on a physical Mac. **No person has used the result yet.** Key presses and clicks were synthetic. The [operator's checklist](NATIVE-SMOKE.md#choosing-photos-and-playing-videos) covers what only a person can judge.

The native app now opens from the Finder, flags, filters, arranges, turns, inspects and compares photos, and plays one selected video without sound. It never writes to a photo or video.

## Status

| Package | Issues | Implemented | Tests | Reviewed | Real media | Performance | Operator |
| --- | --- | --- | --- | --- | --- | --- | --- |
| App bundle (VM-07) | #96 | Yes, for this Mac | `check-bundle.sh`, app tests | Yes | – | Start time | Open |
| Flags and filter (CUR-01, CUR-02) | #102, #103 | Yes | Unit, integration | Yes | Yes | Yes | Open |
| Contact sheets (CUR-03) | #104 | Yes | Unit, integration | Yes | Yes | Yes | Open |
| Quarter turns (CUR-04) | #50 | Yes | Unit, integration | Yes | Yes | Yes | Open |
| Information panel (CUR-05) | #73, #97, #61 | Yes, read only | Unit, integration | Yes | Yes, all 788 files | Yes | Open |
| Playback (VM-05.1) | #98 | Yes, silent and SDR | Unit, integration | Yes | Yes, 76 videos | Yes, [30 minutes](#playing-for-a-long-time) | Open |
| Comparison (CUR-06) | #105 | Yes, two at a time | Unit, integration | Yes | Yes | Memory | Open |
| Sound, HDR | #58 | No | – | – | – | – | [Researched](#findings-for-later-work) |
| Full resolution (CUR-07) | #106 | No | – | – | – | – | [Researched](#deep-zoom) |
| Export (CUR-08) | #7 | No, deferred | – | – | – | – | – |

- **Unit and integration tests** ran on this Mac. Those of the app use a real window model, real decoders and synthetic input, but draw nothing on a screen.
- **Rendered by the GPU:** the frame, playback and start measurements below ran in real windows. Nobody compared their pixels with a reference in this campaign.
- **Linux:** the core, the app and its media crate are compiled and tested by CI only. Playback is absent there, and the information panel knows JPEG and PNG.
- **Production readiness** is not claimed. The app has no Developer ID, no notarization, and no operator's verdict.

## What changed for the user

See [the commands](ARCHITECTURE.md#choosing-photos-cur-01-to-cur-06), [playback](ARCHITECTURE.md#video-vm-05) and [packaging](NATIVE-PACKAGING.md). Decisions worth knowing:

- Flags belong to the file, turns to the object on the canvas.
- The filter, the panel and a comparison are ways to look. They are not saved and cannot be undone.
- A RAW file says that it shows the camera's embedded preview, and how large that is. All 427 RAW files of the corpus have only 1,616 × 1,080 pixels in it, from sensors with 10 to 24 megapixels. So sharpness cannot be judged on them at present.
- The panel never shows a location. It says that the file contains one.
- A video opens nothing until it is played, and only one plays.

## Changed contracts

For [Campaign III-B](#for-campaign-iii-b) and everyone else who builds on the core:

| Contract | Change | Compatibility |
| --- | --- | --- |
| Document, version 1 | Optional `flagged` on assets and `rotation` on objects. Copies and merged files keep unknown fields. | Older documents open unchanged. An older app keeps both fields, with [limits](ARCHITECTURE.md#an-older-version-of-the-app). |
| `Previews<T, K>` | Generic over the subject. The app uses `Shown`, an asset in one of four turns. `adopt` and `outdate` keep turns at the same revision. | `K` defaults to `AssetId` |
| `Scene` | Objects can be hidden. `is_shown` tells. | All are shown by default |
| Media crates | `details(path, cancelled)` returns `Details` | Every platform crate needs it. `native/media-linux` has it. |
| `Player` | Turns, resizes, and stops when its file changes | macOS only |
| `playback` module of the app | `no_playback.rs` has the same functions for systems without a player | Linux compiles against it |

## Tests

| Suite | Passed |
| --- | ---: |
| Core, Rust 1.100.1 and 1.96.1 | 239 each |
| App, with and without `workloads` | 101 each |
| Media | 58 |
| Video | 52 |
| Matroska | 14 |
| Playback experiment | 4 |
| `check-bundle.sh` | 28 checks |
| Web unit tests, Node 26.13 | 188 |
| Playwright | 29, and 7 that the suite skips |

Formatting, Clippy with warnings denied, and Biome are clean. Before the campaign, the native suites had 336 tests. CI runs the same suites on macOS, checks the bundle, and builds and tests the core and the app on Linux.

## Real media

The operator named eleven folders with 788 photos and videos. They were only read.

- **Every file** was described, without an error. The size in the panel is that of the picture in all 788.
- **The whole workflow** ran on seven combinations of folders with an ignored test: open a library, look at up to 24 photos and their information, flag a third, filter, arrange a contact sheet, turn, compare with a flag that is taken away and undone, save, open the document in another window, compare everything with what was saved, play up to 20 videos with steps, pauses and turns, and return to the photos.

| Photos | Overview | After comparing | Videos played | After the return |
| ---: | ---: | ---: | ---: | ---: |
| 352, half of them RAW | 1.7 s | 325 MiB | 10 | 295 MiB |
| 26 HEIC | 1.7 s | 354 MiB | 13 | 127 MiB |
| 59 RAW | 0.6 s | 113 MiB | 5 | 94 MiB |
| 211, mostly RAW | 2.1 s | 237 MiB | 18 | 191 MiB |
| 26 HEIC, with three other video folders | – | – | 3, 16 and 11 | 357 to 364 MiB |

Everything came back as saved. No video was refused, and no thread of a player stayed. Names, sizes, and modification and change times of all source files were the same afterwards. The memory is that of a test process without a screen. The preview budget of 256 MiB is most of it.

18 DNxHR videos have no picture and cannot be played, because macOS has no decoder for them. The app says so.

```sh
VISUAL_MANAGER_JOURNEY=/photos:/videos cargo +1.100.1 test --release --locked \
    --manifest-path native/Cargo.toml --features workloads journey -- --ignored --nocapture
```

## Performance

[Benchmarks](BENCHMARKS.md#campaign-iii-a) has the numbers. In short:

- **Canvas.** No difference from before the campaign beyond the noise: 100,000 objects still take 1.7 to 2.9 ms per frame at p50 and stay below 5 ms at p99, at 120 Hz.
- **Start.** ENDLAUNCH
- **Curation.** Flagging, filtering and turning 100,000 objects takes 0.1 to 1.2 ms. A contact sheet of 100,000 copies takes 21 ms.
- **No budget was raised.** The player has [its own](ARCHITECTURE.md#video-vm-05), which was planned.

### Playing for a long time

ENDURANCE

## Independent review

Six reviewers, none of whom had written the code, read it and tried to break it with tests of their own. Every confirmed defect below was reproduced, fixed and got a regression test, unless it says otherwise. No finding was a loss of data or a change to source media.

| Area | Found and fixed |
| --- | --- |
| Bundle and permissions | A start from the Finder did not mention recoverable work. The check looked at the first type only and hid why a build failed. An old executable could be signed. The permission texts did not fit all uses. |
| Turning and hit testing | Two turns of one file could show different versions of it, and turning back could stop a playing video. A turn could be blank for a moment. Objects at the edge of the world could not be saved. No flag was drawn on a playing video. Almost square videos could be distorted. |
| Documents | Undo could bring a removed object back in another size. This is older than the campaign. Saving while filtered kept the wrong view. Copies and merged files lost unknown fields. |
| Playback | Playing again after an end out of sight showed one frame. Stepping back from the end could do nothing. A blurry frame could stay after a zoom. A replaced file was called damaged. A hanging disk caused constant redraws. |
| Resources | One file that does not answer could take both threads of the panel. A panic there would have ended the app. |
| Comparison, and the fixes above | **One fix was wrong:** a turned photo whose file was gone was read again without end. A flag could move the canvas behind a comparison, and undo could change it unseen. Smaller jumps and needless reads. |

Known and not fixed:

- If a document is still loading while the app asks about recoverable work, choosing **Recover** has no effect. The copy stays, and the button in the toolbar offers it.
- If two turns of a photo are read at the moment its file changes, and no thread is free, both can show the older version until the window becomes active again. This was reasoned and not reproduced.

## Findings for later work

[What sound and HDR would take](ARCHITECTURE.md#what-sound-hdr-and-tiles-would-take) is in the architecture. Both are feasible. Sound fits the player as it is, while HDR needs a layer outside of GPUI.

### Deep zoom

DEEPZOOM

## Remaining work

| Open | Needs |
| --- | --- |
| Finder, Dock, permission prompts, logout, feel, color | The operator: [packaging](NATIVE-PACKAGING.md#verified) and [use](NATIVE-SMOKE.md#choosing-photos-and-playing-videos) |
| Distribution to others | A Developer ID, which the account holder creates |
| Sharpness of RAW files | Decoding RAW data, or larger previews. No issue covers it. |
| Editing or filtering by metadata (#61) | A decision about what is wanted |
| Sound, speed (#58, #54), HDR, tiles (#106), export (#7) | Their own packages |
| Pictures of DNxHR videos | A decoder other than those of macOS |

## For Campaign III-B

- #92, #93, #94, #99, #100 and #101, the robustness of Matroska, and GPU memory on Linux were left alone.
- `Details` for more formats on Linux belongs in `native/media-linux/src/lib.rs`. The panel shows whatever is there.
- A Linux player has to replace `no_playback.rs`. `core/src/playback.rs` decides everything that does not depend on a decoder, and is tested without one.
- Watching folders (#99) should call `WorkspaceView::recheck` with the files that changed. It covers previews in every turn, the panel and a playing video.

## Branches and their order

| Order | Branch | Based on |
| ---: | --- | --- |
| 1 | `feat/vm-07-macos-bundle` | `main` |
| 2 | `feat/cur-01-02-flags-and-filtering` | `main` |
| 3 | `feat/cur-03-04-spatial-curation` | 2 |
| 4 | `feat/cur-05-asset-inspection` | 3 |
| 5 | `feat/vm-05-1-canvas-playback` | `main` |
| 6 | `feat/cur-06-comparison` | 1 to 5 as merged in `qual/campaign-iii-macos-before-comparison` |
| – | `qual/campaign-iii-macos` | All of them. **This is the tree that was tested and measured.** |

Merging 1 to 5 one by one needs the glue between them that only the integration branch has: turned and flagged videos, the sizes of turned frames, and the bundle check in CI. So merge the integration branch as a whole, and use the others to read.

## Going back

- **The app:** build the bundle from an earlier commit and [put it in place](NATIVE-PACKAGING.md#install-update-and-remove). Preferences and documents stay. An older app opens new documents, with [these limits](ARCHITECTURE.md#an-older-version-of-the-app).
- **The code:** revert the merge commit of the integration branch with `git revert -m 1`. Nothing outside of `native/`, `docs/`, `README.md` and `.github/workflows/native-macos.yml` changed.
- **The Tauri app** was not touched.
