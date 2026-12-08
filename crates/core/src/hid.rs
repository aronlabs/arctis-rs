use crate::config::{DeviceSettings, NOVA_5_PIDS, STEELSERIES_VID};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{debug, info, warn};

pub const PACKET_LEN: usize = 64;

/// Nova 5 10-band default graphic EQ frequencies
pub const HW_EQ_FREQS: [u16; 10] = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
pub const HW_EQ_Q_DEFAULT: f32 = 1.41;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeadsetStatus {
    pub connected_dongle: bool,
    pub device_name: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub power: String,          // "on", "off", "unknown"
    pub battery_pct: Option<u8>, // 0..=100
    pub charging: String,       // "on", "off", "plugged_not_charging", "unknown"
    pub wireless_mode: String,  // "speed", "range", "unknown"
    pub chat_mix: Option<u8>,
    pub media_mix: Option<u8>,
    pub hidraw_nodes: BTreeMap<u8, String>,
}

impl Default for HeadsetStatus {
    fn default() -> Self {
        Self {
            connected_dongle: false,
            device_name: "SteelSeries Arctis Nova 5 Wireless".into(),
            vendor_id: STEELSERIES_VID,
            product_id: 0x2232,
            power: "unknown".into(),
            battery_pct: None,
            charging: "unknown".into(),
            wireless_mode: "speed".into(),
            chat_mix: None,
            media_mix: None,
            hidraw_nodes: BTreeMap::new(),
        }
    }
}

impl HeadsetStatus {
    /// Exact ASM D-Bus GetStatus JSON shape so existing consumers (Plasma widgets, desktop controllers, CLI) work seamlessly.
    pub fn to_dbus_json(&self) -> Value {
        if !self.connected_dongle {
            return json!({});
        }
        let mut headset = serde_json::Map::new();
        if self.power != "unknown" {
            headset.insert(
                "headset_power_status".into(),
                json!({ "value": self.power, "type": "label" }),
            );
        }
        if let Some(pct) = self.battery_pct {
            headset.insert(
                "headset_battery_charge".into(),
                json!({ "value": pct, "type": "percentage" }),
            );
        }
        if self.charging != "unknown" {
            headset.insert(
                "cable_charging".into(),
                json!({ "value": self.charging, "type": "label" }),
            );
        }
        if let Some(cm) = self.chat_mix {
            headset.insert(
                "chat_mix".into(),
                json!({ "value": cm, "type": "percentage" }),
            );
        }
        if let Some(mm) = self.media_mix {
            headset.insert(
                "media_mix".into(),
                json!({ "value": mm, "type": "percentage" }),
            );
        }

        let mut root = serde_json::Map::new();
        if !headset.is_empty() {
            root.insert("headset".into(), Value::Object(headset));
        }
        if self.wireless_mode != "unknown" {
            root.insert(
                "wireless".into(),
                json!({
                    "wireless_mode": { "value": self.wireless_mode, "type": "label" }
                }),
            );
        }
        Value::Object(root)
    }

