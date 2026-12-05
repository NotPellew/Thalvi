# AGENTS.md

Thalvi is a desktop voice accessory: it hears you at your computer and delivers
the words to the window you are using, and remembers nothing beyond its
settings. The goals are solid engineering, good UX, and a lean codebase. Decisions in force live in
[decisions/](decisions/), one file per area; read the areas your change touches before
writing code.

Here, *the user* is the person using Thalvi, and *the developer* is the person
directing you.

## Non-negotiables

- Thalvi asks the user to confirm right before any action that reaches other
  people or can't be undone, such as sending a message.
- Never rewrite `main`'s history.
- Every commit message and PR title follows Conventional Commits:
  `type(scope): summary`, the summary not starting with a capital letter.
  Types: `feat fix docs refactor test chore ci build perf`. Scopes: `desktop ci
  deps docs`. The commit-msg hook checks this, and CI runs it on
  every commit and the PR title. Run `git config core.hooksPath .githooks` once
  per clone.
- Never commit secrets, model weights, datasets, audio or camera captures,
  logs, plans or scratch notes, or PR screenshots (`.github/scripts/test-hygiene`
  rejects common artifact extensions outside its allowlist).
  A committed secret is rotated; deleting the file does not fix it.
- Tests and CI never call a paid service
  (`.github/scripts/test-hygiene` rejects known paid-model API URLs in tests and
  workflows).
- If a rule here fights the task, say so and get the developer's sign-off
  before breaking it.

## Good UX

- Latency our code adds is a bug. Keep the path from input to response short,
  use results as they stream in instead of waiting for whole responses, and
  move work that can wait off that path. Tricks that make waiting on a model
  feel shorter (starting early, a quick acknowledgement) are welcome when the
  recordings show they help, but numbers stay honest: report a model's real
  latency and the latency the user perceives separately, never one as the
  other.
- The user can always tell what Thalvi is doing, and can interrupt or cancel
  it at any moment.
- When something fails, the user is told what happened in plain words and the
  session recovers. No silent failures, no stuck states.
- Finish one flow end to end before starting the next. Fewer polished
  features beat many rough ones.

## Solid engineering

- Types carry the rules: make illegal states unrepresentable. No `any` in
  TypeScript; no `unwrap`/`expect` outside tests in Rust.
- Validate external input once, where it enters (network, devices, model
  output, config), and trust the typed value inside.
- Every call to a model, endpoint or tool records its latency and outcome in
  the opt-in metrics, so changes can be judged on real use.
- Fix root causes: trace a bug to where it starts. A guard is a fix only when
  the state it handles is legitimate.
- Tests: full coverage, no bloat. Every behavior is tested, with as few tests
  as that takes: one test per behavior, not per function, and table-driven
  cases instead of near-copies. Test what a caller can observe, not
  internals, and only failures that can really happen, not invented or
  far-fetched ones. A fix or feature first extends the existing test of that
  behavior with a row or an assertion that fails without it, and adds a test
  only when none covers it. Never sleep
  for a fixed time: drive time with a paused or fake clock, or wait for an
  observable event under a bounded timeout (`.github/scripts/test-hygiene`
  checks Rust and TypeScript tests).
- Rust lint exceptions use a narrow `#[expect(..., reason = "...")]` for a
  specific invariant or platform requirement, never to make a gate pass. Do not
  add `#[allow(...)]` shims; review an exception when its surrounding code changes.
- Comments: default to none. Write one only for what the code can't say: a
  constraint, a platform quirk, an invariant (`// SAFETY:` on every `unsafe`
  block). Keep it to one line where possible. Never restate the code or
  narrate history; the commit carries that. Rust `///` states an item's
  contract, and every module starts with a `//!` line saying what it owns,
  so `grep -rm1 '^//!'` maps the code.
- Desktop OS code lives in `#[cfg(target_os)]` modules behind the desktop host
  interface; shared logic has no `cfg` (`.github/scripts/rust-layout` checks
  it). Every host implements every method; what a desktop can't do returns a
  typed reason the user sees, never a no-op.
- Rust layout — flat `crates/` with the directory name as the crate name, lints
  and dependency versions set at the workspace root, `lib.rs` only declaring
  and re-exporting modules, no `mod.rs` — is enforced by
  `.github/scripts/rust-layout` and the workspace lints.
- Prefer a lint or a CI check over a new rule in this file.
- Before calling work done, run the gates and use the change end to end the
  way the user would. Report what you ran and what you could not verify.
  The `verify-thalvi` skill (`.agents/skills/verify-thalvi/`) runs the real
  desktop app for this, in a sandboxed nested Hyprland or GNOME or a Windows
  test account. A desktop PR names each
  desktop it was used on; CI and fixtures are not use.

## Keep it lean (YAGNI)

Build what is needed now, for the cases we have. Code that isn't written
can't break and doesn't slow down the next change.

- Keep changes to what the developer asked. Mention unrelated refactors,
  cleanups, or features you notice instead of doing them.
- No speculative generality: no trait or interface with one implementation, no
  option nobody sets, no plugin point, no layer "for later". Add the
  abstraction when the second implementation arrives. A test fake counts,
  which is why model APIs sit behind an interface.
- Don't extract a single-use helper unless it names a real concept.
- No compatibility shims or dead paths: when something changes, update its
  callers and delete the old code in the same change.
- Prefer the standard library and existing dependencies. A new dependency
  needs a reason in the PR.
