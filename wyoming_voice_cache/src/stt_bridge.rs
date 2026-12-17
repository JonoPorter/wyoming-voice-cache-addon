use crate::config::AppState;
use crate::{handle_transcript, read_pkt, write_pkt};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::{TcpListener, TcpStream},
    sync::RwLock,
};

const PORTS_PATH: &str = "/data/stt_bridge_ports.json";
const START_PORT: u16 = 10350;
const VOICE_CACHE_ATTRIBUTION_URL: &str = "https://github.com/JonoPorter/wyoming-voice-cache-addon";

struct DiscoveryHostnameState {
    hostname: Option<String>,
    failure_logged: bool,
}

static DISCOVERY_HOSTNAME: Mutex<DiscoveryHostnameState> = Mutex::new(DiscoveryHostnameState {
    hostname: None,
    failure_logged: false,
});
static ANNOUNCED_PORTS: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();

fn announced_ports() -> &'static Mutex<HashSet<u16>> {
    ANNOUNCED_PORTS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn build_discovery_json(hostname: &str, port: u16) -> Value {
    json!({
        "service": "wyoming",
        "config": {
            "uri": format!("tcp://{}:{}", hostname, port),
        },
    })
}

fn addon_hostname_from_info(info: &Value) -> Option<String> {
    info["data"]["hostname"]
        .as_str()
        .map(str::trim)
        .filter(|hostname| !hostname.is_empty())
        .map(str::to_string)
}

async fn fetch_addon_hostname(st: &AppState) -> Option<String> {
    let resp = st
        .http
        .get("http://supervisor/addons/self/info")
        .bearer_auth(&st.sup_token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let info = resp.json::<Value>().await.ok()?;
    addon_hostname_from_info(&info)
}

async fn addon_hostname(st: &AppState) -> Option<String> {
    {
        let state = DISCOVERY_HOSTNAME.lock().unwrap();
        if let Some(hostname) = &state.hostname {
            return Some(hostname.clone());
        }
    }
    let fetched = fetch_addon_hostname(st).await;
    let mut state = DISCOVERY_HOSTNAME.lock().unwrap();
    if let Some(hostname) = &state.hostname {
        return Some(hostname.clone());
    }
    match fetched {
        Some(hostname) => {
            state.hostname = Some(hostname.clone());
            Some(hostname)
        }
        None => {
            if !state.failure_logged {
                eprintln!(
                    "Could not fetch add-on hostname from Supervisor; skipping discovery announcements"
                );
                state.failure_logged = true;
            }
            None
        }
    }
}

pub async fn announce_port(st: &AppState, port: u16, label: &str) {
    let Some(hostname) = addon_hostname(st).await else {
        return;
    };
    {
        let mut announced = announced_ports().lock().unwrap();
        if !announced.insert(port) {
            return;
        }
    }
    let result = st
        .http
        .post("http://supervisor/discovery")
        .bearer_auth(&st.sup_token)
        .json(&build_discovery_json(&hostname, port))
        .send()
        .await;
    let announced = matches!(&result, Ok(resp) if resp.status().is_success());
    if !announced {
        // Release the claim so the next refresh retries this port.
        announced_ports().lock().unwrap().remove(&port);
    }
    match result {
        Ok(resp) if resp.status().is_success() => {
            println!(
                "Announced {} to Home Assistant as tcp://{}:{}",
                label, hostname, port
            );
        }
        Ok(resp) => {
            eprintln!(
                "Could not announce {} to Home Assistant: HTTP {}",
                label,
                resp.status().as_u16()
            );
        }
        Err(err) => {
            eprintln!("Could not announce {} to Home Assistant: {}", label, err);
        }
    }
}

#[derive(Clone, Debug)]
struct BridgeEntity {
    entity_id: String,
    friendly_name: String,
}

fn normalize_language(value: &str) -> String {
    value.trim().replace('_', "-").to_lowercase()
}

fn pick_language(requested: Option<&str>, supported: &[String]) -> Option<String> {
    if supported.is_empty() {
        return None;
    }
    let Some(requested) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Some(supported[0].clone());
    };
    let requested = normalize_language(requested);
    if let Some(exact) = supported
        .iter()
        .find(|supported| normalize_language(supported) == requested)
    {
        return Some(exact.clone());
    }
    let requested_part = requested.split('-').next().unwrap_or("");
    if let Some(base) = supported.iter().find(|supported| {
        normalize_language(supported)
            .split('-')
            .next()
            .unwrap_or("")
            == requested_part
    }) {
        return Some(base.clone());
    }
    Some(supported[0].clone())
}

