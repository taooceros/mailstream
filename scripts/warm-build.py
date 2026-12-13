#!/usr/bin/env python3
"""Refreshes the warm build of `main` in the default checkout (~/projects/mailstream), which every
new ovnfs checkout starts from as its own `target/` and `.turso/` (MS-151): the Turso library
(`scripts/turso.sh`) and the repository's one cargo workspace (MS-279; its members are the root
Cargo.toml's) into `target/`, in every configuration the scripts and agents build it. Cargo
unifies dependencies' features per build, over the packages it selects, so each configuration is
built the way its users run it: the release engine, command line and Apple Intelligence tagger
(`CONFIG=release scripts/ffi.py`); on the Mac every member's tests (`cargo test -p MEMBER
--no-run`, as `cargo test` in its folder), NSH in release, debug and seed tests (MS-482, MS-485),
and GPUI in release (install.sh, bench.sh), release with `shots` (shots.py) and debug
(GPUI/run.sh; MS-273); on Linux the engine's tests and, in `devenv shell` as install-linux.py and
shots.py build it, GPUI in release and release with `shots` (MS-294). Flutter is paused (MS-300):
neither its Dart bindings nor their generator (`FFI/bindgen`) are built. A crate added to the
workspace gets its tests warmed with no change here; a new build configuration (a feature, a profile)
is a new step.
Crate-level `*/target` folders, from before the workspace, are deleted. On the Mac it first
installs main's compile budget (`scripts/build-budget.py install`, MS-260). It builds without the
toolchain variables scripts/repo.py drops on macOS (SDKROOT, CPATH, …): agents' shells don't set
them, and a warm build made with them rebuilt 15 crates in every checkout (MS-159).

It builds only when the warm build stopped serving new checkouts (MS-325): what it gives them is
the dependencies' artifacts (hundreds of crates, minutes cold). Cargo decides freshness by
modification time, and a checkout keeps the times of the files it didn't change, so a checkout
of a newer `main` reuses every artifact whose sources are unchanged and rebuilds only the repo's
crates that changed since the warm build, as it would have to for its own edits anyway. The
dependencies' artifacts change only with INPUTS below and the toolchain; their digest is kept in
STAMP after each build (failed steps included: the dependencies are built before a member fails),
and a run whose digest matches, within MAX_AGE of that build, only moves the source. MAX_AGE
bounds how stale the repo's own crates get (and anything INPUTS misses, such as the shell's
environment). --force builds anyway; --clean wipes target/ contents before rebuilding (implies
--force); so does a missing STAMP (a deleted `target/`).

Usage: python3 scripts/warm-build.py [--force] [--clean] [--allow CHECKOUT ...]

Runs only in the default checkout, with no source changes there. It fetches `main` and moves the
default checkout's empty working-copy change onto it, always; then it builds only while every
open ovnfs checkout of it froze these folders when it opened (scripts/checkout.py; those keep the
build they opened with): any other (opened with `ovnfs new` by hand, `--rev` or before MS-152)
reads them live, so a build under it can hand it artifacts built from other source (MS-152), and
it exits 1 instead. --allow names such a checkout that builds nothing and may stay. Tracked files
end as `main` has them and nothing else in the tree changes. On the Mac it unlocks the default
checkout's source for its run and locks it again when it ends, failed or not
(scripts/source_lock.py, MS-156); the lock is macOS ACLs, so Linux's default checkout has none."""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.dont_write_bytecode = True
from repo import (  # noqa: E402
    ROOT, WARM_BUILD_LOCK, build_env, capped, checkouts_of, is_default_checkout, jj, macos_sdk,
    try_lock_file, unlock_file,
)
from checkout import frozen  # noqa: E402
import source_lock  # noqa: E402

