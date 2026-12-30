#!/usr/bin/env python3
"""Opens an agent's ovnfs checkout of the default checkout (~/projects/mailstream), as a jj
workspace of the default checkout's repository at `main` (.omp/skills/ovnfs/SKILL.md); `rm`
removes one.

Usage: python3 ~/projects/mailstream/scripts/checkout.py NAME
       python3 ~/projects/mailstream/scripts/checkout.py rm NAME

It fetches `main` and moves the default checkout's clean working copy onto it (update_default()
below; unlocking its source lock for the write, scripts/source_lock.py, MS-156), runs `ovnfs new
~/projects/mailstream --name NAME`, checks that the repo's `.o2/ovnfs.yml` took effect (frozen()
below), makes sure the checkout is jj workspace NAME of the default checkout's repository
(ovnfs's own or graft() below), then runs `jj git fetch` and `jj new main` in it and prints its
path.

`.o2/ovnfs.yml` makes `.turso/` `source`, so ovnfs captures it when the checkout opens (APFS
clones) instead of serving the default checkout's live: a later build or delete there no longer
reaches the checkout (MS-152). It hides the default checkout's `.jj` and `target`: cargo builds
into ~/.cargo/targets/<project>-<hash>/ (huacnlee/cargo, shared by every checkout of the
repository; its binaries still appear in ./target), so a checkout's `target` stays small and out
of the capture. No `--rev`: ovnfs v0.3.0 serves ignored files of a `--rev` checkout live whatever
the rules say; the default checkout is clean on `main` anyway, and `jj new main` brings the
checkout to `main`'s tip.

Every checkout shares the default checkout's jj repository (MS-179): commits, bookmarks, the
operation log and each checkout's working copy (`NAME@`) show in every checkout at once, without
a fetch or push. ovnfs v0.5 makes the checkout workspace NAME of that repository itself (`ovnfs
--json new` names it as `checkout.jj`), but only with a jj that has `jj workspace add
--no-colocate`: Linux's 0.47.1 has it (MS-323), the Mac's 0.45.1 doesn't
(MS-321), and there `ovnfs new` warns and makes none. graft() then adds it: jj adds a workspace
only in an empty folder, so graft() adds it in an empty temporary folder and moves its `.jj` into
the checkout, pointing `.jj/repo` at the default checkout's repository. jj doesn't document this:
after upgrading jj, test it again (two fresh checkouts: `jj st` clean in each, a commit made in
one shows in the other's `jj log`). A workspace NAME that a checkout removed without `rm` left
behind is forgotten before `ovnfs new` (the ovnfs name being free, no checkout uses it), which
would otherwise name the new one NAME-2. `jj workspace list` shows ovnfs's state folder or
graft()'s temporary folder as the workspace's path. The checkout's `.git` (ovnfs's private git
directory) stays as captured and goes stale: use jj there, not git.

`rm NAME` forgets workspace NAME and runs `ovnfs rm NAME`; either may be gone already. `ovnfs rm`
(v0.5.2) doesn't forget it reliably: the overlay holds the working-copy state jj writes through
the mount in memory, drops it at `rm`, and `jj workspace forget` then fails on the upper's `.jj`
without it (MS-323)."""
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
from repo import default_checkout, jj, ovnfs, run, try_lock_file, unlock_file  # noqa: E402


def frozen(checkout):
    """Whether a checkout (an `ovnfs --json ls` entry) keeps the build folders it opened with:
    opened without `--rev` (ovnfs keeps a `revision-index` in the base of a `--rev` one), `.turso`
    `source`, `target` hidden or, in checkouts opened before MS-320, `source`, and `.jj` hidden."""
    if (Path(ovnfs("status")["state"]) / "bases" / checkout["base"] / "revision-index").exists():
        return False
    def kind(path):
        return ovnfs("explain", checkout["name"], path)["class"]
    return (kind(".jj") == "hidden" and kind(".turso") == "source"
            and kind("target") in ("hidden", "source"))


def workspaces(source):
    listing = jj("--ignore-working-copy", "workspace", "list", "-T", 'name ++ "\\n"',
                      cwd=source)
    return listing.split()


def forget(source, name):
    """Forgets workspace `name` in the default checkout's repository, if it has one. jj abandons
    its working-copy change when that is empty; `--ignore-working-copy` leaves the default
    checkout's own working copy alone."""
    if name in workspaces(source):
        jj("--ignore-working-copy", "workspace", "forget", name, cwd=source)


