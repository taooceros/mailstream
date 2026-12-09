#!/usr/bin/env python3
"""Builds mailstream-apple-tagger (Engine/apple/AppleTagger.swift), the AI tagger's Apple
Intelligence backend, into the given path. The front ends bundle it beside their executable,
where the engine looks for it. macOS only; needs Xcode with the macOS 26 SDK (Foundation Models).
Usage: scripts/apple-tagger.py <output path>"""
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.dont_write_bytecode = True
from repo import build_env, macos_sdk  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "Engine/apple/AppleTagger.swift"

if len(sys.argv) != 2:
    sys.exit(__doc__)
output = Path(sys.argv[1])
output.parent.mkdir(parents=True, exist_ok=True)
# Skips the compile when the binary is newer than its source, as cargo does.
if output.exists() and output.stat().st_mtime >= SOURCE.stat().st_mtime:
    sys.exit(0)
env = build_env()
if sdk := macos_sdk():
    env["SDKROOT"] = sdk
result = subprocess.run(
    ["xcrun", "--sdk", "macosx", "swiftc", "-O", "-target", "arm64-apple-macos26.0", str(SOURCE), "-o", str(output)],
    env=env,
)
sys.exit(result.returncode)