OUTPUT = ["target", ".turso"]
STAMP = ROOT / "target" / ".warm-build.json"
MAX_AGE = 12 * 3600
# What the dependencies' artifacts are built from, as a jj fileset: versions and features
# (Cargo.lock, manifests), patched crates (the vendor folders), cargo's and the C toolchain's
# settings (.cargo, build scripts, devenv on Linux) and how this script builds (its steps, ffi.py's
# environment in repo.py, the Turso version in turso.sh).
INPUTS = ('Cargo.lock | glob:"**/Cargo.toml" | glob:"**/build.rs" | .cargo | Engine/vendor | '
          'GPUI/vendor | glob:"devenv.*" | glob:"rust-toolchain*" | scripts/warm-build.py | '
          'scripts/repo.py | scripts/ffi.py | scripts/turso.sh | scripts/build-budget.py | '
          'scripts/capped')


def fail(message):
    sys.exit(f"warm-build: {message}")


def size(path):
    target = ROOT / path
    if not target.exists():
        return "absent"
    kilobytes = int(subprocess.run(["du", "-sk", str(target)], check=True, text=True,
                                   capture_output=True).stdout.split()[0])
    return f"{kilobytes / 1024 / 1024:.1f} GB"


def inputs_digest():
    """Digest of INPUTS' files as the working copy has them, and of the toolchain."""
    digest = hashlib.sha256()
    for name in jj("file", "list", INPUTS).splitlines():
        digest.update(name.encode() + b"\0" + (ROOT / name).read_bytes() + b"\0")
    for tool in (["rustc", "-vV"], ["cargo", "-V"]):
        digest.update(subprocess.run(tool, cwd=ROOT, check=True, capture_output=True).stdout)
    if sdk := macos_sdk():
        digest.update(b"macos-sdk\0" + sdk.encode() + b"\0")
    return digest.hexdigest()

def still_warm(digest):
    """The last build's stamp when it serves `digest`, else None."""
    try:
        stamp = json.loads(STAMP.read_text())
    except (FileNotFoundError, json.JSONDecodeError):
        return None
    fresh = stamp.get("inputs") == digest and time.time() - stamp.get("built", 0) < MAX_AGE
    return stamp if fresh else None


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--allow", action="append", default=[], metavar="CHECKOUT",
                        help="an open checkout that builds nothing and may stay open")
    parser.add_argument("--force", action="store_true",
                        help="build even when no input changed since the last build")
    parser.add_argument("--clean", action="store_true",
                        help="wipe target/ contents before rebuilding (implies --force)")
    args = parser.parse_args()
    force = args.force or args.clean
    allowed = set(args.allow)

    if not is_default_checkout():
        fail(f"run it in the default checkout, not {ROOT}")
    lock_handle = try_lock_file(WARM_BUILD_LOCK)
    if lock_handle is None:
        print("warm-build: already running; skipping", flush=True)
        return
    try:
        if jj("diff", "--name-only").strip() or jj("log", "--no-graph", "-r", "@", "-T", "description").strip():
            fail("the default checkout has changes or a described working-copy change; see `jj st`")
        open_now = checkouts_of(ROOT)
        blocking = [c["name"] for c in open_now if c["name"] not in allowed and not frozen(c)]

        # Fetch while still locked (.jj is writable) so a no-op run on macOS skips unlock/lock
        # (MS-468).
        at_main = fetch_and_check_main()
        digest = None
        if at_main and not force and all((ROOT / path).exists() for path in OUTPUT):
            digest = inputs_digest()
            if stamp := still_warm(digest):
                hours = (time.time() - stamp["built"]) / 3600
                print(f"Already at main; the warm build of {stamp['revision']} ({hours:.1f} h "
                      "ago) still serves it: no dependency input changed, nothing built", flush=True)
                return

        locked = sys.platform == "darwin"
        if locked:
            source_lock.unlock()
        try:
            # A build folder that isn't there yet would be created in the locked root; the folders
            # themselves are never locked, and `linear-poll.py watch` skips relock while we hold
            # WARM_BUILD_LOCK (MS-273, MS-468).
            for path in OUTPUT:
                (ROOT / path).mkdir(exist_ok=True)
            if not at_main:
                self_files = ("scripts/warm-build.py", "scripts/repo.py")
                before_scripts = {p: (ROOT / p).read_bytes() for p in self_files}
                jj("new", "main")
                if any((ROOT / p).read_bytes() != data for p, data in before_scripts.items()):
                    if locked:
                        source_lock.lock()
                    unlock_file(lock_handle)
                    lock_handle = None
                    os.execv(sys.executable, [sys.executable, str(Path(__file__).resolve()), *sys.argv[1:]])
                digest = None
            if digest is None:
                digest = inputs_digest()
            if not force and (stamp := still_warm(digest)):
                hours = (time.time() - stamp["built"]) / 3600
                print(f"Moved the source to main; the warm build of {stamp['revision']} ({hours:.1f} h "
                      "ago) still serves it: no dependency input changed, nothing built", flush=True)
                return
            if blocking:
                fail("moved the source to main but built nothing: checkouts that read the build "
                     "folders live are open: " + ", ".join(blocking) + " (run it again once they are "
                     "removed, or --allow one that builds nothing)")
            if args.clean:
                clean_target()
            remove_stale()
            failed, any_cargo_ok = build([c["name"] for c in open_now])
            revision = jj("log", "--no-graph", "-r", "@-", "-T", "commit_id.short()")
            if any_cargo_ok:
                stamp_data = {"revision": revision, "inputs": digest, "built": time.time()}
                if failed:
                    stamp_data["failed"] = failed
                STAMP.write_text(json.dumps(stamp_data))
            if failed:
                fail("these steps failed (the others are warm): " + ", ".join(failed))
        finally:
            if locked:
                source_lock.lock()
    finally:
        unlock_file(lock_handle)


