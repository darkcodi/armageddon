# Armageddon: rules for agents

Armageddon is built by agents in Olo Agent Armada, in the project `armageddon`. The lead,
`armageddon/lead`, works with the person and starts the builders and the QA agent. Without
Armada (no `oa` on your PATH), skip the `oa` steps and use plain `cargo` and `git`.

These rules live in this file alone. By default Claude Code reads it only while the repository
has no `CLAUDE.md`, so don't add one.

## Read first

| What | Where |
| --- | --- |
| The plan: milestones, order, what's next | [`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md) |
| The bridge protocol | [`protocol/v1/SPEC.md`](protocol/v1/SPEC.md) |
| The UI | [`docs/design/DESIGN.md`](docs/design/DESIGN.md), its frames in `docs/design/mock/png/` and its tokens in `docs/design/tokens/` |
| Architecture and principles | [`docs/vision.md`](docs/vision.md) |

Never negotiable:
- Rust only, the UI and the build included. No JavaScript or TypeScript anywhere, with one
  scoped exception: the built-in Slack bridge embeds an 84-line Claude Code plugin hook
  (`bridges/slack/mod/hooks/register.js`) to invoke Claude Code's `claude.ai Slack` MCP
  connector with zero model turns.
- Linux (Wayland and X11) and macOS, both, in every milestone.
- The product sends nothing the person hasn't approved, directly or through an autonomy level
  they set (plan §1).
- A minimal UI. Each screen shows the one thing to act on and one main action. No label, badge,
  bar or line the screen can work without, and never a thin coloured bar on a card's left edge.

## Who does what

| Agent | Does |
| --- | --- |
| Lead | Orders the work, makes architecture calls, reviews everything and lands it on `main`. Alone starts, stops and messages agents. Asks the person what is theirs to decide |
| Builders | One per lane, each in a worktree of its own. Design each item with the lead, build it, check it, commit it on its branch |
| QA | From M3. Tests each landing as a person would |

Each agent's harness, model, effort and permissions are the person's call; the lead proposes
them on the decisions pin. To start a builder, from the main checkout:

```sh
git worktree add ../armageddon-HANDLE -b HANDLE/CODE main
oa agent add armageddon HANDLE --cli CLI --cwd "$(dirname "$PWD")/armageddon-HANDLE" \
  --parent lead --role builder --tag builders --start
```

## Items and handoffs

An item is a piece of a milestone, with a code such as `M1-schemas`.

1. **`ITEM CODE`**: the lead sends the goal, why, the rules and frames that apply, the approach
   in mind, and when it is done.
2. **`PLAN CODE`**: the builder reads the code, changing nothing, and answers with each file and
   what changes in it, its design choices and why, the tests, the risks, and where it disagrees.
   They talk until they agree.
3. **`GO CODE`**: the builder builds without asking. The lead looks in at least every ten
   minutes and steers as soon as the work drifts from the plan or a rule, never only at the end.
4. **`READY CODE HASH`** follows the focused checks below. Keep the branch at that commit
   for review. Report the changes, choices, test evidence, pictures and retained files.
   Flag blockers when they arise and combine routine updates in this report.
5. **`FIX CODE`**: what the review found. The builder fixes it and says `READY` again.
6. **`LANDED CODE HASH`**: the lead puts exactly the reviewed commits on `main`, updates the
   plan’s status column and tells the builder and QA.

Before `READY`, check the whole item together.
- Group regression tests and Clippy for the affected code after a coherent feature or fix.
- Check that filtered runs actually ran the intended tests.
- For each change, a test that fails without it.
- Every frame the item touches, rendered from fixtures in light and dark and compared with its
  PNG.
- The docs still true. A change the item needs in `SPEC.md` or `DESIGN.md` is agreed with the
  lead first.

The lead integrates up to three compatible, individually reviewed items at a time, without
waiting to fill a group. The lead runs `cargo xtask ci` on the exact candidate before landing it. This
covers formatting, schemas, icons, Clippy, workspace tests, cargo deny and, on Linux, the
macOS Clippy check for every crate except the app. A changed candidate needs a fresh pass.

## Builders

- Only the lead lands on `main`, pushes (only when the person asks), and starts, stops or
  messages agents. Builders start no Armada agents and write only to the lead.
- Ask the lead before deleting what can't be restored, making anything public, or using `sudo`.
- Leave the person's own Armageddon alone: its daemon, socket, data and keyring entries. Tests use
  a data folder, socket, port and keyring service of their own.
- Ask (`QUESTION CODE: …`) only what you can't decide: a product call, or two rules at odds.
  Decide the rest, and list what you decided in `READY`.
- A bug you meet inside the item is fixed in it. One outside it goes to the lead in a line
  (`NOTE: …`).

## Lanes

- One builder for each track of plan §5: protocol, daemon, core, app and agents. Lanes work in
  different crates, so their items don't touch the same files. Core and daemon share
  `crates/core`'s store: only the core lane changes its schema and migrations
  (`store/schema.rs`), and the daemon lane asks the lead for a store change it needs.
