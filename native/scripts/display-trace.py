#!/usr/bin/env python3
"""Reports when an app's frames were really on the display, from Instruments.

    xctrace record --template 'Metal System Trace' --output app.trace \
        --env VISUAL_MANAGER_OBJECTS=100000 --launch -- <workloads build>
    display-trace.py app.trace visual-manager-native

"shown" is how long the display kept each of the app's frames. "latency" is
Instruments' CPU to display latency. "gpu" is the time from the first to the
last GPU work of a command buffer. Rows are grouped into seconds, since a trace
does not know about the phases of a workload.
"""

import subprocess
import sys
import xml.etree.ElementTree as ET
from collections import defaultdict


def rows(trace, schema):
    path = f'/trace-toc/run[@number="1"]/data/table[@schema="{schema}"]'
    command = ["xctrace", "export", "--input", trace, "--xpath", path]
    root = ET.fromstring(subprocess.run(command, check=True, capture_output=True).stdout)
    names = [col.findtext("mnemonic") for col in root.iter("col")]
    known = {node.get("id"): node for node in root.iter() if node.get("id")}
    for row in root.iter("row"):
        # A repeated value refers to the element that first held it.
        yield dict(zip(names, (known.get(cell.get("ref"), cell) for cell in row)))


def summary(values):
    values = sorted(values)
    at = lambda percent: values[-(-len(values) * percent // 100) - 1]
    return "p50 %.2f  p95 %.2f  p99 %.2f  max %.2f" % (at(50), at(95), at(99), values[-1])


def main(trace, app):
    milliseconds = lambda node: int(node.text) / 1e6
    shown, latency, by_second = [], [], defaultdict(list)
    for row in rows(trace, "displayed-surfaces-interval"):
        if f"({app} (" in row["event-label"].get("fmt", ""):
            duration = milliseconds(row["duration"])
            shown.append(duration)
            by_second[int(milliseconds(row["start"]) // 1000)].append(duration)
            if row["cpu-to-display-latency"].text:
                latency.append(milliseconds(row["cpu-to-display-latency"]))
    if not shown:
        sys.exit(f"no displayed frames of {app}; was its window visible?")
    buffers = {}
    for row in rows(trace, "metal-gpu-intervals"):
        if row["process"].get("fmt", "").startswith(f"{app} ("):
            start, length = milliseconds(row["start"]), milliseconds(row["duration"])
            key = row["cmdbuffer-id"].text
            first, last = buffers.get(key, (start, start))
            buffers[key] = (min(first, start), max(last, start + length))

    print(f"frames {len(shown)}")
    print(f"shown ms    {summary(shown)}")
    if latency:
        print(f"latency ms  {summary(latency)}")
    print(f"gpu ms      {summary([last - first for first, last in buffers.values()])}")
    print("second  frames  longest_ms")
    for second, durations in sorted(by_second.items()):
        print(f"{second:6}  {len(durations):6}  {max(durations):10.2f}")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