def fetch_and_check_main():
    """Fetches `main` and returns whether `@-` is already at `main`. Safe while the default
    checkout's source is locked (`.jj` stays writable)."""
    jj("git", "fetch")
    if not jj("log", "--no-graph", "-r", "@- & ::main", "-T", "commit_id").strip():
        fail("the default checkout's working copy is not on a revision of main")
    return jj("log", "--no-graph", "-r", "@-", "-T", "commit_id") == jj("log", "--no-graph", "-r", "main", "-T", "commit_id")


def clean_target():
    """Empties the workspace `target/` folder (keeping `target/` itself and `.turso/`) so a
    warm build starts free of accumulated stale hashes; open frozen checkouts hold independent
    copy-on-write clones and are unaffected (MS-485)."""
    target = ROOT / "target"
    if not target.is_dir():
        return
    before = size("target")
    for entry in list(target.iterdir()):
        if entry.is_dir() and not entry.is_symlink():
            shutil.rmtree(entry)
        else:
            entry.unlink()
    print(f"Cleaned target/ (was {before})", flush=True)


def remove_stale():
    """Deletes crate-level target folders (`Engine/target`, `FFI/target`, `GPUI/target`), which
    nothing builds into since the workspace (MS-279); open checkouts froze their own copies. Each
    is first moved into `target/` (one rename in its locked parent, while that is unlocked), then
    deleted there."""
    for stale in sorted(ROOT.glob("*/target")):
        if stale.is_symlink() or not stale.is_dir():
            continue
        trash = ROOT / "target" / f".stale-{stale.parent.name}"
        shutil.rmtree(trash, ignore_errors=True)
        stale.rename(trash)
        shutil.rmtree(trash)
        print(f"Deleted {stale.relative_to(ROOT)}", flush=True)


# Packages excluded from desktop `cargo test -p MEMBER --no-run`:
# - `mailstream-bindgen`: Flutter's Dart binding generator (Flutter is paused, MS-300).
# - `mailstream-android-poc` / `mailstream-nsh-android`: Android-only entry crates cross-compiled
#   via `AndroidPoc/build-apk.sh` / `NSH/build-apk.sh`.
SKIP = {"mailstream-bindgen", "mailstream-android-poc", "mailstream-nsh-android"}


def members():
    """The workspace's desktop member packages, by name, without SKIP."""
    metadata = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"],
                                         cwd=ROOT, check=True, text=True, capture_output=True).stdout)
    return sorted(package["name"] for package in metadata["packages"]
                  if package["id"] in metadata["workspace_members"] and package["name"] not in SKIP)


