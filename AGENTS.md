# AGENTS.md — Wyoming Voice Cache add-on (Rust)

Instructions for OpenCode. You implement the task Claude gives you; Claude reviews every line of
your diff and re-runs `scripts/verify.sh`. Do exactly the task described, nothing broader.

## Where you are

- Work only inside the current Git working tree (`git rev-parse --show-toplevel`). Never hardcode an
  absolute path.
- This is a Home Assistant add-on written in Rust. It offers a cached Wyoming speech-to-text
  service for every Home Assistant `stt.*` entity (and proxies optional manual Wyoming backends), keeps "announce" voice clips in RAM, and plays them on
  Assist satellites through the Supervisor API. Clips are served over HTTP on container port 8080 (host port 18765 by default).

## Project layout

- `wyoming_voice_cache/config.yaml` — add-on options (defaults) and their schema.
- `wyoming_voice_cache/Cargo.toml` — crate (edition 2021): tokio, axum 0.7, reqwest, serde, regex, uuid.
- `wyoming_voice_cache/src/main.rs` — Wyoming packet read/write, the proxy (`handle_conn`), the
  HTTP clip server (`serve_wav`), the cleanup loop and `main`.
- `wyoming_voice_cache/src/config.rs` — `Config`, `Backend`, `Clip`, `AppState`, LAN URL detection.
- `wyoming_voice_cache/src/stt_bridge.rs` — one Wyoming ASR server per `stt.*` entity (ports from
  10350, saved in `/data/stt_bridge_ports.json`), forwarding audio to Home Assistant's
  `/api/stt/<entity>` API; Supervisor discovery announcements.
- `wyoming_voice_cache/src/audio.rs` — RMS, wake-phrase trimming, the dinner-triangle chime, WAV
  building.
- `wyoming_voice_cache/Dockerfile`, `build.yaml`, `.github/workflows/` — image build. Do not change.

## Before you change anything

Read the files you are changing in full and match their style, naming, and comment density
(sparse comments). Give new functions names that say what they do (`render_wav`, not `build`).

## Coding rules

- Preserve existing behaviour: the Wyoming pass-through must forward every packet unchanged except
  the transcript blanking the task already does; keep the trigger phrases, the clip URLs
  (`/clip/<id>.wav`, `/clip/latest.wav`, `?token=`), and existing option names and defaults.
- Existing users' `/data/options.json` must keep loading. Every new `Config` field gets a serde
  default, and every new option is added to both `options` and `schema` in `config.yaml`.
- Add unit tests (`#[cfg(test)] mod tests` in the same file) for logic you add or change, such as
  audio trimming, WAV headers, URL building and clip lookup. Tests must not need the network,
  Home Assistant, or `/data/options.json`. Never delete, skip, or weaken existing tests.
- Do not add, remove, or upgrade crates, change the Rust edition, or touch the Dockerfile,
  `build.yaml`, or the GitHub workflow.
- Do not bump `version` in `config.yaml`; Claude does that at release time.
- Do not rename or move files unless the task says so. Do not modify files unrelated to the task.
- Fix compiler warnings in code you touch; leave unrelated warnings alone.

## Git

Make **no Git writes**: no branch, commit, merge, push, stash, reset, or checkout. Claude does all
Git. Read-only Git (`status`, `diff`, `log`, `show`) is fine.

## Forbidden

- Never read, print, or write credentials, passwords, tokens or API keys (`~/.config/opencode/`,
  `~/.local/share/opencode/`, `~/.claude/`, `.env` files).
- No edits outside the current working tree. No `sudo`. No installing tools or crates.

## Verifying

Before you report a change as done, run from the repo root:

```bash
scripts/verify.sh
```

It runs `rustfmt --check`, `clippy -D warnings`, the Debug build, `cargo test`, the Release build, a
check that `config.yaml` options and schema have the same keys, the add-on Docker image build, an HTTP
smoke test against that image, and a check for stray untracked files. It prints `VERIFY: ALL PASS`
or `VERIFY: FAILED (<steps>)`. Run `cargo fmt` before verifying, and fix clippy warnings rather than
silencing them with `#[allow]`.

- Include the `PASS:` / `FAIL:` lines and the `VERIFY:` line in your reply.
- A `FAIL: git status` usually means a stray file. Delete it if it is junk. If it is a new file the
  task requires, say so; Claude stages it.
- Do not edit `scripts/verify.sh` to make a check pass. Report the failure instead.

## When you finish

Reply with: the files you changed, a short description of each change, tests added or updated,
the `scripts/verify.sh` result, and anything you could not complete or were unsure about.
