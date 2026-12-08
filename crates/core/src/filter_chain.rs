use crate::config::{
    atomic_write, pipewire_filter_chain_dir, GeneralSettings, MicroProcessingState, SonarEqBand,
    SonarEqState, SpatialTuningFile,
};
use anyhow::Result;
use std::path::Path;
use std::process::Command;
use tracing::{info, warn};

const LADSPA_RNNOISE: &str = "/usr/lib64/ladspa/librnnoise_ladspa.so";
const LADSPA_GATE: &str = "/usr/lib64/ladspa/gate_1410.so";
const LADSPA_COMP: &str = "/usr/lib64/ladspa/sc4m_1916.so";

#[derive(Debug, Clone)]
pub struct EqPreset {
    pub name: &'static str,
    pub category: &'static str,
    pub gains_10: [f64; 10],
}

pub const SONAR_PRESETS: &[EqPreset] = &[
    EqPreset {
        name: "Flat",
        category: "General",
        gains_10: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    EqPreset {
        name: "Immersion",
        category: "Game",
        gains_10: [3.5, 4.5, 2.5, -1.5, -1.0, 0.5, 1.5, 2.5, 3.0, 2.5],
    },
    EqPreset {
        name: "FPS Footsteps",
        category: "Game",
        gains_10: [-4.0, -3.5, -2.0, -1.0, 0.5, 2.0, 4.5, 5.5, 3.0, 1.0],
    },
    EqPreset {
        name: "MMO / WoW",
        category: "Game",
        gains_10: [2.0, 3.0, 1.5, -1.5, 0.0, 1.5, 2.5, 2.0, 2.5, 2.0],
    },
    EqPreset {
        name: "Music Warm",
        category: "Media",
        gains_10: [3.0, 3.5, 2.0, 0.5, -0.5, 0.0, 1.0, 2.0, 2.5, 2.0],
    },
    EqPreset {
        name: "Vocal Clarity",
        category: "Chat",
        gains_10: [-6.0, -4.0, -2.0, -1.0, 1.0, 2.5, 3.5, 2.5, 0.5, -1.0],
    },
    EqPreset {
        name: "Broadcast Mic",
        category: "Micro",
        gains_10: [-12.0, 0.0, 0.0, -3.0, -2.0, 0.0, 2.0, 3.0, 1.0, 0.0],
    },
    EqPreset {
        name: "Deep Voice Mic",
        category: "Micro",
        gains_10: [-10.0, 2.0, 2.5, -2.0, -1.5, 0.5, 2.5, 2.0, 0.5, 0.0],
    },
];

fn bq_label(band_type: &str) -> &'static str {
    match band_type {
        "lowShelving" | "lowshelf" => "bq_lowshelf",
        "highShelving" | "highshelf" => "bq_highshelf",
        "lowPass" | "lowpass" => "bq_lowpass",
        "highPass" | "highpass" => "bq_highpass",
        _ => "bq_peaking",
    }
}

fn pad_18_bands(bands: &[SonarEqBand]) -> Vec<(String, f64, f64, f64)> {
    // ASM uses 18 fixed slots (bq0..bq15 peaking, bq16 lowshelf, bq17 highshelf)
    let mut peaking: Vec<(f64, f64, f64)> = Vec::new();
    let mut low = (31.0, 0.7071, 0.0);
    let mut high = (16000.0, 0.7071, 0.0);

    for b in bands {
        let g = if b.enabled { b.gain.clamp(-12.0, 12.0) } else { 0.0 };
        let q = b.q.clamp(0.2, 10.0);
        let f = b.freq.clamp(20.0, 20000.0);
        match bq_label(&b.band_type) {
            "bq_lowshelf" => low = (f, q, g),
            "bq_highshelf" => high = (f, q, g),
            _ => {
                if peaking.len() < 16 {
                    peaking.push((f, q, g));
                }
            }
        }
    }
    while peaking.len() < 16 {
        peaking.push((1000.0, 0.7071, 0.0));
    }

    let mut out = Vec::with_capacity(18);
    for (f, q, g) in peaking {
        out.push(("bq_peaking".into(), f, q, g));
    }
    out.push(("bq_lowshelf".into(), low.0, low.1, low.2));
    out.push(("bq_highshelf".into(), high.0, high.1, high.2));
    out
}

