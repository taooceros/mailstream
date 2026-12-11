#!/usr/bin/env python3
"""Linux (NixOS): installs affected, already-installed front ends from a clean private checkout at
`main` (MS-224), as scripts/install.sh does on the Mac; install.sh hands Linux runs to this script.

Usage: scripts/install.sh [--fresh] gpui|nsh   (or python3 scripts/install-linux.py [--fresh] gpui|nsh)
--fresh allows installing a front end that is not yet in ~/.local/opt.
flutter is refused: the Flutter front end is paused (MS-300); ~/.local/opt/mailstream stays as last
installed.

Installed front ends, each a folder under ~/.local/opt:
- nsh: ~/.local/opt/mailstream-nsh/ holds the release binary `mailstream-nsh`, the `mailstream`
  command line beside it and the launcher `mailstream-nsh.sh`, which sets LD_LIBRARY_PATH,
  GST_PLUGIN_SYSTEM_PATH_1_0, GDK_PIXBUF_MODULE_FILE and XDG_DATA_DIRS (GTK 4 GSettings schemas)
  from the devenv shell and starts it; ~/.local/bin/mailstream links to the command line. The
  desktop entry ~/.local/share/applications/dev.mailstream.nsh.desktop starts the launcher.
- gpui: ~/.local/opt/mailstream-gpui/ holds the release binary `mailstream-gpui`, the
  `mailstream` command line beside it and the launcher `mailstream-gpui.sh`, which sets
  LD_LIBRARY_PATH to the devenv shell's (GPUI dlopens Vulkan, Wayland and fontconfig and links
  GStreamer; NixOS has no global library path) and GST_PLUGIN_SYSTEM_PATH_1_0 to its GStreamer
  plugins (Chat's videos, MS-221), and starts it; ~/.local/bin/mailstream links to the command
  line. The desktop entry ~/.local/share/applications/dev.mailstream.MailstreamGPUI.desktop starts
  the launcher.
The folder keeps its config.json (OAuth clients; the engine reads it beside the executable) and
AppIcon.png, gets the built commit in `revision`, and a `nix-env` profile holding the devenv shell
the build used, so a nix garbage collection keeps the libraries the binaries load.
Builds run in `devenv shell`. The cargo workspace's `target` (MS-279) stays outside the ovnfs
mount (scripts/checkout.py's header: MS-201, MS-320, MS-323): it becomes a symlink to
~/.cache/mailstream-checkouts/<checkout>/target (where scripts/checkout.py puts it; `checkout.py
rm` deletes it) unless it is a symlink already.
The running installed copy is stopped (SIGTERM, never forced) and the folder swapped; the previous
one stays in ~/.cache/mailstream-install/previous-<folder> until the next install. Then check each
install: `revision` equals main, and the binary stays up 30 s in a scripts/vhypr.py desktop
(AGENTS.md, Release delivery)."""
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOME = Path.home()
OPT = HOME / ".local/opt"
PREVIOUS = HOME / ".cache/mailstream-install"
OUTSIDE = HOME / ".cache/mailstream-checkouts" / ROOT.name
LOCK = Path("/tmp/mailstream-release-install.lock")
FRONTENDS = {
    "gpui": {
        "folder": OPT / "mailstream-gpui",
        "executable": "mailstream-gpui",
        "launcher": "mailstream-gpui.sh",
        "package": "mailstream-gpui",
        "label": "Mailstream GPUI",
        "desktop_name": "Mailstream",
        "comment": "Mail, chat and calendar for Gmail and Outlook (GPUI)",
        "desktop": HOME / ".local/share/applications/dev.mailstream.MailstreamGPUI.desktop",
        "wm_class": "dev.mailstream.MailstreamGPUI",
        "outside": ["target"],
        "icon": "GPUI/assets/AppIcon.png",
    },
    "nsh": {
        "folder": OPT / "mailstream-nsh",
        "executable": "mailstream-nsh",
        "launcher": "mailstream-nsh.sh",
        "package": "mailstream-nsh",
        "label": "Mailstream NSH",
        "desktop_name": "Mailstream NSH",
        "comment": "Mail, chat and calendar for Gmail and Outlook (NSH)",
        "desktop": HOME / ".local/share/applications/dev.mailstream.nsh.desktop",
        "wm_class": "dev.mailstream.nsh",
        "outside": ["target"],
        "icon": "GPUI/assets/AppIcon.png",
    },
}


def fail(message):
    sys.exit(f"install: {message}")


def run(*args, capture=False):
    result = subprocess.run(args, cwd=ROOT, text=True, stdout=subprocess.PIPE if capture else None)
    if result.returncode:
        fail(f"{' '.join(args)} exited {result.returncode}")
    return result.stdout if capture else None


def devenv(script, capture=False):
    # Under the machine's compile limit (scripts/capped, MS-268).
    return run(str(ROOT / "scripts/capped"), "devenv", "shell", "--", "sh", "-euc", script, capture=capture)


def main_revision():
    return run("jj", "--no-pager", "log", "--no-graph", "-r", "main", "-T", "commit_id", capture=True).strip()


