use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, path::Path, sync::Arc, time::Instant};
use tokio::sync::RwLock;
use uuid::Uuid;

const OLD_EXAMPLE_LAN_URL: &str = "http://192.168.1.100:8080";
const PLACEHOLDER_API_TOKEN: &str = "change-me-to-a-random-secret";
const DEFAULT_HOST_PORT: u16 = 18765;

fn default_triangle_base_freq() -> f64 {
    2150.0
}

fn default_triangle_duration_ms() -> u64 {
    1500
}

fn default_triangle_volume() -> u32 {
    50
}

fn default_ttl_seconds() -> u64 {
    300
}

fn default_min_trim_ms() -> usize {
    450
}

fn default_max_trim_ms() -> usize {
    1800
}

fn default_fallback_trim_ms() -> usize {
    1000
}

fn default_silence_rms_threshold() -> f64 {
    450.0
}

#[derive(Deserialize, Clone, Debug)]
pub struct Backend {
    pub listen_port: u16,
    pub upstream_host: String,
    pub upstream_port: u16,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Config {
    #[serde(default)]
    pub ha_lan_url: String,
    #[serde(default)]
    pub dinner_bell_media_id: String,
    #[serde(default = "default_triangle_base_freq")]
    pub triangle_base_freq: f64,
    #[serde(default = "default_triangle_duration_ms")]
    pub triangle_duration_ms: u64,
    #[serde(default = "default_triangle_volume")]
    pub triangle_volume: u32,
    #[serde(default = "default_ttl_seconds")]
    pub ttl_seconds: u64,
    #[serde(default = "default_min_trim_ms")]
    pub min_trim_ms: usize,
    #[serde(default = "default_max_trim_ms")]
    pub max_trim_ms: usize,
    #[serde(default = "default_fallback_trim_ms")]
    pub fallback_trim_ms: usize,
    #[serde(default = "default_silence_rms_threshold")]
    pub silence_rms_threshold: f64,
    #[serde(default)]
    pub api_token: String,
    #[serde(default)]
    pub backends: Vec<Backend>,
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub id: String,
    pub text: String,
    pub is_announce: bool,
    pub has_food: bool,
    pub pcm: Vec<u8>,
    pub rate: u32,
    pub width: u16,
    pub channels: u16,
    pub created_at: Instant,
    #[allow(dead_code)]
    pub timestamp_epoch: u64,
    pub expires: Instant,
}

impl Clip {
    #[allow(dead_code)]
    pub fn duration_ms(&self) -> u64 {
        let bytes_per_sec = self.rate as u64 * self.width as u64 * self.channels as u64;
        (self.pcm.len() as u64 * 1000)
            .checked_div(bytes_per_sec)
            .unwrap_or(0)
    }
}

pub struct AppState {
    pub cfg: Config,
    pub sup_token: String,
    pub http: reqwest::Client,
    pub clips: RwLock<HashMap<String, Arc<Clip>>>,
    pub latest_announce_id: RwLock<Option<String>>,
    pub latest_id: RwLock<Option<String>>,
    pub announce_re: Regex,
    pub repeat_re: Regex,
    pub food_re: Regex,
}

fn clip_url(base: &str, id: &str, with_fx: bool, token: &str) -> String {
    let base = base.trim_end_matches('/');
    let suffix = if with_fx { "_fx.wav" } else { ".wav" };
    format!("{}/clip/{}{}?token={}", base, id, suffix, token)
}

impl AppState {
    pub fn build_clip_url(&self, id: &str, with_fx: bool) -> String {
        clip_url(&self.cfg.ha_lan_url, id, with_fx, &self.cfg.api_token)
    }

    pub async fn get_clip(&self, id: &str) -> Option<Arc<Clip>> {
        let clips = self.clips.read().await;
        if id == "latest" {
            if let Some(ref aid) = *self.latest_announce_id.read().await {
                if let Some(clip) = clips.get(aid) {
                    if clip.expires > Instant::now() {
                        return Some(clip.clone());
                    }
                }
            }
            if let Some(ref lid) = *self.latest_id.read().await {
                if let Some(clip) = clips.get(lid) {
                    if clip.expires > Instant::now() {
                        return Some(clip.clone());
                    }
                }
            }
            None
        } else {
            clips
                .get(id)
                .filter(|c| c.expires > Instant::now())
                .cloned()
        }
    }

