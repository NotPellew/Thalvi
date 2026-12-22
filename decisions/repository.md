# Repository

Branches, CI, checks and releases.

- **Merge commits; only `main` is fixed.** PRs land as merge commits, and PR
  branches may be rewritten before merge. Why: the commits show the work being
  iterated, which is enough; no full audit trail. Rejected: squash merge (hides
  the iteration), a force-push block on all branches (more friction).
- **Work lands on `main`; a tag releases it.** PRs target `main`, the only long-lived branch, and only a tag on `main`
  publishes a release. Run by hand on `main` and approved, the release workflow publishes an `X.Y.Z-dev.N` prerelease, never
  Latest, for the Development update choice; when the matching `desktop-vX.Y.Z` tag is already a strict ancestor of the built
  commit, the build is `X.Y.(Z+1)-dev.N`, so it still sorts newer than that stable and the Development feed names it (#935).
  Why: GitHub closes issues natively, and few dev builds get tested. Rejected: a
  second integration branch (a workflow faked issue closing for it), a version commit per dev build, a build per push.
- **No review gate.** PRs merge on the required checks alone; one that changes a guard file names it
  under Guard changes (`guards-explained`). Why: agents open PRs as the owner, who can't approve their
  own PR. The owner judges work by trying it in a build and by the `ready` mark on issues. Rejected:
  code-owner review (`.github/CODEOWNERS`, removed 2026-12-05) and a lock on guard files.
- **One required check per workflow.** The ruleset requires only `ci-ok` and `commits-ok`, which wait
  for every other job of their workflow; a test fails when a job is missing from their `needs`. Why: each
  renamed or added job needed an owner edit of the ruleset. A branch from before a new job can merge
  without it; heavy.yml's run on `main` then runs it and files a ci-regression issue on failure.
  Rejected: naming every job in the ruleset (Vardli's list missed six gates); a glob (rulesets have none).
- **Issues are optional.** Why: in a 9-day solo build, PRs and the commit
  history are record enough. Rejected: an issue for every change.
- **`unsafe` only at native FFI boundaries.** The workspace denies `unsafe`; Windows host modules and
  Linux WebGPU/ONNX integration opt out narrowly, each block with `// SAFETY:`.
  Why: desktop control and GPU discovery/placement need raw native calls.
  Rejected: workspace `forbid` (prevents these integrations), `unsafe` allowed everywhere.
- **Outside issues are held.** `issue-hold` trusts named logins and keeps `ready` off everyone else's issues;
  11 older `ghost` issues are exempt by number. Why: the repository is public and `ready` marks work an agent takes.
  Rejected: the author association (`CONTRIBUTOR` needs one merged commit), limiting who may set `ready` (no such permission).
- **Commit checks run on `pull_request`.** They need only read access, and
  changes to them take effect in the PR that makes them. Rejected:
  `pull_request_target`, which runs the base branch's workflow definition.
- **Releases wait for approval.** `publish` runs in a `release` environment only the developer can approve. `verified` is only
  a pointer. A release checks the GitHub API for a successful heavy run on its commit and refuses otherwise; a development build
  (`X.Y.Z-dev.N`) needs only a commit on `main` and the approval. Why: agent tokens can push tags, and a tag builds and publishes
  to users. Rejected: a tag ruleset (the token acts as the developer, so any bypass for the developer also lets agents through).
- **The approved `publish` job signs for the updater.** It signs the downloaded packages with `tauri signer sign`
  after an `--ignore-scripts` install, checks each signature against the committed public key, and writes `latest.json`.
  Why: the key in the `release` environment never reaches a job that runs build scripts. Rejected: signing inside
  `tauri build` (`createUpdaterArtifacts`), which needs the key in both package jobs and fails PR builds without it.
- **Dependency and secret gates.** cargo-deny checks advisories, licences and sources; gitleaks scans
  history in CI and staged changes in a hook. Why: nothing else watched Rust advisories, the binaries link
  every crate, and on a public repo a pushed secret has leaked. Rejected: bans (nothing to ban), flagging
  unmaintained transitive crates (no upgrade exists), a hook that refuses when gitleaks is missing.
- **Save Rust caches on main only.** Why: per-PR copies drove out shared caches.
  Rejected: saving on every PR.
- **Scope PR checks by paths using one shared mapping.** Why: routine changes can run fewer checks locally and in CI.
  Rejected: a second local mapping and skipping package verification in CI.
- **Package beside lint and tests.** Why: serial packaging delayed merge.
  Rejected: one job per OS. Installed-app smoke follows packaging and gates merge.
- **Dependencies build optimized in tests.** `[profile.dev.package."*"]` sets `opt-level = 2`; workspace crates stay unoptimized.
  Why: overlay rendering and audio work in dependencies dominated the test run: at 4 threads the workspace tests ran
  34 s to 14 s, for a cold build 145 s to 167 s at 4 jobs, paid only on a cache miss. Rejected: a list of chosen
  crates to keep in step with the lockfile; `debug = "line-tables-only"`, which built no faster.
- **Mutation testing gates six high-risk desktop modules.** PR and Heavy CI fail on survivors and timeouts in `examine_globs`.
  PR CI shards its diff, Heavy the diff since `verified`; a mutant gets 120 s (`mutants-timeout`).
  Why: a curated scope covers desktop state, capture, delivery and settings; one limit makes both agree.
  Rejected: advisory workspace-wide sweeps, Windows runs, local runs by default, a baseline-derived limit.
- **Property tests only where event order is the rule.** The hold hook, runner controls across captures, one
  engine capture (`tests/desktop/capture_order.rs`) and Settings (`crates/thalvi-app/ui/explore`, fast-check).
  Why: random orders of presses, speech, releases, cancels and clicks find bugs beyond the bounded models and
  handwritten tests. Rejected: properties everywhere.
- **Settings exploration uses fast-check and Playwright.** `explore/settings.ts` drives Settings in headless Chromium against `?fake`,
  under a paused page clock, with a fixed seed in `gates desktop-ui` and a random one in the heavy run.
  Why: the prototype found #454, #531 and #533–#536 on its own at about 22 actions a second, and every shrunk trace replayed 3 of 3.
  Rejected: Bombadil 0.7.10, which takes no seed and whose shrinker replayed #454 in 0 of 3 tries.
- **Fuzz targets for outside input.** `fuzz/` uses a pinned nightly and line-based text seeds for spoken commands, spoken numbers,
  settings and recognizer frames. Desktop or full PR CI builds the targets on Linux. Heavy runs each for 60 s.
  Why: catch build failures before merge and exercise malformed input. Rejected: the root workspace (nightly for `cargo lint`),
  `arbitrary` structs (unreadable seeds).
- **Pre-release break-it run on a rented sandbox.** `break-it cloud` runs the long stages (1,000,000 property cases, every fuzz
  target, optionally all mutants) on a Docker cloud sandbox, 16 vCPU at about $1.12/h, started by hand.
  Why: hours of fuzzing on the main PC competed with training and interactive work. Rejected: CI (no paid services), the
  main PC, a long-lived cloud machine (a TTL and a trap delete each sandbox).
- **Repeatable property cases, separate exploration.** Cargo defaults to 256 ChaCha cases with a fixed seed;
  exploratory runs override and record the seed, and failures become minimized regressions.
  Why: required checks need replayable inputs while exploration needs new ones. Rejected: fixed seeds alone.
- **Selective lint enforcement.** Vardli and Thalvi share one Rust lint set: pedantic except `missing_errors_doc` and
  `must_use_candidate`; production unwrap, expect, panic, todo and unimplemented denied; narrow reasoned expectations.
  Why: catch mistakes without forcing artificial error paths, fragmented functions or docs that restate a signature.
  Rejected: all nursery lints, an indexing lint (#508: 200 of 218 sites are code-guaranteed; the external ones get checks at entry, #1001), lower hard complexity caps, suppression to pass a gate.