/// Generate PipeWire filter-chain config for `sonar-micro-eq.conf` (10-band EQ + ClearCast RNNoise + Gate + Compressor).
pub fn render_sonar_micro_conf(
    eq: &SonarEqState,
    proc_state: &MicroProcessingState,
    mic_source: &str,
) -> String {
    let slots = pad_18_bands(&eq.bands);
    let mut nodes = String::new();
    let mut links = String::new();

    for (i, (lbl, f, q, g)) in slots.iter().enumerate() {
        nodes.push_str(&format!(
            "                    {{ type = builtin  name = bq{i}  label = {lbl}\n                      control = {{ Freq = {f:.1}  Q = {q:.4}  Gain = {g:.2} }} }}\n"
        ));
        if i > 0 {
            links.push_str(&format!(
                "                    {{ output = \"bq{}:Out\"  input = \"bq{i}:In\" }}\n",
                i - 1
            ));
        }
    }

    nodes.push_str(&format!(
        "                    {{ type = builtin  name = macro_basses  label = bq_peaking\n                      control = {{ Freq = 80.0  Q = 0.5  Gain = {:.2} }} }}\n",
        eq.basses_db
    ));
    nodes.push_str(&format!(
        "                    {{ type = builtin  name = macro_voix  label = bq_peaking\n                      control = {{ Freq = 2000.0  Q = 0.6  Gain = {:.2} }} }}\n",
        eq.voix_db
    ));
    nodes.push_str(&format!(
        "                    {{ type = builtin  name = macro_aigus  label = bq_peaking\n                      control = {{ Freq = 9000.0  Q = 0.8  Gain = {:.2} }} }}\n",
        eq.aigus_db
    ));
    nodes.push_str(&format!(
        "                    {{ type = builtin  name = boost  label = bq_highshelf\n                      control = {{ Freq = 10.0  Q = 0.7071  Gain = {:.2} }} }}\n",
        eq.boost_db
    ));

    links.push_str("                    { output = \"bq17:Out\"  input = \"macro_basses:In\" }\n");
    links.push_str("                    { output = \"macro_basses:Out\"  input = \"macro_voix:In\" }\n");
    links.push_str("                    { output = \"macro_voix:Out\"  input = \"macro_aigus:In\" }\n");
    links.push_str("                    { output = \"macro_aigus:Out\"  input = \"boost:In\" }\n");

    let mut last_out = String::from("boost:Out");

    if proc_state.noise_canceling.enabled && Path::new(LADSPA_RNNOISE).exists() {
        let vad = (proc_state.noise_canceling.value * 100.0).clamp(0.0, 99.0);
        nodes.push_str(&format!(
            "                    {{ type = ladspa  name = rnnoise\n                      plugin = {LADSPA_RNNOISE}  label = noise_suppressor_mono\n                      control = {{ \"VAD Threshold (%)\" = {vad:.1} }} }}\n"
        ));
        links.push_str(&format!(
            "                    {{ output = \"{last_out}\"  input = \"rnnoise:Input\" }}\n"
        ));
        last_out = "rnnoise:Output".into();
    }

    if proc_state.noise_gate.enabled && Path::new(LADSPA_GATE).exists() {
        let thresh = proc_state.noise_gate.value.clamp(-70.0, 0.0);
        nodes.push_str(&format!(
            "                    {{ type = ladspa  name = gate\n                      plugin = {LADSPA_GATE}  label = gate\n                      control = {{ \"Threshold (dB)\" = {thresh:.1}  \"Attack (ms)\" = 5.0  \"Hold (ms)\" = 120.0  \"Decay (ms)\" = 200.0  \"Range (dB)\" = -60.0 }} }}\n"
        ));
        links.push_str(&format!(
            "                    {{ output = \"{last_out}\"  input = \"gate:Input\" }}\n"
        ));
        last_out = "gate:Output".into();
    }

    if proc_state.compressor.enabled && Path::new(LADSPA_COMP).exists() {
        let amt = proc_state.compressor.value.clamp(0.0, 1.0);
        let ratio = 1.5 + amt * 4.5;
        let thresh = -12.0 - amt * 18.0;
        let makeup = amt * 6.0;
        nodes.push_str(&format!(
            "                    {{ type = ladspa  name = compressor\n                      plugin = {LADSPA_COMP}  label = sc4m\n                      control = {{ \"RMS/peak\" = 0  \"Attack time (ms)\" = 10.0  \"Release time (ms)\" = 150.0  \"Threshold level (dB)\" = {thresh:.1}  \"Ratio (1:n)\" = {ratio:.2}  \"Knee radius (dB)\" = 6.0  \"Makeup gain (dB)\" = {makeup:.1} }} }}\n"
        ));
        links.push_str(&format!(
            "                    {{ output = \"{last_out}\"  input = \"compressor:Input\" }}\n"
        ));
        last_out = "compressor:Output".into();
    }

    format!(
        r#"# Auto-generated by arctis-rs — DO NOT EDIT
# ASM-CONF-VERSION: 6
# Channel: micro  |  Band slots: 18  |  Macros: 3
context.modules = [
  {{ name = libpipewire-module-filter-chain
    flags = [ nofail ]
    args = {{
      node.description = "Sonar Micro EQ"
      filter.graph = {{
        nodes = [
{nodes}        ]
        links = [
{links}        ]
        inputs  = [ "bq0:In" ]
        outputs = [ "{last_out}" ]
      }}
      capture.props = {{
        node.name      = "effect_input.sonar-micro-eq"
        node.passive   = true
        node.autoconnect     = false
        state.restore-target = false
        target.object  = "{mic_source}"
        audio.rate     = 48000
        audio.channels = 1
        audio.position = [ MONO ]
      }}
      playback.props = {{
        node.name             = "effect_output.sonar-micro-eq"
        media.class           = Audio/Source
        audio.rate            = 48000
        audio.channels        = 1
        audio.position        = [ MONO ]
        node.latency          = 1024/48000
        node.lock-quantum     = true
        priority.session      = 1010
      }}
    }}
  }}
]
"#
    )
}

