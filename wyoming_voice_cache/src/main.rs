mod audio;
mod config;
mod stt_bridge;

use crate::config::{ensure_api_token, resolve_lan_url, AppState, Backend, Clip, Config};
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env, fs,
    path::Path as FsPath,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::RwLock,
};
use uuid::Uuid;

pub(crate) async fn read_pkt<R: AsyncBufReadExt + AsyncReadExt + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<(Value, Vec<u8>, Vec<u8>)>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let mut hdr: Value = serde_json::from_str(&line).unwrap_or(json!({}));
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
    if let Some(Value::Object(inline)) = hdr.get("data").cloned() {
        let mut merged = Value::Object(inline);
        if let Ok(Value::Object(separate)) = serde_json::from_slice::<Value>(&data) {
            if let Some(merged_object) = merged.as_object_mut() {
                for (key, value) in separate {
                    merged_object.insert(key, value);
                }
            }
        }
        data = serde_json::to_vec(&merged).unwrap_or_default();
        if let Some(header_object) = hdr.as_object_mut() {
            header_object.remove("data");
        }
    }
    Ok(Some((hdr, data, payload)))
}

pub(crate) async fn write_pkt<W: AsyncWriteExt + Unpin>(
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

async fn store_clip(
    st: &AppState,
    text: &str,
    pcm: Vec<u8>,
    format: (u32, u16, u16),
    is_announce: bool,
    has_food: bool,
) -> String {
    let (rate, width, channels) = format;
    let cid = Uuid::new_v4().simple().to_string();
    let now = Instant::now();
    let timestamp_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    st.clips.write().await.insert(
        cid.clone(),
        Arc::new(Clip {
            id: cid.clone(),
            text: text.to_string(),
            is_announce,
            has_food,
            pcm,
            rate,
            width,
            channels,
            created_at: now,
            timestamp_epoch,
            expires: now + Duration::from_secs(st.cfg.ttl_seconds),
        }),
    );
    *st.latest_id.write().await = Some(cid.clone());
    if is_announce {
        *st.latest_announce_id.write().await = Some(cid.clone());
    }
    cid
}

pub(crate) async fn handle_transcript(
    st: &Arc<AppState>,
    text: &str,
    pcm: &[u8],
    format: (u32, u16, u16),
) -> bool {
    let is_announce = st.announce_re.is_match(text);
    let is_repeat = st.repeat_re.is_match(text);
    let mut blank = false;
    if !text.trim().is_empty() && !pcm.is_empty() {
        let (rate, width, channels) = format;
        let has_food = st.food_re.is_match(text);
        let stored_pcm = if is_announce {
            let offset = audio::detect_smart_offset(pcm, rate, width, channels, &st.cfg);
            pcm[offset..].to_vec()
        } else {
            pcm.to_vec()
        };
        if !stored_pcm.is_empty() {
            let cid = store_clip(st, text, stored_pcm, format, is_announce, has_food).await;
            if is_announce {
                let st_bg = st.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let (all_sats, _) = get_satellites(&st_bg).await;
                    let has_dinner_bell = !st_bg.cfg.dinner_bell_media_id.trim().is_empty();
                    if has_food && has_dinner_bell {
                        play_announce(&st_bg, &all_sats, &st_bg.cfg.dinner_bell_media_id).await;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    let with_fx = has_food && !has_dinner_bell;
                    let url = st_bg.build_clip_url(&cid, with_fx);
                    play_announce(&st_bg, &all_sats, &url).await;
                });
                blank = true;
            }
        }
    }
    if is_repeat {
        if let Some(clip) = st.get_latest_announce().await {
            let cid = clip.id.clone();
            let with_fx = clip.has_food && st.cfg.dinner_bell_media_id.trim().is_empty();
            let (all_sats, active_sats) = get_satellites(st).await;
            let st_bg = st.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let targets = if active_sats.is_empty() {
                    &all_sats
                } else {
                    &active_sats
                };
                let url = st_bg.build_clip_url(&cid, with_fx);
                play_announce(&st_bg, targets, &url).await;
            });
        }
        blank = true;
    }
    blank
}