fn speech_content_header(rate: u32, width: u16, channels: u16, language: &str) -> String {
    format!(
        "format=wav; codec=pcm; sample_rate={}; bit_rate={}; channel={}; language={}",
        rate,
        u32::from(width) * 8,
        channels,
        language
    )
}

fn is_bridge_candidate(entity_id: &str, friendly_name: &str) -> bool {
    entity_id.starts_with("stt.")
        && !friendly_name
            .trim_end()
            .to_lowercase()
            .ends_with("(voice cache)")
}

fn assign_ports(
    entity_ids: &[String],
    existing: &BTreeMap<String, u16>,
    reserved: &HashSet<u16>,
    start: u16,
) -> BTreeMap<String, u16> {
    let mut assigned = BTreeMap::new();
    let mut used: HashSet<u16> = existing.values().copied().collect();
    for entity_id in entity_ids {
        if let Some(&port) = existing.get(entity_id) {
            assigned.insert(entity_id.clone(), port);
        }
    }
    for entity_id in entity_ids {
        if assigned.contains_key(entity_id) {
            continue;
        }
        let mut candidate = u32::from(start);
        while candidate <= u32::from(u16::MAX) {
            let port = candidate as u16;
            if !reserved.contains(&port) && !used.contains(&port) {
                assigned.insert(entity_id.clone(), port);
                used.insert(port);
                break;
            }
            candidate += 1;
        }
    }
    assigned
}

fn merge_saved_ports(
    persisted: &BTreeMap<String, u16>,
    assigned: &BTreeMap<String, u16>,
) -> BTreeMap<String, u16> {
    let mut saved = persisted.clone();
    for (entity_id, port) in assigned {
        saved.insert(entity_id.clone(), *port);
    }
    saved
}

fn load_ports(path: &Path) -> BTreeMap<String, u16> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, u16>>(&raw).ok())
        .unwrap_or_default()
}

fn save_ports(path: &Path, ports: &BTreeMap<String, u16>) -> std::io::Result<()> {
    let raw = serde_json::to_vec_pretty(ports).map_err(std::io::Error::other)?;
    fs::write(path, raw)
}

fn build_info_json(friendly_name: &str, entity_id: &str, languages: &[String]) -> Value {
    let attribution = json!({
        "name": "Wyoming Voice Cache",
        "url": VOICE_CACHE_ATTRIBUTION_URL,
    });
    json!({
        "asr": [{
            "name": format!("{} (Voice Cache)", friendly_name),
            "description": format!("{} through Wyoming Voice Cache", friendly_name),
            "attribution": attribution.clone(),
            "installed": true,
            "version": env!("CARGO_PKG_VERSION"),
            "models": [{
                "name": entity_id,
                "description": friendly_name,
                "attribution": attribution,
                "installed": true,
                "version": Value::Null,
                "languages": languages,
            }],
        }]
    })
}