def move_outside(relative):
    """Keeps a cargo target outside the ovnfs mount (scripts/checkout.py's header)."""
    inside = ROOT / relative
    if inside.is_symlink():
        return
    target = OUTSIDE / relative
    target.mkdir(parents=True, exist_ok=True)
    if inside.exists():
        shutil.rmtree(inside)
    inside.symlink_to(target, target_is_directory=True)


def build(frontend):
    """Builds `frontend` (gpui or nsh) in devenv shell; returns the folder to install."""
    spec = FRONTENDS[frontend]
    pkg = spec["package"]
    exe = spec["executable"]
    devenv(f"cargo build --release -p {pkg} -p mailstream-engine --bin {exe} --bin mailstream")
    staged = Path(os.path.realpath(ROOT / "target")) / f"release/{exe}-install"
    shutil.rmtree(staged, ignore_errors=True)
    staged.mkdir()
    shutil.copy2(ROOT / "target/release/mailstream", staged / "mailstream")
    shutil.copy2(ROOT / f"target/release/{exe}", staged / exe)
    return staged


def stop(executable):
    """SIGTERM the installed copy (only that path) and wait up to 15 s; never force it."""
    pattern = f"^{executable}( |$)"
    pids = subprocess.run(["pgrep", "-f", pattern], text=True, capture_output=True).stdout.split()
    for pid in pids:
        os.kill(int(pid), signal.SIGTERM)
    for pid in pids:
        for _ in range(15):
            try:
                os.kill(int(pid), 0)
            except ProcessLookupError:
                break
            time.sleep(1)
        else:
            fail(f"installed process {pid} has not exited; not forcing termination")


def install(frontend, built, revision, env_paths, shell):
    spec = FRONTENDS[frontend]
    folder = spec["folder"]
    folder.parent.mkdir(parents=True, exist_ok=True)
    staging = folder.with_name(f".{folder.name}-install-{os.getpid()}")
    if staging.exists():
        fail(f"{staging} already exists")
    shutil.copytree(built, staging, symlinks=True)
    for keep in ["config.json"]:
        if (folder / keep).exists():
            shutil.copy2(folder / keep, staging / keep)
        else:
            # First install of another front end reuses an already-installed sibling's config.json.
            for other in FRONTENDS.values():
                candidate = other["folder"] / keep
                if candidate.exists():
                    shutil.copy2(candidate, staging / keep)
                    break
    shutil.copy2(ROOT / spec["icon"], staging / "AppIcon.png")
    (staging / "revision").write_text(revision + "\n")
    executable = folder / spec["executable"]
    ld_library_path = env_paths["LD_LIBRARY_PATH"]
    gst_plugin_path = env_paths["GST_PLUGIN_SYSTEM_PATH_1_0"]
    extra_env = ""
    if frontend == "nsh":
        schemas = env_paths.get("GSETTINGS_SCHEMAS_PATH", "")
        pixbuf = env_paths.get("GDK_PIXBUF_MODULE_FILE", "")
        if schemas:
            extra_env += f'export XDG_DATA_DIRS="${{XDG_DATA_DIRS:+$XDG_DATA_DIRS:}}{schemas}"\n'
        if pixbuf:
            extra_env += f'export GDK_PIXBUF_MODULE_FILE="{pixbuf}"\n'
    launcher = staging / spec["launcher"]
    launcher.write_text(
        "#!/bin/sh\n"
        f"# {spec['label']}, built from main {revision} (scripts/install-linux.py).\n"
        "# NixOS has no global library path: the app loads libraries and plugins from the devenv\n"
        "# shell, kept from garbage collection by the nix-env profile beside this script.\n"
        "# --help/--version only print what is installed: probing the launcher must never open the\n"
        "# app on the person's screen (two install agents did on 11-12).\n"
        'case "${1:-}" in -h|--help|--version|-V)\n'
        f'  echo "{spec["label"]}, built from main {revision}; run without arguments to start it"\n'
        "  exit 0;;\n"
        "esac\n"
        f'export LD_LIBRARY_PATH="{ld_library_path}${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}"\n'
        f'export GST_PLUGIN_SYSTEM_PATH_1_0="{gst_plugin_path}"\n'
        f"{extra_env}"
        f'exec "{executable}" "$@"\n')
    launcher.chmod(0o755)
    stop(executable)
    PREVIOUS.mkdir(parents=True, exist_ok=True)
    previous = PREVIOUS / f"previous-{folder.name}"
    had_previous = folder.exists()
    if had_previous:
        shutil.rmtree(previous, ignore_errors=True)
        folder.rename(previous)
    try:
        staging.rename(folder)
    except OSError as error:
        if had_previous:
            previous.rename(folder)
        else:
            shutil.rmtree(staging, ignore_errors=True)
        fail(f"installation failed ({error}); previous folder restored" if had_previous
             else f"installation failed ({error})")
    # A GC root for the devenv shell's closure, which holds every library LD_LIBRARY_PATH and the
    # binaries' RPATHs name; nix-env registers a profile by its absolute path, so set it here.
    for link in folder.glob("nix-env*"):
        link.unlink()
    run("nix-env", "--profile", str(folder / "nix-env"), "--set", shell)

    desktop = spec["desktop"]
    desktop.parent.mkdir(parents=True, exist_ok=True)
    desktop.write_text(
        f"[Desktop Entry]\nType=Application\nName={spec['desktop_name']}\n"
        f"Comment={spec['comment']}\n"
        f"Exec={folder / spec['launcher']}\nIcon={folder / 'AppIcon.png'}\n"
        f"Terminal=false\nCategories=Network;Email;\nStartupWMClass={spec['wm_class']}\n")
    link = HOME / ".local/bin/mailstream"
    if link.is_symlink() or not link.exists():
        link.parent.mkdir(parents=True, exist_ok=True)
        link.unlink(missing_ok=True)
        link.symlink_to(folder / "mailstream")
    if had_previous:
        print(f"Installed {folder} at {revision}; previous folder kept at {previous}.", flush=True)
    else:
        print(f"Installed {folder} at {revision} (fresh install).", flush=True)