    pub fn is_online(&self) -> bool {
        self.connected_dongle && self.power == "on"
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveredHidraw {
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_name: String,
    pub nodes: BTreeMap<u8, PathBuf>,
    pub numbered_reports: BTreeMap<u8, bool>,
}

/// Walk HID report descriptor bytes to detect Global Report ID items (0x84..=0x87).
pub fn descriptor_uses_report_ids(desc: &[u8]) -> bool {
    let mut i = 0;
    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xFE {
            if i + 1 >= desc.len() {
                break;
            }
            i += 3 + desc[i + 1] as usize;
            continue;
        }
        let size = match prefix & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if (prefix & 0xFC) == 0x84 {
            return true;
        }
        i += 1 + size;
    }
    false
}

/// Scan /sys/class/hidraw/hidraw* for a SteelSeries Arctis Nova 5 dongle and map USB interface -> /dev/hidrawN.
pub fn discover_steelseries_hidraw() -> Option<DiscoveredHidraw> {
    let entries = fs::read_dir("/sys/class/hidraw").ok()?;
    let mut found_pid: Option<u16> = None;
    let mut found_name = String::from("SteelSeries Arctis Nova 5 Wireless");
    let mut nodes: BTreeMap<u8, PathBuf> = BTreeMap::new();
    let mut numbered_reports: BTreeMap<u8, bool> = BTreeMap::new();

    for entry in entries.flatten() {
        let hidraw_name = entry.file_name().to_string_lossy().to_string();
        let dev_dir = entry.path().join("device");
        let uevent = match fs::read_to_string(dev_dir.join("uevent")) {
            Ok(s) => s,
            Err(_) => continue,
        };

        let mut vid: Option<u16> = None;
        let mut pid: Option<u16> = None;
        let mut hid_name: Option<String> = None;

        for line in uevent.lines() {
            if let Some(rest) = line.strip_prefix("HID_ID=") {
                // Format: 0003:00001038:00002232
                let parts: Vec<&str> = rest.split(':').collect();
                if parts.len() == 3 {
                    vid = u32::from_str_radix(parts[1], 16).ok().map(|v| v as u16);
                    pid = u32::from_str_radix(parts[2], 16).ok().map(|v| v as u16);
                }
            } else if let Some(rest) = line.strip_prefix("HID_NAME=") {
                hid_name = Some(rest.trim().to_string());
            }
        }

        let (Some(v), Some(p)) = (vid, pid) else {
            continue;
        };
        if v != STEELSERIES_VID || !NOVA_5_PIDS.contains(&p) {
            continue;
        }

        // Resolve canonical sysfs path to find parent USB interface bInterfaceNumber
        let Ok(canon) = fs::canonicalize(&dev_dir) else {
            continue;
        };
        let mut iface_num: Option<u8> = None;
        let mut cur: Option<&Path> = Some(canon.as_path());
        while let Some(dir) = cur {
            let b_iface = dir.join("bInterfaceNumber");
            if let Ok(raw) = fs::read_to_string(&b_iface) {
                if let Ok(n) = u8::from_str_radix(raw.trim(), 16) {
                    iface_num = Some(n);
                    break;
                }
            }
            cur = dir.parent();
        }

        let Some(iface) = iface_num else {
            continue;
        };

        let desc = fs::read(dev_dir.join("report_descriptor")).unwrap_or_default();
        let has_rep_id = descriptor_uses_report_ids(&desc);

        found_pid = Some(p);
        if let Some(n) = hid_name {
            if !n.is_empty() {
                found_name = n;
            }
        }
        nodes.insert(iface, PathBuf::from("/dev").join(&hidraw_name));
        numbered_reports.insert(iface, has_rep_id);
    }

    let pid = found_pid?;
    if nodes.is_empty() {
        return None;
    }
    Some(DiscoveredHidraw {
        vendor_id: STEELSERIES_VID,
        product_id: pid,
        device_name: found_name,
        nodes,
        numbered_reports,
    })
}

/// Build a 64-byte padded Nova 5 command payload.
pub fn pad_command(bytes: &[u8]) -> [u8; PACKET_LEN] {
    let mut buf = [0u8; PACKET_LEN];
    let n = bytes.len().min(PACKET_LEN);
    buf[..n].copy_from_slice(&bytes[..n]);
    buf
}

/// Parse a Nova 5 incoming HID report (interface 3 or 5) into status updates.
/// Returns true if any field changed.
pub fn parse_nova5_packet(pkt: &[u8], status: &mut HeadsetStatus, settings: &mut DeviceSettings) -> bool {
    if pkt.is_empty() {
        return false;
    }
    let before = status.clone();
    match pkt[0] {
        // 0xB0 status reply: [1]=power (02=off, 03=on), [3]=battery %, [4]=charging (0=unk,1=on,2=plugged,3=off)
        0xb0 if pkt.len() >= 5 => {
            status.power = decode_power(pkt[1]);
            if pkt[3] <= 100 {
                status.battery_pct = Some(pkt[3]);
            }
            status.charging = decode_charging(pkt[4]);
        }
        // 0x36 wireless mode reply: [1]=0 range / 1 speed
        0x36 if pkt.len() >= 2 => {
            status.wireless_mode = decode_wireless_mode(pkt[1]);
            settings.wireless_mode = if pkt[1] == 0 { 0 } else { 1 };
        }
        // Interface 5 push events (zero polling needed!)
        0xb9 if pkt.len() >= 2 => {
            status.power = decode_power(pkt[1]);
        }
        0xbb if pkt.len() >= 2 => {
            status.charging = decode_charging(pkt[1]);
        }
        0xb7 if pkt.len() >= 2 => {
            if pkt[1] <= 100 {
                status.battery_pct = Some(pkt[1]);
            }
        }
        // ChatMix dial (Nova 5X): [1]=media_mix (0-100), [2]=chat_mix (0-100)
        0x45 if pkt.len() >= 3 => {
            status.media_mix = Some(pkt[1].min(100));
            status.chat_mix = Some(pkt[2].min(100));
        }
        // 0x20 audio settings readback: keep user's persisted YAML authoritative (only store EQ readback)
        0x20 => {}
        // 0xA0 UX settings readback: keep user's persisted YAML authoritative
        0xa0 => {}
        _ => {}
    }
    let _ = settings;
    *status != before
}

fn decode_power(b: u8) -> String {
    match b {
        0x03 => "on".into(),
        0x02 => "off".into(),
        _ => "unknown".into(),
    }
}

fn decode_charging(b: u8) -> String {
    match b {
        0x01 => "on".into(),
        0x02 => "plugged_not_charging".into(),
        0x03 => "off".into(),
        _ => "unknown".into(),
    }
}

fn decode_wireless_mode(b: u8) -> String {
    match b {
        0x00 => "range".into(),
        0x01 => "speed".into(),
        _ => "unknown".into(),
    }
}

/// Encode a single 6-byte Nova 5 parametric EQ band (offset_binary gain: 0..=40 where 20 = 0 dB).
pub fn encode_nova5_eq_band(freq_hz: u16, filter_type: u8, gain_step_0_40: u8, q: f32) -> [u8; 6] {
    let f = freq_hz.clamp(20, 20000).to_le_bytes();
    let g = gain_step_0_40.min(40);
    let q_u16 = (q * 1000.0).round().clamp(200.0, 10000.0) as u16;
    let qb = q_u16.to_le_bytes();
    [f[0], f[1], filter_type, g, qb[0], qb[1]]
}

/// Encode Nova 5 hardware EQ preset name frame (opcode 0xA5) + band frame (opcode 0x33).
/// Nova 5 uses bands_carry_connection = false (band 1 starts at byte 1) and offset_binary gain (0..=40, 20 = 0 dB).
pub fn encode_nova5_eq_frames(preset_name: &str, bands_0_40: &[u8; 10]) -> ([u8; PACKET_LEN], [u8; PACKET_LEN]) {
    let mut name_frame = [0u8; PACKET_LEN];
    name_frame[0] = 0xa5;
    name_frame[1] = 0x00; // CONNECTION_WIRELESS
    name_frame[2] = 0x01; // PRESET_CUSTOM
    let nb = preset_name.as_bytes();
    let copy_len = nb.len().min(PACKET_LEN - 3);
    name_frame[3..3 + copy_len].copy_from_slice(&nb[..copy_len]);

    let mut band_frame = [0u8; PACKET_LEN];
    band_frame[0] = 0x33;
    for (i, &step) in bands_0_40.iter().enumerate() {
        let enc = encode_nova5_eq_band(HW_EQ_FREQS[i], 0x01, step, HW_EQ_Q_DEFAULT);
        let off = 1 + i * 6;
        band_frame[off..off + 6].copy_from_slice(&enc);
    }
    (name_frame, band_frame)
}

/// Decode 10 bands (0..=40 offset_binary) from a Nova 5 0x20 audio_settings reply.
pub fn decode_nova5_eq_from_0x20(pkt: &[u8]) -> Option<[u8; 10]> {
    if pkt.len() < 61 || pkt[0] != 0x20 {
        return None;
    }
    let mut out = [20u8; 10];
    for i in 0..10 {
        let off = 1 + i * 6;
        out[i] = pkt[off + 3].min(40);
    }
    Some(out)
}

/// Live hidraw handle for the Nova 5 command interface (interface 3) + push listener (interface 5).
pub struct Nova5Hid {
    pub info: DiscoveredHidraw,
    cmd_iface: u8,
    cmd_file: Mutex<File>,
    last_eq_readback: Mutex<Option<[u8; 10]>>,
}

impl Nova5Hid {
    pub fn open() -> Result<Arc<Self>> {
        let info = discover_steelseries_hidraw()
            .context("No SteelSeries Arctis Nova 5 hidraw device found")?;
        let cmd_iface = if info.nodes.contains_key(&3) {
            3
        } else if info.nodes.contains_key(&0) {
            0
        } else {
            *info.nodes.keys().next().context("no hidraw interface")?
        };
        let cmd_path = info
            .nodes
            .get(&cmd_iface)
            .context("missing command hidraw path")?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(cmd_path)
            .with_context(|| format!("open {}", cmd_path.display()))?;

        // Write usb_transport_state.json for diagnostic parity
        let mut nodes_str = BTreeMap::new();
        for (k, v) in &info.nodes {
            nodes_str.insert(k.to_string(), v.display().to_string());
        }
        let mut nr_str = BTreeMap::new();
        for (k, v) in &info.numbered_reports {
            nr_str.insert(k.to_string(), *v);
        }
        let state_path = crate::config::config_dir().join("usb_transport_state.json");
        let _ = crate::config::atomic_write(
            &state_path,
            &serde_json::to_string_pretty(&json!({
                "chosen": "hidraw",
                "active": "hidraw",
                "engine": "arctis-rs",
                "device": info.device_name,
                "nodes": nodes_str,
                "numbered_reports": nr_str,
            }))
            .unwrap_or_default(),
        );

        Ok(Arc::new(Self {
            info,
            cmd_iface,
            cmd_file: Mutex::new(file),
            last_eq_readback: Mutex::new(None),
        }))
    }

