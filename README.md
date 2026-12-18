# Wyoming Voice Cache Add-on Repository

> **Archived. This add-on is replaced by [Z-Voice Tell Everyone](https://github.com/z-voice/tell-everyone)**,
> a pure Home Assistant integration (no add-on, no ports, no token) with the same
> "tell everyone" announcements in your own voice and "repeat", plus Alexa-style phrases
> and better trimming of the wake phrase. Install it from **Settings → Marketplace**.
> This repository is kept read-only for reference; it receives no further updates.

A Home Assistant add-on repository with one add-on:

## Wyoming Voice Cache & Announcer

A RAM-only cache in front of your Home Assistant speech-to-text services (Whisper, onnx-asr,
Speech-to-Phrase, ...). Every speech-to-text entity gets a cached "(Voice Cache)" version that
appears under **Discovered**; no addresses to type.

- Say **"Tell everyone …"** or **"Announce …"** and your own recorded voice is played on every
  Assist satellite, with the wake phrase trimmed off.
- Food words add a built-in dinner-triangle chime (pitch, length and volume are configurable).
- Say **"Repeat"** to hear the latest announcement again on the satellite you are talking to.
- Every utterance is cached in RAM for 5 minutes (configurable) with its transcript, and listed at
  `GET /clips` so automations can find and play specific phrases. Nothing is written to disk.

Full setup, all configuration options and the HTTP API are in
[`wyoming_voice_cache/DOCS.md`](wyoming_voice_cache/DOCS.md).

## Installation

1. In Home Assistant, go to **Settings → Add-ons → Add-on Store → ⋮ → Repositories**.
2. Add `https://github.com/JonoPorter/wyoming-voice-cache-addon`.
3. Install **Wyoming Voice Cache & Announcer**, and start it. The clip address and `api_token` are set up automatically.
4. Click **Add** on its entries under **Settings → Devices & services → Wyoming Protocol → Discovered**,
   then pick the "(Voice Cache)" speech-to-text in your voice assistant (see the docs).

## HTTP API at a glance

All endpoints are on host port 18765 by default and require `?token=<api_token>`.

| Endpoint | Returns |
| --- | --- |
| `GET /clips` | JSON metadata for every cached clip |
| `GET /clip/<id>.wav` | Voice only |
| `GET /clip/<id>_fx.wav` | Chime + voice |
| `GET /clip/latest.wav`, `/clip/latest_fx.wav` | Latest announcement |

## Development

The add-on is written in Rust (`wyoming_voice_cache/`). Run `scripts/verify.sh` to build and test.
Pushes to `main` build and publish the images for `amd64` and `aarch64`.
