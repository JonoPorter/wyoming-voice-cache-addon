use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env, fs,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::RwLock,
};
use uuid::Uuid;

#[derive(Deserialize, Clone)]
struct Backend {
    listen_port: u16,
    upstream_host: String,
    upstream_port: u16,
}

#[derive(Deserialize, Clone)]
struct Config {
    ha_lan_url: String,
    dinner_bell_media_id: String,
    ttl_seconds: u64,
    min_trim_ms: usize,
    max_trim_ms: usize,
    fallback_trim_ms: usize,
    silence_rms_threshold: f64,
    api_token: String,
    backends: Vec<Backend>,
}

struct Clip {
    wav: Vec<u8>,
    expires: Instant,
}

struct AppState {
    cfg: Config,
    sup_token: String,
    http: reqwest::Client,
    clips: RwLock<HashMap<String, Clip>>,
    latest_id: RwLock<Option<String>>,
    announce_re: Regex,
    repeat_re: Regex,
    food_re: Regex,
}

fn frame_rms(frame_bytes: &[u8]) -> f64 {
    if frame_bytes.len() < 2 {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    for chunk in frame_bytes.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64;
        sum_sq += sample * sample;
        count += 1;
    }
    (sum_sq / count as f64).sqrt()
}

fn detect_smart_offset(pcm: &[u8], rate: u32, width: u16, channels: u16, cfg: &Config) -> usize {
    let bytes_per_ms = (rate as usize * width as usize * channels as usize) / 1000;
    if bytes_per_ms == 0 || width != 2 {
        return pcm.len().min(cfg.fallback_trim_ms * bytes_per_ms);
    }

    let frame_ms = 20usize;
    let frame_bytes = frame_ms * bytes_per_ms;
    let min_byte = pcm.len().min(cfg.min_trim_ms * bytes_per_ms);
    let max_byte = pcm.len().min(cfg.max_trim_ms * bytes_per_ms);

    let mut pos = min_byte;
    let mut silent_frames = 0usize;
    let mut saw_pause = false;

    while pos + frame_bytes <= max_byte {
        let rms = frame_rms(&pcm[pos..pos + frame_bytes]);
        if rms < cfg.silence_rms_threshold {
            silent_frames += 1;
            if silent_frames >= 3 {
                saw_pause = true;
            }
        } else if saw_pause {
            let lead_in = 3 * frame_bytes;
            return pos.saturating_sub(lead_in);
        } else {
            silent_frames = 0;
        }
        pos += frame_bytes;
    }

    pcm.len().min(cfg.fallback_trim_ms * bytes_per_ms)
}

fn generate_dinner_bell_pcm(rate: u32, width: u16, channels: u16) -> Vec<u8> {
    if width != 2 {
        return Vec::new();
    }
    // Classic 3-strike steel chuckwagon dinner triangle (two quick taps + lingering ring)
    let strikes: &[(f64, f64, f64)] = &[
        (0.00, 0.25, 0.70), // Strike 1
        (0.18, 0.25, 0.75), // Strike 2
        (0.36, 1.15, 1.00), // Strike 3 (rings out)
    ];
    let base_freq = 2150.0f64;
    // Inharmonic steel bar partials (ratio, amplitude, decay_rate)
    let partials: &[(f64, f64, f64)] = &[
        (1.000, 0.55, 3.2),
        (2.756, 0.35, 5.5),
        (5.404, 0.20, 9.0),
        (8.933, 0.10, 14.0),
    ];
    let total_sec = 1.50;
    let total_samples = (rate as f64 * total_sec) as usize;
    let mut out = Vec::with_capacity(total_samples * 2 * channels as usize);

    for i in 0..total_samples {
        let t = i as f64 / rate as f64;
        let mut mix = 0.0f64;
        let shimmer = 0.88 + 0.12 * (2.0 * std::f64::consts::PI * 16.0 * t).sin();

        for &(start, dur, gain) in strikes {
            if t >= start && t <= start + dur {
                let dt = t - start;
                let attack = (dt / 0.0015).min(1.0);
                let release = if dt > dur - 0.03 {
                    ((dur - dt) / 0.03).max(0.0)
                } else {
                    1.0
                };
                let mut strike_sum = 0.0f64;
                for &(ratio, amp, decay) in partials {
                    let freq = base_freq * ratio;
                    if freq < (rate as f64 * 0.45) {
                        strike_sum += amp
                            * (-dt * decay).exp()
                            * (2.0 * std::f64::consts::PI * freq * dt).sin();
                    }
                }
                mix += gain * attack * release * strike_sum;
            }
        }
        let sample = ((mix * shimmer).clamp(-1.0, 1.0) * 14500.0) as i16;
        let bytes = sample.to_le_bytes();
        for _ in 0..channels {
            out.extend_from_slice(&bytes);
        }
    }
    out
}

