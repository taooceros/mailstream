#!/usr/bin/env python3
"""Automated light and dark screenshots of the NSH app (`mailstream-nsh`) for UI verification and
hand-over, without stealing keyboard focus or touching personal mail (MS-486). Aligned with
`scripts/shots.py` for GPUI. Run it in your own checkout.

Usage: python3 scripts/nsh-shots.py [SCRIPT] [--out DIR] [--size WxH] [--only light|dark]
                                    [--upload] [--no-build] [--debug] [--keep]

When SCRIPT is omitted, runs the built-in core suite covering all 7 main views:
    inbox, bundle, reader, compose, chat, calendar, settings

It builds `mailstream-nsh` with `--features seed` through `scripts/capped` (release by default, or
`--debug` for faster incremental UI iteration), copies the binary aside to
`target/{release|debug}/mailstream-nsh-shots`, and runs it once in light mode and once in dark mode
over isolated synthetic mail, chat and calendar data (`NSH/src/seed.rs`). On macOS the window runs
under `NSApplicationActivationPolicy::Prohibited` and ordered behind other windows (`orderBack`),
capturing the window server's composited 2x Retina surface (AppKit views, CoreText, SVGs, shadows,
and WKWebView HTML bodies) without activating or requiring Screen Recording permission.

SCRIPT (a file, `-` for stdin, or omitted for the core suite) drives the window, one command per
line, `#` for comments; X Y are window points from its top left:

    wait MS                      let MS pass (data arriving, WebView loads, animations)
    wait-for TARGET [TIMEOUT]    wait until TARGET is visible (default 10000 ms)
    wait-gone TARGET [TIMEOUT]   wait until TARGET disappears (default 5000 ms)
    shot NAME                    save NAME-light.png / NAME-dark.png
    press TARGET                 click center of TARGET (`id:TEST_ID`, `prefix:PREFIX`, or TEXT)
    click X Y [right|double] [secondary|shift|alt]...
                                 click at window point (X, Y)
    move X Y                     hover at (X, Y)
    scroll X Y DY [DX]           scroll at (X, Y) by DY down (negative: up)
    key COMBO...                 escape, enter, tab, down, secondary-n, secondary-,, j, ...
    type TEXT                    type into the focused field
    size W H                     resize the window content to WxH points

--upload puts each PNG on Linear (using the machine's app token via `scripts/linear-poll.py`) and
prints Markdown image links, light first then dark.
"""
import argparse
import importlib.util
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

sys.dont_write_bytecode = True
from repo import clone_tree  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
MACOS = platform.system() == "Darwin"

CORE_SCRIPT = """# Built-in NSH core views verification suite (MS-486)
wait-for id:mail-list
wait-for prefix:swipe-row-
wait 400
shot inbox

# Smart Bundle overlay
press id:bundle-notifications
wait-for id:bundle-back
wait 350
shot bundle
press id:bundle-back
wait-gone id:bundle-back
# Mail Reader (split pane + WKWebView HTML body)
press prefix:swipe-row-
wait-for id:reader-pane
wait 1600
shot reader
press id:reader-close
wait-gone id:reader-pane
wait 250

# Compose column
press id:compose-button
wait-for id:compose-column
wait 350
shot compose
press id:compose-close
wait-gone id:compose-column
wait 250

# Google Chat (spaces list + active conversation timeline)
press id:tab-chat
wait-for id:chat-spaces-island
wait-for prefix:chat-space-
press prefix:chat-space-
wait 450
shot chat

# Calendar
press id:tab-calendar
wait-for id:calendar-new
wait 450
shot calendar

# Settings
press id:tab-settings
wait-for id:settings-view
wait 350
shot settings
"""


def fail(message):
    sys.exit(f"nsh-shots: {message}")


def target_outside():
    """Keep the workspace's target outside the ovnfs mount (MS-201, MS-320)."""
    inside = ROOT / "target"
    if inside.is_symlink() or inside.exists():
        return
    outside = Path.home() / ".cache/mailstream-checkouts" / ROOT.name / "target"
    if not outside.exists():
        others = [path for path in (Path.home() / ".cache/mailstream-checkouts").glob("*/target")
                  if (path / "release").is_dir() and path != outside]
        outside.parent.mkdir(parents=True, exist_ok=True)
        if others:
            newest = max(others, key=lambda path: (path / "release").stat().st_mtime)
            print(f"nsh-shots: starting the build from {newest}", file=sys.stderr)
            clone_tree(newest, outside)
        else:
            outside.mkdir(parents=True)
    inside.symlink_to(outside, target_is_directory=True)


def build_env():
    """Match the active Xcode SDK on macOS so cargo does not hit CommandLineTools tapi errors."""
    env = os.environ.copy()
    if MACOS:
        sdkroot = env.get("SDKROOT", "")
        if not sdkroot or sdkroot.startswith("/Library/Developer/CommandLineTools/"):
            res = subprocess.run(
                ["xcrun", "--sdk", "macosx", "--show-sdk-path"],
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
            )
            sdk = res.stdout.strip()
            if res.returncode == 0 and sdk:
                env["SDKROOT"] = sdk
    return env