    pub fn write_command(&self, raw: &[u8]) -> Result<()> {
        let padded = pad_command(raw);
        let numbered = self
            .info
            .numbered_reports
            .get(&self.cmd_iface)
            .copied()
            .unwrap_or(false);

        let mut f = self.cmd_file.lock().unwrap();
        if numbered {
            f.write_all(&padded)?;
        } else {
            // hidraw expects report ID 0x00 prepended when the descriptor has no numbered reports
            let mut out = [0u8; PACKET_LEN + 1];
            out[0] = 0x00;
            out[1..].copy_from_slice(&padded);
            f.write_all(&out)?;
        }
        f.flush()?;
        Ok(())
    }

    /// Query status (0xB0) + wireless mode (0x36) + readback (0x20, 0xA0) without periodic polling.
    pub fn request_status_and_readback(&self) -> Result<()> {
        for cmd in [&[0xb0u8][..], &[0x36u8][..], &[0x20u8][..], &[0xa0u8][..]] {
            self.write_command(cmd)?;
            std::thread::sleep(Duration::from_millis(55));
        }
        Ok(())
    }

    pub fn request_status_once(&self) -> Result<()> {
        self.write_command(&[0xb0])
    }

    pub fn apply_setting(&self, key: &str, val: i64) -> Result<()> {
        let opcode = match key {
            "mic_mute_led_brightness" => 0xae,
            "mic_volume" => 0x37,
            "pm_shutdown" => 0xa3,
            "volume_limiter" => 0x27,
            "mic_side_tone" => 0x39,
            "wireless_mode" => 0x35,
            _ => anyhow::bail!("unsupported Nova 5 hardware setting: {key}"),
        };
        let b = (val.clamp(0, 255)) as u8;
        self.write_command(&[opcode, b])?;
        info!("HID applied {key} = {val} (0x{opcode:02x} 0x{b:02x})");
        Ok(())
    }