/// Generate PipeWire filter-chain config for 8-channel Game/Media EQ (`sonar-game-eq.conf`, `sonar-media-eq.conf`).
pub fn render_sonar_8ch_conf(channel: &str, eq: &SonarEqState) -> String {
    let (desc, target) = match channel {
        "media" => ("Sonar Media EQ", "effect_input.virtual-surround-7.1-hesuvi-media"),
        "aux" => ("Sonar Aux EQ", "effect_input.virtual-surround-7.1-hesuvi-aux"),
        _ => ("Sonar Game EQ", "effect_input.virtual-surround-7.1-hesuvi"),
    };
    let slots = pad_18_bands(&eq.bands);
    let mut nodes = String::new();
    let mut links = String::new();

    for (i, (lbl, f, q, g)) in slots.iter().enumerate() {
        nodes.push_str(&format!(
            "                    {{ type = builtin  name = bq{i}  label = {lbl}\n                      control = {{ Freq = {f:.1}  Q = {q:.4}  Gain = {g:.2} }} }}\n"
        ));
        if i > 0 {
            links.push_str(&format!(
                "                    {{ output = \"bq{}:Out\"  input = \"bq{i}:In\" }}\n",
                i - 1
            ));
        }
    }
    nodes.push_str(&format!(
        "                    {{ type = builtin  name = macro_basses  label = bq_peaking\n                      control = {{ Freq = 80.0  Q = 0.5  Gain = {:.2} }} }}\n",
        eq.basses_db
    ));
    nodes.push_str(&format!(
        "                    {{ type = builtin  name = macro_voix  label = bq_peaking\n                      control = {{ Freq = 2000.0  Q = 0.6  Gain = {:.2} }} }}\n",
        eq.voix_db
    ));
    nodes.push_str(&format!(
        "                    {{ type = builtin  name = macro_aigus  label = bq_peaking\n                      control = {{ Freq = 9000.0  Q = 0.8  Gain = {:.2} }} }}\n",
        eq.aigus_db
    ));
    nodes.push_str(&format!(
        "                    {{ type = builtin  name = boost  label = bq_highshelf\n                      control = {{ Freq = 10.0  Q = 0.7071  Gain = {:.2} }} }}\n",
        eq.boost_db
    ));

    let sv = eq.smart_volume.clone().unwrap_or_default();
    let (ratio, thresh, makeup) = if sv.enabled {
        let lvl = sv.level.clamp(0.0, 1.0);
        (1.0 + lvl * 3.0, -18.0 - lvl * 12.0, lvl * 4.0)
    } else {
        (1.0, -18.0, 0.0)
    };
    nodes.push_str(&format!(
        "                    {{ type = ladspa  name = compressor  plugin = {LADSPA_COMP}  label = sc4m\n                      control = {{ \"RMS/peak\" = 0  \"Attack time (ms)\" = 10.0  \"Release time (ms)\" = 200.0  \"Threshold level (dB)\" = {thresh:.1}  \"Ratio (1:n)\" = {ratio:.2}  \"Knee radius (dB)\" = 6.0  \"Makeup gain (dB)\" = {makeup:.1} }} }}\n"
    ));

    links.push_str("                    { output = \"bq17:Out\"  input = \"macro_basses:In\" }\n");
    links.push_str("                    { output = \"macro_basses:Out\"  input = \"macro_voix:In\" }\n");
    links.push_str("                    { output = \"macro_voix:Out\"  input = \"macro_aigus:In\" }\n");
    links.push_str("                    { output = \"macro_aigus:Out\"  input = \"boost:In\" }\n");
    links.push_str("                    { output = \"boost:Out\"  input = \"compressor:Input\" }\n");

    format!(
        r#"# Auto-generated by arctis-rs — DO NOT EDIT
# ASM-CONF-VERSION: 6
# Channel: {channel}  |  Band slots: 18  |  Macros: 3
context.modules = [
  {{ name = libpipewire-module-filter-chain
    flags = [ nofail ]
    args = {{
      node.description = "{desc}"
      filter.graph = {{
        nodes = [
{nodes}        ]
        links = [
{links}        ]
      }}
      capture.props = {{
        node.name         = "effect_input.sonar-{channel}-eq"
        media.class       = Audio/Sink/Internal
        priority.session  = 1000
        audio.channels = 8
        audio.position = [ FL FR FC LFE RL RR SL SR ]
      }}
      playback.props = {{
        node.name           = "effect_output.sonar-{channel}-eq"
        node.target         = "{target}"
        target.object       = "{target}"
        node.autoconnect     = false
        state.restore-target = false
        node.dont-fallback  = true
        node.linger         = true
        node.pause-on-idle  = false
        audio.channels      = 8
        audio.position      = [ FL FR FC LFE RL RR SL SR ]
      }}
    }}
  }}
]
"#
    )
}

