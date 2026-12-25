#!/usr/bin/env python3
"""Changes MP4 and Matroska files in ways that ffmpeg cannot. Used by generate.sh."""
import struct, sys

CONTAINERS = {b"moov": 8, b"trak": 8, b"mdia": 8, b"minf": 8, b"stbl": 8, b"edts": 8, b"stsd": 16, b"avc1": 86}


def path(data, target, at=0, end=None):
    """The places of a box and of those around it, from the outside."""
    end = len(data) if end is None else end
    while at + 8 <= end:
        size, kind = struct.unpack(">I4s", data[at : at + 8])
        if kind == target:
            return [at]
        if kind in CONTAINERS and (inner := path(data, target, at + CONTAINERS[kind], at + size)):
            return [at, *inner]
        at += size
    return None


def put(data, at, layout, *values):
    data[at : at + struct.calcsize(layout)] = struct.pack(layout, *values)


def edit(data, start_ms, length_ms):
    """Shows only a part, as trimming on a phone does."""
    at, clock = path(data, b"elst")[-1], path(data, b"mdhd")[-1]
    scale = struct.unpack(">I", data[clock + 20 : clock + 24])[0]
    before = struct.unpack(">i", data[at + 20 : at + 24])[0]
    put(data, at + 16, ">Ii", int(length_ms), before + int(start_ms) * scale // 1000)


def size(data, width, height):
    """Sets the size to show in the track header."""
    put(data, path(data, b"tkhd")[-1] + 84, ">II", int(width) << 16, int(height) << 16)


def crop(data, width, height, right, down):
    """Adds a clean aperture, with its middle moved by so much."""
    boxes = path(data, b"avc1")
    end = boxes[-1] + struct.unpack(">I", data[boxes[-1] : boxes[-1] + 4])[0]
    numbers = [n for value in (width, height, right, down) for n in (int(value), 1)]
    data[end:end] = struct.pack(">I4s8i", 40, b"clap", *numbers)
    for box in boxes:
        put(data, box, ">I", struct.unpack(">I", data[box : box + 4])[0] + 40)


def spoil(data):
    """Overwrites every picture and leaves the headers."""
    at = path(data, b"mdat")[-1]
    end = at + struct.unpack(">I", data[at : at + 4])[0]
    at += 8
    while at < end:
        length = struct.unpack(">I", data[at : at + 4])[0]
        data[at + 5 : at + 4 + length] = b"\xff" * (length - 1)
        at += 4 + length


def rename(data, old, new):
    """Gives an element of a Matroska file another ID."""
    old, new = bytes.fromhex(old), bytes.fromhex(new)
    assert data.count(old) == 1
    data[:] = data.replace(old, new)


source, target, change, *values = sys.argv[1:]
data = bytearray(open(source, "rb").read())
{"edit": edit, "size": size, "crop": crop, "spoil": spoil, "rename": rename}[change](data, *values)
open(target, "wb").write(data)
