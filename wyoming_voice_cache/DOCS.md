# Wyoming Voice Cache & Announcer

This add-on sits between Home Assistant and your speech-to-text services (Whisper, onnx-asr,
Speech-to-Phrase, ...). For every speech-to-text entity in Home Assistant it offers a cached
version, such as **"onnx-asr (Voice Cache)"**, that gives exactly the same text. Along the way it
keeps a short-lived copy of what was said, in RAM only.

- **Announcements:** say *"Tell everyone dinner is ready"* or *"Announce, the car is here"*. The
  wake phrase is cut off and **your own recorded voice** is played on every Assist satellite.
- **Dinner chime:** if the announcement mentions food (dinner, lunch, breakfast, supper, brunch,
  food, eat, eating, pizza, tacos, burgers, pancakes, meal), a dinner-triangle chime plays first.
- **Repeat:** say *"Repeat"*, *"Repeat that"*, *"What did they say"* or *"Say that again"* to hear
  the latest announcement again on the satellite you are talking to. Ordinary commands spoken
  since then (like "turn on the lights") are skipped.
- **Clip cache:** every utterance is kept in RAM for `ttl_seconds` (default 5 minutes) with its
  transcript, so automations can look clips up through the HTTP API. Nothing is written to disk.

## Setup

1. Install and start the add-on. No configuration is needed.
2. Go to **Settings → Devices & services → Wyoming Protocol**. Under **Discovered**, click
   **Add** on each entry from this add-on (one per speech-to-text entity).
3. In **Settings → Voice assistants**, open your assistant and set **Speech-to-text** to the
   "(Voice Cache)" version of the service you already use, for example
   **onnx-asr (Voice Cache)**. To take the add-on out of the loop, switch back.

### How it works

On start (and every 5 minutes) the add-on lists Home Assistant's `stt.*` entities. Each one gets
its own Wyoming port, starting at `10350`; the assignment is saved in the add-on's storage, so a
service keeps its port across restarts. When you speak, Home Assistant sends the audio to that
port; the add-on keeps a copy and passes the audio on to the real entity through Home Assistant's
speech-to-text API, so the text is exactly what that entity would return. Its own "(Voice Cache)"
entities are skipped, so it can never call itself. New entities are picked up within 5 minutes.

## Configuration options

| Option | Default | Description |
| --- | --- | --- |
| `ha_lan_url` | *(blank)* | Base URL satellites use to fetch clips. Leave it blank to auto-detect: Home Assistant's primary LAN IP plus the host port from the add-on's **Network** section (default `http://<ip>:18765`). The old example value `http://192.168.1.100:8080` is also treated as blank. If you type an address yourself, include the port from the Network section. |
| `dinner_bell_media_id` | `""` | Optional media ID (for example `media-source://...` or a URL) played before food announcements instead of the built-in chime. Leave blank to use the built-in triangle. |
| `triangle_base_freq` | `2150` | Pitch of the built-in triangle chime, in Hz. |
| `triangle_duration_ms` | `1500` | Length of the built-in chime in milliseconds. The three strikes scale with it. |
| `triangle_volume` | `50` | Loudness of the built-in chime, 0–100. |
| `ttl_seconds` | `300` | How long each clip stays in RAM. |
| `min_trim_ms` | `450` | Earliest point where the wake phrase ("tell everyone") may be cut off. |
| `max_trim_ms` | `1800` | Latest point searched for the pause after the wake phrase. |
| `fallback_trim_ms` | `1000` | Amount cut off when no clear pause is found. |
| `silence_rms_threshold` | `450` | Loudness below which audio counts as silence when looking for that pause. Raise it in noisy rooms. |
| `api_token` | *(blank)* | Secret required on every HTTP request. Leave it blank and the add-on generates a random 64-character token on first start and saves it here (reveal it with the eye icon). The old placeholder `change-me-to-a-random-secret` is replaced the same way. If saving fails, the token is printed once in the add-on log. |
| `backends` | *(empty)* | Optional extra Wyoming speech-to-text servers that are not in Home Assistant. Each entry has `listen_port` (port this add-on listens on, below `10350`), `upstream_host` and `upstream_port` (the real server). These are announced under **Discovered** too. Not needed for services Home Assistant already knows. |

## HTTP API

Served on host port `18765` by default (change it in the add-on's **Network** section). Every request needs `?token=<api_token>`. A missing or wrong token gets
`403 Forbidden`; an unknown or expired clip gets `404 Expired`.

| Endpoint | Returns |
| --- | --- |
| `GET /clips?token=...` | JSON list of every clip currently in RAM, newest first. |
| `GET /clip/<id>.wav?token=...` | The clip's voice audio (WAV). |
| `GET /clip/<id>_fx.wav?token=...` | The built-in chime followed by the voice. |
| `GET /clip/latest.wav?token=...` | The latest announcement (or, if none, the latest clip). |
| `GET /clip/latest_fx.wav?token=...` | Same, with the chime. |

Announcement clips have the wake phrase trimmed off; other clips contain the full recording.

Example `/clips` response:

```json
{
  "clips": [
    {
      "id": "3f2a9c...",
      "text": "Tell everyone dinner is ready",
      "is_announce": true,
      "has_food": true,
      "age_seconds": 12,
      "clean_url": "http://192.168.1.50:18765/clip/3f2a9c....wav?token=...",
      "fx_url": "http://192.168.1.50:18765/clip/3f2a9c..._fx.wav?token=..."
    }
  ]
}
```

### Automation example

Play the latest clip that mentions "garage" on a speaker:

```yaml
rest_command:
  voice_cache_clips:
    url: "http://192.168.1.50:18765/clips?token=YOUR_TOKEN"

script:
  play_garage_clip:
    sequence:
      - action: rest_command.voice_cache_clips
        response_variable: resp
      - variables:
          match: >
            {{ resp.content.clips | selectattr('text', 'search', 'garage', ignorecase=True) | list | first }}
      - condition: "{{ match is defined and match }}"
      - action: media_player.play_media
        target:
          entity_id: media_player.kitchen
        data:
          media_content_id: "{{ match.clean_url }}"
          media_content_type: music
```

## Privacy

Audio and transcripts live only in the add-on's memory and disappear after `ttl_seconds`, or when
the add-on restarts. Anyone who knows `api_token` and can reach the clip port can play the clips, so
keep the token secret.