- Before adding complexity for an unlikely case (a race, an attack, scale we
  don't have), state the failure, how likely it is, and the cost, and ask.

## Gates

CI runs these as required checks on `main`. `.github/scripts/gates <component>`
runs a component's checks exactly as CI does and stops at the first failure;
`all` runs every gate this OS can run and says which it skipped; `changed
[BASE [HEAD]]` runs the gates for the units `.github/scripts/changed BASE HEAD`
prints (`GATES_DRY_RUN=1` prints the plan instead of running). The script
names its components and, above each gate, the toolchains and system packages
that gate needs and does not install. CI jobs call the script after their
toolchain setup, so a new check goes in the script, and a new component adds
its case and pinned toolchain there and its CI job; one that ships on Windows
also runs its gate on `windows-2025-vs2026`. npm is the package manager; lockfiles
are committed.

The `main` ruleset requires only `ci-ok` and `commits-ok`. Each waits for every
other job of its workflow and fails when one failed, so a new job goes in its
workflow's `-ok` `needs`, never in the ruleset;
`.github/scripts/required-checks.test.py` fails when one is missing.

The `desktop-windows` gate's tests use the real clipboard of the session they run in, and put
back what it held; they need a desktop session, which `windows-2025-vs2026` runners have.

Two CI checks are not in the script:

- Dependencies (`deny.toml`, cargo-deny 0.22.2): `cargo deny --workspace --locked
  check advisories licenses sources`.
- Secrets (`.gitleaks.toml`, gitleaks 8.30.1): `gitleaks git --redact --no-banner
  --verbose --log-opts=HEAD .` on the full history. With gitleaks on `PATH`, the
  pre-commit hook scans what is staged.

Locally, run checks in three stages; none replaces a required CI result.

- **Editing:** the closest check that sees the edit: `cargo test -p <crate> <filter>`,
  or the desktop UI test and `npm run typecheck` for the files touched. No
  workspace tests, docs, mutation testing or packaging. `cargo lint` needs the
  desktop UI built first (`npm ci`, then `npm run build`, each with
  `--prefix crates/thalvi-app/ui`).
- **Before pushing,** with the work committed: `.github/scripts/gates changed origin/main HEAD`
  runs each distinct gate the change affects once, as CI would (`desktop` and
  `app` narrow the server gate's `TESTS` to the changed crates, `desktop-ui`
  also runs the `desktop-ui` gate, and so on). Only an `all` change builds the
  AppImage or NSIS package locally (`package-linux`, `package-windows`).
  A gate this OS can't run is reported as skipped, never passed.
- **After pushing:** PR CI runs the steps the changed paths affect, and a PR whose diff
  touches a file in `examine_globs` also runs `cargo mutants` over its own diff, sharded,
  with `ci-ok` waiting for the shards, so a survivor or timeout blocks the merge.
  `.github/workflows/heavy.yml` runs every gate on `main`, with Settings
  exploration, the GNOME AppImage check, a short run of each fuzz target and its own
  mutation testing since `verified`.

Fuzz targets live in `fuzz/fuzz_targets/`, a nightly-only workspace of its own; run one with
`cargo fuzz run <target> -- -max_total_time=300` from `fuzz/`.
Before a release, `.github/scripts/break-it` runs long property tests, every fuzz target and
optionally mutants for hours (`--help`). Only a person, or an agent explicitly asked to, starts
`break-it cloud`: it rents a paid Docker cloud sandbox.

Run local mutation testing only through `.github/scripts/mutants-local` and
only when an issue asks for it. The script clears desktop session variables
and uses a temporary `HOME` because deliberately broken code could reach the
real clipboard, input or settings.

## Git and PRs

- Commit in small steps that each say what changed. PRs land as merge
  commits, so a branch's commits stay in the history. Tidying a branch
  before merge is fine; don't squash it into one commit.
- Branches: `<type>/<slug>`, three hyphenated words or fewer, cut from
  `main`.
- A release bumps the version on `main` through a PR (`chore(desktop):
  release X.Y.Z`), then tags `desktop-vX.Y.Z` on `main`.
- The PR title becomes the merge commit's subject. The body states the
  problem, then the fix. PRs target `main`. `Closes #N` closes the issue
  when the PR merges. The Issues workflow reopens those issues when a merged
  `Reverts #N` PR takes the change out. Use `Refs #N` when a PR only touches
  one.
- A PR merges once the required checks pass. One that changes a path in
  `.github/CODEOWNERS` also waits for the owner's review.
- Use `.github/pull_request_template.md` for every PR body, including PRs
  created through CLI tools; preserve its headings and remove instructional
  comments.
- A PR that edits or deletes an existing test names each one under Changed
  tests, with why it changed; `.github/scripts/changed-tests origin/main HEAD`
  lists them, and the `tests-explained` check fails on one left out.
- Label every issue `area:desktop`, plus `windows`
  when Windows behaviour is involved. `ready` marks an issue an agent
  can take; `ci-regression` marks the one the heavy tier files.
- When opening an issue, use the matching form in `.github/ISSUE_TEMPLATE/`.
  For CLI-created issues, use its field labels as Markdown headings. Blank
  issues remain available for cases neither form fits; issues are optional.

## Docs

- Write only what the code cannot answer.
- A `decisions/` bullet records a choice someone might revisit:
  `**Name.** Rule. Why: … Rejected: …`, four lines at most. Edit it in place,
  in the PR that changes the decision.
- This file changes in the same PR as the convention it describes.
