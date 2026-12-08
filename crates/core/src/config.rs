use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const DBUS_BUS_NAME: &str = "name.giacomofurlan.ArctisManager.Next";
pub const DBUS_CONFIG_PATH: &str = "/name/giacomofurlan/ArctisManager/Next/Config";
pub const DBUS_STATUS_PATH: &str = "/name/giacomofurlan/ArctisManager/Next/Status";
pub const DBUS_SETTINGS_PATH: &str = "/name/giacomofurlan/ArctisManager/Next/Settings";

pub const STEELSERIES_VID: u16 = 0x1038;
pub const NOVA_5_PIDS: &[u16] = &[0x2232, 0x2253, 0x2255, 0x2264];

pub const SINK_GAME: &str = "Arctis_Game";
pub const SINK_CHAT: &str = "Arctis_Chat";
pub const SINK_MEDIA: &str = "Arctis_Media";
pub const SINK_AUX: &str = "Arctis_Aux";
pub const SOURCE_MICRO: &str = "effect_output.sonar-micro-eq";

pub fn config_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("arctis_manager");
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("arctis_manager")
}

pub fn pipewire_filter_chain_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg)
                .join("pipewire")
                .join("filter-chain.conf.d");
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("pipewire")
        .join("filter-chain.conf.d")
}

pub fn atomic_write(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp.rs");
    fs::write(&tmp, content).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneralSettings {
    #[serde(default = "default_true")]
    pub aux_enabled: bool,
    #[serde(default = "default_idle_off")]
    pub headset_idle_off_minutes: i64,
    #[serde(default)]
    pub micro_input_source: Option<String>,
    #[serde(default)]
    pub redirect_audio_on_disconnect: bool,
    #[serde(default)]
    pub redirect_audio_on_disconnect_device: Option<String>,
    #[serde(default)]
    pub chatmix_channels: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_yaml::Value>,
}

fn default_true() -> bool {
    true
}
fn default_idle_off() -> i64 {
    15
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            aux_enabled: true,
            headset_idle_off_minutes: 15,
            micro_input_source: None,
            redirect_audio_on_disconnect: false,
            redirect_audio_on_disconnect_device: None,
            chatmix_channels: vec!["game".into()],
            extra: BTreeMap::new(),
        }
    }
}

impl GeneralSettings {
    pub fn path() -> PathBuf {
        config_dir().join("settings").join("general_settings.yaml")
    }

    pub fn load() -> Self {
        let p = Self::path();
        fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_yaml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let yaml = serde_yaml::to_string(self)?;
        atomic_write(&Self::path(), &yaml)
    }
}

/// Hardware settings for Nova 5 (stored in ~/.config/arctis_manager/settings/1038_2232.yaml)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSettings {
    #[serde(default = "default_mic_led")]
    pub mic_mute_led_brightness: i64, // 0=off, 1=low, 4=med, 10=high
    #[serde(default = "default_sidetone")]
    pub mic_side_tone: i64, // 0..=10
    #[serde(default = "default_mic_vol")]
    pub mic_volume: i64, // 0..=15
    #[serde(default = "default_pm_shutdown")]
    pub pm_shutdown: i64, // 0, 1, 5, 10, 15, 30, 45, 60, 75, 90
    #[serde(default)]
    pub volume_limiter: i64, // 0 or 1
    #[serde(default = "default_wireless_mode")]
    pub wireless_mode: i64, // 0=range, 1=speed
    #[serde(default = "default_dial_interface")]
    pub dial_interface: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_yaml::Value>,
}

fn default_mic_led() -> i64 {
    10
}
fn default_sidetone() -> i64 {
    0
}
fn default_mic_vol() -> i64 {
    15
}
fn default_pm_shutdown() -> i64 {
    15
}
fn default_wireless_mode() -> i64 {
    1
}
fn default_dial_interface() -> i64 {
    -1
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            mic_mute_led_brightness: 10,
            mic_side_tone: 0,
            mic_volume: 15,
            pm_shutdown: 15,
            volume_limiter: 0,
            wireless_mode: 1,
            dial_interface: -1,
            extra: BTreeMap::new(),
        }
    }
}

