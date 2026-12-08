use arctis_core::config::ChannelOutputDevices;
use arctis_core::hid::HeadsetStatus;
use arctis_core::pipewire::{apply_all_pipewire_links, find_headset_sink, list_sinks};
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, ToolTip, Tray, TrayMethods};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

pub struct ArctisTray {
    pub status: Arc<Mutex<HeadsetStatus>>,
    pub on_repair: Arc<dyn Fn() + Send + Sync>,
}

/// Generate a crisp 32x32 ARGB32 headset icon (dark rounded pill + baby-blue headset silhouette + status dot).
fn render_tray_icon(online: bool, charging: bool, battery_pct: Option<u8>) -> Vec<Icon> {
    let w = 32i32;
    let h = 32i32;
    let mut data = vec![0u8; (w * h * 4) as usize];

    let accent: (u8, u8, u8) = if charging {
        (138, 215, 255)
    } else if !online {
        (138, 158, 181)
    } else if battery_pct.unwrap_or(100) <= 20 {
        (248, 113, 113)
    } else {
        (72, 185, 245)
    };

    let set_px = |buf: &mut [u8], x: i32, y: i32, a: u8, r: u8, g: u8, b: u8| {
        if x >= 0 && x < w && y >= 0 && y < h {
            let idx = ((y * w + x) * 4) as usize;
            // ksni expects ARGB32 big-endian (network byte order: A, R, G, B)
            buf[idx] = a;
            buf[idx + 1] = r;
            buf[idx + 2] = g;
            buf[idx + 3] = b;
        }
    };

    // Headband arc centered at (16, 16), radius 9.5..12.5, top half
    for y in 2..26 {
        for x in 2..30 {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();
            if dy <= 2.0 && dist >= 9.0 && dist <= 12.2 {
                set_px(&mut data, x, y, 255, accent.0, accent.1, accent.2);
            }
            // Left earcup
            if x >= 4 && x <= 9 && y >= 14 && y <= 24 {
                set_px(&mut data, x, y, 255, 236, 243, 251);
            }
            // Right earcup
            if x >= 22 && x <= 27 && y >= 14 && y <= 24 {
                set_px(&mut data, x, y, 255, 236, 243, 251);
            }
            // Small mic boom under left earcup
            if y >= 25 && y <= 27 && x >= 7 && x <= 14 {
                set_px(&mut data, x, y, 255, accent.0, accent.1, accent.2);
            }
        }
    }

    vec![Icon {
        width: w,
        height: h,
        data,
    }]
}

fn open_or_focus_ui() {
    // Check if arctis-rs-ui is already open
    let running = Command::new("pgrep")
        .args(["-x", "arctis-rs-ui"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if running {
        let _ = Command::new("hyprctl")
            .args(["dispatch", "focuswindow", "class:arctis-rs-ui"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return;
    }

    let bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("arctis-rs-ui")))
        .filter(|p| p.exists())
        .or_else(|| {
            dirs::home_dir()
                .map(|h| h.join(".local/bin/arctis-rs-ui"))
                .filter(|p| p.exists())
        })
        .unwrap_or_else(|| std::path::PathBuf::from("arctis-rs-ui"));

    if let Err(e) = Command::new(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        warn!("Tray failed to launch arctis-rs-ui: {e}");
    }
}

fn switch_output_all(headset: bool) {
    let Ok(sinks) = list_sinks() else {
        return;
    };
    let target = if headset {
        find_headset_sink(&sinks)
    } else {
        sinks
            .iter()
            .find(|s| !s.is_virtual && !s.is_headset && s.name.contains("analog-stereo"))
            .or_else(|| sinks.iter().find(|s| !s.is_virtual && !s.is_headset))
            .map(|s| s.name.clone())
    };
    if let Some(sink) = target {
        let mut devs = ChannelOutputDevices::load();
        devs.set_all(Some(sink.clone()));
        if devs.save().is_ok() {
            let _ = apply_all_pipewire_links();
            info!("Tray switched all outputs -> {sink}");
        }
    }
}

impl Tray for ArctisTray {
    fn id(&self) -> String {
        "arctis-rs-tray".into()
    }

    fn title(&self) -> String {
        "Arctis Sound Manager".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        let st = self.status.lock().unwrap().clone();
        render_tray_icon(st.is_online(), st.charging == "on", st.battery_pct)
    }

    fn tool_tip(&self) -> ToolTip {
        let st = self.status.lock().unwrap().clone();
        let state = if st.is_online() { "Online" } else { "Standby" };
        let bat = match (st.battery_pct, st.charging == "on") {
            (Some(b), true) => format!("{b}% (Charging)"),
            (Some(b), false) => format!("{b}%"),
            _ => "--".into(),
        };
        ToolTip {
            title: "Arctis Sound Manager (Rust)".into(),
            description: format!("Nova 5 {state} · Battery {bat}"),
            icon_name: String::new(),
            icon_pixmap: Vec::new(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        open_or_focus_ui();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let st = self.status.lock().unwrap().clone();
        let state = if st.is_online() { "Online" } else { "Standby" };
        let bat = match (st.battery_pct, st.charging == "on") {
            (Some(b), true) => format!("{b}% (Charging)"),
            (Some(b), false) => format!("{b}%"),
            _ => "--".into(),
        };

        vec![
            StandardItem {
                label: "Open Arctis Sound Manager".into(),
                activate: Box::new(|_| open_or_focus_ui()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: format!("Nova 5: {state} · {bat}"),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Output -> Nova 5 Wireless".into(),
                activate: Box::new(|_| switch_output_all(true)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Output -> Speakers".into(),
                activate: Box::new(|_| switch_output_all(false)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Repair Audio Links".into(),
                activate: Box::new(|tray: &mut Self| (tray.on_repair)()),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub async fn spawn_tray(
    status: Arc<Mutex<HeadsetStatus>>,
    on_repair: Arc<dyn Fn() + Send + Sync>,
) -> Option<ksni::Handle<ArctisTray>> {
    let tray = ArctisTray { status, on_repair };
    match tray.spawn().await {
        Ok(handle) => {
            info!("Registered Waybar/SNI system tray icon (arctis-rs-tray)");
            Some(handle)
        }
        Err(e) => {
            warn!("Could not register SNI tray icon: {e}");
            None
        }
    }
}