def build(open_before):
    revision = jj("log", "--no-graph", "-r", "main", "-T", 'commit_id.short() ++ " " ++ description.first_line()')
    print(f"Building main at {revision}", flush=True)

    started = time.monotonic()
    # The Mac's compile budget (MS-260) as main has it: its rustc wrapper in ~/.cargo/config.toml.
    subprocess.run([sys.executable, "scripts/build-budget.py", "install"], cwd=ROOT, check=True)
    steps = [
        # ffi.py caps its own cargo.
        ("turso.sh", capped(["sh", "scripts/turso.sh"]), {}),
        ("ffi.py", [sys.executable, "scripts/ffi.py"], {"CONFIG": "release"}),
    ]
    nsh = ["cargo", "build", "-p", "mailstream-nsh"]
    gpui = ["cargo", "build", "-p", "mailstream-gpui"]
    if sys.platform == "darwin":
        steps += [(f"{member} tests", capped(["cargo", "test", "-p", member, "--no-run"]), {})
                  for member in members()]
        # GPUI, then NSH (primary, MS-482) last so NSH keeps the unhashed FFI cdylib outputs
        # and warms `cargo check -p mailstream-nsh` (MS-273, MS-485).
        steps += [
            ("GPUI release", capped([*gpui, "-p", "mailstream-engine", "--bin", "mailstream-gpui", "--bin", "mailstream", "--release"]), {}),
            ("GPUI shots", capped([*gpui, "--release", "--features", "shots"]), {}),
            ("GPUI debug", capped(gpui), {}),
            ("NSH release", capped([*nsh, "-p", "mailstream-engine", "--bin", "mailstream-nsh", "--bin", "mailstream", "--release"]), {}),
            ("NSH debug", capped(nsh), {}),
            ("NSH check", capped(["cargo", "check", "-p", "mailstream-nsh"]), {}),
            ("NSH seed tests", capped(["cargo", "test", "-p", "mailstream-nsh", "--features", "seed", "--no-run"]), {}),
        ]
    else:
        steps.append(("engine tests", capped(["cargo", "test", "-p", "mailstream-engine", "--no-run"]), {}))
        # GPUI in `devenv shell` (the libraries it links, devenv.nix), release for install-linux.py
        # and with `shots` for scripts/shots.py (MS-294).
        gpui = ["devenv", "shell", "--", *gpui, "--release"]
        steps += [
            ("GPUI release", capped([*gpui, "-p", "mailstream-engine", "--bin", "mailstream-gpui", "--bin", "mailstream"]), {}),
            ("GPUI shots", capped([*gpui, "--features", "shots"]), {}),
        ]
    failed = []
    for name, command, extra in steps:
        step = time.monotonic()
        # A step that fails (a member's tests not compiling on main) leaves the others warm:
        # every step still runs, and the run fails at the end naming it.
        code = subprocess.run(command, cwd=ROOT, env=build_env(**extra)).returncode
        print(f"{name}: {time.monotonic() - step:.0f} s" + (f", FAILED ({code})" if code else ""), flush=True)
        if code:
            failed.append(name)
    # Workspace incremental sessions belong to the default checkout's path and bloat target/debug
    # (~19 GB across all members); deleting them leaves every Cargo fingerprint 100% Fresh (MS-485).
    shutil.rmtree(ROOT / "target/debug/incremental", ignore_errors=True)
    print(f"Warm build done in {time.monotonic() - started:.0f} s; " +
          ", ".join(f"{path} {size(path)}" for path in OUTPUT))

    if changed := jj("diff", "--name-only").strip():
        fail("the build changed tracked files:\n" + changed)
    if opened := [c["name"] for c in checkouts_of(ROOT) if c["name"] not in open_before]:
        print("warm-build: checkouts opened during the build and may hold half-built output: " +
              ", ".join(opened), file=sys.stderr)
    cargo_steps = [name for name, _, _ in steps if name != "turso.sh"]
    any_cargo_ok = any(name not in failed for name in cargo_steps)
    return failed, any_cargo_ok

if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        if error.stderr:
            sys.stderr.write(error.stderr)
        sys.exit(f"warm-build: {' '.join(map(str, error.cmd))} failed ({error.returncode})")