impl DeviceSettings {
    pub fn path(vid: u16, pid: u16) -> PathBuf {
        config_dir()
            .join("settings")
            .join(format!("{vid:04x}_{pid:04x}.yaml"))
    }

    pub fn load(vid: u16, pid: u16) -> Self {
        let p = Self::path(vid, pid);
        fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_yaml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, vid: u16, pid: u16) -> Result<()> {
        let yaml = serde_yaml::to_string(self)?;
        atomic_write(&Self::path(vid, pid), &yaml)
    }

    pub fn get_value(&self, key: &str) -> Option<i64> {
        match key {
            "mic_mute_led_brightness" => Some(self.mic_mute_led_brightness),
            "mic_side_tone" => Some(self.mic_side_tone),
            "mic_volume" => Some(self.mic_volume),
            "pm_shutdown" => Some(self.pm_shutdown),
            "volume_limiter" => Some(self.volume_limiter),
            "wireless_mode" => Some(self.wireless_mode),
            _ => None,
        }
    }

    pub fn set_value(&mut self, key: &str, val: i64) -> Result<()> {
        match key {
            "mic_mute_led_brightness" => {
                // Wire values: 0, 1, 4, 10
                if ![0, 1, 4, 10].contains(&val) {
                    anyhow::bail!("mic_mute_led_brightness must be 0, 1, 4, or 10");
                }
                self.mic_mute_led_brightness = val;
            }
            "mic_side_tone" => {
                self.mic_side_tone = val.clamp(0, 10);
            }
            "mic_volume" => {
                self.mic_volume = val.clamp(0, 15);
            }
            "pm_shutdown" => {
                if ![0, 1, 5, 10, 15, 30, 45, 60, 75, 90].contains(&val) {
                    anyhow::bail!("invalid pm_shutdown value: {val}");
                }
                self.pm_shutdown = val;
            }
            "volume_limiter" => {
                self.volume_limiter = if val != 0 { 1 } else { 0 };
            }
            "wireless_mode" => {
                self.wireless_mode = if val != 0 { 1 } else { 0 };
            }
            _ => anyhow::bail!("unknown device setting: {key}"),
        }
        Ok(())
    }

    pub fn to_json_map(&self) -> Value {
        serde_json::json!({
            "mic_mute_led_brightness": self.mic_mute_led_brightness,
            "mic_side_tone": self.mic_side_tone,
            "mic_volume": self.mic_volume,
            "pm_shutdown": self.pm_shutdown,
            "volume_limiter": self.volume_limiter,
            "wireless_mode": self.wireless_mode,
        })
    }
}

/// Per-channel output sink assignments: ~/.config/arctis_manager/channel_output_devices.json
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChannelOutputDevices {
    #[serde(default)]
    pub game: Option<String>,
    #[serde(default)]
    pub chat: Option<String>,
    #[serde(default)]
    pub media: Option<String>,
    #[serde(default)]
    pub aux: Option<String>,
}