fn build_wav(pcm: &[u8], rate: u32, width: u16, channels: u16, cfg: &Config, prepend_bell: bool) -> Vec<u8> {
    let offset = detect_smart_offset(pcm, rate, width, channels, cfg);
    let voice_data = &pcm[offset..];
    let bell_pcm = if prepend_bell {
        generate_dinner_bell_pcm(rate, width, channels)
    } else {
        Vec::new()
    };
    let data_len = (bell_pcm.len() + voice_data.len()) as u32;
    let byte_rate = rate * width as u32 * channels as u32;
    let block_align = width * channels;

    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&(width * 8).to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&bell_pcm);
    wav.extend_from_slice(voice_data);
    wav
}

async fn read_pkt<R: AsyncBufReadExt + AsyncReadExt + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<(Value, Vec<u8>, Vec<u8>)>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let hdr: Value = serde_json::from_str(&line).unwrap_or(json!({}));
    let d_len = hdr["data_length"].as_u64().unwrap_or(0) as usize;
    let p_len = hdr["payload_length"].as_u64().unwrap_or(0) as usize;
    let mut data = vec![0u8; d_len];
    if d_len > 0 {
        r.read_exact(&mut data).await?;
    }
    let mut payload = vec![0u8; p_len];
    if p_len > 0 {
        r.read_exact(&mut payload).await?;
    }
    Ok(Some((hdr, data, payload)))
}

async fn write_pkt<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    ptype: &str,
    data: &[u8],
    payload: &[u8],
) -> std::io::Result<()> {
    let mut hdr = json!({ "type": ptype });
    if !data.is_empty() {
        hdr["data_length"] = json!(data.len());
    }
    if !payload.is_empty() {
        hdr["payload_length"] = json!(payload.len());
    }
    let mut out = hdr.to_string().into_bytes();
    out.push(b'\n');
    w.write_all(&out).await?;
    if !data.is_empty() {
        w.write_all(data).await?;
    }
    if !payload.is_empty() {
        w.write_all(payload).await?;
    }
    w.flush().await
}

async fn get_satellites(st: &AppState) -> (Vec<String>, Vec<String>) {
    let Ok(resp) = st
        .http
        .get("http://supervisor/core/api/states")
        .bearer_auth(&st.sup_token)
        .send()
        .await
    else {
        return (vec![], vec![]);
    };
    let Ok(states) = resp.json::<Vec<Value>>().await else {
        return (vec![], vec![]);
    };
    let mut all = Vec::new();
    let mut active = Vec::new();
    for s in states {
        if let Some(eid) = s["entity_id"].as_str() {
            if eid.starts_with("assist_satellite.") {
                all.push(eid.to_string());
                if matches!(s["state"].as_str(), Some("processing" | "listening")) {
                    active.push(eid.to_string());
                }
            }
        }
    }
    (all, active)
}

async fn play_announce(st: &AppState, targets: &[String], media_id: &str) {
    if targets.is_empty() {
        return;
    }
    let _ = st
        .http
        .post("http://supervisor/core/api/services/assist_satellite/announce")
        .bearer_auth(&st.sup_token)
        .json(&json!({ "entity_id": targets, "media_id": media_id }))
        .send()
        .await;
}

