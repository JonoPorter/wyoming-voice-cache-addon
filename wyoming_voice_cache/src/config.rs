use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::Arc,
    time::Instant,
};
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
    pub timestamp_epoch: u64,
    pub expires: Instant,
}

impl Clip {
    pub fn duration_ms(&self) -> u64 {
        let bytes_per_sec = self.rate as u64 * self.width as u64 * self.channels as u64;
        if bytes_per_sec == 0 {
            0
        } else {
            (self.pcm.len() as u64 * 1000) / bytes_per_sec
        }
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

impl AppState {
    pub fn build_clip_url(&self, id: &str, with_fx: bool) -> String {
        let suffix = if with_fx { "_fx.wav" } else { ".wav" };
        let base = self.cfg.ha_lan_url.trim_end_matches('/');
        if self.cfg.api_token.is_empty() {
            format!("{}/clip/{}{}", base, id, suffix)
        } else {
            format!("{}/clip/{}{}?token={}", base, id, suffix, self.cfg.api_token)
        }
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
            clips.get(id).filter(|c| c.expires > Instant::now()).cloned()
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
