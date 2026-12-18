# AGENTS.md

## Current focus: NSH

- Product work, new features and UI acceptance go to `NSH/` unless the user names another
  front end (MS-482; previously GPUI from MS-240, Flutter before that). The GPUI and AppKit
  front ends stay (not deprecated) and keep working through engine changes, but don't grow
  their features or get new NSH features ported to them.
- Flutter is paused (MS-300): `Flutter/` stays in the repo, but nobody works on it, nothing
  builds, installs or publishes it, and engine changes no longer update it or keep it compiling
  (its Dart bindings and `lib/backend/models.dart` may fall behind the FFI). The installed
  `Mailstream Flutter.app` stays as it is and gets no more updates. Windows, where Flutter is the
  only front end, is paused with it: no Flutter work for Windows, and its CI
  (`.github/workflows/windows.yml`) runs only by hand. An older open issue for Flutter or
  Flutter on Windows (its `flutter` Area, a Flutter or Windows project) is not a request to
  resume: ask the user ([Working an issue](#working-an-issue)). Only the user resumes either, by
  saying so.

## Version control: jj

Colocated jj repo (`.jj` + `.git`), pushed to `github.com/taooceros/mailstream` (public).

- Use `jj`, not raw `git`: `jj st`, `jj diff`, `jj describe -m "…"`, `jj new`, `jj log`.
- Each issue's work lives on its own bookmark `ms-<n>` (`ms-179`) in the shared repository
  below. Each change is its own described commit (`jj commit -m "<what and why>"`, then `jj
  bookmark set ms-<n> -r @-`; `jj bookmark create` the first time), made unprompted as soon as it
  is built and verified. Never leave finished work uncommitted in `@`; commit it to `ms-<n>`
  before you stop for any reason (question, blocker, hand-over), so the next agent finds it.
  `ms-<n>` stays local: every checkout sees it without a push.
- Landing: once the tests for what you changed pass and you have checked it in the real app,
  the issue's own agent lands it with `python3 scripts/land.py MS-<n>` in its checkout. Under a
  lock shared by every lander it fetches, rebases `ms-<n>` onto `main@origin`, moves `main` to
  it, pushes `main` and deletes `ms-<n>`; it prints the landed commits for the hand-over. When
  it stops on a conflict, resolve it in `ms-<n>`'s commits, rerun the tests it touches (and look
  again in the real app when it touches UI), then run it again. Nobody moves or pushes `main`
  any other way.
- Every agent works in its own ovnfs checkout, opened with `python3
  ~/projects/mailstream/scripts/checkout.py <unique>` and removed with `python3
  ~/projects/mailstream/scripts/checkout.py rm <unique>` once its part is done (landed and handed
  to the install batch or In Review, [Release delivery](#release-delivery)); how to use one is the
  `ovnfs` skill (`.omp/skills/ovnfs/SKILL.md`, its first section for this repo). Never the default
  checkout, never `jj workspace add` yourself (the `../mailstream-*` workspaces take no new work),
  never omp's `isolated` option for subagents. A woken agent opens a fresh one and carries on
  with `jj new ms-<n>`. Work the user keeps off `main` (a standalone trial) stays on its own
  bookmark.
- Shared repository (MS-179): each checkout is a jj workspace of the default checkout's
  repository, so every commit, bookmark and working copy (`<checkout>@` in `jj log`; `jj diff -r
  <checkout>@` shows what that agent is changing now) is visible in every checkout at once, and
  so is the operation log. Hence: never `jj undo` or `jj op restore` (they take back other
  agents' operations too); to take back one of your own, `jj op log`, then `jj op revert <id>`.
  Never rewrite, abandon or move commits and bookmarks of another issue or another checkout's
  working copy. When jj says your working copy is stale (another workspace rewrote a commit under
  it), run `jj workspace update-stale`; your uncommitted changes stay. Use jj, not git, in a
  checkout: its `.git` is ovnfs's capture and goes stale. Checkouts opened before MS-179 keep a jj
  repository of their own until removed; they land with `land.py` too. After upgrading jj or
  ovnfs, test the workspace again (`scripts/checkout.py`'s header says how).
- The default checkout is locked (MS-156, `scripts/source_lock.py`): every agent's tools start in
  `~/projects/mailstream`, and a relative path or a missing `cwd` put agents' edits and deletes
  there. Its tracked files and folders refuse writes, new files, deletes and renames, whatever
  the tool; reads, `jj st`, `jj git fetch` and opening checkouts work, and its `.jj` (the
  repository every checkout shares) stays writable.   `Permission denied` under
  `~/projects/mailstream` means a path missed your checkout: redo it with the checkout's absolute
  path or `cwd`, and never unlock it. Only `warm-build.py` unlocks it, for its run (skipping the
  unlock when already at `main` and still warm); `linear-poll.py watch` locks it again whenever
  anything there is writable, skipping while `warm-build.py` holds its lock (MS-468). A `jj` command that
  rewrites its working copy fails there and leaves it stale; the script's header says how to
  recover.
- One line: every front end (`NSH/` + `NSH/android` for Android APK via `NSH/build-apk.sh`,
  `GPUI/`, the AppKit app, Android's `AndroidPoc/` which reuses `GPUI/` over `gpui-mobile` +
  `gpui-fast`, and the paused `Flutter/`) and the engine they share (`Engine/`,
  `Sources/MailstreamKit`, `FFI/`) live on `main`, and every checkout starts from it and lands on
  it; `ms-<n>` bookmarks live only until their issue lands; the `gpui-ui` and `flutter-ui`
  bookmarks are history and take no new commits. An engine change updates `NSH/`, `GPUI/` and the
  AppKit app where they call what it changed, in the same change; not Flutter (paused, MS-300).
- The repo is public: never commit secrets, tokens, OAuth client files or personal mail data.

## Work tracking: Linear

One Linear team per project (MS-386), the issue key's prefix naming it: `MS` (the Mailstream
app: code in this repo), `WIN` (the Windows machine's own chores and tools, nothing in this repo),
and saturn's `MRV` (Marvell OCTEON DPU, `~/dev/marvell` there) and `HET` (hetero TPU/GPU serving
research). `MS` is split into projects by effort; issue IDs look like `MS-12`. Use omp's Linear
tools. The issue, not the session, is the record other sessions read.

Five machines poll, each as its own Linear OAuth app: the Mac (`mac-omp`), the second Mac
(`Hongtaos-MacBook-Pro`, `mac-omp2`, user id `0def2453-0e5c-4e42-ba96-fbce431b20ca`), Windows
(`windows-omp`), Linux (NixOS, `linux-omp`) and saturn (`saturn-omp`). The poller knows the apps
by their Linear user ids and reads their names from Linear, so renaming an app breaks no routing.
The Mac's app was `omp` until MS-387; Linear couldn't rename it, so `mac-omp` is a new app (user
id `3a60f58a-3306-4ec5-8e88-1819e1f9ce43`, Keychain service `linear-mac-omp`). The poller still
counts the old `omp` (`da14602e-8f26-4082-8ca7-1be2cc5d3c5c`) as the Mac: issues delegated to it,
its comments and `@omp` reach the Mac. The app an issue is delegated to works it
([Polling session](#polling-session)). The `omp` label keeps its name and meaning (rerun the
issue on the machine it is delegated to). On the second Mac, Windows, Linux and saturn there are
no omp Linear tools or keychain item (the second Mac runs `linear-poll.py` with
`LINEAR_TOKEN_FILE` and `LINEAR_CREDENTIALS` set to the two files below). Linear is reached as the
machine's OAuth app: its client id (line 1) and secret
(line 2) are in `~/.config/linear/credentials`, and the access token in
`~/.config/linear/token.json`. Call `https://api.linear.app/graphql` with `Authorization: Bearer
<access_token>`. On an `AUTHENTICATION_ERROR` (tokens last ~30 days) fetch a new one with
`curl https://api.linear.app/oauth/token -d grant_type=client_credentials -d client_id=… -d
client_secret=… -d scope=read,write,app:assignable,app:mentionable` into `token.json` (on Linux,
`~/.config/linear/bearer.sh` does this); `linear-poll.py` does this itself. Never print or commit
either file. The apps can't create teams or labels; ask the user for new ones.

Every machine's app is a Linear agent (MS-377, MS-386): its token's scopes include
`app:assignable` and `app:mentionable`, so the user can delegate an issue to it (Linear's "assign
to agent", which sets the issue's delegate; an app can't be its assignee) or @-mention it. An app
whose token lacks `app:assignable` is missing from the picker and can't be delegated anything.
Where Linear opens an agent session for a delegation or mention, `linear-poll.py` finds it by
polling (no webhook), prints it as issue and comment lines like any other, acknowledges in the
session and posts the result there once the agent hands over (its header has the details). Every
process that renews an app's token must ask for the same scopes, or Linear revokes the others'
tokens: `read,write,app:assignable,app:mentionable`, the poller's LINEAR_SCOPE default, which the
Mac's `~/.pi/agent/extensions/linear/renew-omp-token.sh` and Linux's `~/.config/linear/bearer.sh`
ask for too.

### Writing

Everything on Linear is plain Chinese that someone who has not read the code understands at
once: conclusion first, then what happened, how it affects the user, what was done and what
remains. Explain the terms the reader needs in a few words; leave out the rest and long logs. No
hedging or repeated disclaimers ("未授权", "不代表", "不算通过"); own mistakes; state real unknowns
as facts and never present the unverified as done. Identifiers, paths, commands and commit
hashes stay as they are.

Every comment an agent posts, the polling session's included, starts with `[omp @ <checkout> ·
<model>]`: its checkout's folder name and the model it runs on, so the issue shows which model
wrote what (MS-334). The model is the `Model:` line of the `<workstation>` block in the agent's
own system prompt, copied as it stands: `anthropic/claude-opus-5-5`, or
`google-vertex/gemini-4-argon` for `gemini-task`, `google-vertex/gemini-4-hydrogen` for the
user's `m1` and `@smol` agents such as `ms-install`. Never the model a task, an agent definition
or a role (`@task`, `@smol`) names: config overrides change what actually runs. Markers such as
`**待安装**` and `**❓ 需要你回答：**` come right after the prefix.

### Filing

- Labels: one type (`Bug`, `Feature`, `Improvement`, `Performance`, `Regression`) plus one `Area`
  (Linear allows one; for work across areas, the one most of it is in). Areas are the parts of
  the app (`chat`, `concurrency`, `flutter`, `gpui`, `motion`, `ui-shell`) or the layer (`sync`,
  `cache`, `ffi`). Repo tooling (AGENTS.md, scripts, CI, build setup) takes no Area.
- Project: the team project whose description the issue fits. When none fits, create one (team
  `MS`, short Chinese name, one-line scope description, lead taooceros). Sub-issues go in their
  parent's project.
- Priority (MS-250): every MS issue has Linear's priority set, never "No priority". Urgent only
  when the user sets it. High: a regression that blocks daily use or every push (CI failing on
  every push, GPUI stutter) and the current refactor. Medium: small bugs and experience
  improvements. Low: another machine's chores, the older front ends (AppKit, Flutter) and what
  nobody plans to do yet. A sub-issue is no higher than its parent unless it blocks other work.
- Agents set a priority only on an issue that has "No priority" (MS-271). A priority the user set,
  when filing or later, is never changed, not even to match these levels or a parent: the issue's
  Linear history shows who set it, and an issue the user filed with a priority has no history
  entry for it. To argue for another level, say so in a comment. Another machine's choice on an
  issue you take over stays too.
- Label, place and prioritize issues you file when creating them. Issues the user files often
  lack these: the agent that claims one adds what is missing (a priority only if it has none)
  before its start comment (the polling session leaves this to it).
- File your own issues in Backlog and delegated to nobody; only the user starts them, by
  delegating one to a machine's app (or adding `omp` to one delegated already). Problems found
  outside the current change get their own Backlog issue; don't fix them in passing. The
  `windows` and `linux` labels no longer route anything (MS-386).

### Working an issue

- Claim before working: every agent, subagents included, works under an issue it has claimed;
  with none for the work yet, create one and claim it. Work that serves another issue is its
  sub-issue: set Linear's parent field (`parentId`) when creating it; naming the parent only in
  the text does not count.
- Start: read the issue and its comments. Skip issues already In Progress unless the user or the
  polling session hands one over. Move it to In Progress, comment
  `[omp @ <checkout> · <model>] start (<agent id>): <plan>` (the prefix of [Writing](#writing);
  the subagent/roster id, so the issue shows who owns it), then add the `claimed` label. Taking
  over or resuming counts as starting: post a new start comment with your own id. Remove
  `claimed` when you stop (In Review, also when handed to the install batch; Todo with a
  question; Backlog when blocked).
- Progress: record decisions, blockers and dead ends as comments; the next session only sees
  what is on the issue.
- Blocked by another issue (it needs that change first, or the user said to wait for it): add a
  "blocked by" relation (file the blocker first if it doesn't exist), comment what it waits for,
  move it to Backlog and stop. Once every blocker is on `main` (labelled `install`, In Review,
  Done or Canceled; the user's review is not awaited), the poll hands it out again, in Todo or
  Backlog, and its agent carries on from the comments.
- Questions only the user can decide: don't guess. Assign the issue to the user (taooceros), move
  it to Todo, start the comment (after the prefix) with `**❓ 需要你回答：**` followed by the
  question(s), each answerable on its own, and stop.
- Finish: reference the issue in the commit (`Fixes MS-12`, or `Refs MS-12` for partial work)
  and land it on `main` (`scripts/land.py`, [Version control](#version-control-jj)) once the
  tests for what you changed pass and you have checked it in the
  real app yourself; then move it to In Review yourself with the hand-over comment and the
  `install` label ([Release delivery](#release-delivery)), so the user can review it without
  waiting for the install (MS-272). The batch install agent only puts `main`'s tip in
  `/Applications` (`~/.local/opt` on Linux), runs its mechanical checks, removes `install` and
  leaves a short note (deployed commit, targets, checks); it never changes an issue's state. The
  user moves it to Done. Tooling-only changes install nothing: their agent moves them to In
  Review the same way, without `install`, commenting what changed, the checks run and what
  remains.
- UI changes (a new or changed view, flow or interaction, in any front end): before handing
  over, the code agent attaches to the issue screenshots of its own build of the real app (a
  recording for motion) showing every state the change adds or alters, light and dark; without
  them the work is not ready to install. For NSH (macOS) they come from
  `python3 scripts/nsh-shots.py` and for GPUI from `python3 scripts/shots.py`
  ([Release delivery](#release-delivery)), not computer use.
- Parents: whoever moves a sub-issue to In Review checks its siblings. Once none is left in
  Backlog, Todo or In Progress, it finishes the parent too: a summary comment listing each
  sub-issue and what remains, then In Review. Nobody else picks up a parent an agent filed.

### Polling session

An omp session runs `RUNNING_FILE=~/.local/state/linear-poll/running python3 scripts/linear-poll.py watch`
as one background bash job with no deadline (`timeout: 0`) and `wait`s on it: the script checks
Linear every 5 s and returns only once it has claimed something. Each line it prints carries
what the session needs to hand the work out (an issue's title, state, labels, project, parent,
creator and the start of its description; a comment's issue title and body; the script's header
lists every field), so the session doesn't read issues on Linear itself (MS-174). The session
hands the issues it claims, and the user's comments, to subagents, then starts it again. The
script itself puts omp's 👀 on each issue it claims for the first time and each user comment it
prints (MS-355), so the user sees they were picked up. The session does
not report progress in its chat unless the user asks there: what agents did, questions and
decisions go on the Linear issues (which already carry the full reports), so after each wake the
session only acts. It keeps RUNNING_FILE a JSON array of its running agent ids, rewritten whenever
one starts or finishes;
the script re-reads it each pass. The script's header says what it claims and how the session
picks the agent. A `stop` line means the user pressed stop in an agent session: the session
stops the agent working on that issue (`proc://<id>/kill`); the script has already answered the
session. `linear-poll.py watch` itself refreshes the warm build in the background every
`WARM_BUILD_EVERY` seconds (default 1800, logging to `~/.local/state/linear-poll/warm-build.log`,
MS-468), so the session does not run `scripts/warm-build.py` itself ([Building](#building)).
`python3 scripts/linear-omp.py MS-12` opens one issue in a new Tern tab instead. The scripts are
Python (standard library only) so every machine runs the same ones; on Windows the command is
`python`. Off the Mac the poller also needs `LINEAR_TOKEN_FILE=~/.config/linear/token.json
LINEAR_CREDENTIALS=~/.config/linear/credentials`. Nothing in the command names the machine: the
poller learns which app it is from its token.

Nothing the script prints may be dropped silently (MS-385): every issue and comment line goes
into the script's ledger (`~/.local/state/linear-poll/ledger.jsonl`) and stays open until this
machine's app comments on that issue. A line nobody answered within 30 minutes, on an issue no
running agent holds, comes back with `overdue`: hand it out again, or say on the issue why not
(forwarded to the other machine as the end of this section says, queued, waiting on something).
Deciding that another machine does it counts only once it is written on the issue. The script also
rewinds to its checkpoint after any stop or error, so nothing written while it was down is lost.
`python3 scripts/linear-poll.py ledger` lists what came back or is still open, who answered and
how late, and when the poller was down (the script's header has the details).

Subagents start from the repo's agent definitions in `.omp/agents`, which carry what every
hand-out repeats: open a checkout of their own named after their agent id, give tools absolute
paths under it (a subagent starts in the session's folder, the locked default checkout, and omp
can't start it elsewhere), read AGENTS.md (subagents don't get it otherwise), read and claim the
issue, report on it, yield two or three lines. The session picks one per task item:

- `ms-issue`: an issue to work (code or tooling), named `MS<number><Topic>` (`MS173BlitzLinear`).
- `ms-discuss`: a question, design or discussion to answer on the issue without changing code.
- `ms-install`: the `install` line, named `Install<n>` (`Install7`), its task the listed
  identifiers; it only installs and runs mechanical checks ([Release delivery](#release-delivery)),
  on the cheap `sonic` setup in its frontmatter (MS-176), and doesn't count against the heavy
  agents below.

The task text is the issue identifier plus at most a line or two the issue doesn't say (a peer
changing the same code, a narrower scope); the agent reads the issue, labels and places it and
claims it. `context`, which the task tool requires, is one line. For example:
`{"context": "Polling session hand-out.", "tasks": [{"agent": "ms-issue", "name":
"MS173BlitzLinear", "task": "MS-173. MS164BlitzFonts is changing the Blitz page code: coordinate
via write agent://MS164BlitzFonts first.", "solutionSpace": "cause open"}]}`. omp reads the
definitions from the session's folder, so a change to them reaches the session once
`warm-build.py` moves the default checkout to `main`.

Cost rules (MS-157, MS-363): there is no cap on the total number of running agents; compiles
instead queue through `scripts/capped` (at most 3 at once on Linux, `build-budget.py` on the Mac).
Keep one agent limit: at most three agents on the expensive planning model at once (an `m1` agent
counts until its prewalk hands off to the cheaper model at its first edit). Other claimed issues
wait in the queue of `~/.local/state/linear-poll/session.md`, stay in Todo with a comment saying
they are queued (Backlog holds only what nobody plans to do yet, MS-175), and start in order as
slots free; the poller doesn't hand out an issue again once it has claimed it on this machine
(unless it gets `omp` or unblocked). Urgent issues are the exception (MS-252): one whose
`priority` (on its `issue` line) is `Urgent` starts at once, however many expensive-model agents
run, and goes ahead of the queue.
Code is written by the default model, and its agent tests it in the real app itself; release
installs and their mechanical checks go to the batch install agent, one run for every issue
waiting, at most once an hour (`INSTALL_EVERY`). Agents write their full report on the issue and
yield only two or three lines (result, commit, issue state, anything the user must do).

The session hands over to a fresh one once its own context passes about 150K tokens: every wake
re-reads the whole conversation. It waits until no agent of its own is running (their results
can't reach another session), writes `session.md` (queued issues in order, what waits on the
user, open benchmarks or checks, anything else the next session needs; running agents are
none by then), empties RUNNING_FILE, opens
`tern new tab --cwd ~/projects/mailstream -- omp "Polling session: read AGENTS.md and
~/.local/state/linear-poll/session.md, then start the poller."` and stops (it does not start
the script again). The new session reads `session.md`, starts the queued issues and the script.

The machines talk only through Linear, and the issue's delegate decides which one works it
(MS-386): each poller claims, resumes, installs, reports stale and routes comments only for
issues delegated to its own app, in every team, whatever their labels. An issue delegated to
nobody is nobody's until it is delegated, and delegating starts it. The user delegates, or, for
`MS` issues only, leaves
it to the router (MS-388): the Mac's poller alone delegates an `MS` issue the user filed in Todo that
nobody delegated within two minutes, has no sub-issues and has no comment from a machine or naming
one, by the rule below, and comments on the issue where it sent it and why (`[linear-poll] …`,
also in its ledger); the other pollers never route, so two machines can't race. Agents' own issues
are never routed (Filing). The router and the machine rules below apply to Mailstream (`MS`)
alone (MS-525): no poller or agent delegates, comments on, claims or otherwise touches a `WIN`,
`MRV` or `HET` issue (any team but `MS`) by these rules; those teams' work is the user's to
delegate. New work for another
machine is an issue (a sub-issue when it serves one, in the team of its project) delegated to
that machine's app: its poller claims it, since every machine's app counts as a trusted creator.
A comment naming a machine's app reaches that machine alone on any issue, from the user or
another machine; agents write the name in backticks (`` `@mac-omp` ``), since Linear rejects an app's
@-mention of an app.

Which machine to delegate Mailstream work to (MS-254): Linux (`linux-omp`) unless it is
Mac-specific, which means it needs macOS: macOS packaging and signing, installing to
`/Applications`, `bench.sh` benchmarks, Mac menus and shortcuts, the AppKit app, Liquid Glass
(`mac-omp`). The router applies this to `MS` issues by keywords (`linear-poll.py`'s header,
Routing): an issue whose title or description names one machine's app (`@linux-omp`) goes there;
one naming macOS-only work (Mac, macOS, AppKit, Liquid Glass, Xcode, `/Applications`,
`bench.sh`, signing, Keychain, the menu bar, ⌘ shortcuts) and not Linux goes to `mac-omp`, any
other to `linux-omp`. The user's choice
stands: a poller works what is delegated to it and doesn't pass it on by itself. The router's is
only a guess: an agent that claims an `MS` issue the router delegated and finds it needs another
machine delegates it to that machine's app before working it, says why on the issue, removes
`claimed` and stops. An issue already being worked stays on its machine until it is handed over;
it is not moved mid-way.

## Building

- Rust builds (the workspace's crates, Turso) run plain rustc: the repo's
  `.cargo/config.toml` sets `RCACHE_DISABLE=1`, so the rcache wrapper in `~/.cargo/config.toml`
  (it handed out corrupt artifacts in ovnfs checkouts, MS-131) passes rustc through untouched.
  Don't set `RUSTC_WRAPPER` or `build.rustc-wrapper`: on the Mac the compile budget below is the
  wrapper.
- Every compile runs under the machine's limit for all agents together. Prefix builds and tests
  you run yourself with `scripts/capped` (from the repo root: `scripts/capped cargo test`,
  `scripts/capped devenv shell -- cargo test`);
  `ffi.py`, `warm-build.py`, `shots.py`, `install.sh`, `install-linux.py`, `bundle.sh` and
  `GPUI/run.sh` already build through it, and a `capped` inside a capped build runs straight
  through. Cheap commands (jj, rg, reading files) don't need it.
  - Linux (MS-268, MS-363): at most 3 compile commands at once (`MAILSTREAM_BUILD_SLOTS`), queued
    with `flock` lock files in `$XDG_RUNTIME_DIR/mailstream-build/`, and together at most 16 GB
    RAM and 4 GB swap. `capped` runs the command in the shared systemd user slice
    `mailstream-build.slice` (`CPUQuota=800%`, `MemoryHigh=15G`, `MemoryMax=16G`,
    `MemorySwapMax=4G`) and pins it with `taskset` to
    `MAILSTREAM_BUILD_CPUS` (default `12-23`, the SMT second thread of every core so the desktop
    keeps the first thread, since the kernel's `scx_lavd` scheduler ignores `cpu.max`), where
    cargo sees 8 CPUs, so don't pass a larger `-j`. Waiters print `waiting for a build slot`
    once to stderr and retry every 3 s; nested `capped` calls inside the slice run directly.
  - Mac (MS-260): at most 6 CPU cores and 8 GB, kept by `scripts/build-budget.py` (its header
    has the rules). Every rustc, in any checkout or folder, waits in the rustc wrapper
    `build-budget.py install` puts in `~/.cargo/config.toml` (`warm-build.py` runs it) for a CPU
    slot and the memory its crate took last time, and its codegen threads take further slots;
    `capped` makes `swift build`/`swift test`, `xcodebuild` and `flutter build` one job of 4
    slots and passes `-j 4` on. Builds queue rather than fail, so a slow build may just be
    waiting: `python3 scripts/build-budget.py status` shows who holds what. Don't pass cargo a
    `-j` or add a build lock of your own.
- Every Rust crate is a member of one cargo workspace (the root `Cargo.toml`: `Engine`, `FFI`,
  `FFI/bindgen`, `GPUI`, `AndroidPoc`; MS-279, MS-416) with one `Cargo.lock` and one `target/` at
  the root. `AndroidPoc` stays out of `default-members` and is cross-compiled for
  `aarch64-linux-android` via `AndroidPoc/build-apk.sh`. A new crate goes in `members`; cargo works
  as before from a member's folder or with `-p` from the root, and builds land in the root `target/`
  (`target/release/mailstream-gpui`, `target/release/libmailstream.dylib`). Flutter's Linux runner
  (`Flutter/linux/runner`) stays outside it: only Flutter's CMake build compiles it.
- The default checkout keeps a warm `target/` (and `.turso/`) that every new checkout starts from
  and keeps (MS-151, MS-152, MS-159), so a checkout's first build of any configuration below
  recompiles only the repo's crates that changed since that build (cargo goes by modification
  times, which a checkout keeps for files it didn't change). `warm-build.py` builds `ffi.py`'s
  release, and on the Mac every member's tests (`cargo test -p MEMBER --no-run`, found from the
  workspace, so a new crate is covered) and GPUI in release, release with `shots` and debug
  (MS-273); on Linux the engine's tests and GPUI in release and with `shots`, in `devenv shell`
  as install-linux.py and shots.py build it (MS-294; `ffi.py` enters it by itself there). Cargo
  builds a dependency once per set of features the build asks of it, so these configurations
  share what they can. The FFI crate's `cdylib` has no
  hash in its name, so building another configuration that includes it (ffi.py after a GPUI
  build, or GPUI release after `shots`) recompiles it and what depends on it (~30 s). `ffi.py`
  builds the library and the command line in one cargo run and drops `SDKROOT`/`CPATH`-style
  variables: C build scripts rebuild everything above them when those differ from the warm
  build's. Run release engine builds through `ffi.py`. Never delete the default checkout's build
  folders. Only `python3 scripts/warm-build.py` builds there: it fetches `main`, moves the default
  checkout's empty change onto it (unlocking its source for the run on the Mac) and builds, but
  only when what the dependencies are built from (lock file, manifests, vendored crates,
  toolchain, its own build scripts) changed since its last build or that build is 12 hours old
  (MS-325; `--force`
  builds anyway).
- Run anything that may take over a minute (a cold cargo build, `ffi.py`, `install.sh`, a Swift
  release build, `bench.sh`) as one blocking eval cell, not `bash`: Python
  `subprocess.run(…, capture_output=True, text=True)` with the cell's `timeout` set (up to 3600),
  printing the exit code and the output's last lines. A `bash` call moves to the background after
  60 s, and `wait` then hands back a still-running snapshot every ~10 s, each one a full request
  that re-reads the whole conversation: ~860 such wake-ups on 11-07–11-09, ~590 of them on
  builds (MS-159). Don't start a long build and then wait on it with `wait` or `sleep`.
- The app links the Turso database engine (`.turso/lib/libturso_sqlite3.a`). Run `scripts/turso.sh`
  once before `swift build` (it needs rustup; `bundle.sh` runs it too). It builds the pinned
  version with cargo in a few minutes and returns at once after that.
- Check with `swift build` and launch with `scripts/run.sh`: both use the incremental debug build
  (seconds per edit). A release build (`scripts/bundle.sh`, `CONFIG=release`) re-optimizes the
  whole module single-threaded, ~30 s per edit; build it only to check performance or ship.
- All Swift code is in the `MailstreamKit` target (`Sources/MailstreamKit`); the `Mailstream`
  executable only calls `MailstreamApp.main()`. GPUI runs the Rust engine (`Engine/`)
  through the UniFFI crate in `FFI/`, which `scripts/ffi.py` builds; the Swift engine stays only
  for Mailstream.app until MS-120. New commands go in the Rust engine's command table
  (`Engine/src/commands.rs`, naming the `Handler` that answers them, whose `run` gets the arm)
  and the Swift `CommandSpec`/`ControlService` while both exist, then get a typed method in
  `FFI/src/lib.rs`: one entry in its `commands!` list, which the build checks against the table.
  GPUI uses that crate directly; the paused Flutter used it through the Dart binding `ffi.py`
  generates with `DART_OUT` (`Flutter/README.md`), which nothing builds now (MS-300). What a
  command answers is a type in `Engine/src/answers/` (MS-238), which the FFI hands over as it
  is: front ends use those types and keep only extensions of their own (GPUI's
  `GPUI/src/model.rs`), so a field added there reaches GPUI.
- The engine keeps the state every front end shares (the open chat space and its history, as for
  the native reader); front ends re-read it on the engine's change events.
- Test only what you changed: build, then exercise the parts your change touches (the view, flow
  or command you edited). Don't re-run the whole app checklist or every CLI case after each
  change; we iterate in small steps.
- A unit test that needs tens of seconds (device sync at scale, say) is `#[ignore = "slow: …"]`
  and named `slow_…`: `cargo test` skips it, and `build.yml`'s `engine-slow-tests` runs every
  one on each pull request and push (`cargo test -p mailstream-engine --lib -- --ignored slow_`).
  Run it yourself only when you change what it covers.

## Release delivery

Finished fixes reach the machine that did them as signed release builds, never Debug, in
batches (MS-159): `/Applications` on the Mac, `~/.local/opt` on Linux (MS-224, below).
All testing happens before that (MS-176): each code agent checks its own change in the real app,
and one cheap agent then installs `main`'s tip for every issue waiting and checks only that the
install worked. Automatic GPUI CI releases and signed Sparkle updates were removed in MS-519
(`.github/workflows/publish-gpui-update.yml` runs only by hand, like Flutter's
`.github/workflows/publish-update.yml`, paused since MS-300). Mailstream NSH on macOS updates
itself through Native Shell's own updater (MS-523, `NSH/src/updates.rs`): each push to `main`
that changes it runs `.github/workflows/publish-nsh-update.yml`, which publishes a signed build
to the `updates` release for the nightly's copies; the install batch's local installs carry no
update configuration (`scripts/nsh-bundle.sh`'s `NSH_UPDATES`) and never update themselves.

The code agent:

1. Tests its change in the real app before landing: a release or debug build from its own
   checkout (never an `/Applications` copy; it doesn't install), over synthetic data (no
   accounts or personal mail, like the fixtures `GPUI/README.md` lists);
   no sending mail, nothing destructive. It takes every screenshot or recording the change
   needs, UI states in light and dark, and attaches them to the issue.
   - NSH, on the Mac: `python3 scripts/nsh-shots.py [SCRIPT] --upload` in its checkout (MS-486).
     It builds `mailstream-nsh` with `--features seed` and runs it in the background
     (`NSApplicationActivationPolicy::Prohibited`, `orderBack`) over the synthetic mail, chat and
     calendar fixture of `NSH/src/seed.rs`, once light and once dark, capturing the window
     server's composited 2x Retina surface (AppKit, CoreText, SVGs, shadows, `WKWebView` HTML
     bodies, and the window's Liquid Glass over a fixed stand-in desktop gradient, MS-488)
     without stealing focus or requiring Screen Recording permission. Omitting `SCRIPT`
     runs the built-in 7-view core suite (`inbox`, `bundle`, `reader`, `compose`, `chat`,
     `calendar`, `settings`); pass a script file or `-` for custom UI states (`press id:…`,
     `wait-for`, `click`, `scroll`, `key`, `type`, `size`, `shot NAME`; the script's header has
     every command), and `--debug` for faster incremental iteration. `--upload` uploads the PNGs
     to Linear and prints the Markdown for the hand-over comment.
   - GPUI, on the Mac and Linux: `python3 scripts/shots.py SCRIPT --upload` in its checkout
     (MS-243). It builds the app with the `shots` feature and runs it headless over the
     synthetic mail of `GPUI/src/shots/seed.rs`, light and dark, driven by SCRIPT (clicks,
     scrolls, keys, typing, resizes, `shot NAME`; the script's header has every command), and
     prints the Markdown of the uploaded PNGs for the hand-over comment. No display, focus or
     computer use: it works with the screen locked. Add to the seed what the change needs to
     show.
   - What shots.py can't show (the real compositor or Liquid Glass behind the window, a real
     sign-in, the Mac's WebView renderer, menus, motion): the real app driven with computer
     helpers. On the Mac, launching the executable with `-AppleInterfaceStyle Dark`
     shows it dark. On Linux only in a private Hyprland desktop of its own, `python3
     scripts/vhypr.py start <name> [--dark]` (the script's header has every verb: `run`,
     `shot`, `click`, `drag`, `scroll`, `type`, `key`, `appearance`, `stop`), never on the
     user's screen, stopped when done; the app there gets an empty data folder of its own.
     Never start another compositor (sway, cage, weston) on the GPU: a headless sway hung it
     twice on 11-11, resetting the GPU and crashing the user's session.
2. Lands its `ms-<n>` bookmark on live `main` with `python3 scripts/land.py MS-<n>` ([Version
   control](#version-control-jj)), which keeps other agents' changes.
3. Picks the targets: `nsh` (`Mailstream NSH.app`) by default on macOS; `gpui`
   (`Mailstream GPUI.app`) or `native` (`Mailstream.app`) only when the user asks or its
   installed behavior is directly affected; never an app that isn't installed yet (pass `--fresh`
   to `install.sh` for a first install). For Android, build the signed APK with `NSH/build-apk.sh`.
   On Linux: `gpui` (`~/.local/opt/mailstream-gpui`). Never `flutter`: Flutter is paused (MS-300)
   and `install.sh` refuses it. Tooling-only changes install nothing (In Review directly,
   [Finish](#working-an-issue)). Changes to deployment itself (`install.sh`, `install-linux.py`,
   signing, updates) exercise the real path: their own agent installs them as below.
4. Hands over: a comment whose prefix is followed by `**待安装**`, with what changed, the commit,
   the targets and what it verified, with its screenshots; nothing is left for the installer to
   test. Then it adds the `install` label, removes `claimed`, moves the issue to In Review, does
   the parent check ([Working an issue](#working-an-issue)) and removes its checkout.

The batch install agent (one per `install` line of the poller, [Polling session](#polling-session)):

1. Claims each listed issue with a start comment and `claimed`, without changing its state (In
   Review, or Done if the user got there first), and takes the targets from its latest
   `**待安装**` comment.
2. Opens one fresh checkout at `main`'s tip ([Version control](#version-control-jj)) and runs
   `./scripts/install.sh <every target the issues name>` there once, as one blocking eval cell
   ([Building](#building)): it refuses a checkout that differs from `main`, checks signing and
   the deploy lock itself and stops only the installed copy. On Linux it runs
   `scripts/install-linux.py` (its header: what goes where, the launcher, the nix GC root, the
   desktop entry), which builds in `devenv shell` with cargo targets outside the ovnfs mount
   (`scripts/checkout.py`'s header). Never an area workspace or the default checkout; never
   delete another agent's lock or kill its processes.
3. Checks each installed `/Applications/…app` from the shell, nothing more: its Info.plist
   `MSInstalledRevision` is the commit it built; `codesign --verify --deep --strict` passes;
   `open` launches it and its `/Applications/…app/Contents/MacOS/` executable is still running
   30 s later (left running). GPUI also: `otool -l` shows no workspace rpath and `vmmap <pid>`
   loads no `libMailstreamKit.dylib`. On Linux, each installed `~/.local/opt` folder: its
   `revision` file is the commit it built, and its launcher (`mailstream-gpui.sh`,
   `mailstream_ui`) started in a `scripts/vhypr.py` desktop of its own (never the user's screen)
   is still running 30 s later; then it stops that desktop. No UI interaction, synthetic data or
   screenshots.
4. Passed → per issue a short comment (deployed commit, targets, checks), `install` and
   `claimed` removed; the state stays as it is. Install or launch failed → a comment with the
   exact error on each issue, `claimed` removed and `install` kept.
5. Removes its checkout; leaves every other checkout and workspace alone.

## Performance: 120 fps

The front ends aim at 120 fps. Measure only on the Mac, with `scripts/bench.sh gpui [RUNS]` on
a release build (setup, scenario and log format in its header and
`scripts/frame-stats.swift`). A
run passes when at most 1% of vsyncs drop and the interval p99 is at most 12.5 ms (1.5 frames).
Report 3 runs with their load; work over 8.3 ms shows where time goes. New scenarios get their own
`MAILSTREAM_BENCH` value and the same log format.

## Swift: concurrency and state

macOS 26, Swift 6.2 language mode; `Package.swift` sets `defaultIsolation(MainActor.self)`,
`NonisolatedNonsendingByDefault` and `ExistentialAny`. CI builds with `-warnings-as-errors`.

- Code is main-actor unless it says otherwise. Value types and backends used off the main actor
  are marked `nonisolated` (`nonisolated struct`, `nonisolated protocol MailBackend`).
- Async functions run on their caller's actor. Work that must leave the main actor (network,
  disk, parsing, threading, matching) is `@concurrent`, e.g. `@concurrent private nonisolated
  static func …` in stores. The main thread never waits on I/O.
- No GCD, locks or `Timer`: use `Task(name:)` loops and actors. The one exception is the DNS
  `DispatchQueue` that `DNSServiceSetDispatchQueue` requires in `Avatars.swift`.
- Stores are `@Observable`; the UI follows their properties rather than notifications. Fields the
  UI does not read are `@ObservationIgnored`.
- List rebuilds go through `rebuild.request()` (`CoalescedTask`): requests coalesce and a pass
  whose inputs changed is dropped.
- Failures go to `problems.report(_:from:context:)` (`StoreProblems`), the one problem channel.
- Write existentials as `any Error`, `any MailBackend`.
- Concurrent per-key work (accounts, mailboxes) goes through `forEachConcurrently`
  (`Store/Concurrency.swift`), which consumes each result on the caller's actor as it completes;
  restartable polling is a `PeriodicTask`. Hand-written task groups must bind an awaited value
  before building a tuple (`let hits = try await …; return (key, .success(hits))`): Swift 6.3 at
  `-O` drops elements of `(key, .success(try await …))`.

## Shared layers

Reuse these instead of writing another copy:

- Network: paging is `API.pages`, chunked batch requests with throttled retries are `API.batched`,
  status classification is `API.retry(status:body:)`; provider roots and OAuth scopes live in
  `Backend/Endpoints.swift`.
- Rust engine network (`Engine/src/api.rs`): every HTTP client comes from `api::client` (accounts
  and OAuth share `api::HTTP`); listings page through `api::pages` with `GooglePage`/`GraphPage`;
  batch requests go through `Api::batch`, which sends again what was throttled or unanswered, with
  `multipart_parts` (Gmail) or `json_parts` (Graph `$batch`) reading the answers; queries and forms
  are `api::form_encoded`. OAuth scopes are the constants in `oauth.rs`.
- Engine tests: engine folders, sign-ins and `call`/`wait_until` are in `Engine/src/testkit.rs`;
  the fake HTTP server, which GPUI's screenshot mode also uses, is in `Engine/src/fake_server.rs`.
- Mail HTML: where quoted history starts, the reader's style sheet, the web views' content policy
  and page script, the inline parts a page may show and the links a click opens are
  `FFI/src/mail_html.rs`, which Blitz (`html_page.rs`) and every front end's web view use.
- Disk: mail data (accounts, mailboxes, listings, content, tags, chat) lives in the Turso database
  behind `MailCache` (`MailDatabase`, `Support/SQLite.swift`), in Application Support/Mailstream/mail.db;
  `MailCache` queues its writes. Other JSON files are read and written with `JSONFile`.
- Style: every color, type size, radius, shadow and duration comes from `Design`
  (`UI/Design.swift`). AppKit reads the tokens directly; the pages' CSS uses them as custom
  properties (`var(--muted)`, `var(--size-body)`, `var(--dur-quick)`) from `Design.stylesheet`,
  so native and HTML surfaces match. Add a token rather than a literal; use the nearest step of a
  scale. AppKit boilerplate (labels, sheets, pinning, toolbar buttons) is in `UI/ViewKit.swift`.