async fn handle_conn(mut ha_stream: TcpStream, backend: Backend, st: Arc<AppState>) {
    let Ok(mut up_stream) =
        TcpStream::connect((backend.upstream_host.as_str(), backend.upstream_port)).await
    else {
        return;
    };
    let _ = ha_stream.set_nodelay(true);
    let _ = up_stream.set_nodelay(true);

    let (ha_r, mut ha_w) = ha_stream.into_split();
    let (up_r, mut up_w) = up_stream.into_split();
    let mut ha_buf = BufReader::new(ha_r);
    let mut up_buf = BufReader::new(up_r);

    let pcm = Arc::new(RwLock::new(Vec::<u8>::new()));
    let fmt = Arc::new(RwLock::new((16000u32, 2u16, 1u16)));

    let pcm_in = pcm.clone();
    let fmt_in = fmt.clone();
    let to_up = tokio::spawn(async move {
        while let Ok(Some((hdr, data, payload))) = read_pkt(&mut ha_buf).await {
            let ptype = hdr["type"].as_str().unwrap_or("");
            if ptype == "audio-start" {
                pcm_in.write().await.clear();
                if let Ok(d) = serde_json::from_slice::<Value>(&data) {
                    *fmt_in.write().await = (
                        d["rate"].as_u64().unwrap_or(16000) as u32,
                        d["width"].as_u64().unwrap_or(2) as u16,
                        d["channels"].as_u64().unwrap_or(1) as u16,
                    );
                }
            } else if ptype == "audio-chunk" {
                pcm_in.write().await.extend_from_slice(&payload);
            }
            if write_pkt(&mut up_w, ptype, &data, &payload).await.is_err() {
                break;
            }
        }
    });

    let to_ha = tokio::spawn(async move {
        while let Ok(Some((hdr, mut data, payload))) = read_pkt(&mut up_buf).await {
            let ptype = hdr["type"].as_str().unwrap_or("");
            if ptype == "transcript" {
                if let Ok(mut d) = serde_json::from_slice::<Value>(&data) {
                    let text = d["text"].as_str().unwrap_or("").to_string();
                    if st.announce_re.is_match(&text) {
                        let audio = pcm.read().await;
                        if !audio.is_empty() {
                            let (rate, width, channels) = *fmt.read().await;
                            let has_food = st.food_re.is_match(&text);
                            let use_builtin_bell = has_food && st.cfg.dinner_bell_media_id.trim().is_empty();
                            let wav = build_wav(&audio, rate, width, channels, &st.cfg, use_builtin_bell);
                            let cid = Uuid::new_v4().simple().to_string();
                            st.clips.write().await.insert(
                                cid.clone(),
                                Clip {
                                    wav,
                                    expires: Instant::now() + Duration::from_secs(st.cfg.ttl_seconds),
                                },
                            );
                            *st.latest_id.write().await = Some(cid.clone());
                            let st_bg = st.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                let (all_sats, _) = get_satellites(&st_bg).await;
                                if has_food && !st_bg.cfg.dinner_bell_media_id.trim().is_empty() {
                                    play_announce(&st_bg, &all_sats, &st_bg.cfg.dinner_bell_media_id).await;
                                    tokio::time::sleep(Duration::from_secs(2)).await;
                                }
                                let url = format!(
                                    "{}/clip/{}.wav?token={}",
                                    st_bg.cfg.ha_lan_url.trim_end_matches('/'),
                                    cid,
                                    st_bg.cfg.api_token
                                );
                                play_announce(&st_bg, &all_sats, &url).await;
                            });
                            d["text"] = json!("");
                            data = serde_json::to_vec(&d).unwrap_or(data);
                        }
                    } else if st.repeat_re.is_match(&text) {
                        let (all_sats, active_sats) = get_satellites(&st).await;
                        if let Some(cid) = st.latest_id.read().await.clone() {
                            if st.clips.read().await.contains_key(&cid) {
                                let st_bg = st.clone();
                                tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                    let targets = if active_sats.is_empty() { &all_sats } else { &active_sats };
                                    let url = format!(
                                        "{}/clip/{}.wav?token={}",
                                        st_bg.cfg.ha_lan_url.trim_end_matches('/'),
                                        cid,
                                        st_bg.cfg.api_token
                                    );
                                    play_announce(&st_bg, targets, &url).await;
                                });
                            }
                        }
                        d["text"] = json!("");
                        data = serde_json::to_vec(&d).unwrap_or(data);
                    }
                }
            }
            if write_pkt(&mut ha_w, ptype, &data, &payload).await.is_err() {
                break;
            }
        }
    });

    let _ = tokio::join!(to_up, to_ha);
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

