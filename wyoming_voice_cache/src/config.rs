use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Instant};
use tokio::sync::RwLock;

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

pub async fn resolve_lan_url(http: &reqwest::Client, sup_token: &str, configured: &str) -> String {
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

    fn test_state() -> AppState {
        AppState {
            cfg: Config {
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
            },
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
}
