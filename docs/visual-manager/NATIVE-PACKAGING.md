# Packaging the native app for macOS

`Visual Manager Native.app` is the GPUI app in a bundle that the Finder can start. It lives beside the Tauri app, `SIGMA Canvas Studio.app`, and shares no identifier, file or setting with it. Nothing here is notarized or released yet.

## Build

Needs an Apple silicon Mac with Xcode or its command line tools, and Rust 1.100.1. Start from the repository root.

```sh
rustup toolchain install 1.100.1 --profile minimal
native/scripts/bundle-macos.sh                               # ad-hoc signature
native/scripts/bundle-macos.sh --sign "Apple Development"    # development identity
native/scripts/bundle-macos.sh --developer-id                # for distribution
```

The result is `native/target/bundle/Visual Manager Native.app`. It replaces the previous one only after everything, including the signature, has succeeded. Generated files, the icon among them, are not committed.

| Signature | Use | Permissions after an update |
| --- | --- | --- |
| Ad hoc | Trying a build on the Mac that built it | macOS recognizes exactly this build, so it may ask for folders and disks again after each update |
| Development identity | Daily use by a tester | The requirement names the identifier and the identity, not the build, so they should survive. An operator has to confirm it. |
| Developer ID | Giving the app to others, once notarized | As above |

`--sign` takes any part of the name that is unique in `security find-identity -v -p codesigning`. The script reads that list and never changes a keychain. If `codesign` waits for a password, it is ended after 60 seconds (`VM_SIGN_TIMEOUT`) and nothing is replaced. `--developer-id` stops before the build if there is no such identity. It has never run to its end, because no Developer ID identity was available.

## Verify

```sh
native/scripts/check-bundle.sh     # builds twice, takes the same options, starts nothing

app="native/target/bundle/Visual Manager Native.app"
plutil -lint "$app/Contents/Info.plist"
codesign --verify --strict --verbose=2 "$app"
codesign --display --verbose=2 "$app"        # identifier and flags=…(runtime)
codesign --display --entitlements - "$app"   # prints no entitlements
spctl --assess --type execute --verbose "$app"
```

`spctl` says **rejected** for ad-hoc and development signatures. That is correct: Gatekeeper accepts only notarized apps. A copy that was built on this Mac starts anyway, because it has no quarantine attribute. One that was downloaded or received by AirDrop does not. Do not remove the attribute to get around that. Build it there, or notarize it.

**Same commit, same executable.** Compiling the app's own crates again gives an identical executable, icon and `Info.plist`, which `check-bundle.sh` compares. The paths of the user and of the repository are replaced in it. Another folder, Xcode version or Mac has not been compared. A signature with a timestamp differs every time. The commit, and whether files were modified, are in `Info.plist` and not in the executable:

```sh
plutil -extract VMGitCommit raw "$app/Contents/Info.plist"
```

The script compiles with other flags than a plain `cargo build --release`. Cargo keeps both sets, which takes about 900 MB more in `native/target`.

## Install, update and remove

Quit the app first.

```sh
ditto "native/target/bundle/Visual Manager Native.app" "$HOME/Applications/Visual Manager Native.app"
```

To **update**, move the installed app aside and copy the new one. Keep the old one until the new one works:

```sh
mv "$HOME/Applications/Visual Manager Native.app" "$HOME/Applications/Visual Manager Native (previous).app"
ditto "native/target/bundle/Visual Manager Native.app" "$HOME/Applications/Visual Manager Native.app"
```

To **roll back**, remove the new one and give the previous one its name again. Workspaces have one format so far, so both can read them. To go back to the Tauri app, just open it: it was never touched.

To **remove** the app and its association, and nothing else:

```sh
app="$HOME/Applications/Visual Manager Native.app"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -u "$app"
rm -rf "$app"
```

This keeps everything the user made. macOS also registers a copy in `native/target/bundle` once it has been opened. Unregister it in the same way, or the Finder may start that one.

**Separate, and only if wanted: remove its data.** Open the app once more before, and save or delete recovered work. Workspaces that were saved elsewhere are not affected.

```sh
id=com.asynthetic.visual-manager.native
rm -rf "$HOME/Library/Caches/$id"                # previews, can always go
rm -rf "$HOME/Library/Application Support/$id"   # copies of UNSAVED work
defaults delete "$id"                            # one setting that GPUI writes
```

macOS keeps the answers about folders and disks. Forget them with `tccutil reset All com.asynthetic.visual-manager.native`, before the app is removed: `tccutil` does not accept an identifier that belongs to no app.

## Decisions