def graft(source, path, name):
    """Makes `path` (a fresh checkout of `source`) jj workspace `name` of `source`'s repository, its
    working copy on the revision ovnfs captured: the parent of the default checkout's working
    copy, which `jj workspace add` takes when given no revision. Only when ovnfs made none (a jj
    without `--no-colocate`, header)."""
    with tempfile.TemporaryDirectory(prefix=f"checkout-{name}-") as temporary:
        workspace = Path(temporary) / name
        jj("workspace", "add", "--name", name, str(workspace), cwd=source)
        shutil.move(str(workspace / ".jj"), str(path / ".jj"))
    (path / ".jj" / "repo").write_text(str(source / ".jj" / "repo"))


def update_default(source):
    """Fetches `main` and moves the default checkout's clean working copy onto it, so a new
    checkout captures `main`'s files; on the Mac it unlocks the default checkout's source
    (scripts/source_lock.py) for the write and locks it again afterwards. A default checkout with
    changes or a described working copy, or one another opener is updating, is left alone
    (set_up() still brings the new checkout to `main`)."""
    lock = try_lock_file(source / ".jj" / "checkout.lock")  # repo.UPDATE_LOCK in the default
    if lock is None:
        return
    try:
        if (jj("diff", "--name-only", cwd=source).strip()
                or jj("log", "--no-graph", "-r", "@", "-T", "description", cwd=source).strip()):
            print("checkout: the default checkout has changes; not moving it to main",
                  file=sys.stderr)
            return
        jj("git", "fetch", cwd=source)
        at_main = (jj("log", "--no-graph", "-r", "@-", "-T", "commit_id", cwd=source)
                   == jj("log", "--no-graph", "-r", "main", "-T", "commit_id", cwd=source))
        if at_main:
            return
        locked = sys.platform == "darwin"
        if locked:
            run(sys.executable, str(source / "scripts/source_lock.py"), "unlock", cwd=source)
        try:
            jj("new", "main", cwd=source)
        finally:
            if locked:
                run(sys.executable, str(source / "scripts/source_lock.py"), "lock", cwd=source)
    finally:
        unlock_file(lock)


def remove(name):
    source = default_checkout()
    forget(source, name)
    removed = subprocess.run(["ovnfs", "rm", name], text=True, capture_output=True)
    if removed.returncode and "not_found" not in removed.stderr:
        sys.exit(f"checkout: ovnfs rm {name} failed: {removed.stderr.strip()}")
    print(f"removed {name}")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "rm":
        return remove(sys.argv[2])
    if len(sys.argv) != 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__.split("\n\n")[1])
    source = default_checkout()
    name = sys.argv[1]
    update_default(source)
    if name not in [c["name"] for c in ovnfs("ls").get("checkouts") or []]:
        forget(source, name)
    opened = ovnfs("new", str(source), "--name", name)
    checkout = opened["checkout"]
    path = Path(checkout["path"])
    if not frozen(checkout):
        run("ovnfs", "rm", checkout["name"])
        sys.exit("checkout: the default checkout has no .o2/ovnfs.yml freezing .turso and hiding "
                 ".jj and target; removed " + checkout["name"])
    capture = opened["capture"]
    print(f"Opened {path}: {capture['files']} files ({capture['bytes'] / 1e9:.1f} GB, .turso "
          f"included) in {capture['seconds']:.1f} s", flush=True)
    try:
        set_up(source, path, checkout)
    except BaseException:
        remove(checkout["name"])
        raise


def set_up(source, path, checkout):
    name = checkout["name"]
    if not checkout.get("jj"):
        graft(source, path, name)

    if jj("diff", "--name-only", cwd=path).strip():
        # The capture and the default checkout's working copy disagree (it changed meanwhile):
        # the fresh checkout holds no work, so take the revision's files.
        jj("restore", cwd=path)
    jj("git", "fetch", cwd=path)
    jj("new", "main", cwd=path)
    print(path, "at main", jj("log", "--no-graph", "-r", "main",
                              "-T", 'commit_id.short() ++ " " ++ description.first_line()', cwd=path))


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        if error.stderr:
            sys.stderr.write(error.stderr)
        sys.exit(f"checkout: {' '.join(map(str, error.cmd))} failed ({error.returncode})")
