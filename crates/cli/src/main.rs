use anyhow::Result;
use arctis_core::config::{
    load_routing_overrides, save_routing_overrides, ChannelOutputDevices, DBUS_BUS_NAME,
    DBUS_CONFIG_PATH, DBUS_SETTINGS_PATH, DBUS_STATUS_PATH, SINK_AUX, SINK_CHAT, SINK_GAME,
    SINK_MEDIA,
};
use arctis_core::pipewire::{find_headset_sink, list_sinks};
use clap::{Parser, Subcommand};
use serde_json::Value;
use zbus::{Connection, Proxy};

#[derive(Parser)]
#[command(name = "arctis-rs-cli", about = "Fast Rust CLI for Arctis Sound Manager")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show live headset status, battery, wireless mode, and PipeWire link health
    Status,
    /// Show current hardware & general settings
    Settings,
    /// Set a Nova 5 hardware setting (sidetone 0..10, mic-vol 0..15, mic-led off|low|med|high, auto-off 0..90, limiter on|off, wireless speed|range)
    Set { key: String, value: String },
    /// Switch output device for all channels (or one channel) to `headset`, `speakers`, or exact PipeWire sink name
    Output {
        target: String,
        #[arg(short, long)]
        channel: Option<String>,
    },
    /// Pin an application to a channel (game|chat|media|aux)
    Route { app: String, channel: String },
    /// Trigger PipeWire filter-chain & link repair
    Repair,
    /// List available physical PipeWire output sinks
    Sinks,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let conn = Connection::session().await?;

    match cli.cmd {
        Cmd::Status => {
            let p_status = Proxy::new(
                &conn,
                DBUS_BUS_NAME,
                DBUS_STATUS_PATH,
                "name.giacomofurlan.ArctisManager.Next.Status",
            )
            .await?;
            let status_s: String = p_status.call("GetStatus", &()).await?;
            let health_s: String = p_status.call("GetHealth", &()).await?;
            let st: Value = serde_json::from_str(&status_s).unwrap_or(Value::Null);
            let hl: Value = serde_json::from_str(&health_s).unwrap_or(Value::Null);
            println!("=== Headset Status ===");
            println!("{}", serde_json::to_string_pretty(&st)?);
            println!("=== Audio Graph Health ===");
            println!("{}", serde_json::to_string_pretty(&hl)?);
        }
        Cmd::Settings => {
            let p = Proxy::new(
                &conn,
                DBUS_BUS_NAME,
                DBUS_SETTINGS_PATH,
                "name.giacomofurlan.ArctisManager.Next.Settings",
            )
            .await?;
            let s: String = p.call("GetSettings", &()).await?;
            let v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Set { key, value } => {
            let (dbus_key, json_val) = match key.as_str() {
                "sidetone" | "mic_side_tone" => ("mic_side_tone", value.parse::<i64>()?.to_string()),
                "mic-vol" | "mic_volume" => ("mic_volume", value.parse::<i64>()?.to_string()),
                "mic-led" | "mic_mute_led_brightness" => {
                    let n = match value.to_lowercase().as_str() {
                        "off" | "0" => 0,
                        "low" | "1" => 1,
                        "med" | "medium" | "4" => 4,
                        "high" | "10" => 10,
                        _ => anyhow::bail!("mic-led must be off|low|med|high (or 0|1|4|10)"),
                    };
                    ("mic_mute_led_brightness", n.to_string())
                }
                "auto-off" | "pm_shutdown" => {
                    let n = if value.eq_ignore_ascii_case("never") {
                        0
                    } else {
                        value.parse::<i64>()?
                    };
                    ("pm_shutdown", n.to_string())
                }
                "limiter" | "volume_limiter" => {
                    let n = match value.to_lowercase().as_str() {
                        "on" | "1" | "true" => 1,
                        "off" | "0" | "false" => 0,
                        _ => anyhow::bail!("limiter must be on|off"),
                    };
                    ("volume_limiter", n.to_string())
                }
                "wireless" | "wireless_mode" => {
                    let n = match value.to_lowercase().as_str() {
                        "speed" | "1" => 1,
                        "range" | "0" => 0,
                        _ => anyhow::bail!("wireless must be speed|range"),
                    };
                    ("wireless_mode", n.to_string())
                }
                other => (other, value),
            };
            let p = Proxy::new(
                &conn,
                DBUS_BUS_NAME,
                DBUS_SETTINGS_PATH,
                "name.giacomofurlan.ArctisManager.Next.Settings",
            )
            .await?;
            let ok: bool = p.call("SetSetting", &(dbus_key, json_val.as_str())).await?;
            println!("{dbus_key} = {json_val} -> {}", if ok { "ok" } else { "failed" });
        }
        Cmd::Output { target, channel } => {
            let sinks = list_sinks()?;
            let resolved = match target.to_lowercase().as_str() {
                "headset" | "nova5" | "nova" => find_headset_sink(&sinks)
                    .ok_or_else(|| anyhow::anyhow!("No SteelSeries headset sink found"))?,
                "speakers" | "analog" => sinks
                    .iter()
                    .find(|s| !s.is_virtual && !s.is_headset && s.name.contains("analog-stereo"))
                    .or_else(|| sinks.iter().find(|s| !s.is_virtual && !s.is_headset))
                    .map(|s| s.name.clone())
                    .ok_or_else(|| anyhow::anyhow!("No non-headset speaker sink found"))?,
                _ => target,
            };

            let mut devs = ChannelOutputDevices::load();
            match channel.as_deref() {
                Some("game") => devs.game = Some(resolved.clone()),
                Some("chat") => devs.chat = Some(resolved.clone()),
                Some("media") => devs.media = Some(resolved.clone()),
                Some("aux") => devs.aux = Some(resolved.clone()),
                None => devs.set_all(Some(resolved.clone())),
                Some(c) => anyhow::bail!("unknown channel: {c}"),
            }
            devs.save()?;

            let p = Proxy::new(
                &conn,
                DBUS_BUS_NAME,
                DBUS_CONFIG_PATH,
                "name.giacomofurlan.ArctisManager.Next.Config",
            )
            .await?;
            let ok: bool = p.call("ApplyChannelOutputs", &()).await?;
            println!("Switched output -> {resolved} ({})", if ok { "ok" } else { "failed" });
        }
        Cmd::Route { app, channel } => {
            let sink = match channel.to_lowercase().as_str() {
                "game" => SINK_GAME,
                "chat" => SINK_CHAT,
                "media" => SINK_MEDIA,
                "aux" => SINK_AUX,
                _ => anyhow::bail!("channel must be game|chat|media|aux"),
            };
            let mut ov = load_routing_overrides();
            ov.insert(app.clone(), sink.into());
            save_routing_overrides(&ov)?;
            println!("Pinned '{app}' -> {sink}");
        }
        Cmd::Repair => {
            let p = Proxy::new(
                &conn,
                DBUS_BUS_NAME,
                DBUS_STATUS_PATH,
                "name.giacomofurlan.ArctisManager.Next.Status",
            )
            .await?;
            let res: String = p.call("RepairAudio", &()).await?;
            println!("{res}");
        }
        Cmd::Sinks => {
            for s in list_sinks()? {
                if !s.is_virtual {
                    println!("{}  [{}]{}", s.name, s.description, if s.is_headset { " (HEADSET)" } else { "" });
                }
            }
        }
    }
    Ok(())
}