def linear():
    """scripts/linear-poll.py's token handling and `gql`, with this machine's token."""
    token = Path.home() / ".config/linear/token.json"
    if "LINEAR_TOKEN_FILE" not in os.environ and token.exists():
        os.environ["LINEAR_TOKEN_FILE"] = str(token)
        os.environ.setdefault("LINEAR_CREDENTIALS", str(Path.home() / ".config/linear/credentials"))
    sys.path.insert(0, str(ROOT / "scripts"))
    spec = importlib.util.spec_from_file_location("linear_poll", ROOT / "scripts/linear-poll.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def upload(poll, file):
    """Puts `file` on Linear's private storage and returns its URL for Markdown."""
    data = file.read_bytes()
    out = poll.gql("""mutation($size: Int!, $name: String!) {
        fileUpload(contentType: "image/png", filename: $name, size: $size, makePublic: false) {
            success uploadFile { uploadUrl assetUrl headers { key value } } } }""",
                   {"size": len(data), "name": file.name})["fileUpload"]
    if not out["success"]:
        fail(f"Linear refused the upload of {file.name}")
    target = out["uploadFile"]
    headers = {"Content-Type": "image/png", "Cache-Control": "public, max-age=31536000"}
    headers.update({header["key"]: header["value"] for header in target["headers"]})
    request = urllib.request.Request(target["uploadUrl"], data, headers, method="PUT")
    with urllib.request.urlopen(request, timeout=120):
        pass
    return target["assetUrl"]


def main():
    parser = argparse.ArgumentParser(
        description="Automated light and dark background screenshots of the NSH app."
    )
    parser.add_argument(
        "script",
        nargs="?",
        help="script file, '-' for stdin, or omit for the built-in 7-view core suite",
    )
    parser.add_argument("--out", help="directory for output PNGs")
    parser.add_argument("--size", default="1240x800", help="window size in points, WxH")
    parser.add_argument("--only", choices=["light", "dark"], help="capture one appearance only")
    parser.add_argument("--upload", action="store_true", help="upload PNGs to Linear and print Markdown")
    parser.add_argument("--no-build", action="store_true", help="skip cargo build and reuse last binary")
    parser.add_argument("--debug", action="store_true", help="build/run debug profile for faster iteration")
    parser.add_argument("--keep", action="store_true", help="keep the synthetic seed data directories")
    args = parser.parse_args()

    if not MACOS:
        fail("NSH background screenshot capture is currently implemented for macOS")
    if ROOT == (Path.home() / "projects/mailstream").resolve():
        fail("run it in your own checkout (scripts/checkout.py), not the default one")

    temp_script = None
    if args.script is None:
        temp_script = Path(tempfile.mkstemp(prefix="mailstream-nsh-core-", suffix=".txt")[1])
        temp_script.write_text(CORE_SCRIPT, encoding="utf-8")
        script = temp_script
        default_stem = "core"
    elif args.script == "-":
        temp_script = Path(tempfile.mkstemp(prefix="mailstream-nsh-shots-", suffix=".txt")[1])
        temp_script.write_text(sys.stdin.read(), encoding="utf-8")
        script = temp_script
        default_stem = temp_script.stem
    else:
        script = Path(args.script).resolve()
        if not script.is_file():
            fail(f"{args.script}: no such file")
        default_stem = script.stem

    out = Path(args.out).resolve() if args.out else Path(tempfile.gettempdir()) / "mailstream-nsh-shots" / default_stem
    out.mkdir(parents=True, exist_ok=True)

    profile = "debug" if args.debug else "release"
    built_bin = ROOT / "target" / profile / "mailstream-nsh"
    shots_bin = ROOT / "target" / profile / "mailstream-nsh-shots"

    t0 = time.monotonic()
    try:
        if not args.no_build:
            target_outside()
            cmd = [str(ROOT / "scripts/capped"), "cargo", "build", "-p", "mailstream-nsh", "--features", "seed"]
            if not args.debug:
                cmd.append("--release")
            res = subprocess.run(cmd, cwd=ROOT, env=build_env())
            if res.returncode != 0:
                fail(f"cargo build exited {res.returncode}")
            shutil.copy2(built_bin, shots_bin)
        elif not shots_bin.exists():
            fail(f"no {shots_bin.relative_to(ROOT)} yet: run once without --no-build")

        t_build = time.monotonic()
        appearances = [args.only] if args.only else ["light", "dark"]
        files = []
        for appearance in appearances:
            argv = [
                str(shots_bin),
                "--shots", str(script),
                "--out", str(out),
                "--size", args.size,
                f"--{appearance}",
            ]
            if args.keep:
                argv.append("--keep")
            res = subprocess.run(argv, cwd=ROOT, stdout=subprocess.PIPE, text=True)
            if res.returncode != 0:
                fail(f"{appearance} run exited {res.returncode}")
            for line in res.stdout.splitlines():
                if line.endswith(".png"):
                    files.append(Path(line))

        t_capture = time.monotonic()
        for file in files:
            print(file)
        print(
            f"nsh-shots: {len(files)} PNGs in {out} "
            f"(build {t_build - t0:.1f}s, capture {t_capture - t_build:.1f}s, total {t_capture - t0:.1f}s)",
            file=sys.stderr,
        )

        if args.upload:
            poll = linear()
            print()
            for file in sorted(files, key=lambda f: (f.stem.endswith("-dark"), f.stem)):
                name = file.stem.rsplit("-", 1)
                alt = f"{name[0]} ({'深色' if name[-1] == 'dark' else '浅色'})"
                print(f"![{alt}]({upload(poll, file)})")
    finally:
        if temp_script is not None:
            temp_script.unlink(missing_ok=True)


if __name__ == "__main__":
    main()