    pub async fn get_latest_announce(&self) -> Option<Arc<Clip>> {
        let clips = self.clips.read().await;
        if let Some(ref aid) = *self.latest_announce_id.read().await {
            if let Some(clip) = clips.get(aid) {
                if clip.expires > Instant::now() {
                    return Some(clip.clone());
                }
            }
        }
        clips
            .values()
            .filter(|c| c.is_announce && c.expires > Instant::now())
            .max_by_key(|c| c.created_at)
            .cloned()
    }

    pub async fn list_active_clips_json(&self) -> Value {
        let now = Instant::now();
        let clips = self.clips.read().await;
        let mut active: Vec<Arc<Clip>> = clips
            .values()
            .filter(|c| c.expires > now)
            .cloned()
            .collect();
        active.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        let items: Vec<Value> = active
            .into_iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "text": c.text,
                    "is_announce": c.is_announce,
                    "has_food": c.has_food,
                    "age_seconds": now.saturating_duration_since(c.created_at).as_secs(),
                    "clean_url": self.build_clip_url(&c.id, false),
                    "fx_url": self.build_clip_url(&c.id, true),
                })
            })
            .collect();
        json!({ "clips": items })
    }
}

fn trim_lan_url(value: &str) -> &str {
    value.trim().trim_end_matches('/')
}

pub fn is_auto_lan_url(configured: &str) -> bool {
    let trimmed = trim_lan_url(configured);
    trimmed.is_empty() || trimmed == OLD_EXAMPLE_LAN_URL
}

