#!/usr/bin/env python3
"""Publish Mailstream NSH's self-update (MS-523), prepared by mailstream-nsh-release (NSH/release),
to the `updates` GitHub release, beside the Sparkle feeds of the Flutter and GPUI apps.

publish DIR   upload DIR's archive, latest.json.sig and then latest.json, one after the other, once
              its version is newer than the published one (the same version again does nothing
              when its signature and archive are there: a rerun); then keep only its archive and
              the one the replaced manifest offered (a client may still be downloading that one)

Versions are 0.1.N, N the number of commits up to the build on main (`git rev-list --count HEAD`,
which the nightly's bundle takes as well), so an update is never offered to a copy built from the
same or a later commit. An interrupted publication is repaired by the next one: each file is
uploaded over any earlier upload of its name, and a manifest goes out only after its signature
and archive.

NSH's updater reads https://github.com/taooceros/mailstream/releases/download/updates/latest.json
and its signature beside it (the names are nsh-updater's). The `updates` release is a GitHub
prerelease, created here if it is missing and never deleted or recreated. Uses the gh command
line (GH_TOKEN in CI); one run at a time (the workflow's concurrency group).
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

RELEASE = "updates"
MANIFEST = "latest.json"
SIGNATURE = "latest.json.sig"
VERSION = re.compile(r"0\.1\.([0-9]+)")
ARCHIVE = re.compile(r"Mailstream-NSH-0\.1\.([0-9]+)-[a-z0-9_]+-[a-z0-9_]+\.tar\.gz")


def gh(*args):
    return subprocess.run(["gh", *args], check=True, text=True, capture_output=True).stdout


def build_of(manifest):
    match = VERSION.fullmatch(json.loads(manifest)["version"])
    if not match:
        raise ValueError("manifest version is not 0.1.N")
    return int(match.group(1))


def archive_of(manifest):
    """The one archive a manifest offers, named for its version and beside it."""
    archives = [entry["url"] for entry in json.loads(manifest)["platforms"].values()]
    match = ARCHIVE.fullmatch(archives[0]) if len(archives) == 1 else None
    if not match or int(match.group(1)) != build_of(manifest):
        raise ValueError("a manifest must offer exactly its own version's archive, beside it")
    return archives[0]


def release_assets():
    """The release's asset names; None when the release does not exist yet."""
    try:
        return [asset["name"] for asset in json.loads(gh("release", "view", RELEASE, "--json", "assets"))["assets"]]
    except subprocess.CalledProcessError as error:
        if "release not found" in (error.stderr or ""):
            return None
        raise


def published(name):
    """The release's asset `name`; None when it has none."""
    if name not in (release_assets() or []):
        return None
    with tempfile.TemporaryDirectory() as folder:
        gh("release", "download", RELEASE, "--pattern", name, "--dir", folder)
        return (Path(folder) / name).read_bytes()


def stale_archives(names, keep):
    return [name for name in names if ARCHIVE.fullmatch(name) and name not in keep]


def publish(directory):
    manifest = (directory / MANIFEST).read_bytes()
    build, archive, signature = build_of(manifest), directory / archive_of(manifest), directory / SIGNATURE
    if not archive.is_file() or not signature.is_file():
        raise ValueError("the prepared directory lacks the archive or the signature")
    if release_assets() is None:
        gh("release", "create", RELEASE, "--prerelease", "--latest=false", "--title", "Signed updates",
           "--notes", "Signed self-updates of the Mailstream apps; installed copies read their feeds here. "
                      "Download the app from the nightly release instead.")
    current = published(MANIFEST)
    previous = None
    if current:
        assets = release_assets()
        if build < build_of(current):
            raise ValueError(f"build {build} is older than published build {build_of(current)}")
        if build == build_of(current) and SIGNATURE in assets and archive_of(current) in assets:
            print(f"Mailstream NSH 0.1.{build} is published already")
            return
        if build > build_of(current):
            previous = archive_of(current)
    # One at a time, each complete before the next (gh uploads several files at once): the
    # archive, the manifest's signature, then the manifest, so a published manifest always has
    # its signature and archive beside it.
    for path in (archive, signature, directory / MANIFEST):
        gh("release", "upload", RELEASE, str(path), "--clobber")
    if published(MANIFEST) != manifest or published(SIGNATURE) != signature.read_bytes():
        raise ValueError("the published latest.json or its signature differs from the prepared one")
    for name in stale_archives(release_assets(), {archive.name, previous}):
        gh("release", "delete-asset", RELEASE, name, "--yes")
    print(f"Published Mailstream NSH 0.1.{build}: {archive.name}, {MANIFEST} and {SIGNATURE}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("publish").add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        publish(args.directory.resolve())
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as error:
        print(f"publish-nsh-update: {error}", file=sys.stderr)
        if isinstance(error, subprocess.CalledProcessError) and error.stderr:
            print(error.stderr, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