async fn fetch_stt_entities(st: &AppState) -> Option<Vec<BridgeEntity>> {
    let resp = st
        .http
        .get("http://supervisor/core/api/states")
        .bearer_auth(&st.sup_token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let states = resp.json::<Vec<Value>>().await.ok()?;
    let mut entities = Vec::new();
    for state in states {
        let Some(entity_id) = state["entity_id"].as_str() else {
            continue;
        };
        let friendly_name = state["attributes"]["friendly_name"]
            .as_str()
            .unwrap_or(entity_id);
        if is_bridge_candidate(entity_id, friendly_name) {
            entities.push(BridgeEntity {
                entity_id: entity_id.to_string(),
                friendly_name: friendly_name.to_string(),
            });
        }
    }
    Some(entities)
}

async fn fetch_languages(st: &AppState, entity_id: &str) -> Vec<String> {
    let url = format!("http://supervisor/core/api/stt/{}", entity_id);
    let resp = match st.http.get(&url).bearer_auth(&st.sup_token).send().await {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("STT metadata for {} failed: {}", entity_id, err);
            return Vec::new();
        }
    };
    let status = resp.status();
    if !status.is_success() {
        eprintln!(
            "STT metadata for {} failed: HTTP {}",
            entity_id,
            status.as_u16()
        );
        return Vec::new();
    }
    match resp.json::<Value>().await {
        Ok(metadata) => metadata["languages"]
            .as_array()
            .map(|languages| {
                languages
                    .iter()
                    .filter_map(|language| language.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        Err(err) => {
            eprintln!(
                "STT metadata for {} returned invalid JSON (HTTP {}): {}",
                entity_id,
                status.as_u16(),
                err
            );
            Vec::new()
        }
    }
}

async fn transcribe_with_ha(
    st: &AppState,
    entity_id: &str,
    pcm: &[u8],
    format: (u32, u16, u16),
    language: &str,
) -> Option<String> {
    let (rate, width, channels) = format;
    let url = format!("http://supervisor/core/api/stt/{}", entity_id);
    let header = speech_content_header(rate, width, channels, language);
    let resp = st
        .http
        .post(&url)
        .bearer_auth(&st.sup_token)
        .header("X-Speech-Content", header)
        .timeout(Duration::from_secs(60))
        .body(pcm.to_vec())
        .send()
        .await;
    let resp = match resp {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("STT request for {} failed: {}", entity_id, err);
            return None;
        }
    };
    let status = resp.status();
    if !status.is_success() {
        eprintln!(
            "STT request for {} failed: HTTP {}",
            entity_id,
            status.as_u16()
        );
        return None;
    }
    let body = match resp.json::<Value>().await {
        Ok(body) => body,
        Err(err) => {
            eprintln!(
                "STT request for {} returned invalid JSON (HTTP {}): {}",
                entity_id,
                status.as_u16(),
                err
            );
            return None;
        }
    };
    if body["result"].as_str() == Some("success") {
        Some(body["text"].as_str().unwrap_or("").to_string())
    } else {
        eprintln!(
            "STT request for {} failed: result {} (HTTP {})",
            entity_id,
            body["result"].as_str().unwrap_or("unknown"),
            status.as_u16()
        );
        None
    }
}

async fn ensure_languages(
    st: &AppState,
    entity_id: &str,
    languages: &RwLock<Vec<String>>,
) -> Vec<String> {
    {
        let current = languages.read().await;
        if !current.is_empty() {
            return current.clone();
        }
    }
    let fetched = fetch_languages(st, entity_id).await;
    if fetched.is_empty() {
        return Vec::new();
    }
    let mut current = languages.write().await;
    if current.is_empty() {
        *current = fetched;
    }
    current.clone()
}

async fn handle_bridge_conn(
    sock: TcpStream,
    st: Arc<AppState>,
    entity_id: String,
    friendly_name: String,
    languages: Arc<RwLock<Vec<String>>>,
) {
    let _ = sock.set_nodelay(true);
    let (read_half, mut write_half) = sock.into_split();
    let mut reader = BufReader::new(read_half);
    let mut pcm = Vec::new();
    let mut format = (16000u32, 2u16, 1u16);
    let mut requested_language: Option<String> = None;

    while let Ok(Some((hdr, data, payload))) = read_pkt(&mut reader).await {
        let ptype = hdr["type"].as_str().unwrap_or("");
        match ptype {
            "describe" => {
                let current_languages = ensure_languages(&st, &entity_id, &languages).await;
                let info = build_info_json(&friendly_name, &entity_id, &current_languages);
                let info_data = serde_json::to_vec(&info).unwrap_or_default();
                if write_pkt(&mut write_half, "info", &info_data, &[])
                    .await
                    .is_err()
                {
                    break;
                }
            }
            "ping" => {
                if write_pkt(&mut write_half, "pong", &data, &[])
                    .await
                    .is_err()
                {
                    break;
                }
            }
            "transcribe" => {
                if let Ok(d) = serde_json::from_slice::<Value>(&data) {
                    requested_language = d["language"].as_str().map(str::to_string);
                }
            }
            "audio-start" => {
                pcm.clear();
                if let Ok(d) = serde_json::from_slice::<Value>(&data) {
                    format = (
                        d["rate"].as_u64().unwrap_or(16000) as u32,
                        d["width"].as_u64().unwrap_or(2) as u16,
                        d["channels"].as_u64().unwrap_or(1) as u16,
                    );
                }
            }
            "audio-chunk" => {
                pcm.extend_from_slice(&payload);
            }
            "audio-stop" => {
                let current_languages = ensure_languages(&st, &entity_id, &languages).await;
                let picked = pick_language(requested_language.as_deref(), &current_languages);
                let language = picked
                    .as_deref()
                    .or(requested_language.as_deref())
                    .unwrap_or("en");
                let text = transcribe_with_ha(&st, &entity_id, &pcm, format, language).await;
                let reply_text = match text {
                    Some(text) => {
                        if handle_transcript(&st, &text, &pcm, format).await {
                            String::new()
                        } else {
                            text
                        }
                    }
                    None => String::new(),
                };
                let reply = serde_json::to_vec(&json!({ "text": reply_text })).unwrap_or_default();
                if write_pkt(&mut write_half, "transcript", &reply, &[])
                    .await
                    .is_err()
                {
                    break;
                }
                pcm.clear();
                requested_language = None;
            }
            _ => {}
        }
    }
}

async fn serve_bridge(
    listener: TcpListener,
    st: Arc<AppState>,
    entity_id: String,
    friendly_name: String,
    languages: Arc<RwLock<Vec<String>>>,
) {
    loop {
        if let Ok((sock, _)) = listener.accept().await {
            let st_conn = st.clone();
            let entity = entity_id.clone();
            let friendly = friendly_name.clone();
            let langs = languages.clone();
            tokio::spawn(handle_bridge_conn(sock, st_conn, entity, friendly, langs));
        }
    }
}

pub async fn refresh_bridges(st: &Arc<AppState>, running: &Mutex<HashMap<String, u16>>) -> bool {
    for backend in &st.cfg.backends {
        let label = format!("{}:{}", backend.upstream_host, backend.upstream_port);
        announce_port(st, backend.listen_port, &label).await;
    }
    let Some(entities) = fetch_stt_entities(st).await else {
        return false;
    };
    let entity_ids: Vec<String> = entities
        .iter()
        .map(|entity| entity.entity_id.clone())
        .collect();
    let reserved: HashSet<u16> = st
        .cfg
        .backends
        .iter()
        .map(|backend| backend.listen_port)
        .collect();
    let persisted = load_ports(Path::new(PORTS_PATH));
    let running_snapshot = running.lock().unwrap().clone();
    let mut existing = persisted.clone();
    existing.extend(running_snapshot);
    let assigned = assign_ports(&entity_ids, &existing, &reserved, START_PORT);
    let saved = merge_saved_ports(&persisted, &assigned);
    if saved != persisted {
        if let Err(err) = save_ports(Path::new(PORTS_PATH), &saved) {
            eprintln!("Could not save STT bridge ports: {}", err);
        }
    }

    for entity in entities {
        let already_running = running.lock().unwrap().contains_key(&entity.entity_id);
        if already_running {
            continue;
        }
        let Some(&port) = assigned.get(&entity.entity_id) else {
            continue;
        };
        let languages = Arc::new(RwLock::new(fetch_languages(st, &entity.entity_id).await));
        let listener = match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!(
                    "Could not bind STT bridge for {} on port {}: {}",
                    entity.entity_id, port, err
                );
                continue;
            }
        };
        {
            let mut running_map = running.lock().unwrap();
            if running_map.contains_key(&entity.entity_id) {
                continue;
            }
            running_map.insert(entity.entity_id.clone(), port);
        }
        println!(
            "Voice Cache bridge for {} on port {}",
            entity.entity_id, port
        );
        let st_bridge = st.clone();
        tokio::spawn(serve_bridge(
            listener,
            st_bridge,
            entity.entity_id,
            entity.friendly_name,
            languages,
        ));
    }
    let running_ports: Vec<(String, u16)> = running
        .lock()
        .unwrap()
        .iter()
        .map(|(entity_id, port)| (entity_id.clone(), *port))
        .collect();
    for (entity_id, port) in running_ports {
        announce_port(st, port, &entity_id).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn pick_language_matches_exact_part_and_falls_back() {
        let supported = strings(&["en_US", "de-DE"]);
        assert_eq!(
            pick_language(Some("EN-us"), &supported),
            Some("en_US".to_string())
        );
        assert_eq!(
            pick_language(Some("de"), &supported),
            Some("de-DE".to_string())
        );
        assert_eq!(
            pick_language(Some("fr-CA"), &supported),
            Some("en_US".to_string())
        );
        assert_eq!(pick_language(None, &supported), Some("en_US".to_string()));
        assert_eq!(pick_language(Some("en"), &[]), None);
    }

    #[test]
    fn speech_content_header_formats_metadata() {
        assert_eq!(
            speech_content_header(16000, 2, 1, "en"),
            "format=wav; codec=pcm; sample_rate=16000; bit_rate=16; channel=1; language=en"
        );
        assert_eq!(
            speech_content_header(48000, 4, 2, "en-US"),
            "format=wav; codec=pcm; sample_rate=48000; bit_rate=32; channel=2; language=en-US"
        );
    }

    #[test]
    fn is_bridge_candidate_skips_non_stt_and_own_bridges() {
        assert!(is_bridge_candidate("stt.onnx_asr", "ONNX ASR"));
        assert!(!is_bridge_candidate("assist_satellite.kitchen", "Kitchen"));
        assert!(!is_bridge_candidate(
            "stt.onnx_asr",
            "ONNX ASR (voice cache)"
        ));
        assert!(!is_bridge_candidate(
            "stt.onnx_asr",
            "ONNX ASR (VOICE CACHE)  "
        ));
    }

    #[test]
    fn assign_ports_keeps_existing_skips_reserved_and_allocates_next() {
        let existing = BTreeMap::from([
            ("stt.a".to_string(), 10352u16),
            ("stt.old".to_string(), 10350u16),
        ]);
        let reserved = HashSet::from([10351u16]);
        let ids = strings(&["stt.a", "stt.b", "stt.c"]);
        let assigned = assign_ports(&ids, &existing, &reserved, 10350);
        assert_eq!(assigned.get("stt.a"), Some(&10352));
        assert_eq!(assigned.get("stt.b"), Some(&10353));
        assert_eq!(assigned.get("stt.c"), Some(&10354));
        assert!(!assigned.contains_key("stt.old"));
    }

    #[test]
    fn assign_ports_does_not_reuse_missing_entity_port() {
        let existing = BTreeMap::from([("stt.missing".to_string(), 10350u16)]);
        let reserved = HashSet::new();
        let assigned = assign_ports(&strings(&["stt.new"]), &existing, &reserved, 10350);
        assert_eq!(assigned.get("stt.new"), Some(&10351));
        let saved = merge_saved_ports(&existing, &assigned);
        assert_eq!(saved.get("stt.missing"), Some(&10350));
        assert_eq!(saved.get("stt.new"), Some(&10351));
    }

    #[test]
    fn saved_port_file_keeps_missing_entity_port() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("wvc-missing-ports-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stt_bridge_ports.json");
        let persisted = BTreeMap::from([("stt.missing".to_string(), 10350u16)]);
        save_ports(&path, &persisted).unwrap();
        let assigned = assign_ports(&strings(&["stt.new"]), &persisted, &HashSet::new(), 10350);
        let saved = merge_saved_ports(&persisted, &assigned);
        save_ports(&path, &saved).unwrap();
        let reloaded = load_ports(&path);
        assert_eq!(reloaded.get("stt.missing"), Some(&10350));
        assert_eq!(reloaded.get("stt.new"), Some(&10351));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn assign_ports_is_stable_when_order_changes() {
        let reserved = HashSet::new();
        let first = assign_ports(
            &strings(&["stt.a", "stt.b"]),
            &BTreeMap::new(),
            &reserved,
            10350,
        );
        let second = assign_ports(&strings(&["stt.b", "stt.a"]), &first, &reserved, 10350);
        assert_eq!(first, second);
    }

    #[test]
    fn info_json_has_asr_and_model_fields() {
        let info = build_info_json("ONNX ASR", "stt.onnx_asr", &strings(&["en", "de"]));
        let asr = &info["asr"][0];
        assert_eq!(asr["name"], "ONNX ASR (Voice Cache)");
        assert_eq!(asr["description"], "ONNX ASR through Wyoming Voice Cache");
        assert_eq!(asr["attribution"]["name"], "Wyoming Voice Cache");
        assert_eq!(
            asr["attribution"]["url"],
            "https://github.com/JonoPorter/wyoming-voice-cache-addon"
        );
        assert_eq!(asr["installed"], true);
        assert_eq!(asr["version"], env!("CARGO_PKG_VERSION"));
        let model = &asr["models"][0];
        assert_eq!(model["name"], "stt.onnx_asr");
        assert_eq!(model["description"], "ONNX ASR");
        assert_eq!(model["attribution"], asr["attribution"]);
        assert_eq!(model["installed"], true);
        assert!(model["version"].is_null());
        assert_eq!(model["languages"], json!(["en", "de"]));
    }

    #[test]
    fn discovery_json_has_wyoming_uri() {
        assert_eq!(
            build_discovery_json("wyoming_voice_cache", 10350),
            json!({
                "service": "wyoming",
                "config": { "uri": "tcp://wyoming_voice_cache:10350" }
            })
        );
    }

    #[test]
    fn port_map_saves_and_loads_round_trip() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("wvc-ports-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stt_bridge_ports.json");
        assert!(load_ports(&path).is_empty());
        let ports = BTreeMap::from([
            ("stt.a".to_string(), 10350u16),
            ("stt.b".to_string(), 10352u16),
        ]);
        save_ports(&path, &ports).unwrap();
        assert_eq!(load_ports(&path), ports);
        fs::remove_dir_all(&dir).unwrap();
    }
}
