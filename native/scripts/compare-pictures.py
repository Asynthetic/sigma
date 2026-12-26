#!/usr/bin/env python3
"""Compares the previews of native/media with ImageMagick, which decodes with
libjpeg-turbo, libpng, libtiff, libheif and LittleCMS and not with ImageIO.

compare-pictures.py [--side PIXELS] [--each] FILE...

Build the decoder first:
    cargo +1.100.1 build --release --locked --manifest-path native/media/Cargo.toml --example pixels

Both are compared as sRGB over a gray background, at the size that native/media
returned. A RAW file is compared with the JPEG that exiftool takes out of it.
"better turned" counts pictures that match more closely in another orientation.
Files are only read, and without --each only totals by file type are printed.
"""

import argparse
import collections
import json
import math
import os
import pathlib
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor

TOOL = pathlib.Path(__file__).parent.parent / "media/target/release/examples/pixels"
SRGB = "/System/Library/ColorSync/Profiles/sRGB Profile.icc"
TURNS = {1: [], 2: ["-flop"], 3: ["-rotate", "180"], 4: ["-flip"], 5: ["-transpose"],
         6: ["-rotate", "90"], 7: ["-transverse"], 8: ["-rotate", "270"]}
RAW = {"arw", "dng", "nef", "cr2", "raf", "orf", "rw2"}


def output(*command, **options):
    return subprocess.run([str(part) for part in command], check=True, capture_output=True,
                          **options).stdout


def pixels(*command, **options):
    return output("magick", *command, "-background", "gray50", "-alpha", "remove",
                  "-alpha", "off", "-depth", "8", "rgb:-", **options)


def compare(file, ours, folder):
    size = output("magick", "identify", "-format", "%wx%h", ours).decode()
    width, height = map(int, size.split("x"))
    source, turn, before = file, ["-auto-orient"], []
    kind = pathlib.Path(file).suffix.lower().lstrip(".")
    if kind in RAW:
        tags = json.loads(output("exiftool", "-j", "-n", "-Orientation", "-IFD0:Orientation",
                                 "-ColorSpace", "-InteropIndex", file))[0]
        source = folder / f"{ours.stem}.jpg"
        largest = b""
        for tag in ("-PreviewImage", "-JpgFromRaw"):
            largest = max(largest, output("exiftool", "-b", tag, file), key=len)
        source.write_bytes(largest)
        turn = TURNS[tags.get("Orientation", 1)]
        if "R03" in str(tags.get("InteropIndex", "")):
            before = ["-profile", "/System/Library/ColorSync/Profiles/AdobeRGB1998.icc"]
    resize = ["-filter", "Triangle", "-resize", f"{width}x{height}!"]
    # "[0]" is the primary image of a file with several.
    theirs = pixels(f"{source}[0]", *before, "-profile", SRGB, *turn, *resize)
    shape = output("magick", f"{source}[0]", *turn, "-format", "%w %h", "info:").split()
    ratio = int(shape[0]) / int(shape[1])
    # The rounding of one side to whole pixels, or 0.5%.
    stretched = abs(width - height * ratio) > max(1 + ratio, 0.005 * width)
    mine = pixels(ours)

    def error(a, b):
        total = sum((x - y) ** 2 for x, y in zip(a, b))
        return 99.0 if total == 0 else 10 * math.log10(255**2 * len(a) / total)

    # Small versions are enough to tell the orientation.
    small = lambda data, turn: pixels("-size", size, "-depth", "8", "rgb:-", *turn, "-resize",
                                      "32x32!", input=data)
    reference = small(theirs, [])
    turns = {number: error(small(mine, turn), reference) for number, turn in TURNS.items()}
    means = [sum(mine[c::3]) / len(mine[c::3]) - sum(theirs[c::3]) / len(theirs[c::3])
             for c in range(3)]
    return {
        "kind": kind, "size": size, "psnr": error(mine, theirs),
        "shift": max(means, key=abs), "stretched": stretched,
        # Turning a symmetrical picture changes nothing.
        "turned": max(turns.values()) > turns[1] + 1,
    }


def main():
    options = argparse.ArgumentParser(description=__doc__,
                                      formatter_class=argparse.RawDescriptionHelpFormatter)
    options.add_argument("--side", type=int, default=512)
    options.add_argument("--each", action="store_true")
    options.add_argument("files", nargs="+")
    options = options.parse_args()
    groups, failed = collections.defaultdict(list), collections.Counter()
    with tempfile.TemporaryDirectory() as folder:
        folder = pathlib.Path(folder)
        for line in output(TOOL, folder, options.side, *options.files).decode().splitlines():
            number, reason = line.split(" ", 1)
            failed[pathlib.Path(options.files[int(number)]).suffix.lower(), reason] += 1

        def one(number):
            ours = folder / f"{number}.pam"
            if not ours.exists():
                return None
            try:
                return compare(options.files[number], ours, folder)
            except subprocess.CalledProcessError as error:
                return error.stderr.decode(errors="replace").splitlines()[-1:]

        with ThreadPoolExecutor(os.cpu_count() // 2) as pool:
            results = list(pool.map(one, range(len(options.files))))
    for number, result in enumerate(results):
        if isinstance(result, list):
            failed["reference", "cannot be decoded"] += 1
            if options.each:
                print(number, result)
        elif result:
            groups[result["kind"]].append(result)
            if options.each:
                print(number, result)
    for kind, group in sorted(groups.items()):
        values = sorted(row["psnr"] for row in group)
        print(f"{kind}: {len(group)} compared, PSNR min {values[0]:.1f} "
              f"median {values[len(values) // 2]:.1f} dB, "
              f"largest mean shift {max((abs(row['shift']) for row in group)):.2f} of 255, "
              f"{sum(row['stretched'] for row in group)} stretched, "
              f"{sum(row['turned'] for row in group)} better turned")
    for (kind, reason), count in sorted(failed.items()):
        print(f"{kind}: {count} {reason}")


if __name__ == "__main__":
    main()
