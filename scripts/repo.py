"""Helpers the repo's Python scripts share (MS-239): running commands, jj and ovnfs in the
repository, telling the default checkout (~/projects/mailstream) from an ovnfs checkout of it,
and the environment and limit cargo builds run in. Standard library only, like every script here."""
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# C build scripts (ring, simsimd) and Metal shader builds (gpui-fast-apple) record
# `rerun-if-env-changed=SDKROOT` (and CPATH / C_INCLUDE_PATH / CPLUS_INCLUDE_PATH / LIBRARY_PATH)
# in Cargo's fingerprint. Agents' shells leave them unset, and on macOS `rustc`, the `cc` crate,
# `xcrun --sdk macosx` and `swift` all resolve the active Xcode macOS SDK automatically when
# SDKROOT is unset. Apple's `/usr/bin/python3` shim injects CommandLineTools's `SDKROOT`, `CPATH`
# and `LIBRARY_PATH` whenever SDKROOT is unset (which on macOS beta CLT can point at an SDK
# Xcode's ld/swiftc rejects, MS-485). Dropping DRIFTING here and undoing the shim's injection in
# `scripts/build-budget.py` keeps warm builds, script builds and bare checkout `cargo` commands on
# the same SDK environment without triggering C/sys crate rebuilds (MS-159, MS-485). Elsewhere
# (nix on Linux) the toolchain needs them, so they stay.
DRIFTING = ["SDKROOT", "CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH", "LIBRARY_PATH"]


def macos_sdk():
    """Active Xcode/toolchain macOS SDK path via `xcrun --sdk macosx --show-sdk-path`, ignoring
    any ambient SDKROOT (such as `/usr/bin/python3`'s CommandLineTools fallback, MS-485).
    Returns None off macOS or if xcrun fails."""
    if sys.platform != "darwin":
        return None
    env = {k: v for k, v in os.environ.items() if k != "SDKROOT"}
    try:
        sdk = subprocess.run(
            ["xcrun", "--sdk", "macosx", "--show-sdk-path"],
            check=True, text=True, capture_output=True, env=env,
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return None
    return sdk or None


def build_env(**extra):
    """os.environ for a cargo build, without DRIFTING on macOS, plus `extra`."""
    drop = DRIFTING if sys.platform == "darwin" else []
    return {**{k: v for k, v in os.environ.items() if k not in drop}, **extra}

def capped(argv):
    """argv run under the machine's compile limit (`scripts/capped`, MS-268); unchanged on Windows,
    which has no bash to run it."""
    return argv if sys.platform == "win32" else [str(ROOT / "scripts/capped"), *argv]


def run(*args, cwd=ROOT):
    """Runs a command, raising CalledProcessError (stderr captured) on failure; returns stdout."""
    return subprocess.run(args, cwd=cwd, check=True, text=True, capture_output=True).stdout


def jj(*args, cwd=ROOT):
    return run("jj", "--no-pager", *args, cwd=cwd)


def clone_tree(source, destination):
    """Copies folder `source` to `destination` (which must not exist) as a copy-on-write clone,
    modification times kept for cargo: APFS clones on macOS, reflinks (btrfs) on Linux."""
    flags = ["-c", "-R", "-p"] if sys.platform == "darwin" else ["-a", "--reflink=auto"]
    run("cp", *flags, str(source), str(destination))


def ovnfs(*args):
    return json.loads(run("ovnfs", "--json", *args))


def is_default_checkout():
    """Whether ROOT is the default checkout rather than an ovnfs checkout of it."""
    mount = Path(ovnfs("status")["mount"]).resolve()
    return (ROOT / ".jj").is_dir() and not ROOT.is_relative_to(mount)


def default_checkout():
    """The default checkout, also when the script runs from one of its checkouts."""
    for checkout in ovnfs("ls").get("checkouts") or []:
        if Path(checkout["path"]).resolve() == ROOT:
            return Path(checkout["source"])
    return ROOT


def checkouts_of(source):
    """The open ovnfs checkouts of `source` (`ovnfs --json ls` entries)."""
    return [c for c in ovnfs("ls").get("checkouts") or [] if Path(c["source"]).resolve() == source]


WARM_BUILD_LOCK = ROOT / ".jj" / "warm-build.lock"


def try_lock_file(path):
    """Non-blocking exclusive lock on `path`. Returns an open file handle holding the lock, or
    None if another process holds it. Released when closed or when the process exits."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    handle = open(path, "a+b")
    try:
        if sys.platform == "win32":
            import msvcrt
            handle.seek(0)
            if path.stat().st_size == 0:
                handle.write(b"\0")
                handle.flush()
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        handle.close()
        return None
    return handle


def unlock_file(handle):
    """Releases a lock handle returned by `try_lock_file`."""
    if handle is None:
        return
    try:
        if sys.platform == "win32":
            import msvcrt
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
    except OSError:
        pass
    finally:
        handle.close()


def warm_build_locked(path=None):
    """Whether `warm-build.py` currently holds its lock file."""
    lock_path = Path(path) if path is not None else WARM_BUILD_LOCK
    if not lock_path.exists():
        return False
    handle = try_lock_file(lock_path)
    if handle is None:
        return True
    unlock_file(handle)
    return False
