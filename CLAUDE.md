# CLAUDE.md — Wyoming Voice Cache add-on (Rust)

Instructions for Claude Code. OpenCode follows `AGENTS.md`; both files describe the same project rules.

## Project

A Home Assistant add-on written in Rust. It sits between Home Assistant and one or more Wyoming
speech-to-text servers (for example `core-whisper`) as a transparent proxy. When a transcript starts
with "tell everyone" / "announce", it keeps the raw recorded voice in RAM, trims the wake phrase off
the front, and plays that voice clip on every Assist satellite. "Repeat" / "say that again" replays
the last clip. Food words ("dinner", "pizza", ...) add a dinner-triangle chime first. Clips are served
over HTTP (container port 8080, host port 18765 by default) and expire after `ttl_seconds`.

## Where things are

- `wyoming_voice_cache/` — the add-on: `config.yaml` (add-on options and schema), `Dockerfile`,
  `build.yaml`, `Cargo.toml`, `src/`.
- `wyoming_voice_cache/src/main.rs` — Wyoming proxy, HTTP clip server, startup.
- `wyoming_voice_cache/src/stt_bridge.rs` — per-`stt.*`-entity Wyoming servers that forward to Home
  Assistant's STT API, plus Supervisor discovery.
- `wyoming_voice_cache/src/config.rs`, `src/audio.rs` — config/state types and audio code
  (trimming, chime, WAV). Added by an unfinished Gemini change; see git history.
- `repository.yaml` — Home Assistant add-on repository metadata.
- `.github/workflows/builder.yaml` — builds and **publishes** the add-on images to ghcr.io on every
  push to `main` (except Markdown-only changes). Users' Home Assistant installs pick those up.
- `scripts/verify.sh` — the check every change must pass.

## Role split (minimise Claude usage)

1. Claude is a **light orchestrator**: reads the request, makes design calls, writes task prompts,
   reviews results, and owns all Git writes. OpenCode (`opencode run`, default model from
   `~/.config/opencode/opencode.json`; never pass `--model`) does the coding: implementation, tests,
   build, verification, routine debugging and retries.
2. Delegate **whole, self-contained tasks**, kept small (1-3 related changes each, with explicit
   completion criteria), run one after another. Check `git status` and the reply between runs.
3. **Edit directly** only for tiny fixes (a few lines) or docs.
4. **Escalate** only on real problems (repeated failure, design doubt, suspicious results): send a
   focused follow-up task first; write code yourself only if delegation fails.

## Delegating to OpenCode

```bash
cd "$(git rev-parse --show-toplevel)" && opencode run "<task prompt>"
```

- Run it from the repo root, never from `~/projects`.
- Every prompt states: the goal, the files to change, the expected behaviour and tests, and the
  constraints: follow `AGENTS.md`; no Git writes; no edits outside the repo; no dependency or
  Rust edition changes; preserve existing behaviour beyond the task; fix your own errors and retry
  before giving up; finish with `scripts/verify.sh` and paste its result.
- Before delegating, note `git status --short` so you can tell OpenCode's changes apart from the
  user's.
- For renames or moves, Claude does the `git mv` first, then delegates the content edits.
- After each run: read the reply, `git status`, and the **full** `git diff` (this project is small
  enough to review every change). Re-run `scripts/verify.sh` yourself. Reject or correct changes that
  go beyond the task, alter unrelated behaviour, weaken or delete tests, or change versions. If the
  build or tests fail, send OpenCode a focused fix task with the error output.

## Verification

`scripts/verify.sh` (run from the repo root) is the gate for every change. It runs `rustfmt --check`,
`clippy -D warnings`, the Debug build, `cargo test`, the Release build, a check that `config.yaml`
options and schema list the same keys, the real add-on Docker image build (amd64), an HTTP smoke test
against that image (token checks, empty `/clips`, 404s), and a check for stray untracked files. It
prints `VERIFY: ALL PASS` or `VERIFY: FAILED (<steps>)`. Docker is used directly, or through
`sg docker` when the shell predates the user's `docker` group membership.

The real add-on can only run inside Home Assistant (it needs `/data/options.json`, the Supervisor
API and Assist satellites). Say plainly in reports what was only build/unit-tested and what still
needs a real test on the user's Home Assistant.

## Git workflow

- Claude makes all Git writes; OpenCode makes none, so its changes arrive uncommitted.
- Work on the task branch the session names (currently `gemini-wip`). Commit explicit paths, then
  `git push -u origin <branch>`.
- **Never merge or push to `main` unless the user asks in this conversation**: a push to `main`
  publishes new add-on images to everyone who installed it. When they ask, merge with
  `git merge --no-ff`, run `scripts/verify.sh` on `main`, then push.
- Pushes use SSH with the repo's own deploy key (`~/.ssh/forge_wyoming_voice_cache`, set in this repo's
  `core.sshCommand`). `gh` is logged in with a fine-grained token for this repo only (Actions read/write,
  Contents read): after pushing to `main`, follow the build with `gh run list` / `gh run watch` and read
  failures with `gh run view <id> --log-failed`. Do not read `~/.config/gh/hosts.yml`.
- When a change alters add-on behaviour or options, bump `version` in `config.yaml` (users only get
  an update when it changes) — but only as part of a release the user asked for.
- Never force-push, rewrite published history, run `reset --hard` or `clean`, stash automatically,
  discard changes you did not make, or delete branches with `-D`.
- The `forge-task-session` lock tools in `~/.local/bin` are hard-wired to the game project; do not
  use them here.

## Rules

- **Behaviour:** preserve the Wyoming protocol pass-through, the trigger phrases, the clip URLs
  (`/clip/<id>.wav`, `/clip/latest.wav`, `?token=`) and existing option names and defaults unless the
  user asks for a change. Existing users' `options.json` must keep loading: give new options
  `#[serde(default)]` and add them to both `options` and `schema` in `config.yaml`.
- **Versions:** do not add or upgrade crates, change the Rust edition, the builder/base images, or
  the GitHub Actions versions unless the user asks.
- **Credentials:** never print or quote tokens or keys, including `api_token` values from a real
  `options.json`. Do not read `~/.config/opencode/`, `~/.local/share/opencode/auth.json`,
  `~/.claude/.credentials.json` or `.env` files; list key names only when you must inspect config.
- **Scope:** do not modify files outside the repo. Leave the user's unrelated changes and untracked
  files alone. No `sudo` unless the user authorizes it.
- **Reports:** after a change, tell the user in plain words what changed and why, the verify result,
  and what still needs testing on their Home Assistant.
