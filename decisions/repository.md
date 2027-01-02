# Repository

Branches, CI, checks and releases.

- **Merge commits; only `main` is fixed.** PRs land as merge commits, and PR
  branches may be rewritten before merge. Why: the commits show the iteration. Rejected: squash merge (hides it),
  a force-push block on all branches (more friction).
- **Work lands on `main`; a tag releases it.** PRs target `main`, the only long-lived branch, and only a tag on `main`
  publishes a release. Run by hand on `main` and approved, the release workflow publishes an `X.Y.Z-dev.N` prerelease, never
  Latest, for the Development update choice; when the matching `desktop-vX.Y.Z` tag is already a strict ancestor of the built
  commit, the build is `X.Y.(Z+1)-dev.N`, so it still sorts newer than that stable and the Development feed names it (#935).
  Why: GitHub closes issues natively, and few dev builds get tested. Rejected: a
  second integration branch (a workflow faked issue closing for it), a version commit per dev build, a build per push.
- **No review gate.** PRs merge on the required checks alone; one that changes a guard file names it
  under Guard changes (`guards-explained`). Why: agents open PRs as the owner, who can't approve them. The owner judges work by trying it in a build and by the `ready` mark on issues. Rejected:
  code-owner review (`.github/CODEOWNERS`) and a lock on guard files.
- **One required check per workflow.** The ruleset requires only `ci-ok` and `commits-ok`, which wait
  for every other job of their workflow; a test fails when a job is missing from their `needs`. Why: each
  renamed or added job needed an owner edit of the ruleset. A branch from before a new job can merge
  without it; heavy.yml's run on `main` then runs it and keeps one open ci-regression issue per failing job.
  Rejected: naming every job in the ruleset (Vardli's list missed six gates); a glob (rulesets have none).
- **Issues are optional.** Why: PRs and commits are record enough. Rejected: an issue for every change.
- **`unsafe` only at native FFI boundaries.** The workspace denies `unsafe`; Windows host modules and
  Linux WebGPU/ONNX integration opt out narrowly, each block with `// SAFETY:`.
  Why: desktop control and GPU discovery/placement need raw native calls.
  Rejected: workspace `forbid` (prevents these integrations).
- **Commit checks run on `pull_request`.** They need only read access and take effect
  in the PR that changes them. Rejected:
  `pull_request_target`, which runs the base branch's workflow.
- **Releases wait for approval.** `publish` runs in a `release` environment only the developer can approve. `verified` is only
  a pointer. A release needs a successful heavy run on its commit; a development build
  (`X.Y.Z-dev.N`) needs only a commit on `main` and the approval. Why: agent tokens can push tags, and a tag builds and publishes
  to users. Rejected: a tag ruleset (the token acts as the developer, so a bypass for one lets the other through).
- **The approved `publish` job signs for the updater.** It signs the downloaded packages with `tauri signer sign`
  after an `--ignore-scripts` install, checks each signature against the committed public key, and writes `latest.json`.
  Why: the key in the `release` environment never reaches a job that runs build scripts. Rejected: signing inside
  `tauri build` (`createUpdaterArtifacts`), which needs the key in both package jobs and fails PR builds without it.
- **Dependency and secret gates.** cargo-deny checks advisories, licences and sources; gitleaks scans
  history in CI and staged changes in a hook. Why: nothing else watched Rust advisories, the binaries link
  every crate, and on a public repo a pushed secret has leaked. Rejected: bans (nothing to ban), flagging
  unmaintained transitive crates (no upgrade exists), a hook that refuses when gitleaks is missing.
- **Long checks run on GitHub.** `.github/scripts/try` keeps short ones on free local slots, saves no cache and
  leaves machines for PRs; no ssh: logs are public. Why: long ones blocked slots. Rejected: all gates before each
  push (PR CI repeats them).
- **Save Rust caches on main only.** Why: per-PR copies drove out shared caches. Rejected: saving on every PR.
- **Scope PR checks by paths using one shared mapping.** Why: routine changes run fewer checks.
  Rejected: a second local mapping and skipping package verification in CI.
- **Package beside lint and tests.** Why: serial packaging delayed merge.
  Rejected: one job per OS. Installed-app smoke follows packaging and gates merge.
- **Dependencies build optimized in tests.** `[profile.dev.package."*"]` sets `opt-level = 2`; workspace crates stay unoptimized.
  Why: rendering and audio dominated the tests: 34 s became 14 s, for a cold build of 167 s, not 145 s.
  Rejected: a list of chosen crates to keep in step with the lockfile; `debug = "line-tables-only"`, which built no faster.
- **Audit changed high-risk Rust nightly on main.** Scan changes since the last completed, reported run.
  Record survivors and timed-out mutants once as test work. Incomplete runs leave the range pending.
  Why: these findings concern test strength. Rejected: gating PRs, releases or recovery on them and
  using `verified` as the base (one finding kept the same range in every subsequent run).
- **Property tests only where event order is the rule.** The hold hook, runner controls across captures, one
  engine capture (`tests/desktop/capture_order.rs`) and Settings (`crates/thalvi-app/ui/explore`, fast-check).
  Why: random orders find bugs beyond the bounded models and handwritten tests. Rejected: properties everywhere.
- **A formal model runs when its code changes.** On a PR, `formal-checks.py` compares the items its `source.json` lists;
  the author judges whether the model still fits. Why: the models found #192 and #326.
  Rejected: recorded hashes (326 commits, proved nothing), a run for any edit in a listed file.
- **Settings exploration uses fast-check and Playwright.** `explore/settings.ts` drives Settings in headless Chromium against `?fake`,
  under a paused page clock, with a fixed seed in `gates desktop-ui` and a random one in the heavy run.
  Why: the prototype found #454, #531 and #533–#536, and every shrunk trace replayed 3 of 3.
  Rejected: Bombadil 0.7.10, which takes no seed and whose shrinker replayed #454 in 0 of 3 tries.
- **Fuzz targets for outside input.** `fuzz/` uses a pinned nightly and line-based text seeds for spoken commands and numbers,
  settings, recognizer frames and server replies. PR CI builds them on Linux. Heavy runs each for 5 min nightly and by hand.
  Why: catch build failures before merge and fuzz malformed input. Rejected: the root workspace (nightly for `cargo lint`),
  `arbitrary` structs (unreadable seeds).
- **Pre-release break-it run on a rented sandbox.** `break-it cloud` runs the long stages (1,000,000 property cases, every fuzz
  target, optionally all mutants) on a Docker cloud sandbox, 16 vCPU at about $1.12/h, started by hand.
  Why: long fuzzing on the main PC blocked other work. Rejected: CI (no paid services),
  a long-lived cloud machine (a TTL and a trap delete each sandbox).
- **Repeatable property cases, separate exploration.** Cargo defaults to 256 ChaCha cases with a fixed seed;
  exploratory runs override and record the seed, and failures become minimized regressions.
  Why: required checks must replay; exploration needs new inputs. Rejected: fixed seeds alone.
- **Selective lint enforcement.** Vardli and Thalvi share one Rust lint set: pedantic except `missing_errors_doc` and
  `must_use_candidate`; production unwrap, expect, panic, todo and unimplemented denied; narrow reasoned expectations.
  Why: catch mistakes without artificial error paths, fragmented functions or docs that restate a signature.
  Rejected: all nursery lints, an indexing lint (#508: 200 of 218 sites are code-guaranteed; the external ones get checks at entry, #1001), lower hard complexity caps, suppression to pass a gate.
