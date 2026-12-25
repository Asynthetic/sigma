#!/usr/bin/env python3
"""Compares native/matroska with ffprobe, packet by packet.

compare-matroska.py FILE...

Build the reader first:
    cargo +1.100.1 build --release --locked --manifest-path native/matroska/Cargo.toml --example packets

Prints no file names, only their number in the argument list. Files are only read.
"""

import bisect
import pathlib
import subprocess
import sys

TOOL = pathlib.Path(__file__).parent.parent / "matroska/target/release/examples/packets"


def run(*command):
    done = subprocess.run([str(part) for part in command], capture_output=True, text=True)
    return done.stdout.split()


def compare(file):
    fields = "packet=pts_time,flags,size"
    theirs = []
    first = run("ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                "stream=codec_name", "-of", "csv=p=0", file)
    codec = first[0].strip(",") if first else "no video"
    rows = run("ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", fields,
               "-of", "csv=p=0", file)
    for row in rows:
        time, size, flags = row.split(",")[:3]
        if time != "N/A":
            theirs.append((round(float(time) * 1000), "K" in flags, int(size)))
    output = run(TOOL, file)
    if output and not output[0][0].isdigit() and output[0][0] != "-":
        return codec, f"refused: {output[0]}"
    ours = []
    for row in output:
        if "," in row:
            time, key, size = row.split(",")
            ours.append((round(int(time) / 1e6), key == "1", int(size)))
    problems = []
    if len(ours) != len(theirs):
        problems.append(f"{len(ours)} packets and not {len(theirs)}")
    # A stripped prefix or a rounded time stamp may differ by a little.
    wrong = [n for n, (a, b) in enumerate(zip(ours, theirs))
             if abs(a[0] - b[0]) > 1 or a[1] != b[1] or a[2] != b[2]]
    if wrong:
        problems.append(f"{len(wrong)} differ, first {ours[wrong[0]]} {theirs[wrong[0]]}")
    keys = sorted(time for time, key, _ in theirs if key)
    if keys and theirs:
        end = max(time for time, _, _ in theirs)
        targets = [end * part // 10 for part in range(11)]
        for target, row in zip(targets, run(TOOL, file, *targets)):
            place = bisect.bisect_right(keys, target) - 1
            expected = keys[max(place, 0)]
            found = None if row == "end" else round(int(row.split(",")[0]) / 1e6)
            if found is None or abs(found - expected) > 1:
                problems.append(f"seek to {target} ms gives {found} and not {expected}")
    return codec, "; ".join(problems[:4]) or f"same {len(ours)} packets, {len(keys)} keyframes"


def main():
    files = sys.argv[1:]
    for number, file in enumerate(files, 1):
        codec, result = compare(file)
        print(f"{number:3} {codec:8} {result}")


if __name__ == "__main__":
    main()
