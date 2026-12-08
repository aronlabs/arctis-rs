use arctis_core::config::{
    load_hw_eq_bands, load_routing_overrides, save_routing_overrides, ChannelOutputDevices,
    MicroProcessingState, SonarEqState, SpatialTuningFile, DBUS_BUS_NAME, DBUS_CONFIG_PATH,
    DBUS_SETTINGS_PATH, DBUS_STATUS_PATH, SINK_AUX, SINK_CHAT, SINK_GAME, SINK_MEDIA,
    SOURCE_MICRO,
};
use arctis_core::filter_chain::SONAR_PRESETS;
use arctis_core::hid::HW_EQ_FREQS;
use arctis_core::meter::{MeterLevel, PeakMeter};
use arctis_core::pipewire::{
    find_headset_sink, list_sink_inputs, list_sinks, list_sources, move_sink_input,
    set_sink_input_volume, set_sink_mute, set_sink_volume, set_source_mute, set_source_volume,
    AudioDevice, AudioStream,
};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke,
    UiBuilder, Vec2,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::{Connection, Proxy};

// Refined obsidian + frosted slate + baby-blue studio palette
const BG: Color32 = Color32::from_rgb(9, 13, 20);
const PANEL: Color32 = Color32::from_rgb(15, 22, 34);
const CARD: Color32 = Color32::from_rgb(21, 31, 46);
const CARD_ELEV: Color32 = Color32::from_rgb(26, 38, 56);
const TRACK: Color32 = Color32::from_rgb(31, 45, 66);
const BORDER: Color32 = Color32::from_rgb(46, 65, 92);
const BORDER_SOFT: Color32 = Color32::from_rgb(31, 45, 66);
const TEXT: Color32 = Color32::from_rgb(238, 244, 252);
const MUTED: Color32 = Color32::from_rgb(138, 158, 184);
const ACCENT: Color32 = Color32::from_rgb(72, 185, 245);
const ACCENT_BRIGHT: Color32 = Color32::from_rgb(142, 218, 255);
const ACCENT_BG: Color32 = Color32::from_rgb(20, 49, 72);
const ACCENT_DARK_TEXT: Color32 = Color32::from_rgb(8, 16, 26);
const GREEN: Color32 = Color32::from_rgb(56, 217, 169);
const GREEN_BG: Color32 = Color32::from_rgb(18, 52, 45);
const AMBER: Color32 = Color32::from_rgb(245, 185, 66);
const AMBER_BG: Color32 = Color32::from_rgb(54, 42, 18);
const RED: Color32 = Color32::from_rgb(248, 113, 113);
const RED_BG: Color32 = Color32::from_rgb(66, 24, 30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Mixer,
    Headset,
    SonarEq,
    Mic,
    Routing,
}

#[derive(Debug, Clone, Default)]
struct LiveSnapshot {
    status: Value,
    health: Value,
    settings: Value,
    sinks: Vec<AudioDevice>,
    sources: Vec<AudioDevice>,
    streams: Vec<AudioStream>,
    channel_outputs: ChannelOutputDevices,
    overrides: BTreeMap<String, String>,
}

struct ArctisUiApp {
    rt: tokio::runtime::Runtime,
    snap: Arc<Mutex<LiveSnapshot>>,
    meter: PeakMeter,
    tab: Tab,
    eq_channel: String,
    sonar_eq: HashMap<String, SonarEqState>,
    micro_proc: MicroProcessingState,
    spatial_game: SpatialTuningFile,
    spatial_media: SpatialTuningFile,
    hw_eq: [u8; 10],
    // Local smooth drag cache for mixer & streams
    chan_vols: HashMap<String, f32>,
    stream_vols: HashMap<u32, f32>,
    // Local device settings
    dev_sidetone: i64,
    dev_mic_vol: i64,
    dev_mic_led: i64,
    dev_pm_shutdown: i64,
    dev_limiter: bool,
    dev_wireless: i64,
    synced_device_once: bool,
    toast: Option<(String, Color32, Instant)>,
    new_rule_app: String,
    new_rule_sink: String,
}

