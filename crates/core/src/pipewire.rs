use crate::config::{
    load_routing_overrides, save_routing_overrides, ChannelOutputDevices, GeneralSettings,
    SINK_AUX, SINK_CHAT, SINK_GAME, SINK_MEDIA,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

const CHANNELS_8: &[&str] = &["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"];
const CHANNELS_2: &[&str] = &["FL", "FR"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDevice {
    pub index: u32,
    pub name: String,
    pub description: String,
    pub volume_pct: f32,
    pub muted: bool,
    pub is_virtual: bool,
    pub is_headset: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStream {
    pub index: u32,
    pub app_name: String,
    pub binary: String,
    pub media_name: String,
    pub sink_index: u32,
    pub sink_name: String,
    pub volume_pct: f32,
    pub muted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkHealth {
    pub loopbacks_alive: Vec<String>,
    pub virtual_sinks_present: Vec<String>,
    pub headset_sink: Option<String>,
    pub micro_linked: bool,
    pub channel_targets: BTreeMap<String, String>,
}

/// Supervises the pw-loopback child processes for Arctis_Game / Arctis_Chat / Arctis_Media / Arctis_Aux.
pub struct LoopbackSupervisor {
    children: Mutex<HashMap<String, Child>>,
}

impl LoopbackSupervisor {
    pub fn new() -> Self {
        Self {
            children: Mutex::new(HashMap::new()),
        }
    }

    pub fn desired_channels(aux_enabled: bool) -> Vec<(&'static str, &'static str, &'static str, bool)> {
        let mut v = vec![
            ("game", SINK_GAME, "effect_input.sonar-game-eq", true),
            ("chat", SINK_CHAT, "effect_input.sonar-chat-eq", false),
            ("media", SINK_MEDIA, "effect_input.sonar-media-eq", true),
        ];
        if aux_enabled {
            v.push(("aux", SINK_AUX, "effect_input.sonar-aux-eq", true));
        }
        v
    }

    /// Ensure all desired virtual sinks exist. If a sink is already live in PipeWire (e.g. external)
    /// and we don't own a child, we spawn our own only when missing.
    pub fn ensure_all(&self, aux_enabled: bool, device_name: &str) {
        let existing_sinks: HashSet<String> = list_sinks()
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.name)
            .collect();

        let mut map = self.children.lock().unwrap();
        // Drop dead children
        let dead: Vec<String> = map
            .iter_mut()
            .filter_map(|(k, child)| match child.try_wait() {
                Ok(Some(_)) => Some(k.clone()),
                _ => None,
            })
            .collect();
        for k in dead {
            warn!("pw-loopback for {k} exited — will respawn");
            map.remove(&k);
        }

        // Remove aux if disabled
        if !aux_enabled {
            if let Some(mut c) = map.remove("aux") {
                let _ = c.kill();
                let _ = c.wait();
            }
        }

        for (chan, sink_name, target_eq, is_8ch) in Self::desired_channels(aux_enabled) {
            if map.contains_key(chan) {
                continue;
            }
            if existing_sinks.contains(sink_name) {
                debug!("Virtual sink {sink_name} already present in PipeWire");
                continue;
            }
            match spawn_loopback(chan, sink_name, target_eq, is_8ch, device_name) {
                Ok(child) => {
                    info!("Spawned pw-loopback {sink_name} -> {target_eq}");
                    map.insert(chan.to_string(), child);
                }
                Err(e) => warn!("Failed to spawn pw-loopback for {sink_name}: {e}"),
            }
        }
    }

    pub fn recreate(&self, channels: &[&str], aux_enabled: bool, device_name: &str) {
        {
            let mut map = self.children.lock().unwrap();
            for ch in channels {
                if let Some(mut c) = map.remove(*ch) {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        self.ensure_all(aux_enabled, device_name);
    }

    pub fn alive_names(&self) -> Vec<String> {
        let mut map = self.children.lock().unwrap();
        let mut out = Vec::new();
        for (k, child) in map.iter_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                out.push(k.clone());
            }
        }
        out.sort();
        out
    }

    pub fn stop_all(&self) {
        let mut map = self.children.lock().unwrap();
        for (k, mut c) in map.drain() {
            debug!("Stopping pw-loopback {k}");
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for LoopbackSupervisor {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn spawn_loopback(
    chan: &str,
    sink_name: &str,
    target_eq: &str,
    is_8ch: bool,
    device_name: &str,
) -> Result<Child> {
    let pretty = match chan {
        "game" => format!("{device_name} Game"),
        "chat" => format!("{device_name} Chat"),
        "media" => format!("{device_name} Media"),
        "aux" => format!("{device_name} Aux"),
        _ => sink_name.to_string(),
    };
    let (ch_count, pos) = if is_8ch {
        ("8", "[FL FR FC LFE RL RR SL SR]")
    } else {
        ("2", "[FL FR]")
    };
    let capture_props = format!(
        "node.name={sink_name} node.description=\"{pretty}\" media.class=Audio/Sink audio.channels={ch_count} audio.position={pos}"
    );
    let playback_props = format!(
        "node.name={sink_name}_sink_out node.description=\"{pretty}\" audio.channels={ch_count} audio.position={pos} stream.dont-remix=false target.object=\"{target_eq}\" node.target=\"{target_eq}\" state.restore-target=false node.dont-fallback=true node.autoconnect=false node.linger=true latency.msec=50"
    );

    let child = Command::new("pw-loopback")
        .arg(format!("--capture-props={capture_props}"))
        .arg(format!("--playback-props={playback_props}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("spawn pw-loopback {sink_name}"))?;
    Ok(child)
}

/// Detect the physical SteelSeries headset sink in PipeWire.
pub fn find_headset_sink(sinks: &[AudioDevice]) -> Option<String> {
    sinks
        .iter()
        .find(|s| s.is_headset && !s.is_virtual)
        .map(|s| s.name.clone())
}

pub fn find_headset_mic_source(sources: &[AudioDevice]) -> Option<String> {
    sources
        .iter()
        .find(|s| {
            !s.name.ends_with(".monitor")
                && !s.name.starts_with("effect_")
                && (s.name.to_lowercase().contains("steelseries")
                    || s.name.to_lowercase().contains("arctis")
                    || s.description.to_lowercase().contains("arctis"))
        })
        .map(|s| s.name.clone())
}

pub fn is_virtual_sink_name(name: &str) -> bool {
    matches!(name, SINK_GAME | SINK_CHAT | SINK_MEDIA | SINK_AUX)
        || name.starts_with("effect_input.")
        || name.starts_with("effect_output.")
}

pub fn is_headset_sink_name(name: &str, desc: &str) -> bool {
    if is_virtual_sink_name(name) {
        return false;
    }
    let nl = name.to_lowercase();
    let dl = desc.to_lowercase();
    nl.contains("steelseries") || nl.contains("arctis") || dl.contains("arctis") || dl.contains("steelseries")
}

pub fn list_sinks() -> Result<Vec<AudioDevice>> {
    let out = Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
        .context("pactl list sinks")?;
    let arr: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap_or_default();
    Ok(arr.into_iter().map(parse_pa_device).collect())
}

pub fn list_sources() -> Result<Vec<AudioDevice>> {
    let out = Command::new("pactl")
        .args(["-f", "json", "list", "sources"])
        .output()
        .context("pactl list sources")?;
    let arr: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap_or_default();
    Ok(arr.into_iter().map(parse_pa_device).collect())
}

fn parse_pa_device(v: Value) -> AudioDevice {
    let index = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let description = v
        .get("description")
        .and_then(|x| x.as_str())
        .unwrap_or(&name)
        .to_string();
    let muted = v.get("mute").and_then(|x| x.as_bool()).unwrap_or(false);
    let volume_pct = extract_volume_pct(&v);
    let is_virtual = is_virtual_sink_name(&name);
    let is_headset = is_headset_sink_name(&name, &description);
    AudioDevice {
        index,
        name,
        description,
        volume_pct,
        muted,
        is_virtual,
        is_headset,
    }
}

fn extract_volume_pct(v: &Value) -> f32 {
    if let Some(obj) = v.get("volume").and_then(|x| x.as_object()) {
        let mut sum = 0.0f32;
        let mut cnt = 0;
        for ch in obj.values() {
            if let Some(pct_str) = ch.get("value_percent").and_then(|x| x.as_str()) {
                if let Ok(p) = pct_str.trim().trim_end_matches('%').parse::<f32>() {
                    sum += p;
                    cnt += 1;
                }
            }
        }
        if cnt > 0 {
            return (sum / cnt as f32).round();
        }
    }
    100.0
}

pub fn list_sink_inputs() -> Result<Vec<AudioStream>> {
    let sinks = list_sinks().unwrap_or_default();
    let sink_map: HashMap<u32, String> = sinks.into_iter().map(|s| (s.index, s.name)).collect();

    let out = Command::new("pactl")
        .args(["-f", "json", "list", "sink-inputs"])
        .output()
        .context("pactl list sink-inputs")?;
    let arr: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let mut streams = Vec::new();
    for v in arr {
        let index = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        let sink_index = v.get("sink").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        let sink_name = sink_map.get(&sink_index).cloned().unwrap_or_default();
        let props = v.get("properties");
        let app_name = props
            .and_then(|p| p.get("application.name"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let binary = props
            .and_then(|p| p.get("application.process.binary"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let media_name = props
            .and_then(|p| p.get("media.name"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let node_name = props
            .and_then(|p| p.get("node.name"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        // Skip internal ASM / PipeWire loopback and filter-chain streams
        if node_name.starts_with("Arctis_")
            || node_name.starts_with("effect_")
            || app_name.starts_with("PipeWire")
            || media_name.contains("Peak detect")
        {
            continue;
        }
        let muted = v.get("mute").and_then(|x| x.as_bool()).unwrap_or(false);
        let volume_pct = extract_volume_pct(&v);
        streams.push(AudioStream {
            index,
            app_name: if app_name.is_empty() { binary.clone() } else { app_name },
            binary,
            media_name,
            sink_index,
            sink_name,
            volume_pct,
            muted,
        });
    }
    Ok(streams)
}

pub fn set_sink_volume(sink: &str, pct: f32) -> Result<()> {
    let p = pct.round().clamp(0.0, 150.0) as i32;
    Command::new("pactl")
        .args(["set-sink-volume", sink, &format!("{p}%")])
        .status()?;
    Ok(())
}

pub fn set_sink_mute(sink: &str, muted: bool) -> Result<()> {
    Command::new("pactl")
        .args(["set-sink-mute", sink, if muted { "1" } else { "0" }])
        .status()?;
    Ok(())
}

pub fn set_source_volume(source: &str, pct: f32) -> Result<()> {
    let p = pct.round().clamp(0.0, 150.0) as i32;
    Command::new("pactl")
        .args(["set-source-volume", source, &format!("{p}%")])
        .status()?;
    Ok(())
}

pub fn set_source_mute(source: &str, muted: bool) -> Result<()> {
    Command::new("pactl")
        .args(["set-source-mute", source, if muted { "1" } else { "0" }])
        .status()?;
    Ok(())
}

pub fn set_sink_input_volume(index: u32, pct: f32) -> Result<()> {
    let p = pct.round().clamp(0.0, 150.0) as i32;
    Command::new("pactl")
        .args(["set-sink-input-volume", &index.to_string(), &format!("{p}%")])
        .status()?;
    Ok(())
}

pub fn move_sink_input(index: u32, target_sink: &str) -> Result<()> {
    let st = Command::new("pactl")
        .args(["move-sink-input", &index.to_string(), target_sink])
        .status()?;
    if !st.success() {
        anyhow::bail!("pactl move-sink-input {index} -> {target_sink} failed");
    }
    Ok(())
}

/// Snapshot current PipeWire ports & outgoing links via `pw-link`.
fn list_pw_ports(flag: &str) -> HashSet<String> {
    let Ok(out) = Command::new("pw-link").arg(flag).output() else {
        return HashSet::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Parse `pw-link -l` into map: output_port -> Vec<input_port>
fn list_pw_links() -> HashMap<String, Vec<String>> {
    let Ok(out) = Command::new("pw-link").arg("-l").output() else {
        return HashMap::new();
    };
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let mut current: Option<String> = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if !line.starts_with(' ') && !line.starts_with('\t') {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                current = Some(trimmed.to_string());
            }
        } else if let Some(target) = line.trim().strip_prefix("|-> ") {
            if let Some(src) = &current {
                map.entry(src.clone())
                    .or_default()
                    .push(target.trim().to_string());
            }
        }
    }
    map
}

fn pw_link_port(out_port: &str, in_port: &str) {
    let _ = Command::new("pw-link")
        .args([out_port, in_port])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn pw_unlink_port(out_port: &str, in_port: &str) {
    let _ = Command::new("pw-link")
        .args(["-d", out_port, in_port])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Ensure exact link from `src_node:output_<CH>` (or playback_<CH>) to `dst_node:playback_<CH>` (or input_<CH>),
/// removing any competing physical output links from `src_node`.
fn ensure_node_link(
    src_node: &str,
    dst_node: &str,
    channels: &[&str],
    out_ports: &HashSet<String>,
    in_ports: &HashSet<String>,
    links: &HashMap<String, Vec<String>>,
    unlink_others: bool,
) -> usize {
    let mut linked = 0;
    for ch in channels {
        let src_port = [format!("{src_node}:output_{ch}"), format!("{src_node}:playback_{ch}")]
            .into_iter()
            .find(|p| out_ports.contains(p));
        let dst_port = [format!("{dst_node}:playback_{ch}"), format!("{dst_node}:input_{ch}")]
            .into_iter()
            .find(|p| in_ports.contains(p));

        let (Some(sp), Some(dp)) = (src_port, dst_port) else {
            continue;
        };

        let existing = links.get(&sp).cloned().unwrap_or_default();
        if unlink_others {
            for ex in &existing {
                if ex != &dp {
                    pw_unlink_port(&sp, ex);
                }
            }
        }
        if !existing.contains(&dp) {
            pw_link_port(&sp, &dp);
        }
        linked += 1;
    }
    linked
}

/// Enforce the full Sonar EQ -> HeSuVi -> per-channel physical output link graph + Mic input link.
/// Instant device switch without restarting PipeWire or dropping streams!
pub fn apply_all_pipewire_links() -> Result<LinkHealth> {
    let sinks = list_sinks().unwrap_or_default();
    let sources = list_sources().unwrap_or_default();
    let headset_sink = find_headset_sink(&sinks);
    let devices = ChannelOutputDevices::load();
    let gs = GeneralSettings::load();

    let out_ports = list_pw_ports("-o");
    let in_ports = list_pw_ports("-i");
    let links = list_pw_links();

    // 1. Loopback -> Sonar EQ links (in case pw-loopback didn't auto-link after filter-chain restart)
    let loopback_pairs = [
        ("Arctis_Game_sink_out", "effect_input.sonar-game-eq", CHANNELS_8),
        ("Arctis_Chat_sink_out", "effect_input.sonar-chat-eq", CHANNELS_2),
        ("Arctis_Media_sink_out", "effect_input.sonar-media-eq", CHANNELS_8),
        ("Arctis_Aux_sink_out", "effect_input.sonar-aux-eq", CHANNELS_8),
    ];
    for (src, dst, chs) in loopback_pairs {
        ensure_node_link(src, dst, chs, &out_ports, &in_ports, &links, true);
    }

    // 2. Sonar EQ -> HeSuVi Spatial links (8ch)
    let spatial_pairs = [
        ("effect_output.sonar-game-eq", "effect_input.virtual-surround-7.1-hesuvi"),
        ("effect_output.sonar-media-eq", "effect_input.virtual-surround-7.1-hesuvi-media"),
        ("effect_output.sonar-aux-eq", "effect_input.virtual-surround-7.1-hesuvi-aux"),
    ];
    for (src, dst) in spatial_pairs {
        ensure_node_link(src, dst, CHANNELS_8, &out_ports, &in_ports, &links, false);
    }

    // 3. Per-channel final output stage -> configured physical sink (or fallback to headset)
    let fallback_sink = headset_sink.clone().or_else(|| {
        sinks
            .iter()
            .find(|s| !s.is_virtual)
            .map(|s| s.name.clone())
    });

    let mut channel_targets = BTreeMap::new();
    let resolve_target = |chan: &str| -> Option<String> {
        if let Some(cfg) = devices.target_for(chan) {
            if !cfg.is_empty() && sinks.iter().any(|s| s.name == cfg) {
                return Some(cfg.to_string());
            }
        }
        fallback_sink.clone()
    };

    let channel_outputs: &[(&str, &[&str])] = &[
        (
            "game",
            &[
                "effect_output.virtual-surround-7.1-hesuvi",
                "effect_output.sonar-game-downmix",
                "effect_output.sonar-game-surround-levels",
            ],
        ),
        ("chat", &["effect_output.sonar-chat-eq"]),
        (
            "media",
            &[
                "effect_output.virtual-surround-7.1-hesuvi-media",
                "effect_output.sonar-media-downmix",
                "effect_output.sonar-media-surround-levels",
            ],
        ),
        (
            "aux",
            &[
                "effect_output.virtual-surround-7.1-hesuvi-aux",
                "effect_output.sonar-aux-downmix",
                "effect_output.sonar-aux-surround-levels",
            ],
        ),
    ];

    for (chan, src_nodes) in channel_outputs {
        let Some(target) = resolve_target(chan) else {
            continue;
        };
        channel_targets.insert((*chan).to_string(), target.clone());
        for src in *src_nodes {
            ensure_node_link(src, &target, CHANNELS_2, &out_ports, &in_ports, &links, true);
        }
    }

    // 4. Mic input -> effect_input.sonar-micro-eq
    let mic_src = gs
        .micro_input_source
        .clone()
        .filter(|s| !s.is_empty() && s != "auto" && s != "manual" && sources.iter().any(|x| x.name == *s))
        .or_else(|| find_headset_mic_source(&sources));

    let mut micro_linked = false;
    if gs.micro_input_source.as_deref() != Some("manual") {
        if let Some(ms) = mic_src {
            let sp_mono = format!("{ms}:capture_MONO");
            let sp_fl = format!("{ms}:capture_FL");
            let dp_mono = "effect_input.sonar-micro-eq:input_MONO";
            let dp_fl = "effect_input.sonar-micro-eq:input_FL";
            if in_ports.contains(dp_mono) {
                if out_ports.contains(&sp_mono) {
                    if !links.get(&sp_mono).map(|v| v.iter().any(|x| x == dp_mono)).unwrap_or(false) {
                        pw_link_port(&sp_mono, dp_mono);
                    }
                    micro_linked = true;
                } else if out_ports.contains(&sp_fl) {
                    if !links.get(&sp_fl).map(|v| v.iter().any(|x| x == dp_mono)).unwrap_or(false) {
                        pw_link_port(&sp_fl, dp_mono);
                    }
                    micro_linked = true;
                }
            } else if in_ports.contains(dp_fl) && out_ports.contains(&sp_fl) {
                if !links.get(&sp_fl).map(|v| v.iter().any(|x| x == dp_fl)).unwrap_or(false) {
                    pw_link_port(&sp_fl, dp_fl);
                }
                micro_linked = true;
            }
        }
    }

    let virtual_sinks_present = sinks
        .iter()
        .filter(|s| matches!(s.name.as_str(), SINK_GAME | SINK_CHAT | SINK_MEDIA | SINK_AUX))
        .map(|s| s.name.clone())
        .collect();

    Ok(LinkHealth {
        loopbacks_alive: Vec::new(),
        virtual_sinks_present,
        headset_sink,
        micro_linked,
        channel_targets,
    })
}

/// Classify an application stream to its default Arctis virtual sink.
pub fn classify_app_sink(
    app_name: &str,
    binary: &str,
    media_name: &str,
    overrides: &BTreeMap<String, String>,
) -> Option<&'static str> {
    // 1. Explicit override match (exact or "app|media" composite key)
    let composite = format!("{app_name}|{media_name}");
    if let Some(target) = overrides.get(&composite).or_else(|| overrides.get(app_name)).or_else(|| overrides.get(binary)) {
        return match target.as_str() {
            SINK_GAME => Some(SINK_GAME),
            SINK_CHAT => Some(SINK_CHAT),
            SINK_MEDIA => Some(SINK_MEDIA),
            SINK_AUX => Some(SINK_AUX),
            _ => None,
        };
    }

    let a = app_name.to_lowercase();
    let b = binary.to_lowercase();
    let m = media_name.to_lowercase();

    // 2. Voice / Chat apps -> Arctis_Chat
    if a.contains("discord")
        || a.contains("webrtc")
        || a.contains("teamspeak")
        || a.contains("mumble")
        || a.contains("vesktop")
        || a.contains("zoom")
        || b.contains("discord")
    {
        return Some(SINK_CHAT);
    }

    // 3. Browsers / Media players -> Arctis_Media
    if a.contains("chrome")
        || a.contains("chromium")
        || a.contains("firefox")
        || a.contains("brave")
        || a.contains("spotify")
        || a.contains("vlc")
        || a.contains("mpv")
        || a.contains("youtube")
        || b.contains("chrome")
        || b.contains("firefox")
    {
        return Some(SINK_MEDIA);
    }

    // 4. Games (WoW, Wine/Proton, Steam, Gamescope) -> Arctis_Game
    if a.contains("wow")
        || a.contains("world of warcraft")
        || a.contains("steam")
        || a.contains("gamescope")
        || a.contains("wine")
        || a.contains("proton")
        || b.contains("wine")
        || b.ends_with(".exe")
        || m.contains("wow")
    {
        return Some(SINK_GAME);
    }

    None
}

/// Run one routing pass over all active sink-inputs.
pub fn route_active_streams(seen: &Arc<Mutex<HashMap<u32, String>>>) {
    let Ok(streams) = list_sink_inputs() else {
        return;
    };
    let overrides = load_routing_overrides();
    let mut seen_map = seen.lock().unwrap();

    // Drop closed stream indices
    let live_ids: HashSet<u32> = streams.iter().map(|s| s.index).collect();
    seen_map.retain(|id, _| live_ids.contains(id));

    for st in streams {
        // Detect manual move: if we saw this stream before on a different Arctis sink, save override
        if let Some(prev_sink) = seen_map.get(&st.index) {
            if prev_sink != &st.sink_name
                && matches!(st.sink_name.as_str(), SINK_GAME | SINK_CHAT | SINK_MEDIA | SINK_AUX)
            {
                if !st.app_name.is_empty() {
                    let mut ov = load_routing_overrides();
                    if ov.get(&st.app_name) != Some(&st.sink_name) {
                        info!("Manual move detected: '{}' -> {} (saved)", st.app_name, st.sink_name);
                        ov.insert(st.app_name.clone(), st.sink_name.clone());
                        let _ = save_routing_overrides(&ov);
                    }
                }
                seen_map.insert(st.index, st.sink_name.clone());
                continue;
            }
        }

        // First-time stream or landed on physical/wrong sink -> auto-route
        if let Some(desired) = classify_app_sink(&st.app_name, &st.binary, &st.media_name, &overrides) {
            if st.sink_name != desired {
                if move_sink_input(st.index, desired).is_ok() {
                    info!("Auto-routed '{}' (#{}) -> {}", st.app_name, st.index, desired);
                    seen_map.insert(st.index, desired.to_string());
                    continue;
                }
            }
        }
        seen_map.insert(st.index, st.sink_name.clone());
    }
}

/// Stream Guard: keep non-game channels (e.g. Discord Chat / Media) out of Discord screen-share captures.
pub fn enforce_stream_guard() {
    let links = list_pw_links();
    for (src, dsts) in links {
        if src.starts_with("Arctis_Chat:") || src.starts_with("effect_output.sonar-chat-eq:") {
            for dst in dsts {
                let dl = dst.to_lowercase();
                if dl.contains("discord") && dl.contains("capture") || dl.contains("chromium") && dl.contains("input") {
                    info!("StreamGuard: unlinking {src} -> {dst}");
                    pw_unlink_port(&src, &dst);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_app_sink() {
        let mut ov = BTreeMap::new();
        ov.insert("CustomApp".into(), SINK_AUX.into());

        assert_eq!(classify_app_sink("Google Chrome", "chrome", "", &ov), Some(SINK_MEDIA));
        assert_eq!(classify_app_sink("WEBRTC VoiceEngine", "Discord", "", &ov), Some(SINK_CHAT));
        assert_eq!(classify_app_sink("Wow.exe", "wine64-preloader", "", &ov), Some(SINK_GAME));
        assert_eq!(classify_app_sink("CustomApp", "custom", "", &ov), Some(SINK_AUX));
        assert_eq!(classify_app_sink("UnknownTool", "tool", "", &ov), None);
    }
}