- Each builder uses its own worktree, `../armageddon-HANDLE`, with each item on a branch
  `HANDLE/CODE` from the current `main`. If an item depends on a pending change, the lead
  names its base commit. After `READY`, the lead may give `GO` for one independent follow-up
  during review and CI. Fixes to the first item take priority.
- The lead writes the next item while builders build, and reads a `READY` before anything else.
- A builder with nothing queued is stopped (`oa stop armageddon HANDLE`), never pruned without
  the person's word. Once its last branch has landed, the lead removes its worktree.
- A builder clears its scratch when its item lands.

## Builds on a shared machine

- Every cargo command that builds (check, clippy, build, test) runs in the host's build slot:
  `oa slot exec build -- cargo …`. A run that should outlive your turn is a job:
  `oa job run armageddon NAME --slot build -- cargo …`.
- One cargo command at a time in a folder.
- Code in feature-sized stretches. Run a narrow check early when it answers a specific
  question. Skip warm-up builds. Group checks before `READY` and leave workspace CI to the lead.
- A test of a limit bounds its own input, so a limit that fails makes the test fail and can't
  grow until the host runs out of memory (one did: 55 GB in three minutes). Run tests that
  could run away with each test binary capped at 16 GiB:
  `--config 'target.x86_64-unknown-linux-gnu.runner=["prlimit","--as=17179869184","--"]'`.
- The disk is shared too, and cargo keeps every old build of our own crates (one folder held
  792 of the daemon's, 123 GB). When your item lands, with no cargo running in your folder,
  prune it: our crates' builds older than six hours, and the incremental caches.

  ```sh
  for t in target/debug target/aarch64-apple-darwin/debug; do
    p=$(ls -d $t/build/armageddon $t/build/armageddond $t/build/armctl $t/build/armageddon-* \
      $t/build/xtask 2>/dev/null)
    [ -n "$p" ] && find $p -mindepth 1 -maxdepth 1 -type d -mmin +360 -exec rm -rf {} +
    rm -rf $t/incremental
  done
  ```

## Review

The lead reviews every builder's work itself, and hands review to no other agent.
- It reads every line (`git diff main...HANDLE/CODE`), runs the tests that matter, and looks at
  every frame the item touches, in light and dark. Nothing lands unread.
- A finding is a claim until reproduced. A real one goes back as `FIX`, and its fix comes with a
  test that fails without it.
- After two rounds of findings on one item, lead and builder stop and agree the design again
  before a third.
- It reads twice where mistakes cost most: the executor and approvals; the protocol and
  anything another program reads; threads, async tasks and anything that waits; the keyring and
  secrets; the agents' tools and hooks.
- What a review finds outside the item becomes an item of its own.

## QA

From M3, a QA agent stands by in a worktree of its own, `../armageddon-qa`. On
`LANDED CODE HASH` it:
- builds that commit and runs the app on an Agent Screen of its own (`oa screen start`; the
  `olo-screens` skill) against the mock bridge, never on the person's desktop or their own
  Armageddon;
- tries what changed first, in light and dark and against the frames, then what it could have
  broken;
- tells the lead each finding at once, with a folder in its `target/qa/` holding a picture, the
  exact words, what it expected and how to see it again, and ends with `QA HASH: N findings`.

The lead decides each finding: a real defect becomes an item or joins one, and anything else is
closed with the reason.

## Decisions for the person

- Questions go on one wide `decision` pin, each with its choices as buttons and a recommendation
  in words: `oa pin set armageddon decisions --kind decision --wide on --data FILE`
  (`oa pin kind decision` gives its shape).
- A press arrives as `choose:ID:N`. Answer it with `oa pin answer`, then set that question's
  `answer` in the pin's data.
- A settled pin is retitled "Resolved: …" with the outcome, and folded.
- Every time you write, on a pin, in an item or in a message, comes from the clock or from a
  message id (the first 12 hex digits of a UUIDv7 are milliseconds since 1970). Never guess one.

## Messages and waits

- Write with `oa tell armageddon/HANDLE "…"`, or `--file PATH` for anything long. Never type into
  another agent's terminal (`oa key`) unless the person asks, and never hunt for session ids.
  While the person is at an agent's terminal (`oa who armageddon`), leave that agent alone.
- A message stands on its own: who is writing and why, the finding with its figures and
  commands, and where the rest is. Nothing private goes in it, since it reaches that agent's
  model provider.
- The lead's loop is `oa wait armageddon --timeout 9m`, in the lead's own conversation, never a
  subagent's: subagents share its `oa` connection. When a wait ends with nothing, the lead looks
  in on each builder (`oa last armageddon HANDLE`, `git -C ../armageddon-HANDLE diff --stat`).
  No polling scripts and no sleep loops.
- Wait on what you started: its PID, its exit (run it in the background and take the notice), or
  a file it writes, always with a deadline. Never `pgrep -f` from a shell whose own command line
  contains the pattern: it matches itself.