def resolve_devenv_env():
    raw = devenv(
        'printf "%s\\n%s\\n%s\\n%s" "$LD_LIBRARY_PATH" "$GST_PLUGIN_SYSTEM_PATH_1_0" '
        '"${GSETTINGS_SCHEMAS_PATH:-}" "${GDK_PIXBUF_MODULE_FILE:-}"',
        capture=True,
    )
    lines = raw.splitlines()
    while len(lines) < 4:
        lines.append("")
    env_paths = {
        "LD_LIBRARY_PATH": lines[0],
        "GST_PLUGIN_SYSTEM_PATH_1_0": lines[1],
        "GSETTINGS_SCHEMAS_PATH": lines[2],
        "GDK_PIXBUF_MODULE_FILE": lines[3],
    }
    shell = os.path.realpath(ROOT / ".devenv/gc/shell")
    if not env_paths["LD_LIBRARY_PATH"] or not env_paths["GST_PLUGIN_SYSTEM_PATH_1_0"] or not shell.startswith("/nix/store/"):
        fail("devenv shell gave no LD_LIBRARY_PATH, GST_PLUGIN_SYSTEM_PATH_1_0 or .devenv/gc/shell")
    closure = set(run("nix-store", "--query", "--requisites", shell, capture=True).split())
    paths = []
    for key in ("LD_LIBRARY_PATH", "GST_PLUGIN_SYSTEM_PATH_1_0", "GSETTINGS_SCHEMAS_PATH", "GDK_PIXBUF_MODULE_FILE"):
        paths.extend(p for p in env_paths[key].split(":") if p)
    def store_root(path):
        parts = Path(path).parts
        return str(Path(*parts[:4])) if len(parts) >= 4 and parts[1:3] == ("nix", "store") else path
    missing = [p for p in paths if store_root(p) not in closure]
    if missing:
        fail(f"devenv shell's closure misses {missing}")
    return env_paths, shell


def main():
    args = sys.argv[1:]
    fresh = False
    while args and args[0] == "--fresh":
        fresh = True
        args.pop(0)
    targets = args
    if not targets:
        fail("choose affected installed front ends: gpui, nsh (see AGENTS.md)")
    for frontend in targets:
        if frontend == "flutter":
            fail("Flutter is paused (MS-300): no Flutter installs; ~/.local/opt/mailstream stays as it is")
        if frontend not in FRONTENDS:
            fail(f"unknown front end on Linux: {frontend}")
        spec = FRONTENDS[frontend]
        if not fresh and not (spec["folder"] / spec["executable"]).is_file():
            fail(f"{spec['folder']} is not installed (pass --fresh for a first install)")
    revision = main_revision()
    if not run("jj", "--no-pager", "log", "--no-graph", "-r", "main & (@ | @-)", "-T", "commit_id", capture=True):
        fail("create a clean private checkout at current main (scripts/checkout.py NAME); do not deploy an area workspace")
    if run("jj", "--no-pager", "diff", "--from", "main", "--to", "@", "--name-only", capture=True).strip():
        fail("checkout differs from main")
    if ROOT == (HOME / "projects/mailstream").resolve():
        fail("never install from the default checkout")

    try:
        LOCK.mkdir()
    except FileExistsError:
        fail(f"another release deployment holds {LOCK}; coordinate before retrying")
    try:
        for frontend in dict.fromkeys(targets):
            for relative in FRONTENDS[frontend]["outside"]:
                move_outside(relative)
        env_paths, shell = resolve_devenv_env()
        for frontend in dict.fromkeys(targets):
            built = build(frontend)
            if main_revision() != revision:
                fail("main advanced during build; rebuild at current main before installing")
            install(frontend, built, revision, env_paths, shell)
    finally:
        LOCK.rmdir()
    print("Check each install: revision equals main, launch in a vhypr desktop (AGENTS.md).")


if __name__ == "__main__":
    main()
