// config.toml next to the exe, everything has a default

use std::path::Path;

use serde::Deserialize;

#[derive(Deserialize, Clone)]
pub struct Config {
    #[serde(default)]
    pub device: DeviceCfg,
    #[serde(default)]
    pub lights: LightsCfg,
    #[serde(default)]
    pub sensors: SensorsCfg,
    #[serde(default)]
    pub render: RenderCfg,
    #[serde(default)]
    pub engine: EngineCfg,
}

#[derive(Deserialize, Clone)]
pub struct DeviceCfg {
    #[serde(default = "default_kill_conflict")]
    pub kill_conflict: bool,
}

#[derive(Deserialize, Clone)]
pub struct LightsCfg {
    #[serde(default = "default_pace")]
    pub pace: u8,
    #[serde(default = "default_mode")]
    pub mode: String,
}

#[derive(Deserialize, Clone)]
pub struct SensorsCfg {
    #[serde(default = "default_poll")]
    pub poll_seconds: u64,
    #[serde(default = "default_lhm")]
    pub lhm_url: String,
}

#[derive(Deserialize, Clone)]
pub struct RenderCfg {
    #[serde(default = "default_template")]
    pub template: String,
    #[serde(default = "default_stream_seconds")]
    pub stream_seconds: u64,
    #[serde(default = "default_chrome")]
    pub chrome: String,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
}

#[derive(Deserialize, Clone)]
pub struct EngineCfg {
    #[serde(default = "default_scene")]
    pub scene: String,
    #[serde(default = "default_tick_ms")]
    pub tick_ms: u64,
    #[serde(default = "default_max_frames")]
    pub max_frames: u16,
    #[serde(default = "default_templates_dir")]
    pub templates: String,
    #[serde(default = "default_media_dir")]
    pub media: String,
}

impl Default for DeviceCfg {
    fn default() -> Self {
        DeviceCfg { kill_conflict: false }
    }
}

impl Default for LightsCfg {
    fn default() -> Self {
        LightsCfg { pace: default_pace(), mode: default_mode() }
    }
}

impl Default for SensorsCfg {
    fn default() -> Self {
        SensorsCfg { poll_seconds: default_poll(), lhm_url: default_lhm() }
    }
}

impl Default for RenderCfg {
    fn default() -> Self {
        RenderCfg {
            template: default_template(),
            stream_seconds: default_stream_seconds(),
            chrome: default_chrome(),
            fps: default_fps(),
            jpeg_quality: default_jpeg_quality(),
        }
    }
}

fn default_kill_conflict() -> bool {
    false
}

fn default_pace() -> u8 {
    16
}

fn default_mode() -> String {
    "sensor".to_string()
}

fn default_poll() -> u64 {
    5
}

fn default_lhm() -> String {
    "http://127.0.0.1:18080".to_string()
}

fn default_template() -> String {
    "templates/system.html".to_string()
}

fn default_stream_seconds() -> u64 {
    3
}

fn default_chrome() -> String {
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe".to_string()
}

fn default_fps() -> u32 {
    30
}

fn default_jpeg_quality() -> u8 {
    70
}

fn default_scene() -> String {
    "antigravity".to_string()
}

fn default_tick_ms() -> u64 {
    5000
}

fn default_max_frames() -> u16 {
    48
}

fn default_templates_dir() -> String {
    "templates".to_string()
}

fn default_media_dir() -> String {
    "media".to_string()
}

impl Config {
    pub fn load() -> Config {
        let path = Path::new("config.toml");
        if path.exists() {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(cfg) = toml::from_str::<Config>(&text) {
                    return cfg;
                }
                println!("config.toml is not valid, using defaults");
            }
        }
        Config::default()
    }
}

impl Default for EngineCfg {
    fn default() -> Self {
        EngineCfg {
            scene: default_scene(),
            tick_ms: default_tick_ms(),
            max_frames: default_max_frames(),
            templates: default_templates_dir(),
            media: default_media_dir(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            device: DeviceCfg::default(),
            lights: LightsCfg::default(),
            sensors: SensorsCfg::default(),
            render: RenderCfg::default(),
            engine: EngineCfg::default(),
        }
    }
}