/// Generate PipeWire filter-chain config for 2-channel Chat EQ (`sonar-chat-eq.conf`).
pub fn render_sonar_chat_conf(eq: &SonarEqState, target_sink: &str) -> String {
    let slots = pad_18_bands(&eq.bands);
    let mut nodes = String::new();
    let mut links = String::new();

    for side in ["L", "R"] {
        for (i, (lbl, f, q, g)) in slots.iter().enumerate() {
            nodes.push_str(&format!(
                "                    {{ type = builtin  name = bq{i}_{side}  label = {lbl}\n                      control = {{ Freq = {f:.1}  Q = {q:.4}  Gain = {g:.2} }} }}\n"
            ));
            if i > 0 {
                links.push_str(&format!(
                    "                    {{ output = \"bq{}_{side}:Out\"  input = \"bq{i}_{side}:In\" }}\n",
                    i - 1
                ));
            }
        }
        nodes.push_str(&format!(
            "                    {{ type = builtin  name = macro_basses_{side}  label = bq_peaking\n                      control = {{ Freq = 80.0  Q = 0.5  Gain = {:.2} }} }}\n",
            eq.basses_db
        ));
        nodes.push_str(&format!(
            "                    {{ type = builtin  name = macro_voix_{side}  label = bq_peaking\n                      control = {{ Freq = 2000.0  Q = 0.6  Gain = {:.2} }} }}\n",
            eq.voix_db
        ));
        nodes.push_str(&format!(
            "                    {{ type = builtin  name = macro_aigus_{side}  label = bq_peaking\n                      control = {{ Freq = 9000.0  Q = 0.8  Gain = {:.2} }} }}\n",
            eq.aigus_db
        ));
        nodes.push_str(&format!(
            "                    {{ type = builtin  name = boost_{side}  label = bq_highshelf\n                      control = {{ Freq = 10.0  Q = 0.7071  Gain = {:.2} }} }}\n",
            eq.boost_db
        ));
        nodes.push_str(&format!(
            "                    {{ type = ladspa  name = comp_{side}  plugin = {LADSPA_COMP}  label = sc4m\n                      control = {{ \"RMS/peak\" = 0  \"Attack time (ms)\" = 10.0  \"Release time (ms)\" = 200.0  \"Threshold level (dB)\" = -18.0  \"Ratio (1:n)\" = 1.0  \"Knee radius (dB)\" = 6.0  \"Makeup gain (dB)\" = 0.0 }} }}\n"
        ));
        links.push_str(&format!("                    {{ output = \"bq17_{side}:Out\"  input = \"macro_basses_{side}:In\" }}\n"));
        links.push_str(&format!("                    {{ output = \"macro_basses_{side}:Out\"  input = \"macro_voix_{side}:In\" }}\n"));
        links.push_str(&format!("                    {{ output = \"macro_voix_{side}:Out\"  input = \"macro_aigus_{side}:In\" }}\n"));
        links.push_str(&format!("                    {{ output = \"macro_aigus_{side}:Out\"  input = \"boost_{side}:In\" }}\n"));
        links.push_str(&format!("                    {{ output = \"boost_{side}:Out\"  input = \"comp_{side}:Input\" }}\n"));
    }

    format!(
        r#"# Auto-generated by arctis-rs — DO NOT EDIT
# ASM-CONF-VERSION: 6
# Channel: chat  |  Band slots: 18  |  Macros: 3
context.modules = [
  {{ name = libpipewire-module-filter-chain
    flags = [ nofail ]
    args = {{
      node.description = "Sonar Chat EQ"
      filter.graph = {{
        nodes = [
{nodes}        ]
        links = [
{links}        ]
        inputs  = [ "bq0_L:In"  "bq0_R:In" ]
        outputs = [ "comp_L:Output"  "comp_R:Output" ]
      }}
      capture.props = {{
        node.name         = "effect_input.sonar-chat-eq"
        media.class       = Audio/Sink/Internal
        priority.session  = 1000
        audio.channels = 2
        audio.position = [ FL FR ]
      }}
      playback.props = {{
        node.name           = "effect_output.sonar-chat-eq"
        node.target         = "{target_sink}"
        target.object       = "{target_sink}"
        node.autoconnect     = false
        state.restore-target = false
        node.dont-fallback  = true
        node.linger         = true
        node.pause-on-idle  = false
        audio.channels      = 2
        audio.position      = [ FL FR ]
      }}
    }}
  }}
]
"#
    )
}