impl ArctisUiApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::apply_theme(&cc.egui_ctx);
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let snap = Arc::new(Mutex::new(LiveSnapshot::default()));

        let meter = PeakMeter::start(vec![
            ("game".into(), format!("{SINK_GAME}.monitor"), 2.0),
            ("chat".into(), format!("{SINK_CHAT}.monitor"), 1.0),
            ("media".into(), format!("{SINK_MEDIA}.monitor"), 2.0),
            ("aux".into(), format!("{SINK_AUX}.monitor"), 2.0),
            ("micro".into(), SOURCE_MICRO.into(), 1.0),
        ]);

        let mut sonar_eq = HashMap::new();
        for ch in ["game", "chat", "media", "aux", "micro"] {
            sonar_eq.insert(ch.to_string(), SonarEqState::load(ch));
        }

        let snap_bg = snap.clone();
        let ctx_bg = cc.egui_ctx.clone();
        rt.spawn(async move {
            let conn = Connection::session().await.ok();
            loop {
                let mut next = LiveSnapshot {
                    channel_outputs: ChannelOutputDevices::load(),
                    overrides: load_routing_overrides(),
                    ..Default::default()
                };
                if let Some(c) = &conn {
                    if let Ok(p) = Proxy::new(
                        c,
                        DBUS_BUS_NAME,
                        DBUS_STATUS_PATH,
                        "name.giacomofurlan.ArctisManager.Next.Status",
                    )
                    .await
                    {
                        if let Ok(s) = p.call::<_, _, String>("GetStatus", &()).await {
                            next.status = serde_json::from_str(&s).unwrap_or(Value::Null);
                        }
                        if let Ok(s) = p.call::<_, _, String>("GetHealth", &()).await {
                            next.health = serde_json::from_str(&s).unwrap_or(Value::Null);
                        }
                    }
                    if let Ok(p) = Proxy::new(
                        c,
                        DBUS_BUS_NAME,
                        DBUS_SETTINGS_PATH,
                        "name.giacomofurlan.ArctisManager.Next.Settings",
                    )
                    .await
                    {
                        if let Ok(s) = p.call::<_, _, String>("GetSettings", &()).await {
                            next.settings = serde_json::from_str(&s).unwrap_or(Value::Null);
                        }
                    }
                }
                let (sinks, sources, streams) = tokio::task::spawn_blocking(|| {
                    (
                        list_sinks().unwrap_or_default(),
                        list_sources().unwrap_or_default(),
                        list_sink_inputs().unwrap_or_default(),
                    )
                })
                .await
                .unwrap_or_default();
                next.sinks = sinks;
                next.sources = sources;
                next.streams = streams;

                *snap_bg.lock().unwrap() = next;
                ctx_bg.request_repaint();
                tokio::time::sleep(Duration::from_millis(1200)).await;
            }
        });

        let start_tab = match std::env::var("ARCTIS_UI_TAB").unwrap_or_default().to_lowercase().as_str() {
            "headset" => Tab::Headset,
            "eq" | "sonar" => Tab::SonarEq,
            "mic" | "micro" => Tab::Mic,
            "routing" | "health" => Tab::Routing,
            _ => Tab::Mixer,
        };

        Self {
            rt,
            snap,
            meter,
            tab: start_tab,
            eq_channel: "game".into(),
            sonar_eq,
            micro_proc: MicroProcessingState::load(),
            spatial_game: SpatialTuningFile::load("game"),
            spatial_media: SpatialTuningFile::load("media"),
            hw_eq: load_hw_eq_bands(),
            chan_vols: HashMap::new(),
            stream_vols: HashMap::new(),
            dev_sidetone: 7,
            dev_mic_vol: 15,
            dev_mic_led: 10,
            dev_pm_shutdown: 15,
            dev_limiter: false,
            dev_wireless: 1,
            synced_device_once: false,
            toast: None,
            new_rule_app: String::new(),
            new_rule_sink: SINK_GAME.into(),
        }
    }

    fn apply_theme(ctx: &egui::Context) {
        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = Vec2::new(10.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.combo_height = 240.0;
        style.visuals = egui::Visuals::dark();
        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.window_corner_radius = CornerRadius::same(16);
        v.menu_corner_radius = CornerRadius::same(12);
        v.extreme_bg_color = TRACK;
        v.popup_shadow = egui::Shadow {
            offset: [0, 8],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(120),
        };
        v.widgets.noninteractive.bg_fill = CARD;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SOFT);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
        v.widgets.noninteractive.corner_radius = CornerRadius::same(12);

        v.widgets.inactive.bg_fill = CARD_ELEV;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SOFT);
        v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
        v.widgets.inactive.corner_radius = CornerRadius::same(12);

        v.widgets.hovered.bg_fill = Color32::from_rgb(33, 48, 70);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
        v.widgets.hovered.corner_radius = CornerRadius::same(12);

        v.widgets.active.bg_fill = ACCENT_BG;
        v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_BRIGHT);
        v.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
        v.widgets.active.corner_radius = CornerRadius::same(12);

        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0_f32, ACCENT_BRIGHT);
        ctx.set_style(style);
    }

    fn notify(&mut self, msg: impl Into<String>, col: Color32) {
        self.toast = Some((msg.into(), col, Instant::now()));
    }

    // -------------------------------------------------------------------------
    // Custom-painted flagship widgets (rounded pills, custom sliders, switches)
    // -------------------------------------------------------------------------

    fn card_frame(radius: u8, pad_x: i8, pad_y: i8) -> egui::Frame {
        egui::Frame::NONE
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, BORDER_SOFT))
            .corner_radius(CornerRadius::same(radius))
            .inner_margin(Margin::symmetric(pad_x, pad_y))
    }

    fn pill_badge(ui: &mut egui::Ui, text: &str, text_col: Color32, bg: Color32, border: Color32) {
        egui::Frame::NONE
            .fill(bg)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).strong().size(11.5).color(text_col)).extend());
            });
    }

    fn pill_button(
        ui: &mut egui::Ui,
        label: &str,
        active: bool,
        min_size: Vec2,
    ) -> bool {
        let (fill, stroke, txt) = if active {
            (ACCENT, ACCENT_BRIGHT, ACCENT_DARK_TEXT)
        } else {
            (CARD_ELEV, BORDER_SOFT, TEXT)
        };
        ui.add(
            egui::Button::new(RichText::new(label).strong().size(12.5).color(txt))
                .fill(fill)
                .stroke(Stroke::new(1.0_f32, stroke))
                .corner_radius(CornerRadius::same(12))
                .min_size(min_size),
        )
        .clicked()
    }

    /// Sleek custom horizontal pill slider with glowing baby-blue fill and smooth round thumb.
    /// Returns (changed, released).
    fn pill_slider(
        ui: &mut egui::Ui,
        width: f32,
        val: &mut f32,
        min: f32,
        max: f32,
        step: f32,
        accent: Color32,
    ) -> (bool, bool) {
        let h = 24.0;
        let thumb_r = 8.5;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width.max(80.0), h), Sense::click_and_drag());
        let mut changed = false;
        let released = resp.drag_stopped() || resp.clicked();

        if resp.dragged() || resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let usable = (rect.width() - thumb_r * 2.0).max(1.0);
                let t = ((pos.x - (rect.left() + thumb_r)) / usable).clamp(0.0, 1.0);
                let raw = min + t * (max - min);
                let snapped = if step > 0.0 {
                    (raw / step).round() * step
                } else {
                    raw
                }
                .clamp(min, max);
                if (snapped - *val).abs() >= (step * 0.25).max(0.001) {
                    *val = snapped;
                    changed = true;
                }
            }
        }

        let p = ui.painter();
        let cy = rect.center().y;
        let track_h = 8.0;
        let track_r = Rect::from_min_max(
            Pos2::new(rect.left() + thumb_r, cy - track_h / 2.0),
            Pos2::new(rect.right() - thumb_r, cy + track_h / 2.0),
        );
        let cr = CornerRadius::same(4);
        p.rect_filled(track_r, cr, TRACK);

        let frac = ((*val - min) / (max - min).max(0.0001)).clamp(0.0, 1.0);
        let tx = track_r.left() + track_r.width() * frac;
        if frac > 0.005 {
            p.rect_filled(
                Rect::from_min_max(track_r.min, Pos2::new(tx, track_r.bottom())),
                cr,
                accent,
            );
        }

        // Subtle outer glow on hover/drag
        if resp.hovered() || resp.dragged() {
            p.circle_filled(
                Pos2::new(tx, cy),
                thumb_r + 4.0,
                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 48),
            );
        }
        p.circle(
            Pos2::new(tx, cy),
            thumb_r,
            Color32::from_rgb(245, 250, 255),
            Stroke::new(2.0_f32, accent),
        );

        (changed, released)
    }

    /// Sleek custom vertical EQ fader with 0 dB center line and bidirectional fill.
    fn vertical_eq_slider(
        ui: &mut egui::Ui,
        height: f32,
        val: &mut f32,
        min: f32,
        max: f32,
        step: f32,
    ) -> (bool, bool) {
        let w = 28.0;
        let thumb_r = 7.5;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click_and_drag());
        let mut changed = false;
        let released = resp.drag_stopped() || resp.clicked();

        if resp.dragged() || resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let usable = (rect.height() - thumb_r * 2.0).max(1.0);
                // Top is max, bottom is min
                let t = 1.0 - ((pos.y - (rect.top() + thumb_r)) / usable).clamp(0.0, 1.0);
                let raw = min + t * (max - min);
                let snapped = (raw / step).round() * step;
                let clamped = snapped.clamp(min, max);
                if (clamped - *val).abs() >= step * 0.25 {
                    *val = clamped;
                    changed = true;
                }
            }
        }

        let p = ui.painter();
        let cx = rect.center().x;
        let track_w = 7.0;
        let track_r = Rect::from_min_max(
            Pos2::new(cx - track_w / 2.0, rect.top() + thumb_r),
            Pos2::new(cx + track_w / 2.0, rect.bottom() - thumb_r),
        );
        p.rect_filled(track_r, CornerRadius::same(4), TRACK);

        // Center 0 dB tick
        let mid_y = track_r.center().y;
        p.line_segment(
            [Pos2::new(cx - 10.0, mid_y), Pos2::new(cx + 10.0, mid_y)],
            Stroke::new(1.0_f32, BORDER),
        );

        let frac = ((*val - min) / (max - min).max(0.0001)).clamp(0.0, 1.0);
        let ty = track_r.bottom() - track_r.height() * frac;

        // Fill from 0 dB center to thumb
        let fill_top = ty.min(mid_y);
        let fill_bot = ty.max(mid_y);
        if (fill_bot - fill_top) > 1.0 {
            let col = if *val >= 0.0 { ACCENT } else { Color32::from_rgb(90, 140, 210) };
            p.rect_filled(
                Rect::from_min_max(Pos2::new(track_r.left(), fill_top), Pos2::new(track_r.right(), fill_bot)),
                CornerRadius::same(3),
                col,
            );
        }

        if resp.hovered() || resp.dragged() {
            p.circle_filled(
                Pos2::new(cx, ty),
                thumb_r + 3.5,
                Color32::from_rgba_unmultiplied(72, 185, 245, 50),
            );
        }
        p.circle(
            Pos2::new(cx, ty),
            thumb_r,
            Color32::from_rgb(245, 250, 255),
            Stroke::new(2.0_f32, ACCENT),
        );

        (changed, released)
    }

    /// Smooth capsule toggle switch (replaces ugly square checkboxes).
    fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> bool {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(46.0, 24.0), Sense::click());
        let mut changed = false;
        if resp.clicked() {
            *on = !*on;
            changed = true;
        }
        let p = ui.painter();
        let bg = if *on { ACCENT } else { TRACK };
        let stroke = if *on { ACCENT_BRIGHT } else { BORDER };
        p.rect(rect, CornerRadius::same(12), bg, Stroke::new(1.0_f32, stroke), egui::StrokeKind::Inside);
        let knob_x = if *on { rect.right() - 12.0 } else { rect.left() + 12.0 };
        p.circle_filled(Pos2::new(knob_x, rect.center().y), 8.5, Color32::from_rgb(245, 250, 255));
        changed
    }

    fn paint_vu_bar(ui: &mut egui::Ui, width: f32, level: &MeterLevel) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 9.0), Sense::hover());
        let p = ui.painter();
        p.rect(
            rect,
            CornerRadius::same(5),
            Color32::from_rgb(10, 15, 23),
            Stroke::new(1.0_f32, BORDER_SOFT),
            egui::StrokeKind::Inside,
        );
        let frac = (level.pct / 100.0).clamp(0.0, 1.0) as f32;
        if frac > 0.01 {
            let inner = rect.shrink(1.0);
            let total_w = inner.width() * frac;
            let g_end = (inner.width() * 0.72).min(total_w);
            if g_end > 0.5 {
                p.rect_filled(
                    Rect::from_min_size(inner.min, Vec2::new(g_end, inner.height())),
                    CornerRadius::same(4),
                    GREEN,
                );
            }
            if total_w > inner.width() * 0.72 {
                let y0 = inner.left() + inner.width() * 0.72;
                let y1 = (inner.left() + inner.width() * 0.88).min(inner.left() + total_w);
                p.rect_filled(
                    Rect::from_min_max(Pos2::new(y0, inner.top()), Pos2::new(y1, inner.bottom())),
                    CornerRadius::ZERO,
                    AMBER,
                );
            }
            if total_w > inner.width() * 0.88 {
                let r0 = inner.left() + inner.width() * 0.88;
                let r1 = inner.left() + total_w;
                p.rect_filled(
                    Rect::from_min_max(Pos2::new(r0, inner.top()), Pos2::new(r1, inner.bottom())),
                    CornerRadius::ZERO,
                    RED,
                );
            }
        }
    }

    fn paint_battery_widget(ui: &mut egui::Ui, pct: Option<u8>, charging: bool, online: bool) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(26.0, 13.0), Sense::hover());
        let p = ui.painter();
        let body = Rect::from_min_max(rect.min, Pos2::new(rect.right() - 3.0, rect.bottom()));
        let nub = Rect::from_min_max(
            Pos2::new(body.right(), rect.top() + 3.0),
            Pos2::new(rect.right(), rect.bottom() - 3.0),
        );
        let col = if charging {
            ACCENT_BRIGHT
        } else if !online {
            MUTED
        } else if pct.unwrap_or(100) <= 20 {
            RED
        } else if pct.unwrap_or(100) <= 40 {
            AMBER
        } else {
            GREEN
        };
        p.rect_stroke(body, CornerRadius::same(3), Stroke::new(1.3_f32, col), egui::StrokeKind::Inside);
        p.rect_filled(nub, CornerRadius::same(1), col);
        if let Some(v) = pct {
            let inner = body.shrink(2.0);
            let w = inner.width() * (v as f32 / 100.0).clamp(0.0, 1.0);
            if w > 0.5 {
                p.rect_filled(Rect::from_min_size(inner.min, Vec2::new(w, inner.height())), CornerRadius::same(1), col);
            }
        }
    }

    /// Vector headset badge icon for header & hero card.
    fn paint_headset_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
        let c = rect.center();
        let r = rect.width().min(rect.height()) * 0.36;
        // Top headband arc via polyline
        let mut pts = Vec::with_capacity(13);
        for i in 0..=12 {
            let ang = std::f32::consts::PI + (i as f32 / 12.0) * std::f32::consts::PI;
            pts.push(Pos2::new(c.x + ang.cos() * r, c.y + ang.sin() * r));
        }
        painter.add(egui::Shape::line(pts, Stroke::new(2.2_f32, color)));
        let ew = r * 0.38;
        let eh = r * 0.78;
        let left_cup = Rect::from_center_size(Pos2::new(c.x - r, c.y + eh * 0.25), Vec2::new(ew, eh));
        let right_cup = Rect::from_center_size(Pos2::new(c.x + r, c.y + eh * 0.25), Vec2::new(ew, eh));
        painter.rect_filled(left_cup, CornerRadius::same(3), color);
        painter.rect_filled(right_cup, CornerRadius::same(3), color);
    }

    fn paint_nav_icon(painter: &egui::Painter, rect: Rect, tab: Tab, color: Color32) {
        let c = rect.center();
        let s = Stroke::new(1.7_f32, color);
        match tab {
            Tab::Mixer => {
                // Three vertical fader lines with tiny knobs
                for (dx, ky) in [(-5.0, -2.0), (0.0, 3.0), (5.0, -3.0)] {
                    painter.line_segment([Pos2::new(c.x + dx, c.y - 6.5), Pos2::new(c.x + dx, c.y + 6.5)], s);
                    painter.circle_filled(Pos2::new(c.x + dx, c.y + ky), 2.3, color);
                }
            }
            Tab::Headset => {
                Self::paint_headset_icon(painter, rect.shrink(1.0), color);
            }
            Tab::SonarEq => {
                // Smooth wave curve
                let pts = vec![
                    Pos2::new(c.x - 7.0, c.y + 2.0),
                    Pos2::new(c.x - 3.5, c.y - 4.5),
                    Pos2::new(c.x + 1.0, c.y + 3.5),
                    Pos2::new(c.x + 5.0, c.y - 3.5),
                    Pos2::new(c.x + 7.5, c.y),
                ];
                painter.add(egui::Shape::line(pts, s));
            }
            Tab::Mic => {
                // Mic capsule + stand
                let cap = Rect::from_center_size(Pos2::new(c.x, c.y - 2.0), Vec2::new(6.0, 9.5));
                painter.rect_stroke(cap, CornerRadius::same(3), s, egui::StrokeKind::Inside);
                painter.line_segment([Pos2::new(c.x, c.y + 3.5), Pos2::new(c.x, c.y + 7.0)], s);
                painter.line_segment([Pos2::new(c.x - 4.0, c.y + 7.0), Pos2::new(c.x + 4.0, c.y + 7.0)], s);
            }
            Tab::Routing => {
                // Two nodes connected by line
                painter.circle_stroke(Pos2::new(c.x - 5.0, c.y - 3.5), 2.6, s);
                painter.circle_stroke(Pos2::new(c.x + 5.0, c.y + 3.5), 2.6, s);
                painter.line_segment([Pos2::new(c.x - 2.6, c.y - 2.0), Pos2::new(c.x + 2.6, c.y + 2.0)], s);
            }
        }
    }

    // -------------------------------------------------------------------------
    // D-Bus async helpers
    // -------------------------------------------------------------------------

    fn dbus_set_setting(&self, key: &str, json_val: String) {
        let k = key.to_string();
        self.rt.spawn(async move {
            if let Ok(c) = Connection::session().await {
                if let Ok(p) = Proxy::new(
                    &c,
                    DBUS_BUS_NAME,
                    DBUS_SETTINGS_PATH,
                    "name.giacomofurlan.ArctisManager.Next.Settings",
                )
                .await
                {
                    let _: Result<bool, _> = p.call("SetSetting", &(k.as_str(), json_val.as_str())).await;
                }
            }
        });
    }

    fn dbus_call_config_noargs(&self, method: &'static str) {
        self.rt.spawn(async move {
            if let Ok(c) = Connection::session().await {
                if let Ok(p) = Proxy::new(
                    &c,
                    DBUS_BUS_NAME,
                    DBUS_CONFIG_PATH,
                    "name.giacomofurlan.ArctisManager.Next.Config",
                )
                .await
                {
                    let _: Result<bool, _> = p.call(method, &()).await;
                }
            }
        });
    }

    fn dbus_apply_eq_channel(&self, channel: String) {
        self.rt.spawn(async move {
            if let Ok(c) = Connection::session().await {
                if let Ok(p) = Proxy::new(
                    &c,
                    DBUS_BUS_NAME,
                    DBUS_CONFIG_PATH,
                    "name.giacomofurlan.ArctisManager.Next.Config",
                )
                .await
                {
                    let _: Result<bool, _> = p.call("ApplyEqChannel", &(channel.as_str(),)).await;
                }
            }
        });
    }

    fn dbus_send_hw_eq(&self, bands: [u8; 10]) {
        let payload = serde_json::to_string(&bands.to_vec()).unwrap_or_default();
        self.rt.spawn(async move {
            if let Ok(c) = Connection::session().await {
                if let Ok(p) = Proxy::new(
                    &c,
                    DBUS_BUS_NAME,
                    DBUS_SETTINGS_PATH,
                    "name.giacomofurlan.ArctisManager.Next.Settings",
                )
                .await
                {
                    let _: Result<bool, _> = p.call("SendEqCommand", &(payload.as_str(),)).await;
                }
            }
        });
    }

    fn dbus_repair_audio(&self) {
        self.rt.spawn(async move {
            if let Ok(c) = Connection::session().await {
                if let Ok(p) = Proxy::new(
                    &c,
                    DBUS_BUS_NAME,
                    DBUS_STATUS_PATH,
                    "name.giacomofurlan.ArctisManager.Next.Status",
                )
                .await
                {
                    let _: Result<String, _> = p.call("RepairAudio", &()).await;
                }
            }
        });
    }

    fn switch_all_outputs(&mut self, sink_name: String, label: &str) {
        let mut devs = ChannelOutputDevices::load();
        devs.set_all(Some(sink_name));
        if devs.save().is_ok() {
            self.dbus_call_config_noargs("ApplyChannelOutputs");
            self.notify(format!("All channels -> {label}"), GREEN);
        }
    }

    // -------------------------------------------------------------------------
    // Header & Tabs
    // -------------------------------------------------------------------------

    fn draw_header(&mut self, ui: &mut egui::Ui, snap: &LiveSnapshot) {
        let hs = snap.status.get("headset");
        let power = hs
            .and_then(|h| h.get("headset_power_status"))
            .and_then(|v| v.get("value"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let online = power == "on" || power == "online";
        let battery = hs
            .and_then(|h| h.get("headset_battery_charge"))
            .and_then(|v| v.get("value"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u8);
        let charging = hs
            .and_then(|h| h.get("cable_charging"))
            .and_then(|v| v.get("value"))
            .and_then(|v| v.as_str())
            == Some("on");

        let headset_sink = find_headset_sink(&snap.sinks);
        let speaker_sink = snap
            .sinks
            .iter()
            .find(|s| !s.is_virtual && !s.is_headset && s.name.contains("analog-stereo"))
            .or_else(|| snap.sinks.iter().find(|s| !s.is_virtual && !s.is_headset))
            .map(|s| s.name.clone());

        let cur_game_out = snap.channel_outputs.game.as_deref().unwrap_or("");
        let on_headset =
            (cur_game_out.is_empty() && headset_sink.is_some())
                || headset_sink.as_deref() == Some(cur_game_out);
        let on_speakers = !cur_game_out.is_empty() && speaker_sink.as_deref() == Some(cur_game_out);

        egui::Frame::NONE
            .fill(PANEL)
            .stroke(Stroke::new(1.0_f32, BORDER_SOFT))
            .corner_radius(CornerRadius::same(18))
            .inner_margin(Margin::symmetric(18, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Brand icon badge
                    let (icon_r, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                    ui.painter().rect(
                        icon_r,
                        CornerRadius::same(11),
                        ACCENT_BG,
                        Stroke::new(1.0_f32, ACCENT),
                        egui::StrokeKind::Inside,
                    );
                    Self::paint_headset_icon(ui.painter(), icon_r.shrink(4.0), ACCENT_BRIGHT);

                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new("Arctis Sound Manager").strong().size(16.0).color(TEXT));
                        ui.label(RichText::new("SteelSeries Nova 5 · Native Rust + PipeWire").size(11.5).color(MUTED));
                    });

                    ui.add_space(18.0);

                    // Live status + battery capsule
                    egui::Frame::NONE
                        .fill(CARD)
                        .stroke(Stroke::new(1.0_f32, BORDER_SOFT))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (dot_col, st_lbl) = if online {
                                    (GREEN, "Online")
                                } else if power == "off" {
                                    (AMBER, "Standby")
                                } else {
                                    (MUTED, "Daemon Offline")
                                };
                                let (drect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                                ui.painter().circle_filled(
                                    drect.center(),
                                    6.0,
                                    Color32::from_rgba_unmultiplied(dot_col.r(), dot_col.g(), dot_col.b(), 55),
                                );
                                ui.painter().circle_filled(drect.center(), 3.8, dot_col);
                                ui.label(RichText::new(st_lbl).strong().size(12.5).color(TEXT));

                                if battery.is_some() {
                                    ui.add_space(6.0);
                                    Self::paint_battery_widget(ui, battery, charging, online);
                                    let btxt = match (battery, charging) {
                                        (Some(b), true) => format!("{b}% Charging"),
                                        (Some(b), false) => format!("{b}%"),
                                        _ => "--".into(),
                                    };
                                    ui.label(
                                        RichText::new(btxt)
                                            .strong()
                                            .size(12.5)
                                            .color(if charging { ACCENT_BRIGHT } else { TEXT }),
                                    );
                                }
                            });
                        });

                    // Right-aligned unified segmented output switcher
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        egui::Frame::NONE
                            .fill(CARD)
                            .stroke(Stroke::new(1.0_f32, BORDER_SOFT))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(Margin::same(4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    // Added right-to-left so visual order is [Nova 5] [Speakers]
                                    if let Some(sp) = speaker_sink {
                                        if Self::pill_button(ui, "Speakers", on_speakers, Vec2::new(92.0, 30.0)) {
                                            self.switch_all_outputs(sp, "Speakers");
                                        }
                                    }
                                    if let Some(hs_sink) = headset_sink {
                                        if Self::pill_button(ui, "Nova 5", on_headset, Vec2::new(92.0, 30.0)) {
                                            self.switch_all_outputs(hs_sink, "Nova 5 Wireless");
                                        }
                                    }
                                });
                            });
                        ui.label(RichText::new("Master Output").size(12.0).color(MUTED));
                    });
                });
            });
    }

    fn draw_mixer_tab(&mut self, ui: &mut egui::Ui, snap: &LiveSnapshot, meters: &HashMap<String, MeterLevel>) {
        let physical_sinks: Vec<&AudioDevice> = snap.sinks.iter().filter(|s| !s.is_virtual).collect();

        ui.horizontal(|ui| {
            ui.label(RichText::new("VIRTUAL MIXER CHANNELS").strong().size(12.0).color(ACCENT_BRIGHT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new("15 Hz PipeWire Peak Meters").size(11.5).color(MUTED));
            });
        });
        ui.add_space(4.0);

        let channels: &[(&str, &str, &str, &str, bool)] = &[
            ("game", "Game", "8ch Spatial · HeSuVi", SINK_GAME, false),
            ("chat", "Chat", "2ch Voice · Discord", SINK_CHAT, false),
            ("media", "Media", "8ch Browser & Video", SINK_MEDIA, false),
            ("aux", "Aux", "8ch Auxiliary Bus", SINK_AUX, false),
            ("micro", "Microphone", "Sonar Micro · ClearCast AI", SOURCE_MICRO, true),
        ];

        for (key, label, sub, node_name, is_source) in channels {
            let dev = if *is_source {
                snap.sources.iter().find(|s| s.name == *node_name)
            } else {
                snap.sinks.iter().find(|s| s.name == *node_name)
            };
            let Some(dev) = dev else {
                continue;
            };
            let mut vol = {
                let e = self.chan_vols.entry((*key).to_string()).or_insert(dev.volume_pct);
                if !ui.ctx().is_using_pointer() {
                    *e = dev.volume_pct;
                }
                *e
            };
            let muted = dev.muted;
            let lvl = meters.get(*key).cloned().unwrap_or_default();

            Self::card_frame(16, 16, 12).show(ui, |ui| {
                // Row 1: Mute pill + Name/Subtitle + Output selector
                ui.horizontal(|ui| {
                    let (m_bg, m_border, m_txt, m_lbl) = if muted {
                        (RED_BG, RED, RED, "MUTED")
                    } else {
                        (ACCENT_BG, ACCENT, ACCENT_BRIGHT, "LIVE")
                    };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(m_lbl).strong().size(11.0).color(m_txt))
                                .fill(m_bg)
                                .stroke(Stroke::new(1.0_f32, m_border))
                                .corner_radius(CornerRadius::same(10))
                                .min_size(Vec2::new(62.0, 26.0)),
                        )
                        .clicked()
                    {
                        if *is_source {
                            let _ = set_source_mute(node_name, !muted);
                        } else {
                            let _ = set_sink_mute(node_name, !muted);
                        }
                    }

                    ui.label(RichText::new(*label).strong().size(14.5).color(TEXT));
                    ui.label(RichText::new(*sub).size(11.5).color(MUTED));

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !*is_source && !physical_sinks.is_empty() {
                            let fallback_hs = find_headset_sink(&snap.sinks).unwrap_or_default();
                            let raw_target = snap.channel_outputs.target_for(key).unwrap_or("");
                            let cur_target = if raw_target.is_empty() {
                                fallback_hs.as_str()
                            } else {
                                raw_target
                            };
                            let cur_label = physical_sinks
                                .iter()
                                .find(|s| s.name == cur_target)
                                .map(|s| {
                                    if s.is_headset {
                                        "Nova 5 Wireless".to_string()
                                    } else {
                                        s.description.chars().take(24).collect()
                                    }
                                })
                                .unwrap_or_else(|| "Nova 5 Wireless".into());
                            egui::ComboBox::from_id_salt(format!("out_{key}"))
                                .width(180.0)
                                .selected_text(cur_label)
                                .show_ui(ui, |ui| {
                                    for ps in &physical_sinks {
                                        let short = if ps.is_headset {
                                            "Nova 5 Wireless".to_string()
                                        } else {
                                            ps.description.clone()
                                        };
                                        if ui.selectable_label(cur_target == ps.name, short).clicked() {
                                            let mut devs = ChannelOutputDevices::load();
                                            match *key {
                                                "game" => devs.game = Some(ps.name.clone()),
                                                "chat" => devs.chat = Some(ps.name.clone()),
                                                "media" => devs.media = Some(ps.name.clone()),
                                                "aux" => devs.aux = Some(ps.name.clone()),
                                                _ => {}
                                            }
                                            if devs.save().is_ok() {
                                                self.dbus_call_config_noargs("ApplyChannelOutputs");
                                                self.notify(format!("{label} -> updated output"), GREEN);
                                            }
                                        }
                                    }
                                });
                        }
                        ui.label(
                            RichText::new(format!("{vol:.0}%"))
                                .strong()
                                .size(14.0)
                                .color(if muted { MUTED } else { ACCENT_BRIGHT }),
                        );
                    });
                });

                ui.add_space(6.0);
                // Row 2: Custom full-width pill slider + VU meter + dB readout
                let avail = ui.available_width();
                let meter_w = 185.0;
                let db_w = 62.0;
                let slider_w = (avail - meter_w - db_w - 24.0).max(160.0);
                ui.horizontal(|ui| {
                    let (ch, _) = Self::pill_slider(
                        ui,
                        slider_w,
                        &mut vol,
                        0.0,
                        100.0,
                        1.0,
                        if muted { MUTED } else { ACCENT },
                    );
                    if ch {
                        self.chan_vols.insert((*key).to_string(), vol);
                        if *is_source {
                            let _ = set_source_volume(node_name, vol);
                        } else {
                            let _ = set_sink_volume(node_name, vol);
                        }
                    }
                    ui.add_space(6.0);
                    Self::paint_vu_bar(ui, meter_w, &lvl);
                    let db_txt = lvl
                        .db
                        .map(|d| format!("{d:>5.1} dB"))
                        .unwrap_or_else(|| "   -- dB".into());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(db_txt).size(11.5).color(MUTED));
                    });
                });
            });
            ui.add_space(6.0);
        }

        ui.add_space(10.0);
        ui.label(RichText::new("ACTIVE APPLICATION STREAMS").strong().size(12.0).color(ACCENT_BRIGHT));
        ui.add_space(4.0);

        if snap.streams.is_empty() {
            Self::card_frame(16, 16, 14).show(ui, |ui| {
                ui.label(RichText::new("No active application audio streams right now. Play audio in a game, browser, or Discord to route it here.").size(12.5).color(MUTED));
            });
        } else {
            for st in &snap.streams {
                let mut v = {
                    let e = self.stream_vols.entry(st.index).or_insert(st.volume_pct);
                    if !ui.ctx().is_using_pointer() {
                        *e = st.volume_pct;
                    }
                    *e
                };
                Self::card_frame(14, 14, 10).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            Vec2::new(200.0, 22.0),
                            egui::Label::new(RichText::new(&st.app_name).strong().size(13.5).color(TEXT)).truncate(),
                        );
                        let (ch, _) = Self::pill_slider(ui, 190.0, &mut v, 0.0, 100.0, 1.0, ACCENT);
                        if ch {
                            self.stream_vols.insert(st.index, v);
                            let _ = set_sink_input_volume(st.index, v);
                        }
                        ui.label(RichText::new(format!("{v:>3.0}%")).size(12.0).color(MUTED));

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            egui::Frame::NONE
                                .fill(PANEL)
                                .stroke(Stroke::new(1.0_f32, BORDER_SOFT))
                                .corner_radius(CornerRadius::same(11))
                                .inner_margin(Margin::same(3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 3.0;
                                        // Added right-to-left so visual order is [Game] [Chat] [Media] [Aux]
                                        for (lbl, target_sink) in [
                                            ("Aux", SINK_AUX),
                                            ("Media", SINK_MEDIA),
                                            ("Chat", SINK_CHAT),
                                            ("Game", SINK_GAME),
                                        ] {
                                            let active = st.sink_name == target_sink;
                                            if Self::pill_button(ui, lbl, active, Vec2::new(56.0, 26.0)) {
                                                if move_sink_input(st.index, target_sink).is_ok() {
                                                    let mut ov = load_routing_overrides();
                                                    ov.insert(st.app_name.clone(), target_sink.into());
                                                    let _ = save_routing_overrides(&ov);
                                                    self.notify(format!("Pinned '{}' -> {lbl}", st.app_name), GREEN);
                                                }
                                            }
                                        }
                                    });
                                });
                        });
                    });
                });
                ui.add_space(5.0);
            }
        }
    }

    fn draw_headset_tab(&mut self, ui: &mut egui::Ui, snap: &LiveSnapshot) {
        if !self.synced_device_once {
            if let Some(d) = snap.settings.get("device").and_then(|v| v.as_object()) {
                if let Some(v) = d.get("mic_side_tone").and_then(|x| x.as_i64()) {
                    self.dev_sidetone = v;
                }
                if let Some(v) = d.get("mic_volume").and_then(|x| x.as_i64()) {
                    self.dev_mic_vol = v;
                }
                if let Some(v) = d.get("mic_mute_led_brightness").and_then(|x| x.as_i64()) {
                    self.dev_mic_led = v;
                }
                if let Some(v) = d.get("pm_shutdown").and_then(|x| x.as_i64()) {
                    self.dev_pm_shutdown = v;
                }
                if let Some(v) = d.get("volume_limiter").and_then(|x| x.as_i64()) {
                    self.dev_limiter = v != 0;
                }
                if let Some(v) = d.get("wireless_mode").and_then(|x| x.as_i64()) {
                    self.dev_wireless = v;
                }
                self.synced_device_once = true;
            }
        }

        let hs = snap.status.get("headset");
        let power = hs.and_then(|h| h.get("headset_power_status")).and_then(|v| v.get("value")).and_then(|v| v.as_str()).unwrap_or("unknown");
        let online = power == "on" || power == "online";
        let battery = hs.and_then(|h| h.get("headset_battery_charge")).and_then(|v| v.get("value")).and_then(|v| v.as_u64()).map(|v| v as u8);
        let charging = hs.and_then(|h| h.get("cable_charging")).and_then(|v| v.get("value")).and_then(|v| v.as_str()) == Some("on");

        // Hero Banner
        egui::Frame::NONE
            .fill(CARD)
            .stroke(Stroke::new(1.0_f32, ACCENT))
            .corner_radius(CornerRadius::same(18))
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (emblem, _) = ui.allocate_exact_size(Vec2::splat(52.0), Sense::hover());
                    ui.painter().rect(emblem, CornerRadius::same(15), ACCENT_BG, Stroke::new(1.0_f32, ACCENT), egui::StrokeKind::Inside);
                    Self::paint_headset_icon(ui.painter(), emblem.shrink(6.0), ACCENT_BRIGHT);

                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("SteelSeries Arctis Nova 5 Wireless").strong().size(18.0).color(TEXT));
                        ui.label(RichText::new("USB 1038:2232 · Direct /dev/hidraw Push Transport (Zero Crackle Polling)").size(12.0).color(MUTED));
                    });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(b) = battery {
                            Self::pill_badge(
                                ui,
                                &if charging { format!("{b}% Charging") } else { format!("Battery {b}%") },
                                if charging { ACCENT_BRIGHT } else if online { GREEN } else { TEXT },
                                if charging { ACCENT_BG } else if online { GREEN_BG } else { CARD_ELEV },
                                if charging { ACCENT } else if online { GREEN } else { BORDER },
                            );
                        }
                        Self::pill_badge(
                            ui,
                            if online { "Headset Online" } else { "Standby" },
                            if online { GREEN } else { AMBER },
                            if online { GREEN_BG } else { AMBER_BG },
                            if online { GREEN } else { AMBER },
                        );
                    });
                });
            });

        ui.add_space(10.0);

        // Two-column settings cards
        ui.columns(2, |cols| {
            // Left: Microphone hardware
            Self::card_frame(16, 16, 14).show(&mut cols[0], |ui| {
                ui.label(RichText::new("MICROPHONE HARDWARE").strong().size(12.0).color(ACCENT_BRIGHT));
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Sidetone (Mic Monitoring)").strong().size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("{} / 10", self.dev_sidetone)).strong().color(ACCENT_BRIGHT));
                    });
                });
                let mut st_f = self.dev_sidetone as f32;
                let (ch, rel) = Self::pill_slider(ui, ui.available_width(), &mut st_f, 0.0, 10.0, 1.0, ACCENT);
                if ch {
                    self.dev_sidetone = st_f.round() as i64;
                }
                if rel {
                    self.dbus_set_setting("mic_side_tone", self.dev_sidetone.to_string());
                    self.notify(format!("Sidetone -> {}", self.dev_sidetone), ACCENT_BRIGHT);
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Mic Hardware Gain").strong().size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("{} / 15", self.dev_mic_vol)).strong().color(ACCENT_BRIGHT));
                    });
                });
                let mut mv_f = self.dev_mic_vol as f32;
                let (ch, rel) = Self::pill_slider(ui, ui.available_width(), &mut mv_f, 0.0, 15.0, 1.0, ACCENT);
                if ch {
                    self.dev_mic_vol = mv_f.round() as i64;
                }
                if rel {
                    self.dbus_set_setting("mic_volume", self.dev_mic_vol.to_string());
                    self.notify(format!("Mic hardware gain -> {}", self.dev_mic_vol), ACCENT_BRIGHT);
                }

                ui.add_space(12.0);
                ui.label(RichText::new("Mic Mute LED Brightness").strong().size(13.0));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    for (val, lbl) in [(0, "Off"), (1, "Low"), (4, "Medium"), (10, "High")] {
                        if Self::pill_button(ui, lbl, self.dev_mic_led == val, Vec2::new(78.0, 30.0)) {
                            self.dev_mic_led = val;
                            self.dbus_set_setting("mic_mute_led_brightness", val.to_string());
                            self.notify(format!("Mic Mute LED -> {lbl}"), ACCENT_BRIGHT);
                        }
                    }
                });
            });

            // Right: Wireless & Power
            Self::card_frame(16, 16, 14).show(&mut cols[1], |ui| {
                ui.label(RichText::new("WIRELESS & POWER").strong().size(12.0).color(ACCENT_BRIGHT));
                ui.add_space(8.0);

                ui.label(RichText::new("2.4 GHz Radio Mode").strong().size(13.0));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if Self::pill_button(ui, "Speed (Low Latency)", self.dev_wireless == 1, Vec2::new(165.0, 32.0)) {
                        self.dev_wireless = 1;
                        self.dbus_set_setting("wireless_mode", "1".into());
                        self.notify("Wireless mode -> Speed", ACCENT_BRIGHT);
                    }
                    if Self::pill_button(ui, "Range", self.dev_wireless == 0, Vec2::new(100.0, 32.0)) {
                        self.dev_wireless = 0;
                        self.dbus_set_setting("wireless_mode", "0".into());
                        self.notify("Wireless mode -> Range", ACCENT_BRIGHT);
                    }
                });

                ui.add_space(12.0);
                ui.label(RichText::new("Auto-Off Inactivity Timer").strong().size(13.0));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (v, l) in [(0, "Never"), (5, "5m"), (10, "10m"), (15, "15m"), (30, "30m"), (60, "60m"), (90, "90m")] {
                        if Self::pill_button(ui, l, self.dev_pm_shutdown == v, Vec2::new(54.0, 28.0)) {
                            self.dev_pm_shutdown = v;
                            self.dbus_set_setting("pm_shutdown", v.to_string());
                            self.notify(format!("Auto-off timer -> {l}"), ACCENT_BRIGHT);
                        }
                    }
                });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if Self::toggle_switch(ui, &mut self.dev_limiter) {
                        let v = if self.dev_limiter { 1 } else { 0 };
                        self.dbus_set_setting("volume_limiter", v.to_string());
                        self.notify(
                            format!("Volume Limiter -> {}", if self.dev_limiter { "ON" } else { "OFF" }),
                            ACCENT_BRIGHT,
                        );
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(RichText::new("EU Volume Limiter").strong().size(13.0));
                        ui.label(RichText::new("Cap hardware output volume").size(11.5).color(MUTED));
                    });
                });
            });
        });

        ui.add_space(12.0);
        Self::card_frame(16, 16, 14).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new("ON-HEADSET 10-BAND PARAMETRIC EQ").strong().size(12.0).color(ACCENT_BRIGHT));
                    ui.label(RichText::new("Stored directly in Nova 5 firmware (-10 dB to +10 dB)").size(11.5).color(MUTED));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Self::pill_button(ui, "Write to Headset", true, Vec2::new(140.0, 32.0)) {
                        self.dbus_send_hw_eq(self.hw_eq);
                        self.notify("Written 10-band EQ to Nova 5 firmware", GREEN);
                    }
                    if Self::pill_button(ui, "Flatten", false, Vec2::new(82.0, 32.0)) {
                        self.hw_eq = [20u8; 10];
                        self.dbus_send_hw_eq(self.hw_eq);
                        self.notify("Flattened Nova 5 hardware EQ", ACCENT_BRIGHT);
                    }
                });
            });
            ui.add_space(10.0);

            ui.columns(10, |cols| {
                for (i, col) in cols.iter_mut().enumerate() {
                    col.vertical_centered(|ui| {
                        let mut db = (self.hw_eq[i] as f32 / 2.0) - 10.0;
                        ui.label(
                            RichText::new(format!("{db:+.1}"))
                                .strong()
                                .size(11.0)
                                .color(if db.abs() > 0.1 { ACCENT_BRIGHT } else { MUTED }),
                        );
                        let (ch, _) = Self::vertical_eq_slider(ui, 130.0, &mut db, -10.0, 10.0, 0.5);
                        if ch {
                            self.hw_eq[i] = ((db + 10.0) * 2.0).round().clamp(0.0, 40.0) as u8;
                        }
                        let flbl = if HW_EQ_FREQS[i] >= 1000 {
                            format!("{}k", HW_EQ_FREQS[i] / 1000)
                        } else {
                            format!("{}", HW_EQ_FREQS[i])
                        };
                        ui.label(RichText::new(flbl).size(11.0).color(MUTED));
                    });
                }
            });
        });
    }

    fn draw_sonar_eq_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            egui::Frame::NONE
                .fill(CARD)
                .stroke(Stroke::new(1.0_f32, BORDER_SOFT))
                .corner_radius(CornerRadius::same(13))
                .inner_margin(Margin::same(4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for (ch, lbl) in [("game", "Game"), ("chat", "Chat"), ("media", "Media"), ("aux", "Aux")] {
                            if Self::pill_button(ui, lbl, self.eq_channel == ch, Vec2::new(76.0, 28.0)) {
                                self.eq_channel = ch.to_string();
                            }
                        }
                    });
                });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if Self::pill_button(ui, "Save & Apply to PipeWire", true, Vec2::new(185.0, 34.0)) {
                    let ch = self.eq_channel.clone();
                    if let Some(eq) = self.sonar_eq.get(&ch) {
                        let _ = eq.save(&ch);
                        self.dbus_apply_eq_channel(ch.clone());
                        self.notify(format!("Applied Sonar {ch} EQ to PipeWire"), GREEN);
                    }
                }
            });
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Presets").strong().size(12.0).color(MUTED));
            for preset in SONAR_PRESETS.iter().filter(|p| p.category != "Micro") {
                if Self::pill_button(ui, preset.name, false, Vec2::new(70.0, 26.0)) {
                    if let Some(eq) = self.sonar_eq.get_mut(&self.eq_channel) {
                        let freqs = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
                        eq.bands = freqs
                            .iter()
                            .enumerate()
                            .map(|(i, &f)| arctis_core::config::SonarEqBand {
                                freq: f,
                                gain: preset.gains_10[i],
                                q: 0.7071,
                                band_type: match i {
                                    0 => "lowShelving".into(),
                                    9 => "highShelving".into(),
                                    _ => "peakingEQ".into(),
                                },
                                enabled: true,
                            })
                            .collect();
                        self.notify(format!("Loaded preset '{}'", preset.name), ACCENT_BRIGHT);
                    }
                }
            }
        });

        ui.add_space(8.0);
        let ch = self.eq_channel.clone();
        if let Some(eq) = self.sonar_eq.get_mut(&ch) {
            // Shaded frequency response curve card
            let (curve_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 112.0), Sense::hover());
            let p = ui.painter();
            p.rect(curve_rect, CornerRadius::same(16), CARD, Stroke::new(1.0_f32, BORDER_SOFT), egui::StrokeKind::Inside);

            // Subtle horizontal gridlines (+6, 0, -6 dB)
            let mid_y = curve_rect.center().y;
            let amp = curve_rect.height() * 0.39;
            for (dy, col, lbl) in [(-amp * 0.5, BORDER_SOFT, "+6"), (0.0, BORDER, "0 dB"), (amp * 0.5, BORDER_SOFT, "-6")] {
                let y = mid_y + dy;
                p.line_segment(
                    [Pos2::new(curve_rect.left() + 38.0, y), Pos2::new(curve_rect.right() - 16.0, y)],
                    Stroke::new(1.0_f32, col),
                );
                p.text(
                    Pos2::new(curve_rect.left() + 10.0, y),
                    egui::Align2::LEFT_CENTER,
                    lbl,
                    FontId::proportional(10.0),
                    MUTED,
                );
            }

            let n = eq.bands.len().min(10);
            if n >= 2 {
                let pts: Vec<Pos2> = (0..n)
                    .map(|i| {
                        let t = i as f32 / (n - 1) as f32;
                        let x = curve_rect.left() + 48.0 + t * (curve_rect.width() - 72.0);
                        let g = (eq.bands[i].gain as f32).clamp(-12.0, 12.0);
                        let y = mid_y - (g / 12.0) * amp;
                        Pos2::new(x, y)
                    })
                    .collect();

                // Soft glow ribbon + crisp curve
                for w in pts.windows(2) {
                    p.line_segment([w[0], w[1]], Stroke::new(6.0_f32, Color32::from_rgba_unmultiplied(72, 185, 245, 36)));
                    p.line_segment([w[0], w[1]], Stroke::new(2.4_f32, ACCENT));
                }
                for pt in pts {
                    p.circle_filled(pt, 6.5, Color32::from_rgba_unmultiplied(72, 185, 245, 55));
                    p.circle_filled(pt, 3.8, ACCENT_BRIGHT);
                }
            }

            ui.add_space(8.0);
            Self::card_frame(16, 14, 12).show(ui, |ui| {
                let count = eq.bands.len().min(10);
                ui.columns(count.max(1), |cols| {
                    for (i, col) in cols.iter_mut().enumerate() {
                        if let Some(b) = eq.bands.get_mut(i) {
                            col.vertical_centered(|ui| {
                                let mut g = b.gain as f32;
                                ui.label(
                                    RichText::new(format!("{g:+.1}"))
                                        .strong()
                                        .size(11.0)
                                        .color(if g.abs() > 0.1 { ACCENT_BRIGHT } else { MUTED }),
                                );
                                let (changed, _) = Self::vertical_eq_slider(ui, 130.0, &mut g, -12.0, 12.0, 0.5);
                                if changed {
                                    b.gain = g as f64;
                                }
                                let flbl = if b.freq >= 1000.0 {
                                    format!("{:.0}k", b.freq / 1000.0)
                                } else {
                                    format!("{:.0}", b.freq)
                                };
                                ui.label(RichText::new(flbl).size(11.0).color(MUTED));
                            });
                        }
                    }
                });
            });

            ui.add_space(8.0);
            ui.columns(2, |cols| {
                Self::card_frame(16, 16, 12).show(&mut cols[0], |ui| {
                    ui.label(RichText::new("TONE MACROS").strong().size(12.0).color(ACCENT_BRIGHT));
                    ui.add_space(6.0);
                    let w = ui.available_width() - 100.0;
                    for (lbl, target) in [
                        ("Bass", &mut eq.basses_db),
                        ("Voice", &mut eq.voix_db),
                        ("Treble", &mut eq.aigus_db),
                        ("Boost", &mut eq.boost_db),
                    ] {
                        ui.horizontal(|ui| {
                            ui.add_sized(Vec2::new(48.0, 20.0), egui::Label::new(RichText::new(lbl).size(12.5).color(MUTED)));
                            let mut fv = *target as f32;
                            let (c, _) = Self::pill_slider(ui, w, &mut fv, -12.0, 12.0, 0.5, ACCENT);
                            if c {
                                *target = fv as f64;
                            }
                            ui.label(RichText::new(format!("{fv:+.1}")).strong().size(11.5).color(ACCENT_BRIGHT));
                        });
                    }
                });

                Self::card_frame(16, 16, 12).show(&mut cols[1], |ui| {
                    ui.label(RichText::new("SMART VOLUME & SPATIAL").strong().size(12.0).color(ACCENT_BRIGHT));
                    ui.add_space(8.0);
                    if let Some(sv) = eq.smart_volume.as_mut() {
                        ui.horizontal(|ui| {
                            Self::toggle_switch(ui, &mut sv.enabled);
                            ui.label(RichText::new("Smart Volume Leveling").strong().size(13.0));
                        });
                        if sv.enabled {
                            ui.add_space(4.0);
                            let mut lv = (sv.level * 100.0) as f32;
                            let (c, _) = Self::pill_slider(ui, ui.available_width() - 48.0, &mut lv, 0.0, 100.0, 5.0, ACCENT);
                            if c {
                                sv.level = (lv / 100.0) as f64;
                            }
                        }
                    }
                });
            });
        }

        if self.eq_channel == "game" || self.eq_channel == "media" {
            ui.add_space(8.0);
            let mut apply_spatial = false;
            let mut imm = if self.eq_channel == "media" {
                self.spatial_media.default.immersion as f32
            } else {
                self.spatial_game.default.immersion as f32
            };
            Self::card_frame(16, 16, 12).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("HeSuVi 7.1 Spatial Immersion").strong().size(13.0));
                    let sw = (ui.available_width() - 210.0).max(120.0);
                    let _ = Self::pill_slider(ui, sw, &mut imm, 0.0, 100.0, 1.0, ACCENT);
                    ui.label(RichText::new(format!("{imm:.0}%")).strong().color(ACCENT_BRIGHT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if Self::pill_button(ui, "Apply Spatial", false, Vec2::new(115.0, 28.0)) {
                            apply_spatial = true;
                        }
                    });
                });
            });
            if self.eq_channel == "media" {
                self.spatial_media.default.immersion = imm.round() as i64;
                if apply_spatial {
                    let _ = self.spatial_media.save("media");
                    self.dbus_call_config_noargs("ApplySpatialAudio");
                    self.notify("Updated HeSuVi 7.1 Spatial Audio", GREEN);
                }
            } else {
                self.spatial_game.default.immersion = imm.round() as i64;
                if apply_spatial {
                    let _ = self.spatial_game.save("game");
                    self.dbus_call_config_noargs("ApplySpatialAudio");
                    self.notify("Updated HeSuVi 7.1 Spatial Audio", GREEN);
                }
            }
        }
    }

    fn draw_mic_tab(&mut self, ui: &mut egui::Ui, meters: &HashMap<String, MeterLevel>) {
        let mic_lvl = meters.get("micro").cloned().unwrap_or_default();

        // Top Live Mic Monitor Card
        Self::card_frame(16, 16, 12).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new("SONAR MICRO · LIVE INPUT").strong().size(12.0).color(ACCENT_BRIGHT));
                    let db_txt = mic_lvl.db.map(|d| format!("{d:.1} dB")).unwrap_or_else(|| "Idle (-inf dB)".into());
                    ui.label(RichText::new(db_txt).size(11.5).color(MUTED));
                });
                ui.add_space(14.0);
                let vw = (ui.available_width() - 200.0).max(140.0);
                Self::paint_vu_bar(ui, vw, &mic_lvl);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Self::pill_button(ui, "Save & Apply Mic Chain", true, Vec2::new(178.0, 34.0)) {
                        let _ = self.micro_proc.save();
                        if let Some(eq) = self.sonar_eq.get("micro") {
                            let _ = eq.save("micro");
                        }
                        self.dbus_apply_eq_channel("micro".into());
                        self.notify("Rebuilt Sonar Micro LADSPA chain", GREEN);
                    }
                });
            });
        });

        ui.add_space(10.0);
        // 3 DSP processor cards side-by-side
        ui.columns(3, |cols| {
            // ClearCast AI RNNoise
            Self::card_frame(16, 14, 14).show(&mut cols[0], |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("ClearCast AI").strong().size(14.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Self::toggle_switch(ui, &mut self.micro_proc.noise_canceling.enabled);
                    });
                });
                ui.label(RichText::new("RNNoise neural voice isolation").size(11.5).color(MUTED));
                ui.add_space(8.0);
                let mut pct = (self.micro_proc.noise_canceling.value * 100.0) as f32;
                let (c, _) = Self::pill_slider(
                    ui,
                    ui.available_width(),
                    &mut pct,
                    0.0,
                    99.0,
                    1.0,
                    if self.micro_proc.noise_canceling.enabled { ACCENT } else { MUTED },
                );
                if c {
                    self.micro_proc.noise_canceling.value = (pct / 100.0) as f64;
                }
                ui.label(RichText::new(format!("VAD Threshold: {pct:.0}%")).size(11.5).color(ACCENT_BRIGHT));
            });

            // Noise Gate
            Self::card_frame(16, 14, 14).show(&mut cols[1], |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Noise Gate").strong().size(14.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Self::toggle_switch(ui, &mut self.micro_proc.noise_gate.enabled);
                    });
                });
                ui.label(RichText::new("Cut keyboard & room floor (gate_1410)").size(11.5).color(MUTED));
                ui.add_space(8.0);
                let mut th = self.micro_proc.noise_gate.value as f32;
                let (c, _) = Self::pill_slider(
                    ui,
                    ui.available_width(),
                    &mut th,
                    -70.0,
                    0.0,
                    1.0,
                    if self.micro_proc.noise_gate.enabled { ACCENT } else { MUTED },
                );
                if c {
                    self.micro_proc.noise_gate.value = th as f64;
                }
                ui.label(RichText::new(format!("Threshold: {th:.0} dB")).size(11.5).color(ACCENT_BRIGHT));
            });

            // Compressor
            Self::card_frame(16, 14, 14).show(&mut cols[2], |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Compressor").strong().size(14.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Self::toggle_switch(ui, &mut self.micro_proc.compressor.enabled);
                    });
                });
                ui.label(RichText::new("Even out shout & whisper levels (sc4m)").size(11.5).color(MUTED));
                ui.add_space(8.0);
                let mut cp = (self.micro_proc.compressor.value * 100.0) as f32;
                let (c, _) = Self::pill_slider(
                    ui,
                    ui.available_width(),
                    &mut cp,
                    0.0,
                    100.0,
                    1.0,
                    if self.micro_proc.compressor.enabled { ACCENT } else { MUTED },
                );
                if c {
                    self.micro_proc.compressor.value = (cp / 100.0) as f64;
                }
                ui.label(RichText::new(format!("Strength: {cp:.0}%")).size(11.5).color(ACCENT_BRIGHT));
            });
        });

        ui.add_space(10.0);
        Self::card_frame(16, 16, 14).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("MIC 10-BAND VOICE EQ").strong().size(12.0).color(ACCENT_BRIGHT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for preset in SONAR_PRESETS.iter().filter(|p| p.category == "Micro" || p.name == "Flat") {
                        if Self::pill_button(ui, preset.name, false, Vec2::new(92.0, 26.0)) {
                            if let Some(eq) = self.sonar_eq.get_mut("micro") {
                                let freqs = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
                                eq.bands = freqs
                                    .iter()
                                    .enumerate()
                                    .map(|(i, &f)| arctis_core::config::SonarEqBand {
                                        freq: f,
                                        gain: preset.gains_10[i],
                                        q: 0.7071,
                                        band_type: match i {
                                            0 => "lowShelving".into(),
                                            9 => "highShelving".into(),
                                            _ => "peakingEQ".into(),
                                        },
                                        enabled: true,
                                    })
                                    .collect();
                            }
                        }
                    }
                });
            });
            ui.add_space(10.0);

            if let Some(eq) = self.sonar_eq.get_mut("micro") {
                let count = eq.bands.len().min(10);
                ui.columns(count.max(1), |cols| {
                    for (i, col) in cols.iter_mut().enumerate() {
                        if let Some(b) = eq.bands.get_mut(i) {
                            col.vertical_centered(|ui| {
                                let mut g = b.gain as f32;
                                ui.label(
                                    RichText::new(format!("{g:+.1}"))
                                        .strong()
                                        .size(11.0)
                                        .color(if g.abs() > 0.1 { ACCENT_BRIGHT } else { MUTED }),
                                );
                                let (ch, _) = Self::vertical_eq_slider(ui, 130.0, &mut g, -12.0, 12.0, 0.5);
                                if ch {
                                    b.gain = g as f64;
                                }
                                let flbl = if b.freq >= 1000.0 {
                                    format!("{:.0}k", b.freq / 1000.0)
                                } else {
                                    format!("{:.0}", b.freq)
                                };
                                ui.label(RichText::new(flbl).size(11.0).color(MUTED));
                            });
                        }
                    }
                });
            }
        });
    }

    fn draw_routing_tab(&mut self, ui: &mut egui::Ui, snap: &LiveSnapshot) {
        Self::card_frame(16, 16, 14).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new("PIPEWIRE GRAPH HEALTH").strong().size(12.0).color(ACCENT_BRIGHT));
                    let engine = snap.health.get("engine").and_then(|v| v.as_str()).unwrap_or("offline");
                    ui.label(RichText::new(format!("Unified Rust Daemon · {engine}")).size(12.0).color(MUTED));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Self::pill_button(ui, "Repair Audio Graph", true, Vec2::new(150.0, 32.0)) {
                        self.dbus_repair_audio();
                        self.notify("Triggered PipeWire repair", AMBER);
                    }
                    if Self::pill_button(ui, "Re-Apply Links", false, Vec2::new(118.0, 32.0)) {
                        self.dbus_call_config_noargs("ApplyChannelOutputs");
                        self.notify("Re-linked PipeWire outputs", GREEN);
                    }
                });
            });

            ui.add_space(10.0);
            let micro_ok = snap.health.get("micro_linked").and_then(|v| v.as_bool()).unwrap_or(false);
            ui.horizontal_wrapped(|ui| {
                Self::pill_badge(
                    ui,
                    if micro_ok { "Sonar Micro: Linked" } else { "Sonar Micro: Unlinked" },
                    if micro_ok { GREEN } else { AMBER },
                    if micro_ok { GREEN_BG } else { AMBER_BG },
                    if micro_ok { GREEN } else { AMBER },
                );
                if let Some(targets) = snap.health.get("channel_targets").and_then(|v| v.as_object()) {
                    for (k, v) in targets {
                        let raw = v.as_str().unwrap_or("--");
                        let short = if raw.contains("SteelSeries") {
                            "Nova 5"
                        } else if raw.contains("analog-stereo") {
                            "Speakers"
                        } else {
                            raw
                        };
                        Self::pill_badge(ui, &format!("{k} -> {short}"), ACCENT_BRIGHT, ACCENT_BG, BORDER);
                    }
                }
            });
        });

        ui.add_space(10.0);
        Self::card_frame(16, 16, 14).show(ui, |ui| {
            ui.label(RichText::new("PINNED APPLICATION OVERRIDES").strong().size(12.0).color(ACCENT_BRIGHT));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_rule_app)
                        .hint_text("App name (e.g. Game.exe, Google Chrome)")
                        .desired_width(260.0),
                );
                egui::ComboBox::from_id_salt("new_rule_sink")
                    .selected_text(&self.new_rule_sink)
                    .show_ui(ui, |ui| {
                        for s in [SINK_GAME, SINK_CHAT, SINK_MEDIA, SINK_AUX] {
                            ui.selectable_value(&mut self.new_rule_sink, s.to_string(), s);
                        }
                    });
                if Self::pill_button(ui, "Add Rule", true, Vec2::new(92.0, 30.0)) && !self.new_rule_app.trim().is_empty() {
                    let mut ov = load_routing_overrides();
                    ov.insert(self.new_rule_app.trim().to_string(), self.new_rule_sink.clone());
                    let _ = save_routing_overrides(&ov);
                    self.notify(format!("Pinned '{}'", self.new_rule_app.trim()), GREEN);
                    self.new_rule_app.clear();
                }
            });

            ui.add_space(10.0);
            let mut to_remove: Option<String> = None;
            for (app, sink) in &snap.overrides {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0_f32, BORDER_SOFT))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(app).strong().size(13.0));
                            ui.label(RichText::new("->").color(MUTED));
                            Self::pill_badge(ui, sink, ACCENT_BRIGHT, ACCENT_BG, ACCENT);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Remove").size(11.5).color(RED))
                                            .fill(RED_BG)
                                            .stroke(Stroke::new(1.0_f32, RED))
                                            .corner_radius(CornerRadius::same(9)),
                                    )
                                    .clicked()
                                {
                                    to_remove = Some(app.clone());
                                }
                            });
                        });
                    });
                ui.add_space(4.0);
            }
            if let Some(rm) = to_remove {
                let mut ov = load_routing_overrides();
                ov.remove(&rm);
                let _ = save_routing_overrides(&ov);
                self.notify(format!("Removed rule '{rm}'"), AMBER);
            }
        });
    }
}