async fn handle_conn(ha_stream: TcpStream, backend: Backend, st: Arc<AppState>) {
    let Ok(up_stream) =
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
                    let pcm_snapshot = pcm.read().await.clone();
                    let format = *fmt.read().await;
                    if handle_transcript(&st, &text, &pcm_snapshot, format).await {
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
    if st.cfg.api_token.is_empty() || q.token.as_deref() != Some(st.cfg.api_token.as_str()) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    let (raw_id, with_fx) = if let Some(id) = clip_file.strip_suffix("_fx.wav") {
        (id, true)
    } else if let Some(id) = clip_file.strip_suffix(".wav") {
        (id, false)
    } else {
        return (StatusCode::NOT_FOUND, "Expired").into_response();
    };

    let Some(clip) = st.get_clip(raw_id).await else {
        return (StatusCode::NOT_FOUND, "Expired").into_response();
    };
    let wav = audio::render_wav(
        &clip.pcm,
        clip.rate,
        clip.width,
        clip.channels,
        with_fx,
        &st.cfg,
    );
    ([(header::CONTENT_TYPE, "audio/wav")], wav).into_response()
}

async fn serve_clips(
    Query(q): Query<TokenQuery>,
    State(st): State<Arc<AppState>>,
) -> impl IntoResponse {
    if st.cfg.api_token.is_empty() || q.token.as_deref() != Some(st.cfg.api_token.as_str()) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    Json(st.list_active_clips_json().await).into_response()
}

#[tokio::main]
async fn main() {
    let cfg_str = fs::read_to_string("/data/options.json").expect("options.json missing");
    let mut cfg: Config = serde_json::from_str(&cfg_str).expect("invalid options.json");
    let sup_token = env::var("SUPERVISOR_TOKEN").unwrap_or_default();
    // The Supervisor proxy forwards X-Speech-Content only with this exact capitalisation.
    let http = reqwest::Client::builder()
        .http1_title_case_headers()
        .build()
        .expect("http client");
    ensure_api_token(
        &http,
        &sup_token,
        &mut cfg,
        FsPath::new("/data/generated_api_token"),
        FsPath::new("/data/options.json"),
    )
    .await;
    cfg.ha_lan_url = resolve_lan_url(&http, &sup_token, &cfg.ha_lan_url).await;
    println!("Wyoming Voice Cache serving clips at {}", cfg.ha_lan_url);

    let st = Arc::new(AppState {
        cfg: cfg.clone(),
        sup_token, http,
        clips: RwLock::new(HashMap::new()),
        latest_announce_id: RwLock::new(None),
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
            {
                let mut latest = st_clean.latest_id.write().await;
                if latest.as_ref().is_some_and(|id| !clips.contains_key(id)) {
                    *latest = None;
                }
            }
            {
                let mut latest_announce = st_clean.latest_announce_id.write().await;
                if latest_announce
                    .as_ref()
                    .is_some_and(|id| !clips.contains_key(id))
                {
                    *latest_announce = None;
                }
            }
        }
    });

    for b in cfg.backends {
        let label = format!("{}:{}", b.upstream_host, b.upstream_port);
        let st_announce = st.clone();
        tokio::spawn(async move {
            stt_bridge::announce_port(&st_announce, b.listen_port, &label).await;
        });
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

    let st_bridges = st.clone();
    tokio::spawn(async move {
        let running = Mutex::new(HashMap::new());
        let mut first_success = false;
        loop {
            if stt_bridge::refresh_bridges(&st_bridges, &running).await {
                first_success = true;
            }
            let delay = if first_success { 300 } else { 30 };
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    });

    let app = Router::new()
        .route("/clip/:clip_file", get(serve_wav))
        .route("/clips", get(serve_clips))
        .with_state(st);
    let http_listener = TcpListener::bind("0.0.0.0:8080").await.unwrap();
    axum::serve(http_listener, app).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_packet(hdr: &str, data: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut bytes = hdr.as_bytes().to_vec();
        bytes.push(b'\n');
        bytes.extend_from_slice(data);
        bytes.extend_from_slice(payload);
        bytes
    }

    #[tokio::test]
    async fn read_pkt_reads_data_section_only() {
        let data = br#"{"rate":16000}"#;
        let hdr = format!(r#"{{"type":"audio-start","data_length":{}}}"#, data.len());
        let bytes = make_packet(&hdr, data, &[]);
        let mut reader = tokio::io::BufReader::new(&bytes[..]);
        let (hdr, data, payload) = read_pkt(&mut reader).await.unwrap().unwrap();
        assert_eq!(hdr["type"], "audio-start");
        assert!(hdr.get("data").is_none());
        assert_eq!(
            serde_json::from_slice::<Value>(&data).unwrap(),
            json!({"rate": 16000})
        );
        assert!(payload.is_empty());
    }

    #[tokio::test]
    async fn read_pkt_reads_inline_data_object() {
        let bytes = b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000}}\n".to_vec();
        let mut reader = tokio::io::BufReader::new(&bytes[..]);
        let (hdr, data, payload) = read_pkt(&mut reader).await.unwrap().unwrap();
        assert_eq!(hdr["type"], "audio-start");
        assert!(hdr.get("data").is_none());
        assert_eq!(
            serde_json::from_slice::<Value>(&data).unwrap(),
            json!({"rate": 16000})
        );
        assert!(payload.is_empty());
    }

    #[tokio::test]
    async fn read_pkt_merges_inline_and_separate_data_with_separate_winning() {
        let separate = br#"{"language":"de","b":2}"#;
        let hdr = format!(
            r#"{{"type":"transcribe","data":{{"language":"en","a":1}},"data_length":{}}}"#,
            separate.len()
        );
        let bytes = make_packet(&hdr, separate, &[]);
        let mut reader = tokio::io::BufReader::new(&bytes[..]);
        let (hdr, data, payload) = read_pkt(&mut reader).await.unwrap().unwrap();
        assert_eq!(hdr["type"], "transcribe");
        assert!(hdr.get("data").is_none());
        assert_eq!(
            serde_json::from_slice::<Value>(&data).unwrap(),
            json!({"language": "de", "a": 1, "b": 2})
        );
        assert!(payload.is_empty());
    }

    #[tokio::test]
    async fn read_pkt_reads_payload_bytes() {
        let data = br#"{"rate":16000}"#;
        let payload = [0u8, 1, 2, 3, 255];
        let hdr = format!(
            r#"{{"type":"audio-chunk","data_length":{},"payload_length":{}}}"#,
            data.len(),
            payload.len()
        );
        let bytes = make_packet(&hdr, data, &payload);
        let mut reader = tokio::io::BufReader::new(&bytes[..]);
        let (hdr, data, read_payload) = read_pkt(&mut reader).await.unwrap().unwrap();
        assert_eq!(hdr["type"], "audio-chunk");
        assert_eq!(
            serde_json::from_slice::<Value>(&data).unwrap(),
            json!({"rate": 16000})
        );
        assert_eq!(read_payload, payload);
    }
}