async fn serve_wav(
    Path(clip_file): Path<String>,
    Query(q): Query<TokenQuery>,
    State(st): State<Arc<AppState>>,
) -> impl IntoResponse {
    if q.token.as_deref() != Some(st.cfg.api_token.as_str()) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    let raw_id = clip_file.trim_end_matches(".wav");
    let cid = if raw_id == "latest" {
        let Some(latest) = st.latest_id.read().await.clone() else {
            return (StatusCode::NOT_FOUND, "Expired").into_response();
        };
        latest
    } else {
        raw_id.to_string()
    };

    let clips = st.clips.read().await;
    let Some(clip) = clips.get(&cid) else {
        return (StatusCode::NOT_FOUND, "Expired").into_response();
    };
    if clip.expires <= Instant::now() {
        return (StatusCode::NOT_FOUND, "Expired").into_response();
    }
    ([(header::CONTENT_TYPE, "audio/wav")], clip.wav.clone()).into_response()
}

async fn resolve_lan_url(http: &reqwest::Client, sup_token: &str, configured: &str) -> String {
    let trimmed = configured.trim().trim_end_matches('/');
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Ok(resp) = http
        .get("http://supervisor/network/info")
        .bearer_auth(sup_token)
        .send()
        .await
    {
        if let Ok(json) = resp.json::<Value>().await {
            if let Some(ifaces) = json["data"]["interfaces"].as_array() {
                for iface in ifaces {
                    if iface["primary"].as_bool() == Some(true) {
                        if let Some(addrs) = iface["ipv4"]["address"].as_array() {
                            if let Some(cidr) = addrs.first().and_then(|v| v.as_str()) {
                                let ip = cidr.split('/').next().unwrap_or("");
                                if !ip.is_empty() {
                                    return format!("http://{}:8080", ip);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    "http://homeassistant.local:8080".to_string()
}

#[tokio::main]
async fn main() {
    let cfg_str = fs::read_to_string("/data/options.json").expect("options.json missing");
    let mut cfg: Config = serde_json::from_str(&cfg_str).expect("invalid options.json");
    let sup_token = env::var("SUPERVISOR_TOKEN").unwrap_or_default();
    let http = reqwest::Client::new();
    cfg.ha_lan_url = resolve_lan_url(&http, &sup_token, &cfg.ha_lan_url).await;
    println!("Wyoming Voice Cache serving clips at {}", cfg.ha_lan_url);

    let st = Arc::new(AppState {
        cfg: cfg.clone(),
        sup_token, http,
        clips: RwLock::new(HashMap::new()),
        latest_id: RwLock::new(None),
        announce_re: Regex::new(r"(?i)^\s*(tell everyone|announce)\b[,:\s]*").unwrap(),
        repeat_re: Regex::new(r"(?i)^\s*(repeat|repeat that|what did they say|say that again)[.!?]*\s*$").unwrap(),
        food_re: Regex::new(r"(?i)\b(dinner|lunch|breakfast|supper|brunch|food|eat|eating|pizza|tacos|burgers|pancakes|meal)\b").unwrap(),
    });

    let st_clean = st.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let now = Instant::now();
            let mut clips = st_clean.clips.write().await;
            clips.retain(|_, c| c.expires > now);
            let mut latest = st_clean.latest_id.write().await;
            if let Some(id) = latest.as_ref() {
                if !clips.contains_key(id) {
                    *latest = None;
                }
            }
        }
    });

    for b in cfg.backends {
        let st_b = st.clone();
        tokio::spawn(async move {
            let listener = TcpListener::bind(("0.0.0.0", b.listen_port)).await.unwrap();
            loop {
                if let Ok((sock, _)) = listener.accept().await {
                    tokio::spawn(handle_conn(sock, b.clone(), st_b.clone()));
                }
            }
        });
    }

    let app = Router::new()
        .route("/clip/:clip_file", get(serve_wav))
        .with_state(st);
    let http_listener = TcpListener::bind("0.0.0.0:8080").await.unwrap();
    axum::serve(http_listener, app).await.unwrap();
}