/// Apply channel EQ to disk and restart filter-chain.service.
pub fn write_and_reload_channel_eq(channel: &str) -> Result<()> {
    let dir = pipewire_filter_chain_dir();
    let eq = SonarEqState::load(channel);
    let conf_path = dir.join(format!("sonar-{channel}-eq.conf"));
    let content = match channel {
        "micro" => {
            let proc_state = MicroProcessingState::load();
            let gs = GeneralSettings::load();
            let mic_src = gs
                .micro_input_source
                .unwrap_or_else(|| "alsa_input.usb-SteelSeries_SteelSeries_Arctis_Nova_5-00.mono-fallback".into());
            render_sonar_micro_conf(&eq, &proc_state, &mic_src)
        }
        "chat" => {
            let devs = crate::config::ChannelOutputDevices::load();
            let target = devs
                .chat
                .unwrap_or_else(|| "alsa_output.usb-SteelSeries_SteelSeries_Arctis_Nova_5-00.analog-stereo".into());
            render_sonar_chat_conf(&eq, &target)
        }
        "game" | "media" | "aux" => render_sonar_8ch_conf(channel, &eq),
        _ => anyhow::bail!("unsupported EQ channel: {channel}"),
    };

    atomic_write(&conf_path, &content)?;
    info!("Wrote {}", conf_path.display());
    restart_filter_chain_service()
}

