#!/usr/bin/env python3
"""Bytes copied per call site from a DHAT copy profile (copy reduction plan C0).

    valgrind --tool=dhat --mode=copy --dhat-out-file=copy.json \
        target/release/read_scaling corpus.txt input 8000
    python3 context-read/agents/scripts/dhat_copies.py copy.json [top]

Each stack is attributed to the compiled function that issued the copy: the
outermost (inlined-into) frame of the first code address outside shared
objects (the memcpy itself lives in libc/valgrind).
"""
import json
import re
import sys
from collections import defaultdict

SHARED_OBJECT = re.compile(r"\(in [^)]*\.so[.0-9]*\)$")
ADDRESS = re.compile(r"^(0x[0-9A-F]+): ")
NOISE = re.compile(
    r"0x[0-9A-F]+: |context_trace::graph::vertex::(id|token)::"
    r"|context_read::stage::overlay::view::|\balloc::|\bcore::"
)


def site(frames):
    """Outermost frame of the first code address outside shared objects:
    inlined frames share their caller's address, so this is the compiled
    function that issued the copy."""
    for index, frame in enumerate(frames):
        if SHARED_OBJECT.search(frame):
            continue
        address = ADDRESS.match(frame)
        group = [frame]
        for following in frames[index + 1:]:
            match = ADDRESS.match(following)
            if not (address and match and match.group(1) == address.group(1)):
                break
            group.append(following)
        frame = group[-1]
        break
    else:
        frame = frames[-1]
    frame = re.sub(r" \((in [^)]*|[^()]*:\d+)\)$", "", frame)
    return NOISE.sub("", frame)[:160]


def main():
    profile = json.load(open(sys.argv[1]))
    top = int(sys.argv[2]) if len(sys.argv) > 2 else 15
    table = profile["ftbl"]
    sites = defaultdict(lambda: [0, 0])
    total_bytes = total_calls = 0
    for point in profile["pps"]:
        entry = sites[site([table[i] for i in point["fs"]])]
        entry[0] += point["tb"]
        entry[1] += point["tbk"]
        total_bytes += point["tb"]
        total_calls += point["tbk"]
    print(f"total {total_bytes / 1e6:.1f} MB in {total_calls} copies")
    ranked = sorted(sites.items(), key=lambda item: -item[1][0])
    for name, (size, calls) in ranked[:top]:
        share = 100 * size / max(total_bytes, 1)
        print(f"{size / 1e6:9.1f} MB {share:5.1f}% {calls:9d}x  {name}")


if __name__ == "__main__":
    main()