| Decision | Reason |
| --- | --- |
| Identifier `com.asynthetic.visual-manager.native` | It already names the folders for previews and recovery. Changing it would lose both, and the permissions. |
| Called **Visual Manager Native** | The Finder, the Dock and the permission questions must not confuse it with the Tauri app. The icon has the same logo on a dark plate, for the same reason. |
| At least macOS 15 | The oldest version that CI tests on. The executable is built for 11 and up, but nobody has tried that. Qualified by hand on 27.3 only. |
| Version from `Cargo.toml`, build number from the number of commits | The build number grows along `main`. Of two copies with one identifier, macOS prefers the higher. |
| Hardened runtime in every build | What it forbids then fails during development and not in a release |
| No entitlements | None is needed. `runtime_shaders` hands its source to Metal, which compiles it in a process of its own, so the app creates no executable memory. It loads only libraries of macOS. Drawing, HEIC, and frames of MP4 and MKV work with the hardened runtime. |
| No sandbox | A workspace refers to files by path, which a sandboxed app could not open again. This rules out the Mac App Store for now. |
| Sudden and automatic termination are not declared | macOS could end the app before it has copied unsaved work |

**File types.** The app exports the type `com.asynthetic.visual-manager.workspace` for `.vmanager` and is its **Owner**, so it opens these files by default. No other app has this type. It conforms to `public.json`, which it is, so text editors and Quick Look can still show one when the app is gone.

Folders are declared as **Alternate**, which only lets the icon in the Dock accept one. With the bundle registered, the Finder was still the default for folders, and the defaults for JSON, JPEG, plain text and MP4 were the same as before. Images, videos and JSON are not declared, because the app cannot open a single photo, and canvases of the Tauri app are imported with **File → Open**.

## Opening and quitting

macOS does not pass a document as an argument. It sends URLs, before there is a window if the document starts the app. `launch.rs` keeps them until the window is there and then uses the same way as the file panel.

| Situation | What happens |
| --- | --- |
| A workspace or folder starts the app | It opens. Nothing is asked then, but **Recover Unsaved Work…** appears in the toolbar and in the File menu if there is any |
| The app is running | The same window shows it, also if it was minimized. Unsaved work is asked about first. |
| Several files at once | The first opens. A message names the others. |
| Another request during a question or a save | The last one waits until that is over. If the answer was **Cancel**, the question returns for it. |
| Click in the Dock, or starting the app again | A minimized window returns |
| **Cmd+Q** or **Quit Visual Manager**, also while minimized | Asks about unsaved work |
| **Quit** in the menu of the Dock icon, logout, restart | GPUI 0.3 cannot delay these. The app writes a copy of unsaved work and offers it at the next start without a document. The saved file stays as it was. |
| The last window closes | The app quits, after asking about unsaved work. It has one window, and without it nothing to do. A copy that stayed in the Dock would keep its memory and look open. |

Starting the app brings it to the front, even with `open -g`.

## Verified

2026-12-25, macOS 27.3.1 (26C91), Apple M5, by an agent. The app ran with a separate home folder, generated media, and another identifier, so that it could not touch the data of an installed copy. Input was synthetic. `open` and quit events stand for the Finder and the Dock.

| Check | Result |
| --- | --- |
| `check-bundle.sh` | Passed |
| Ad-hoc and development signature, both with the hardened runtime | Valid, and the app starts |
| `--developer-id` without an identity | Refused before the build |
| Start without a document, with a workspace named `Zürich 写真 100%.vmanager`, with four items | As described above |
| Open by association, with the bundle registered for a moment | Started the bundle. A second file went to the same process. |
| Workspace and folder while running, clean, edited, minimized | As described above |
| Reopen while minimized | The window returned |
| Quit item while minimized with unsaved work, red button, **Cmd+Q** | Asked, or quit if there was nothing to lose |
| Quit event with unsaved work | The app ended, the file was unchanged, and the next start offered the work |
| After unregistering | `.vmanager` unknown again, all defaults as before |

The commands for installing, updating, rolling back and removing were not run on this Mac, apart from `ditto` into a temporary folder, after which the signature was still valid, and `lsregister -u`.

**Only an operator can verify:**

- [ ] Double-click a workspace in the Finder, and drop a folder on the icon in the Dock
- [ ] Open a folder on a removable disk and allow it. Update to another build with the same development identity. macOS should not ask again.
- [ ] The same with a network volume, Desktop, Documents and Downloads
- [ ] Edit, choose **Quit** in the menu of the Dock icon, and start the app again: it offers the work
- [ ] Edit, log out and in, and start the app: it offers the work
- [ ] Install, update, roll back and remove as above, with the Tauri app installed. It still starts, with its canvases and settings.

## Before giving it to others

Needs membership in the Apple Developer Program and a **Developer ID Application** identity, which its account holder creates. Then:

1. Build with `--developer-id`, from a commit without changes.
2. Save credentials once with `xcrun notarytool store-credentials <profile>`. It asks for them. Keep them out of scripts and of the repository.
3. Pack and submit:

   ```sh
   app="native/target/bundle/Visual Manager Native.app"
   ditto -c -k --keepParent "$app" native/target/bundle/submit.zip
   xcrun notarytool submit native/target/bundle/submit.zip --keychain-profile <profile> --wait
   xcrun stapler staple "$app"
   spctl --assess --type execute --verbose "$app"   # accepted, source=Notarized Developer ID
   ```

4. Pack the stapled app again, download it on another Mac, and start it there.

Also open: the notices of third-party crates, a disk image, and updates. The bundle contains only the license of this repository.