impl eframe::App for ArctisUiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(66));

        let snap = self.snap.lock().unwrap().clone();
        let meters = self.meter.snapshot();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG).inner_margin(Margin::same(14)))
            .show(ctx, |ui| {
                self.draw_header(ui, &snap);
                ui.add_space(12.0);

                let avail = ui.available_rect_before_wrap();
                let side_w = 200.0;
                let side_rect = Rect::from_min_max(avail.min, Pos2::new(avail.left() + side_w, avail.bottom()));
                let main_rect = Rect::from_min_max(Pos2::new(avail.left() + side_w + 12.0, avail.top()), avail.max);

                // Rounded sidebar
                ui.painter().rect(
                    side_rect,
                    CornerRadius::same(18),
                    PANEL,
                    Stroke::new(1.0_f32, BORDER_SOFT),
                    egui::StrokeKind::Inside,
                );
                let mut side_ui = ui.new_child(
                    UiBuilder::new()
                        .max_rect(side_rect.shrink(12.0))
                        .layout(Layout::top_down(Align::Min)),
                );

                side_ui.label(RichText::new("CONTROL").strong().size(10.5).color(MUTED));
                side_ui.add_space(4.0);

                for (t, lbl) in [
                    (Tab::Mixer, "Mixer & Apps"),
                    (Tab::Headset, "Nova 5 Headset"),
                    (Tab::SonarEq, "Sonar EQ"),
                    (Tab::Mic, "Mic Processing"),
                    (Tab::Routing, "Routing & Health"),
                ] {
                    let sel = self.tab == t;
                    let (btn_r, resp) = side_ui.allocate_exact_size(Vec2::new(side_w - 24.0, 42.0), Sense::click());
                    let bg = if sel {
                        ACCENT_BG
                    } else if resp.hovered() {
                        CARD
                    } else {
                        Color32::TRANSPARENT
                    };
                    let stroke = if sel {
                        Stroke::new(1.0_f32, ACCENT)
                    } else {
                        Stroke::NONE
                    };
                    side_ui.painter().rect(btn_r, CornerRadius::same(13), bg, stroke, egui::StrokeKind::Inside);

                    // Active left pill indicator
                    if sel {
                        let ind = Rect::from_min_size(
                            Pos2::new(btn_r.left() + 4.0, btn_r.top() + 10.0),
                            Vec2::new(3.5, btn_r.height() - 20.0),
                        );
                        side_ui.painter().rect_filled(ind, CornerRadius::same(2), ACCENT_BRIGHT);
                    }

                    let icon_col = if sel { ACCENT_BRIGHT } else { MUTED };
                    let text_col = if sel { TEXT } else { MUTED };
                    let icon_r = Rect::from_center_size(Pos2::new(btn_r.left() + 24.0, btn_r.center().y), Vec2::splat(18.0));
                    Self::paint_nav_icon(side_ui.painter(), icon_r, t, icon_col);
                    side_ui.painter().text(
                        Pos2::new(btn_r.left() + 42.0, btn_r.center().y),
                        egui::Align2::LEFT_CENTER,
                        lbl,
                        FontId::proportional(13.5),
                        text_col,
                    );

                    if resp.clicked() {
                        self.tab = t;
                    }
                    side_ui.add_space(4.0);
                }

                // Bottom toast + tray hint inside sidebar
                side_ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.label(RichText::new("Closes cleanly to tray\nDaemon stays ~8 MB").size(11.0).color(MUTED));
                    if let Some((msg, col, ts)) = &self.toast {
                        if ts.elapsed() < Duration::from_secs(4) {
                            ui.add_space(8.0);
                            egui::Frame::NONE
                                .fill(CARD)
                                .stroke(Stroke::new(1.0_f32, *col))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(msg).strong().size(11.5).color(*col));
                                });
                        }
                    }
                });

                // Rounded main content container
                ui.painter().rect(
                    main_rect,
                    CornerRadius::same(18),
                    PANEL,
                    Stroke::new(1.0_f32, BORDER_SOFT),
                    egui::StrokeKind::Inside,
                );
                let mut main_ui = ui.new_child(
                    UiBuilder::new()
                        .max_rect(main_rect.shrink(16.0))
                        .layout(Layout::top_down(Align::Min)),
                );
                main_ui.set_clip_rect(main_rect.shrink(2.0));
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut main_ui, |ui| {
                    match self.tab {
                        Tab::Mixer => self.draw_mixer_tab(ui, &snap, &meters),
                        Tab::Headset => self.draw_headset_tab(ui, &snap),
                        Tab::SonarEq => self.draw_sonar_eq_tab(ui),
                        Tab::Mic => self.draw_mic_tab(ui, &meters),
                        Tab::Routing => self.draw_routing_tab(ui, &snap),
                    }
                });
            });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Arctis Sound Manager")
            .with_app_id("arctis-rs-ui")
            .with_inner_size([1180.0, 740.0])
            .with_min_inner_size([920.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Arctis Sound Manager",
        options,
        Box::new(|cc| Ok(Box::new(ArctisUiApp::new(cc)))),
    )
}