pub fn primary_ipv4_from_network_info(info: &Value) -> Option<String> {
    let ifaces = info["data"]["interfaces"].as_array()?;
    for iface in ifaces {
        if iface["primary"].as_bool() == Some(true) {
            if let Some(addrs) = iface["ipv4"]["address"].as_array() {
                if let Some(cidr) = addrs.first().and_then(|v| v.as_str()) {
                    let ip = cidr.split('/').next().unwrap_or("");
                    if !ip.is_empty() {
                        return Some(ip.to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn host_port_from_addon_info(info: &Value) -> Option<u16> {
    info["data"]["network"]["8080/tcp"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
}

async fn fetch_host_port(http: &reqwest::Client, sup_token: &str) -> Option<u16> {
    let resp = http
        .get("http://supervisor/addons/self/info")
        .bearer_auth(sup_token)
        .send()
        .await
        .ok()?;
    let info = resp.json::<Value>().await.ok()?;
    host_port_from_addon_info(&info)
}

async fn fetch_primary_ipv4(http: &reqwest::Client, sup_token: &str) -> Option<String> {
    let resp = http
        .get("http://supervisor/network/info")
        .bearer_auth(sup_token)
        .send()
        .await
        .ok()?;
    let info = resp.json::<Value>().await.ok()?;
    primary_ipv4_from_network_info(&info)
}

pub async fn resolve_lan_url(http: &reqwest::Client, sup_token: &str, configured: &str) -> String {
    if !is_auto_lan_url(configured) {
        return trim_lan_url(configured).to_string();
    }
    let port = fetch_host_port(http, sup_token)
        .await
        .unwrap_or(DEFAULT_HOST_PORT);
    match fetch_primary_ipv4(http, sup_token).await {
        Some(ip) => format!("http://{}:{}", ip, port),
        None => format!("http://homeassistant.local:{}", port),
    }
}

fn is_placeholder_api_token(token: &str) -> bool {
    let trimmed = token.trim();
    trimmed.is_empty() || trimmed == PLACEHOLDER_API_TOKEN
}

fn generate_api_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub fn resolve_api_token(cfg: &mut Config, generated_token_path: &Path) -> Option<String> {
    if !is_placeholder_api_token(&cfg.api_token) {
        return None;
    }
    let existing = fs::read_to_string(generated_token_path)
        .ok()
        .map(|contents| contents.trim().to_string())
        .filter(|contents| !contents.is_empty());
    let token = match existing {
        Some(token) => token,
        None => {
            let token = generate_api_token();
            if let Err(err) = fs::write(generated_token_path, &token) {
                println!(
                    "Could not write generated api_token to {}: {}",
                    generated_token_path.display(),
                    err
                );
            }
            token
        }
    };
    cfg.api_token = token.clone();
    Some(token)
}

fn options_payload_with_token(options_path: &Path, token: &str) -> Option<Value> {
    let raw = fs::read_to_string(options_path).ok()?;
    let mut options: Value = serde_json::from_str(&raw).ok()?;
    if !options.is_object() {
        return None;
    }
    options["api_token"] = json!(token);
    Some(json!({ "options": options }))
}

pub async fn post_api_token_to_options(
    http: &reqwest::Client,
    sup_token: &str,
    options_path: &Path,
    token: &str,
) -> bool {
    let Some(payload) = options_payload_with_token(options_path, token) else {
        return false;
    };
    let Ok(resp) = http
        .post("http://supervisor/addons/self/options")
        .bearer_auth(sup_token)
        .json(&payload)
        .send()
        .await
    else {
        return false;
    };
    resp.status().is_success()
}

pub async fn ensure_api_token(
    http: &reqwest::Client,
    sup_token: &str,
    cfg: &mut Config,
    generated_token_path: &Path,
    options_path: &Path,
) {
    let Some(token) = resolve_api_token(cfg, generated_token_path) else {
        return;
    };
    if post_api_token_to_options(http, sup_token, options_path, &token).await {
        println!("Generated api_token and saved it to the add-on Configuration tab");
    } else {
        println!(
            "Generated api_token: {} (could not save it to the add-on options; it is kept in /data/generated_api_token)",
            token
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_options_json_loads_with_triangle_defaults() {
        let raw = r#"{
            "ha_lan_url": "http://192.168.1.100:8080",
            "dinner_bell_media_id": "",
            "ttl_seconds": 300,
            "min_trim_ms": 450,
            "max_trim_ms": 1800,
            "fallback_trim_ms": 1000,
            "silence_rms_threshold": 450,
            "api_token": "secret",
            "backends": [
                { "listen_port": 10301, "upstream_host": "core-whisper", "upstream_port": 10300 }
            ]
        }"#;
        let cfg: Config = serde_json::from_str(raw).expect("minimal options should deserialize");
        assert_eq!(cfg.triangle_base_freq, 2150.0);
        assert_eq!(cfg.triangle_duration_ms, 1500);
        assert_eq!(cfg.triangle_volume, 50);
        assert_eq!(cfg.backends.len(), 1);
        assert_eq!(cfg.api_token, "secret");
    }

    #[test]
    fn clip_url_always_includes_token_and_fx_suffix() {
        assert_eq!(
            clip_url("http://home.local:8080/", "abc", false, "tok"),
            "http://home.local:8080/clip/abc.wav?token=tok"
        );
        assert_eq!(
            clip_url("http://home.local:8080", "abc", true, "tok"),
            "http://home.local:8080/clip/abc_fx.wav?token=tok"
        );
        assert_eq!(
            clip_url("http://home.local:8080", "abc", false, ""),
            "http://home.local:8080/clip/abc.wav?token="
        );
    }

    fn test_config() -> Config {
        Config {
            ha_lan_url: "http://home.local:8080".to_string(),
            dinner_bell_media_id: String::new(),
            triangle_base_freq: 2150.0,
            triangle_duration_ms: 1500,
            triangle_volume: 50,
            ttl_seconds: 300,
            min_trim_ms: 450,
            max_trim_ms: 1800,
            fallback_trim_ms: 1000,
            silence_rms_threshold: 450.0,
            api_token: "tok".to_string(),
            backends: Vec::new(),
        }
    }

    fn test_state() -> AppState {
        AppState {
            cfg: test_config(),
            sup_token: String::new(),
            http: reqwest::Client::new(),
            clips: RwLock::new(HashMap::new()),
            latest_announce_id: RwLock::new(None),
            latest_id: RwLock::new(None),
            announce_re: Regex::new(r"(?i)^\s*(tell everyone|announce)\b[,:\s]*").unwrap(),
            repeat_re: Regex::new(r"(?i)^\s*(repeat|repeat that|what did they say|say that again)[.!?]*\s*$").unwrap(),
            food_re: Regex::new(r"(?i)\b(dinner|lunch|breakfast|supper|brunch|food|eat|eating|pizza|tacos|burgers|pancakes|meal)\b").unwrap(),
        }
    }

    async fn insert_clip(
        st: &AppState,
        id: &str,
        is_announce: bool,
        created_at: Instant,
        expires: Instant,
    ) {
        st.clips.write().await.insert(
            id.to_string(),
            Arc::new(Clip {
                id: id.to_string(),
                text: format!("text {id}"),
                is_announce,
                has_food: false,
                pcm: vec![1, 2, 3, 4],
                rate: 16000,
                width: 2,
                channels: 1,
                created_at,
                timestamp_epoch: 0,
                expires,
            }),
        );
    }

    #[tokio::test]
    async fn get_latest_announce_ignores_newer_non_announce() {
        let st = test_state();
        let now = Instant::now();
        insert_clip(
            &st,
            "ann",
            true,
            now - std::time::Duration::from_secs(10),
            now + std::time::Duration::from_secs(300),
        )
        .await;
        insert_clip(
            &st,
            "cmd",
            false,
            now - std::time::Duration::from_secs(1),
            now + std::time::Duration::from_secs(300),
        )
        .await;
        *st.latest_announce_id.write().await = Some("ann".to_string());
        *st.latest_id.write().await = Some("cmd".to_string());
        let clip = st
            .get_latest_announce()
            .await
            .expect("announcement should be found");
        assert_eq!(clip.id, "ann");
    }

    #[tokio::test]
    async fn get_latest_announce_ignores_expired_announcement() {
        let st = test_state();
        let now = Instant::now();
        insert_clip(
            &st,
            "old",
            true,
            now - std::time::Duration::from_secs(400),
            now - std::time::Duration::from_secs(1),
        )
        .await;
        *st.latest_announce_id.write().await = Some("old".to_string());
        assert!(st.get_latest_announce().await.is_none());
    }

    #[tokio::test]
    async fn get_clip_latest_prefers_latest_announcement() {
        let st = test_state();
        let now = Instant::now();
        insert_clip(
            &st,
            "ann",
            true,
            now - std::time::Duration::from_secs(10),
            now + std::time::Duration::from_secs(300),
        )
        .await;
        insert_clip(
            &st,
            "cmd",
            false,
            now - std::time::Duration::from_secs(1),
            now + std::time::Duration::from_secs(300),
        )
        .await;
        *st.latest_announce_id.write().await = Some("ann".to_string());
        *st.latest_id.write().await = Some("cmd".to_string());
        let clip = st
            .get_clip("latest")
            .await
            .expect("latest clip should be found");
        assert_eq!(clip.id, "ann");
    }

    #[tokio::test]
    async fn list_active_clips_json_newest_first_skips_expired_with_urls() {
        let st = test_state();
        let now = Instant::now();
        insert_clip(
            &st,
            "older",
            false,
            now - std::time::Duration::from_secs(30),
            now + std::time::Duration::from_secs(300),
        )
        .await;
        insert_clip(
            &st,
            "newer",
            true,
            now - std::time::Duration::from_secs(5),
            now + std::time::Duration::from_secs(300),
        )
        .await;
        insert_clip(
            &st,
            "gone",
            false,
            now - std::time::Duration::from_secs(400),
            now - std::time::Duration::from_secs(1),
        )
        .await;

        let value = st.list_active_clips_json().await;
        let clips = value["clips"].as_array().expect("clips array");
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0]["id"], "newer");
        assert_eq!(clips[1]["id"], "older");
        assert_eq!(
            clips[0]["clean_url"],
            "http://home.local:8080/clip/newer.wav?token=tok"
        );
        assert_eq!(
            clips[0]["fx_url"],
            "http://home.local:8080/clip/newer_fx.wav?token=tok"
        );
        assert!(clips[0]["age_seconds"].is_u64());
    }

    #[test]
    fn is_auto_lan_url_treats_empty_and_old_example_as_auto() {
        assert!(is_auto_lan_url(""));
        assert!(is_auto_lan_url("   "));
        assert!(is_auto_lan_url("http://192.168.1.100:8080"));
        assert!(is_auto_lan_url(" http://192.168.1.100:8080/ "));
        assert!(!is_auto_lan_url("http://192.168.1.50:18765"));
        assert!(!is_auto_lan_url("http://homeassistant.local:18765"));
    }

    #[test]
    fn primary_ipv4_from_network_info_reads_primary_interface() {
        let info = json!({
            "data": {
                "interfaces": [
                    {"primary": false, "ipv4": {"address": ["10.0.0.2/24"]}},
                    {"primary": true, "ipv4": {"address": ["192.168.1.25/24"]}}
                ]
            }
        });
        assert_eq!(
            primary_ipv4_from_network_info(&info),
            Some("192.168.1.25".to_string())
        );
        assert_eq!(primary_ipv4_from_network_info(&json!({})), None);
    }

    #[test]
    fn host_port_from_addon_info_reads_port_and_handles_null() {
        let info = json!({"data": {"network": {"8080/tcp": 18765}}});
        assert_eq!(host_port_from_addon_info(&info), Some(18765));
        let disabled = json!({"data": {"network": {"8080/tcp": null}}});
        assert_eq!(host_port_from_addon_info(&disabled), None);
        assert_eq!(host_port_from_addon_info(&json!({"data": {}})), None);
    }

    fn temp_token_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("wvc-test-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn empty_and_placeholder_api_token_are_replaced_with_64_hex_chars() {
        for configured in ["", "   ", "change-me-to-a-random-secret"] {
            let dir = temp_token_dir();
            let token_path = dir.join("generated_api_token");
            let mut cfg = test_config();
            cfg.api_token = configured.to_string();
            let token = resolve_api_token(&mut cfg, &token_path).expect("token should be replaced");
            assert_eq!(cfg.api_token, token);
            assert_eq!(token.len(), 64);
            assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
            assert_eq!(
                fs::read_to_string(&token_path).unwrap().trim(),
                token.as_str()
            );
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn real_api_token_is_kept_untouched() {
        let dir = temp_token_dir();
        let token_path = dir.join("generated_api_token");
        let mut cfg = test_config();
        cfg.api_token = "  real-secret-token  ".to_string();
        assert_eq!(resolve_api_token(&mut cfg, &token_path), None);
        assert_eq!(cfg.api_token, "  real-secret-token  ");
        assert!(!token_path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn existing_generated_api_token_file_is_reused() {
        let dir = temp_token_dir();
        let token_path = dir.join("generated_api_token");
        fs::write(&token_path, "existing-generated-token\n").unwrap();
        let mut cfg = test_config();
        cfg.api_token = "change-me-to-a-random-secret".to_string();
        assert_eq!(
            resolve_api_token(&mut cfg, &token_path),
            Some("existing-generated-token".to_string())
        );
        assert_eq!(cfg.api_token, "existing-generated-token");
        assert_eq!(
            fs::read_to_string(&token_path).unwrap(),
            "existing-generated-token\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn options_payload_updates_api_token_without_touching_other_options() {
        let dir = temp_token_dir();
        let options_path = dir.join("options.json");
        fs::write(
            &options_path,
            r#"{"ha_lan_url":"http://192.168.1.100:8080","api_token":"old","ttl_seconds":300}"#,
        )
        .unwrap();
        let payload = options_payload_with_token(&options_path, "newtoken").unwrap();
        assert_eq!(payload["options"]["api_token"], "newtoken");
        assert_eq!(
            payload["options"]["ha_lan_url"],
            "http://192.168.1.100:8080"
        );
        assert_eq!(payload["options"]["ttl_seconds"], 300);
        fs::remove_dir_all(&dir).unwrap();
    }
}
