#!/usr/bin/env python3
"""Count blocks that branch back into two of their own ancestors at once.

The shape vkd3d-proton's dxil-spirv structurizer cannot take: its `visit()`
keeps one back edge per block, and in a release build the second one makes
`LoopMergeTracer::trace_from_parent()` recurse until the stack is gone.

    backedges.py <shader.dxil> [...]     -> "<file> blocks=.. back=.. multi=.."
"""

import os
import re
import subprocess
import sys

DUMPIR = os.path.join(os.environ.get("STAND", os.path.dirname(os.path.abspath(__file__))), "dumpir")


def cfg(ir_text):
    blocks, order, cur = {}, [], None
    for line in ir_text.splitlines():
        m = re.match(r"^(\d+):", line)
        if m:
            cur = int(m.group(1))
            blocks[cur] = []
            order.append(cur)
            continue
        if cur is not None:
            blocks[cur].append(line.strip())
    succ = {}
    for b, lines in blocks.items():
        s = []
        for l in lines:
            m = re.match(r"br %\d+, label %(\d+), label %(\d+)", l)
            if m:
                s = [int(m.group(1)), int(m.group(2))]
            else:
                m = re.match(r"br label %(\d+)", l)
                if m:
                    s = [int(m.group(1))]
            if l.startswith("ret "):
                s = []
        succ[b] = s
    return blocks, order, succ


def back_edges(succ, entry):
    color = {}
    out = []

    def dfs(u):
        color[u] = 1
        for v in succ.get(u, []):
            if color.get(v, 0) == 1:
                out.append((u, v))
            elif color.get(v, 0) == 0:
                dfs(v)
        color[u] = 2

    if entry in succ:
        dfs(entry)
    return out


def count(path):
    ir = subprocess.run([DUMPIR, path], capture_output=True, text=True, timeout=120)
    text = ir.stderr or ir.stdout
    blocks, order, succ = cfg(text)
    if not order:
        return None
    be = back_edges(succ, order[0])
    per = {}
    for b, _ in be:
        per[b] = per.get(b, 0) + 1
    multi = {b: n for b, n in per.items() if n > 1}
    return len(blocks), len(be), multi


def main():
    bad = 0
    for path in sys.argv[1:]:
        r = count(path)
        if r is None:
            print(f"{path} no-ir")
            bad += 1
            continue
        n, be, multi = r
        print(f"{path} blocks={n} back={be} multi={len(multi)}")
        if multi:
            bad += 1
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