impl ChannelOutputDevices {
    pub fn path() -> PathBuf {
        config_dir().join("channel_output_devices.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let mut map = serde_json::Map::new();
        if let Some(v) = &self.game {
            map.insert("game".into(), Value::String(v.clone()));
        }
        if let Some(v) = &self.chat {
            map.insert("chat".into(), Value::String(v.clone()));
        }
        if let Some(v) = &self.media {
            map.insert("media".into(), Value::String(v.clone()));
        }
        if let Some(v) = &self.aux {
            map.insert("aux".into(), Value::String(v.clone()));
        }
        atomic_write(&Self::path(), &serde_json::to_string(&Value::Object(map))?)
    }

    pub fn target_for(&self, channel: &str) -> Option<&str> {
        match channel {
            "game" => self.game.as_deref(),
            "chat" => self.chat.as_deref(),
            "media" => self.media.as_deref(),
            "aux" => self.aux.as_deref(),
            _ => None,
        }
    }

    pub fn set_all(&mut self, sink: Option<String>) {
        self.game = sink.clone();
        self.chat = sink.clone();
        self.media = sink.clone();
        self.aux = sink;
    }
}

/// App routing overrides: ~/.config/arctis_manager/routing_overrides.json
pub fn load_routing_overrides() -> BTreeMap<String, String> {
    let p = config_dir().join("routing_overrides.json");
    let raw: BTreeMap<String, String> = fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    // Filter out known bogus internal PipeWire nodes
    raw.into_iter()
        .filter(|(k, v)| {
            !k.starts_with("Sonar_")
                && !k.starts_with("effect_")
                && matches!(v.as_str(), SINK_GAME | SINK_CHAT | SINK_MEDIA | SINK_AUX)
        })
        .collect()
}

pub fn save_routing_overrides(map: &BTreeMap<String, String>) -> Result<()> {
    let p = config_dir().join("routing_overrides.json");
    atomic_write(&p, &serde_json::to_string_pretty(map)?)
}

/// Default channel volumes loaded from `~/.config/arctis_manager/profiles/default.json`
/// (falling back to game=75%, media=75%, chat=100%, aux=100%).
#[derive(Debug, Clone)]
pub struct DefaultChannelVolumes {
    pub game: f32,
    pub media: f32,
    pub chat: f32,
    pub aux: f32,
}

impl Default for DefaultChannelVolumes {
    fn default() -> Self {
        Self {
            game: 75.0,
            media: 75.0,
            chat: 100.0,
            aux: 100.0,
        }
    }
}

pub fn load_default_profile_volumes() -> DefaultChannelVolumes {
    let mut vols = DefaultChannelVolumes::default();
    let p = config_dir().join("profiles").join("default.json");
    if let Ok(raw) = fs::read_to_string(p) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(m) = v.get("volumes").and_then(|x| x.as_object()) {
                if let Some(x) = m.get("game").and_then(|n| n.as_f64()) {
                    vols.game = (x as f32).clamp(0.0, 100.0);
                }
                if let Some(x) = m.get("media").and_then(|n| n.as_f64()) {
                    vols.media = (x as f32).clamp(0.0, 100.0);
                }
                if let Some(x) = m.get("chat").and_then(|n| n.as_f64()) {
                    vols.chat = (x as f32).clamp(0.0, 100.0);
                }
                if let Some(x) = m.get("aux").and_then(|n| n.as_f64()) {
                    vols.aux = (x as f32).clamp(0.0, 100.0);
                }
            }
        }
    }
    vols
}

/// 10-band hardware EQ stored in ~/.config/arctis_manager/eq_bands.json (0..=40, 20 = 0 dB)
pub fn load_hw_eq_bands() -> [u8; 10] {
    let p = config_dir().join("eq_bands.json");
    if let Ok(s) = fs::read_to_string(p) {
        if let Ok(v) = serde_json::from_str::<Vec<i64>>(&s) {
            if v.len() == 10 {
                let mut out = [20u8; 10];
                for (i, x) in v.iter().enumerate() {
                    out[i] = (*x).clamp(0, 40) as u8;
                }
                return out;
            }
        }
    }
    [20u8; 10]
}

pub fn save_hw_eq_bands(bands: &[u8; 10]) -> Result<()> {
    let p = config_dir().join("eq_bands.json");
    let vec: Vec<u8> = bands.to_vec();
    atomic_write(&p, &serde_json::to_string(&vec)?)
}

