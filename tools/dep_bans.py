#!/usr/bin/env python3
from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

USAGE = """usage: tools/dep_bans.py
  checks every crate's production dependency closure, or its direct
  dependencies where the cell says "directly", against the
  "MUST NOT depend on" column of docs/reference/workspace.md
"""
ROOT = Path(__file__).resolve().parent.parent

ASYNC = (
    "tokio",
    "tokio-util",
    "tokio-stream",
    "async-std",
    "smol",
    "mio",
    "polling",
)
OS = (
    "libc",
    "rustix",
    "nix",
    "windows",
    "windows-sys",
    "windows-targets",
    "core-foundation",
    "core-foundation-sys",
    "objc",
    "objc2",
)
RENDER = (
    "felis-shaping",
    "felis-render-core",
    "felis-render-wgpu",
    "harfrust",
    "skrifa",
    "read-fonts",
    "swash",
    "zeno",
    "fontdb",
    "cosmic-text",
    "harfbuzz",
    "harfbuzz-sys",
    "harfbuzz_rs",
    "freetype",
    "freetype-rs",
    "freetype-sys",
    "ttf-parser",
    "ab_glyph",
    "ab_glyph_rasterizer",
    "wgpu",
    "wgpu-core",
    "wgpu-hal",
    "wgpu-types",
    "raw-window-handle",
    "winit",
    "bytemuck",
    "tiny-skia",
    "skia-safe",
    "lyon",
    "lyon_tessellation",
    "usvg",
    "resvg",
)
GPU_FREE = ("harfrust", "skrifa", "read-fonts", "wgpu", "winit")
FELIS = tuple(sorted(path.name for path in (ROOT / "crates").glob("felis-*")))

BANS: dict[str, tuple[str, ...]] = {
    "felis-protocol": ASYNC + OS + RENDER,
    "felis-vt": ASYNC + OS + tuple(name for name in FELIS if name != "felis-vt"),
    "felis-grid": ASYNC + RENDER,
    "felis-pty": tuple(name for name in FELIS if name != "felis-pty"),
    "felis-transport": ("felis-vt", "felis-grid", "felis-daemon"),
    "felis-daemon": RENDER,
    "felis-client-core": GPU_FREE,
    "felis-shaping": ("wgpu", "winit"),
    "felis-render-core": ("wgpu", "winit"),
    "felis-render-wgpu": ("winit",),
    "felis-cli": GPU_FREE,
}

DIRECT_BANS: dict[str, tuple[str, ...]] = {
    "felis-client": ("felis-protocol", "felis-transport"),
}


def crate_names(tree: str) -> set[str]:
    lines = [line for line in tree.splitlines() if line and not line.startswith("[")]
    return {line.split()[0] for line in lines[1:]}


def violations(bans: tuple[str, ...], tree: str) -> list[str]:
    return sorted(crate_names(tree).intersection(bans))


def cargo_tree(crate: str, *, direct: bool = False) -> str:
    cargo = os.environ.get("CARGO", "cargo")
    depth = ["--depth", "1"] if direct else []
    result = subprocess.run(
        [
            cargo,
            "tree",
            "--package",
            crate,
            "--edges",
            "normal,build",
            "--target",
            "all",
            "--all-features",
            "--prefix",
            "none",
            *depth,
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        sys.exit(f"cargo tree -p {crate} failed:\n{result.stderr}")
    return result.stdout


def check() -> int:
    failed = False
    for crate, bans in BANS.items():
        found = violations(bans, cargo_tree(crate))
        if found:
            failed = True
            print(f"{crate} reaches banned crate(s): {', '.join(found)}")
            print(
                f"  inspect with: cargo tree -p {crate} -e normal,build --target all --all-features -i <crate>"
            )
    for crate, bans in DIRECT_BANS.items():
        found = violations(bans, cargo_tree(crate, direct=True))
        if found:
            failed = True
            print(f"{crate} depends directly on banned crate(s): {', '.join(found)}")
    if failed:
        print('see the "MUST NOT depend on" column of docs/reference/workspace.md')
        return 1
    print(f"dep-bans: {len(BANS) + len(DIRECT_BANS)} crates clean")
    return 0


def main(argv: list[str]) -> int:
    if argv:
        sys.stderr.write(USAGE)
        return 2
    return check()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