    pub fn apply_all_settings(&self, s: &DeviceSettings) -> Result<()> {
        let cmds: &[(&str, i64)] = &[
            ("mic_mute_led_brightness", s.mic_mute_led_brightness),
            ("mic_volume", s.mic_volume),
            ("pm_shutdown", s.pm_shutdown),
            ("volume_limiter", s.volume_limiter),
            ("mic_side_tone", s.mic_side_tone),
        ];
        for (k, v) in cmds {
            if let Err(e) = self.apply_setting(k, *v) {
                warn!("HID init setting {k} failed: {e}");
            }
            std::thread::sleep(Duration::from_millis(55));
        }
        let _ = self.write_command(&[0xb0]);
        Ok(())
    }

    pub fn send_hardware_eq(&self, preset_name: &str, bands_0_40: &[u8; 10]) -> Result<()> {
        let (name_frame, band_frame) = encode_nova5_eq_frames(preset_name, bands_0_40);
        self.write_command(&name_frame)?;
        // Nova 5 firmware requires 600ms between name frame (0xA5) and band frame (0x33)
        std::thread::sleep(Duration::from_millis(600));
        self.write_command(&band_frame)?;
        info!("HID applied 10-band hardware EQ ({preset_name}): {:?}", bands_0_40);
        Ok(())
    }

    pub fn store_eq_readback(&self, bands: [u8; 10]) {
        *self.last_eq_readback.lock().unwrap() = Some(bands);
    }

    pub fn get_eq_readback(&self) -> Option<[u8; 10]> {
        *self.last_eq_readback.lock().unwrap()
    }

