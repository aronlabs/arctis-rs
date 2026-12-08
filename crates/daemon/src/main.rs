mod tray;

use anyhow::Result;
use arctis_core::config::{
    load_default_profile_volumes, load_hw_eq_bands, save_hw_eq_bands, DeviceSettings,
    GeneralSettings, DBUS_BUS_NAME, DBUS_CONFIG_PATH, DBUS_SETTINGS_PATH, DBUS_STATUS_PATH,
    SINK_AUX, SINK_CHAT, SINK_GAME, SINK_MEDIA,
};
use arctis_core::filter_chain::{
    apply_spatial_tuning_gain, restart_filter_chain_service, write_and_reload_channel_eq,
};
use arctis_core::hid::{HeadsetStatus, Nova5Hid};
use arctis_core::pipewire::{
    apply_all_pipewire_links, enforce_stream_guard, list_sinks, list_sources, route_active_streams,
    set_sink_volume, LoopbackSupervisor,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command as TokioCommand;
use tokio::sync::Notify;
use tracing::{info, warn};
use zbus::object_server::SignalEmitter;
use zbus::{interface, Connection};

struct DaemonState {
    status: Arc<Mutex<HeadsetStatus>>,
    device_settings: Arc<Mutex<DeviceSettings>>,
    general_settings: Arc<Mutex<GeneralSettings>>,
    hid: Arc<Mutex<Option<Arc<Nova5Hid>>>>,
    loopbacks: Arc<LoopbackSupervisor>,
    seen_streams: Arc<Mutex<HashMap<u32, String>>>,
    status_notify: Arc<Notify>,
    stop: Arc<AtomicBool>,
}

impl DaemonState {
    fn new() -> Arc<Self> {
        let general_settings = GeneralSettings::load();
        let device_settings = DeviceSettings::load(0x1038, 0x2232);
        Arc::new(Self {
            status: Arc::new(Mutex::new(HeadsetStatus::default())),
            device_settings: Arc::new(Mutex::new(device_settings)),
            general_settings: Arc::new(Mutex::new(general_settings)),
            hid: Arc::new(Mutex::new(None)),
            loopbacks: Arc::new(LoopbackSupervisor::new()),
            seen_streams: Arc::new(Mutex::new(HashMap::new())),
            status_notify: Arc::new(Notify::new()),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    fn device_name(&self) -> String {
        self.status.lock().unwrap().device_name.clone()
    }

    fn aux_enabled(&self) -> bool {
        self.general_settings.lock().unwrap().aux_enabled
    }

    fn status_json(&self) -> String {
        self.status.lock().unwrap().to_dbus_json().to_string()
    }

    fn health_json(&self) -> String {
        let mut h = apply_all_pipewire_links().unwrap_or_else(|_| arctis_core::pipewire::LinkHealth {
            loopbacks_alive: Vec::new(),
            virtual_sinks_present: Vec::new(),
            headset_sink: None,
            micro_linked: false,
            channel_targets: BTreeMap::new(),
        });
        h.loopbacks_alive = self.loopbacks.alive_names();
        let st = self.status.lock().unwrap().clone();
        json!({
            "ok": !h.virtual_sinks_present.is_empty(),
            "engine": "arctis-rs",
            "dongle_connected": st.connected_dongle,
            "headset_power": st.power,
            "battery_pct": st.battery_pct,
            "charging": st.charging,
            "loopbacks_alive": h.loopbacks_alive,
            "virtual_sinks_present": h.virtual_sinks_present,
            "headset_sink": h.headset_sink,
            "micro_linked": h.micro_linked,
            "channel_targets": h.channel_targets,
        })
        .to_string()
    }
}

struct DbusStatus {
    state: Arc<DaemonState>,
}

#[interface(name = "name.giacomofurlan.ArctisManager.Next.Status")]
impl DbusStatus {
    async fn get_status(&self) -> String {
        self.state.status_json()
    }

    async fn get_health(&self) -> String {
        let st = self.state.clone();
        tokio::task::spawn_blocking(move || st.health_json())
            .await
            .unwrap_or_else(|_| "{}".into())
    }

    async fn repair_audio(&self) -> String {
        let st = self.state.clone();
        tokio::task::spawn_blocking(move || {
            let mut steps = Vec::new();
            if let Err(e) = restart_filter_chain_service() {
                return json!({"ok": false, "error": e.to_string()}).to_string();
            }
            steps.push("restarted filter-chain.service");
            st.loopbacks.ensure_all(st.aux_enabled(), &st.device_name());
            steps.push("verified pw-loopback nodes");
            let _ = apply_all_pipewire_links();
            steps.push("re-linked sonar & physical outputs");
            route_active_streams(&st.seen_streams);
            enforce_stream_guard();
            steps.push("re-routed active streams");
            json!({"ok": true, "steps": steps}).to_string()
        })
        .await
        .unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()}).to_string())
    }

    #[zbus(signal)]
    async fn status_changed(emitter: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn health_changed(emitter: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;
}

struct DbusConfig {
    state: Arc<DaemonState>,
}

#[interface(name = "name.giacomofurlan.ArctisManager.Next.Config")]
impl DbusConfig {
    async fn apply_channel_outputs(&self) -> bool {
        tokio::task::spawn_blocking(|| {
            match apply_all_pipewire_links() {
                Ok(h) => {
                    info!("ApplyChannelOutputs -> {:?}", h.channel_targets);
                    true
                }
                Err(e) => {
                    warn!("ApplyChannelOutputs failed: {e}");
                    false
                }
            }
        })
        .await
        .unwrap_or(false)
    }

    async fn reload_configs(&self) -> bool {
        let st = self.state.clone();
        tokio::task::spawn_blocking(move || {
            *st.general_settings.lock().unwrap() = GeneralSettings::load();
            let (vid, pid) = {
                let s = st.status.lock().unwrap();
                (s.vendor_id, s.product_id)
            };
            *st.device_settings.lock().unwrap() = DeviceSettings::load(vid, pid);
            st.loopbacks.ensure_all(st.aux_enabled(), &st.device_name());
            let _ = apply_all_pipewire_links();
            true
        })
        .await
        .unwrap_or(false)
    }

    async fn recreate_loopbacks(&self) -> bool {
        let st = self.state.clone();
        tokio::task::spawn_blocking(move || {
            st.loopbacks
                .recreate(&["game", "chat", "media", "aux"], st.aux_enabled(), &st.device_name());
            let _ = apply_all_pipewire_links();
            true
        })
        .await
        .unwrap_or(false)
    }

    async fn recreate_loopbacks_game_media(&self) -> bool {
        let st = self.state.clone();
        tokio::task::spawn_blocking(move || {
            st.loopbacks
                .recreate(&["game", "media"], st.aux_enabled(), &st.device_name());
            let _ = apply_all_pipewire_links();
            true
        })
        .await
        .unwrap_or(false)
    }

    async fn recreate_loopback_single(&self, channel: String) -> bool {
        let st = self.state.clone();
        tokio::task::spawn_blocking(move || {
            st.loopbacks
                .recreate(&[channel.as_str()], st.aux_enabled(), &st.device_name());
            let _ = apply_all_pipewire_links();
            true
        })
        .await
        .unwrap_or(false)
    }

    async fn apply_spatial_audio(&self) -> bool {
        tokio::task::spawn_blocking(|| {
            let r1 = apply_spatial_tuning_gain("game");
            let r2 = apply_spatial_tuning_gain("media");
            r1.is_ok() && r2.is_ok()
        })
        .await
        .unwrap_or(false)
    }

    async fn regenerate_hesuvi(&self) -> bool {
        self.apply_spatial_audio().await
    }

    async fn reset_filter_chain_safe_mode(&self) -> bool {
        tokio::task::spawn_blocking(|| restart_filter_chain_service().is_ok())
            .await
            .unwrap_or(false)
    }

    /// Extended method: regenerate PipeWire filter-chain conf for a Sonar EQ channel (`game`, `chat`, `media`, `aux`, `micro`) and reload.
    async fn apply_eq_channel(&self, channel: String) -> bool {
        tokio::task::spawn_blocking(move || match write_and_reload_channel_eq(&channel) {
            Ok(()) => {
                info!("ApplyEqChannel({channel}) succeeded");
                true
            }
            Err(e) => {
                warn!("ApplyEqChannel({channel}) failed: {e}");
                false
            }
        })
        .await
        .unwrap_or(false)
    }
}

struct DbusSettings {
    state: Arc<DaemonState>,
}

#[interface(name = "name.giacomofurlan.ArctisManager.Next.Settings")]
impl DbusSettings {
    async fn get_settings(&self) -> String {
        let gs = self.state.general_settings.lock().unwrap().clone();
        let ds = self.state.device_settings.lock().unwrap().clone();
        let st = self.state.status.lock().unwrap().clone();
        json!({
            "general": gs,
            "permission_error": false,
            "device": ds.to_json_map(),
            "device_name": st.device_name,
            "vendor_id": format!("0x{:04x}", st.vendor_id),
            "product_id": format!("0x{:04x}", st.product_id),
            "has_dac": false,
            "has_hardware_eq": true,
            "hardware_eq_range_db": 10,
            "engine": "arctis-rs",
        })
        .to_string()
    }

    async fn set_setting(&self, setting: String, value_json: String) -> bool {
        let Ok(val) = serde_json::from_str::<Value>(&value_json) else {
            warn!("SetSetting invalid JSON for {setting}: {value_json}");
            return false;
        };

        // General settings
        if setting == "aux_enabled" {
            if let Some(b) = val.as_bool() {
                {
                    let mut gs = self.state.general_settings.lock().unwrap();
                    gs.aux_enabled = b;
                    let _ = gs.save();
                }
                let st = self.state.clone();
                tokio::task::spawn_blocking(move || {
                    st.loopbacks.ensure_all(st.aux_enabled(), &st.device_name());
                    let _ = apply_all_pipewire_links();
                });
                return true;
            }
            return false;
        }
        if setting == "micro_input_source" {
            if let Some(s) = val.as_str() {
                {
                    let mut gs = self.state.general_settings.lock().unwrap();
                    gs.micro_input_source = Some(s.to_string());
                    let _ = gs.save();
                }
                tokio::task::spawn_blocking(|| {
                    let _ = apply_all_pipewire_links();
                });
                return true;
            }
            return false;
        }

        // Hardware device settings
        let Some(num) = val
            .as_i64()
            .or_else(|| val.as_bool().map(|b| if b { 1 } else { 0 }))
        else {
            warn!("SetSetting {setting}: expected integer/bool, got {val}");
            return false;
        };

        let (vid, pid) = {
            let s = self.state.status.lock().unwrap();
            (s.vendor_id, s.product_id)
        };
        {
            let mut ds = self.state.device_settings.lock().unwrap();
            if let Err(e) = ds.set_value(&setting, num) {
                warn!("SetSetting {setting} rejected: {e}");
                return false;
            }
            let _ = ds.save(vid, pid);
        }

        if setting == "pm_shutdown" {
            let mut gs = self.state.general_settings.lock().unwrap();
            gs.headset_idle_off_minutes = num;
            let _ = gs.save();
        }
        if setting == "wireless_mode" {
            let mut s = self.state.status.lock().unwrap();
            s.wireless_mode = if num == 0 { "range".into() } else { "speed".into() };
            self.state.status_notify.notify_one();
        }

        let hid_opt = self.state.hid.lock().unwrap().clone();
        if let Some(hid) = hid_opt {
            let key = setting.clone();
            let ok = tokio::task::spawn_blocking(move || hid.apply_setting(&key, num).is_ok())
                .await
                .unwrap_or(false);
            return ok;
        }
        true
    }

    async fn send_eq_command(&self, bands_json: String) -> bool {
        let Ok(arr) = serde_json::from_str::<Vec<i64>>(&bands_json) else {
            return false;
        };
        if arr.len() != 10 {
            return false;
        }
        let mut bands = [20u8; 10];
        for (i, v) in arr.iter().enumerate() {
            bands[i] = (*v).clamp(0, 40) as u8;
        }
        if save_hw_eq_bands(&bands).is_err() {
            return false;
        }
        let hid_opt = self.state.hid.lock().unwrap().clone();
        if let Some(hid) = hid_opt {
            return tokio::task::spawn_blocking(move || {
                hid.send_hardware_eq("Custom", &bands).is_ok()
            })
            .await
            .unwrap_or(false);
        }
        true
    }

    async fn get_eq_bands(&self) -> String {
        let bands = load_hw_eq_bands();
        serde_json::to_string(&bands.to_vec()).unwrap_or_else(|_| "[20,20,20,20,20,20,20,20,20,20]".into())
    }

    async fn read_hardware_eq(&self) -> String {
        let hid_opt = self.state.hid.lock().unwrap().clone();
        let Some(hid) = hid_opt else {
            return json!({"ok": false, "error": "no_device"}).to_string();
        };
        tokio::task::spawn_blocking(move || {
            let _ = hid.write_command(&[0x20]);
            std::thread::sleep(Duration::from_millis(250));
            if let Some(bands) = hid.get_eq_readback() {
                json!({"ok": true, "bands": bands.to_vec()}).to_string()
            } else {
                json!({"ok": false, "error": "timeout"}).to_string()
            }
        })
        .await
        .unwrap_or_else(|_| json!({"ok": false, "error": "join_error"}).to_string())
    }

    async fn get_list_options(&self, list_name: String) -> String {
        tokio::task::spawn_blocking(move || {
            let items: Vec<Value> = match list_name.as_str() {
                "pulse_audio_devices" | "external_audio_devices" => list_sinks()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|s| !s.is_virtual)
                    .map(|s| json!({"id": s.name, "name": s.description}))
                    .collect(),
                "pulse_audio_sources" => {
                    let mut out = vec![
                        json!({"id": "auto", "name": "Auto (Arctis Headset Mic)"}),
                        json!({"id": "manual", "name": "Manual (Do not enforce)"}),
                    ];
                    for src in list_sources().unwrap_or_default() {
                        if !src.name.ends_with(".monitor") && !src.name.starts_with("effect_") {
                            out.push(json!({"id": src.name, "name": src.description}));
                        }
                    }
                    out
                }
                _ => Vec::new(),
            };
            Value::Array(items).to_string()
        })
        .await
        .unwrap_or_else(|_| "[]".into())
    }
}

fn spawn_hid_supervisor(state: Arc<DaemonState>) {
    std::thread::Builder::new()
        .name("arctis-hid-supervisor".into())
        .spawn(move || {
            while !state.stop.load(Ordering::Relaxed) {
                match Nova5Hid::open() {
                    Ok(hid) => {
                        info!(
                            "Opened {} ({:04x}:{:04x}) via hidraw {:?}",
                            hid.info.device_name,
                            hid.info.vendor_id,
                            hid.info.product_id,
                            hid.info.nodes
                        );
                        {
                            let mut st = state.status.lock().unwrap();
                            st.connected_dongle = true;
                            st.device_name = hid.info.device_name.clone();
                            st.vendor_id = hid.info.vendor_id;
                            st.product_id = hid.info.product_id;
                            st.hidraw_nodes = hid
                                .info
                                .nodes
                                .iter()
                                .map(|(k, p)| (*k, p.display().to_string()))
                                .collect();
                        }
                        {
                            let ds = DeviceSettings::load(hid.info.vendor_id, hid.info.product_id);
                            *state.device_settings.lock().unwrap() = ds;
                        }
                        *state.hid.lock().unwrap() = Some(hid.clone());
                        state.status_notify.notify_one();

                        let session_stop = Arc::new(AtomicBool::new(false));
                        let mut handles = Vec::new();
                        for (&iface, path) in &hid.info.nodes {
                            if iface != 3 && iface != 5 {
                                continue;
                            }
                            let h = hid.clone();
                            let p = path.clone();
                            let st = state.status.clone();
                            let se = state.device_settings.clone();
                            let sstop = session_stop.clone();
                            let notify = state.status_notify.clone();
                            let on_change = Arc::new(move || notify.notify_one());
                            handles.push(std::thread::spawn(move || {
                                h.run_interface_listener(iface, p, st, se, sstop, on_change);
                            }));
                        }

                        // Let listeners open before sending initial readback + settings
                        std::thread::sleep(Duration::from_millis(200));
                        if let Err(e) = hid.request_status_and_readback() {
                            warn!("Initial HID status/readback failed: {e}");
                        }
                        std::thread::sleep(Duration::from_millis(300));
                        let saved = state.device_settings.lock().unwrap().clone();
                        let _ = hid.apply_all_settings(&saved);
                        state.status_notify.notify_one();

                        // Wait until any listener exits (USB unplug) or global stop
                        while !state.stop.load(Ordering::Relaxed)
                            && handles.iter().all(|h| !h.is_finished())
                        {
                            std::thread::sleep(Duration::from_millis(500));
                        }
                        session_stop.store(true, Ordering::Relaxed);
                        for h in handles {
                            let _ = h.join();
                        }
                        *state.hid.lock().unwrap() = None;
                        {
                            let mut st = state.status.lock().unwrap();
                            st.connected_dongle = false;
                            st.power = "unknown".into();
                        }
                        state.status_notify.notify_one();
                        warn!("HID session ended — waiting to reconnect...");
                    }
                    Err(e) => {
                        let was_conn = state.status.lock().unwrap().connected_dongle;
                        if was_conn {
                            warn!("HID device gone: {e}");
                            state.status.lock().unwrap().connected_dongle = false;
                            state.status_notify.notify_one();
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        })
        .expect("spawn hid supervisor");
}

async fn run_pipewire_event_loop(state: Arc<DaemonState>) {
    // Initial loopback + link + default profile volume + routing pass
    let st0 = state.clone();
    let _ = tokio::task::spawn_blocking(move || {
        st0.loopbacks.ensure_all(st0.aux_enabled(), &st0.device_name());
        std::thread::sleep(Duration::from_millis(500));
        let vols = load_default_profile_volumes();
        let _ = set_sink_volume(SINK_GAME, vols.game);
        let _ = set_sink_volume(SINK_MEDIA, vols.media);
        let _ = set_sink_volume(SINK_CHAT, vols.chat);
        if st0.aux_enabled() {
            let _ = set_sink_volume(SINK_AUX, vols.aux);
        }
        info!(
            "Applied default profile volumes: game={:.0}% media={:.0}% chat={:.0}% aux={:.0}%",
            vols.game, vols.media, vols.chat, vols.aux
        );
        let _ = apply_all_pipewire_links();
        route_active_streams(&st0.seen_streams);
        enforce_stream_guard();
    })
    .await;

    // Periodic lightweight watchdog (every 30s) in case a loopback died or PipeWire restarted
    let st_wd = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        tick.tick().await;
        while !st_wd.stop.load(Ordering::Relaxed) {
            tick.tick().await;
            let st = st_wd.clone();
            let _ = tokio::task::spawn_blocking(move || {
                st.loopbacks.ensure_all(st.aux_enabled(), &st.device_name());
                let _ = apply_all_pipewire_links();
                enforce_stream_guard();
            })
            .await;
        }
    });

    // Event-driven `pactl subscribe` loop (0% CPU when idle!)
    while !state.stop.load(Ordering::Relaxed) {
        let child_res = TokioCommand::new("pactl")
            .arg("subscribe")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();

        let Ok(mut child) = child_res else {
            warn!("Could not spawn `pactl subscribe`; retrying in 3s");
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        };
        let Some(stdout) = child.stdout.take() else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        };

        let mut lines = BufReader::new(stdout).lines();
        let mut last_route = std::time::Instant::now() - Duration::from_secs(10);
        let mut last_link = std::time::Instant::now() - Duration::from_secs(10);

        while let Ok(Some(line)) = lines.next_line().await {
            if state.stop.load(Ordering::Relaxed) {
                break;
            }
            if line.contains("on sink-input") {
                if last_route.elapsed() >= Duration::from_millis(250) {
                    last_route = std::time::Instant::now();
                    let st = state.clone();
                    tokio::task::spawn_blocking(move || {
                        route_active_streams(&st.seen_streams);
                        enforce_stream_guard();
                    });
                }
            } else if line.contains("Event 'new' on sink ")
                || line.contains("Event 'remove' on sink ")
                || line.contains("Event 'new' on source ")
            {
                if last_link.elapsed() >= Duration::from_millis(600) {
                    last_link = std::time::Instant::now();
                    let st = state.clone();
                    tokio::task::spawn_blocking(move || {
                        st.loopbacks.ensure_all(st.aux_enabled(), &st.device_name());
                        let _ = apply_all_pipewire_links();
                    });
                }
            }
        }
        let _ = child.kill().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "arctis_rs_daemon=info,arctis_core=info".into()),
        )
        .init();

    info!("Starting arctis-rs-daemon (Rust replacement for Arctis Sound Manager)");
    let state = DaemonState::new();

    // Connect to D-Bus session bus and export ASM-compatible interfaces
    let conn = Connection::session().await?;
    conn.object_server()
        .at(DBUS_STATUS_PATH, DbusStatus { state: state.clone() })
        .await?;
    conn.object_server()
        .at(DBUS_CONFIG_PATH, DbusConfig { state: state.clone() })
        .await?;
    conn.object_server()
        .at(DBUS_SETTINGS_PATH, DbusSettings { state: state.clone() })
        .await?;
    conn.request_name(DBUS_BUS_NAME).await?;
    info!("Acquired D-Bus name {DBUS_BUS_NAME}");

    // Start HID supervisor thread (Nova 5 hidraw, zero polling)
    spawn_hid_supervisor(state.clone());

    // Register lightweight Waybar/SNI tray icon inside the daemon (0 MB GPU/UI RAM when window is closed)
    let st_rep = state.clone();
    let tray_handle = tray::spawn_tray(
        state.status.clone(),
        Arc::new(move || {
            let _ = restart_filter_chain_service();
            st_rep.loopbacks.ensure_all(st_rep.aux_enabled(), &st_rep.device_name());
            let _ = apply_all_pipewire_links();
            route_active_streams(&st_rep.seen_streams);
            enforce_stream_guard();
        }),
    )
    .await;

    // Emit D-Bus StatusChanged and refresh tray icon whenever HID state updates
    let st_sig = state.clone();
    let conn_sig = conn.clone();
    tokio::spawn(async move {
        let mut last = String::new();
        while !st_sig.stop.load(Ordering::Relaxed) {
            st_sig.status_notify.notified().await;
            if let Some(ref th) = tray_handle {
                let _ = th.update(|_| {}).await;
            }
            let cur = st_sig.status_json();
            if cur != last {
                last = cur.clone();
                if let Ok(iface_ref) = conn_sig
                    .object_server()
                    .interface::<_, DbusStatus>(DBUS_STATUS_PATH)
                    .await
                {
                    let _ = DbusStatus::status_changed(iface_ref.signal_emitter(), &cur).await;
                }
            }
        }
    });

    // Start event-driven PipeWire loopback/link/router/stream-guard loop
    let st_pw = state.clone();
    tokio::spawn(async move {
        run_pipewire_event_loop(st_pw).await;
    });

    // Wait cleanly for SIGINT or SIGTERM
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => info!("Received SIGINT — shutting down"),
        _ = sigterm.recv() => info!("Received SIGTERM — shutting down"),
    }

    state.stop.store(true, Ordering::Relaxed);
    state.loopbacks.stop_all();
    info!("arctis-rs-daemon stopped cleanly");
    Ok(())
}