pub fn apply_spatial_tuning_gain(channel: &str) -> Result<()> {
    let tuning = SpatialTuningFile::load(channel);
    let gain_db = (tuning.default.immersion as f64 / 50.0) * 6.0;
    let file_name = match channel {
        "media" => "sink-virtual-surround-7.1-hesuvi-media.conf",
        "aux" => "sink-virtual-surround-7.1-hesuvi-aux.conf",
        _ => "sink-virtual-surround-7.1-hesuvi.conf",
    };
    let p = pipewire_filter_chain_dir().join(file_name);
    if !p.exists() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(&p)?;
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        if line.contains("label = bq_highshelf") && line.contains("Gain = ") {
            if let Some(pos) = line.find("Gain = ") {
                let prefix = &line[..pos + 7];
                out.push_str(&format!("{prefix}{gain_db:.1} }} }}\n"));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    atomic_write(&p, &out)?;
    restart_filter_chain_service()
}

pub fn restart_filter_chain_service() -> Result<()> {
    let st = Command::new("systemctl")
        .args(["--user", "restart", "filter-chain.service"])
        .status()?;
    if !st.success() {
        warn!("systemctl --user restart filter-chain.service returned {st}");
    }
    std::thread::sleep(std::time::Duration::from_millis(600));
    let _ = crate::pipewire::apply_all_pipewire_links();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_sonar_micro_conf() {
        let eq = SonarEqState::default();
        let mut mp = MicroProcessingState::default();
        mp.noise_canceling.enabled = true;
        mp.noise_canceling.value = 0.85;
        let conf = render_sonar_micro_conf(&eq, &mp, "alsa_input.test");
        assert!(conf.contains("effect_input.sonar-micro-eq"));
        assert!(conf.contains("effect_output.sonar-micro-eq"));
        assert!(conf.contains("alsa_input.test"));
    }

    #[test]
    fn test_render_sonar_8ch_conf() {
        let eq = SonarEqState::default();
        let conf = render_sonar_8ch_conf("game", &eq);
        assert!(conf.contains("effect_input.sonar-game-eq"));
        assert!(conf.contains("effect_input.virtual-surround-7.1-hesuvi"));
        assert!(conf.contains("audio.channels = 8"));
    }
}