    /// Blocking read loop on one hidraw interface using poll(2) so shutdown is clean & CPU is 0% idle.
    pub fn run_interface_listener(
        self: &Arc<Self>,
        iface: u8,
        path: PathBuf,
        status: Arc<Mutex<HeadsetStatus>>,
        settings: Arc<Mutex<DeviceSettings>>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) {
        let Ok(mut f) = OpenOptions::new().read(true).open(&path) else {
            warn!("HID listener could not open iface {iface} at {}", path.display());
            return;
        };
        let fd = f.as_raw_fd();
        let mut buf = [0u8; 128];
        info!("HID listener active on iface {iface} ({})", path.display());

        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd as *mut libc::pollfd, 1, 500) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                warn!("HID poll error on iface {iface}: {err}");
                break;
            }
            if rc == 0 {
                continue;
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                warn!("HID device disconnected on iface {iface}");
                break;
            }
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let pkt = &buf[..n];
                    debug!("HID rx iface {iface} ({n}B): {:02x?}", &pkt[..n.min(12)]);
                    if pkt[0] == 0x20 {
                        if let Some(eq) = decode_nova5_eq_from_0x20(pkt) {
                            self.store_eq_readback(eq);
                        }
                    }
                    let (changed, powered_on) = {
                        let mut st = status.lock().unwrap();
                        let was_on = st.power == "on";
                        let mut se = settings.lock().unwrap();
                        let ch = parse_nova5_packet(pkt, &mut st, &mut se);
                        let now_on = st.power == "on";
                        (ch, !was_on && now_on)
                    };
                    if powered_on {
                        info!("Headset powered ON — replaying saved Nova 5 settings");
                        let saved = settings.lock().unwrap().clone();
                        std::thread::sleep(Duration::from_millis(250));
                        let _ = self.apply_all_settings(&saved);
                    }
                    if changed {
                        on_change();
                    }
                }
                Err(e) => {
                    warn!("HID read error on iface {iface}: {e}");
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_descriptor_report_id_detection() {
        // Without Report ID (Usage Page 0xFF00, Usage 1, Collection 1, End Collection)
        let no_id = [0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0xC0];
        assert!(!descriptor_uses_report_ids(&no_id));
        // With Report ID 0x06 (0x85 0x06)
        let with_id = [0x06, 0x00, 0xFF, 0x85, 0x06, 0xC0];
        assert!(descriptor_uses_report_ids(&with_id));
    }

    #[test]
    fn test_parse_nova5_status_and_pushes() {
        let mut st = HeadsetStatus {
            connected_dongle: true,
            ..Default::default()
        };
        let mut se = DeviceSettings::default();

        // 0xB0 reply: on (0x03), 83% battery, not charging (0x03)
        let pkt = [0xb0, 0x03, 0x00, 83, 0x03, 0x00];
        assert!(parse_nova5_packet(&pkt, &mut st, &mut se));
        assert_eq!(st.power, "on");
        assert_eq!(st.battery_pct, Some(83));
        assert_eq!(st.charging, "off");

        // Interface 5 pushes: battery drop to 82%, cable plugged charging
        assert!(parse_nova5_packet(&[0xb7, 82], &mut st, &mut se));
        assert_eq!(st.battery_pct, Some(82));
        assert!(parse_nova5_packet(&[0xbb, 0x01], &mut st, &mut se));
        assert_eq!(st.charging, "on");
        assert!(parse_nova5_packet(&[0xb9, 0x02], &mut st, &mut se));
        assert_eq!(st.power, "off");

        let j = st.to_dbus_json();
        assert_eq!(j["headset"]["headset_battery_charge"]["value"], 82);
        assert_eq!(j["headset"]["headset_power_status"]["value"], "off");
        assert_eq!(j["headset"]["cable_charging"]["value"], "on");
    }

    #[test]
    fn test_nova5_eq_codec_roundtrip() {
        let bands = [20, 24, 18, 20, 22, 20, 26, 28, 22, 20];
        let (name_f, band_f) = encode_nova5_eq_frames("Custom", &bands);
        assert_eq!(name_f[0], 0xa5);
        assert_eq!(&name_f[3..9], b"Custom");
        assert_eq!(band_f[0], 0x33);

        // Simulate 0x20 readback using the exact same band layout at offset 1..61
        let mut readback = [0u8; 64];
        readback[0] = 0x20;
        readback[1..61].copy_from_slice(&band_f[1..61]);
        let decoded = decode_nova5_eq_from_0x20(&readback).unwrap();
        assert_eq!(decoded, bands);
    }
}