/// Sonar EQ band
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SonarEqBand {
    pub freq: f64,
    pub gain: f64,
    #[serde(default = "default_q")]
    pub q: f64,
    #[serde(rename = "type", default = "default_band_type")]
    pub band_type: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_q() -> f64 {
    0.7071
}
fn default_band_type() -> String {
    "peakingEQ".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartVolumeState {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub level: f64,
    #[serde(default = "default_loudness")]
    pub loudness: String,
}

fn default_loudness() -> String {
    "balanced".into()
}

impl Default for SmartVolumeState {
    fn default() -> Self {
        Self {
            enabled: false,
            level: 0.0,
            loudness: "balanced".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SonarEqState {
    pub bands: Vec<SonarEqBand>,
    #[serde(default)]
    pub basses_db: f64,
    #[serde(default)]
    pub voix_db: f64,
    #[serde(default)]
    pub aigus_db: f64,
    #[serde(default)]
    pub boost_db: f64,
    #[serde(default)]
    pub smart_volume: Option<SmartVolumeState>,
}

impl Default for SonarEqState {
    fn default() -> Self {
        let freqs = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
        let bands = freqs
            .iter()
            .enumerate()
            .map(|(i, &f)| SonarEqBand {
                freq: f,
                gain: 0.0,
                q: 0.7071,
                band_type: match i {
                    0 => "lowShelving".into(),
                    9 => "highShelving".into(),
                    _ => "peakingEQ".into(),
                },
                enabled: true,
            })
            .collect();
        Self {
            bands,
            basses_db: 0.0,
            voix_db: 0.0,
            aigus_db: 0.0,
            boost_db: 0.0,
            smart_volume: Some(SmartVolumeState::default()),
        }
    }
}

impl SonarEqState {
    pub fn path(channel: &str) -> PathBuf {
        if channel == "micro" {
            config_dir().join("sonar_micro_state.json")
        } else {
            config_dir().join(format!("sonar_eq_state_{channel}.json"))
        }
    }

    pub fn load(channel: &str) -> Self {
        fs::read_to_string(Self::path(channel))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, channel: &str) -> Result<()> {
        atomic_write(&Self::path(channel), &serde_json::to_string_pretty(self)?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToggleVal {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub auto: Option<bool>,
}

impl Default for ToggleVal {
    fn default() -> Self {
        Self {
            enabled: false,
            value: 0.0,
            engine: None,
            auto: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicroProcessingState {
    #[serde(rename = "noiseCanceling", default = "default_nc")]
    pub noise_canceling: ToggleVal,
    #[serde(rename = "bgReduction", default)]
    pub bg_reduction: ToggleVal,
    #[serde(rename = "impactReduction", default)]
    pub impact_reduction: ToggleVal,
    #[serde(rename = "noiseGate", default = "default_gate")]
    pub noise_gate: ToggleVal,
    #[serde(default)]
    pub compressor: ToggleVal,
}

fn default_nc() -> ToggleVal {
    ToggleVal {
        enabled: true,
        value: 0.9,
        engine: Some("rnnoise".into()),
        auto: None,
    }
}

fn default_gate() -> ToggleVal {
    ToggleVal {
        enabled: false,
        value: -60.0,
        engine: None,
        auto: Some(false),
    }
}

impl Default for MicroProcessingState {
    fn default() -> Self {
        Self {
            noise_canceling: default_nc(),
            bg_reduction: ToggleVal::default(),
            impact_reduction: ToggleVal::default(),
            noise_gate: default_gate(),
            compressor: ToggleVal::default(),
        }
    }
}

impl MicroProcessingState {
    pub fn path() -> PathBuf {
        config_dir().join("sonar_micro_processing.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        atomic_write(&Self::path(), &serde_json::to_string_pretty(self)?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpatialChannelTuning {
    #[serde(default = "default_50")]
    pub immersion: i64,
    #[serde(default = "default_50")]
    pub distance: i64,
    #[serde(default)]
    pub channel_gains: BTreeMap<String, f64>,
}

fn default_50() -> i64 {
    50
}

impl Default for SpatialChannelTuning {
    fn default() -> Self {
        Self {
            immersion: 50,
            distance: 50,
            channel_gains: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpatialTuningFile {
    #[serde(default)]
    pub default: SpatialChannelTuning,
    #[serde(default)]
    pub presets: BTreeMap<String, SpatialChannelTuning>,
}

impl SpatialTuningFile {
    pub fn path(channel: &str) -> PathBuf {
        if channel == "media" {
            config_dir().join("sonar_spatial_tuning_media.json")
        } else {
            config_dir().join("sonar_spatial_tuning.json")
        }
    }

    pub fn load(channel: &str) -> Self {
        fs::read_to_string(Self::path(channel))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, channel: &str) -> Result<()> {
        atomic_write(&Self::path(channel), &serde_json::to_string_pretty(self)?)
    }
}
