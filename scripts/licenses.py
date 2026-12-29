#!/usr/bin/env python3
"""配るバイナリに入る依存のライセンス文を 1 つのファイルにまとめる (ADR 0011)。

依存の一覧は Cargo.lock から、文面は cargo が取ってきたソースから取る。ライセンスの表記がない依存があれば止まる。
文面のファイルを同梱していない依存は、表記と入手先を書く。

    python3 -I scripts/licenses.py --target x86_64-unknown-linux-gnu -o THIRD-PARTY-LICENSES.txt
"""

import argparse
import json
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
PREFIXES = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")
SOURCE_SUFFIXES = {".rs", ".c", ".h", ".py", ".go", ".sh"}


def linked(meta):
    """バイナリに入りうる依存 (通常の依存だけ。試験とビルドの依存は除く)"""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]
    seen, todo = {root}, [root]
    while todo:
        for d in nodes[todo.pop()]["deps"]:
            if any(k["kind"] is None for k in d["dep_kinds"]) and d["pkg"] not in seen:
                seen.add(d["pkg"])
                todo.append(d["pkg"])
    seen.discard(root)
    return sorted((p for p in meta["packages"] if p["id"] in seen), key=lambda p: (p["name"], p["version"]))


def license_files(top):
    """ライセンス文のファイル。同梱の C のソースのものも含むよう、下の階層も見る。リンクは辿らない"""
    out = []
    for d, dirs, files in os.walk(top):
        dirs.sort()
        for f in sorted(files):
            p = pathlib.Path(d, f)
            if f.upper().startswith(PREFIXES) and p.suffix not in SOURCE_SUFFIXES and not p.is_symlink():
                out.append(p)
    return out


def render(packages):
    missing = [p["name"] for p in packages if not (p["license"] or p["license_file"])]
    if missing:
        raise SystemExit(f"ライセンスの表記がない依存: {', '.join(missing)}")
    out = ["cacheops のバイナリに含まれる第三者のソフトウェアと、そのライセンス\n"]
    for p in packages:
        out.append("=" * 80)
        out.append(f"{p['name']} {p['version']}\nLicense: {p['license'] or p['license_file']}")
        out.append(f"Source: {p['repository'] or 'https://crates.io/crates/' + p['name']}")
        if p["authors"]:
            out.append(f"Authors: {', '.join(p['authors'])}")
        top = pathlib.Path(p["manifest_path"]).parent
        files = license_files(top)
        if not files:
            out.append("(ライセンス文のファイルは同梱されていない)")
        for f in files:
            out.append(f"\n--- {f.relative_to(top)} ---\n{f.read_text(encoding='utf-8', errors='replace').strip()}")
        out.append("")
    return "\n".join(out) + "\n"


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--target", required=True)
    ap.add_argument("-o", "--output", required=True)
    a = ap.parse_args()
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", a.target]
    meta = json.loads(subprocess.run(cmd, cwd=ROOT, check=True, stdout=subprocess.PIPE, timeout=300).stdout)
    packages = linked(meta)
    pathlib.Path(a.output).write_text(render(packages), encoding="utf-8")
    print(f"{a.output}: {len(packages)} 件", file=sys.stderr)


if __name__ == "__main__":
    main()
