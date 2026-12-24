#!/usr/bin/env python3
"""Write THIRD_PARTY_CRATES.txt: the licence texts of the Rust crates in the
released programs. Run it from the repository's root after a dependency change.
"""
import json
import pathlib
import re
import subprocess

DESKTOP = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-pc-windows-msvc",
           "aarch64-apple-darwin", "x86_64-apple-darwin"]
BUILDS = [(".", ["--features", "window", "--target", t]) for t in DESKTOP] + [
    ("android", ["--target", t]) for t in ("aarch64-linux-android", "x86_64-linux-android")]


def cargo(folder, *args):
    return subprocess.run(["cargo", *args], cwd=folder, check=True, capture_output=True, text=True).stdout


used, crates = set(), {}
for folder, args in BUILDS:
    tree = cargo(folder, "tree", "--locked", "-e", "normal,no-proc-macro", "--prefix", "none", "-f", "{p}", *args)
    used |= {tuple(line.split()[:2]) for line in tree.splitlines()}
for folder in (".", "android"):
    for p in json.loads(cargo(folder, "metadata", "--locked", "--all-features", "--format-version", "1"))["packages"]:
        crates[p["name"], "v" + p["version"]] = p

texts, bare = {}, []
for key in sorted(used):
    p = crates[key]
    if p["source"] is None:
        continue  # ezsnes itself
    line = f"{p['name']} {p['version']} ({p['license']})"
    root = pathlib.Path(p["manifest_path"]).parent
    files = sorted(f for f in root.iterdir() if f.is_file() and re.match(r"(?i)(licen[sc]e|copying|notice|unlicense)", f.name))
    if not files:
        bare.append(f"{line}, by {', '.join(p['authors']) or 'its authors'}: {p['repository']}")
    for f in files:
        text = "\n".join(l.rstrip() for l in f.read_text(errors="replace").strip().splitlines())
        texts.setdefault(text, []).append(line)

out = ["Rust crates in the released programs, and their licences.",
       "Written by tools/crate_notices.py. Where a crate offers a choice of licences,",
       "all of its texts are here. The programs also contain the Rust standard library,",
       "by the Rust Project Developers (MIT OR Apache-2.0)."]
if bare:
    out += ["", "These come without a licence file of their own:", ""] + bare
for text, names in sorted(texts.items(), key=lambda t: t[1]):
    out += ["", "=" * 78, *sorted(set(names)), "=" * 78, "", text]
pathlib.Path("THIRD_PARTY_CRATES.txt").write_text("\n".join(out) + "\n")
