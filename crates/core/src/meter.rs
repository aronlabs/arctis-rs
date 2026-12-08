use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterLevel {
    pub db: Option<f64>,
    pub pct: f64,
    pub peak: f64,
}

impl Default for MeterLevel {
    fn default() -> Self {
        Self {
            db: None,
            pct: 0.0,
            peak: 0.0,
        }
    }
}

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

const PA_SAMPLE_FLOAT32LE: c_int = 5;
const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;
const PA_STREAM_PEAK_DETECT: c_int = 0x0800;
const PA_STREAM_ADJUST_LATENCY: c_int = 0x2000;
const PA_STREAM_DONT_INHIBIT_AUTO_SUSPEND: c_int = 0x8000;

type PaMainloop = c_void;
type PaMainloopApi = c_void;
type PaContext = c_void;
type PaStream = c_void;

type ReadCb = extern "C" fn(*mut PaStream, usize, *mut c_void);

struct LibPulse {
    _handle: *mut c_void,
    mainloop_new: unsafe extern "C" fn() -> *mut PaMainloop,
    mainloop_get_api: unsafe extern "C" fn(*mut PaMainloop) -> *mut PaMainloopApi,
    mainloop_iterate: unsafe extern "C" fn(*mut PaMainloop, c_int, *mut c_int) -> c_int,
    mainloop_free: unsafe extern "C" fn(*mut PaMainloop),
    context_new: unsafe extern "C" fn(*mut PaMainloopApi, *const c_char) -> *mut PaContext,
    context_connect: unsafe extern "C" fn(*mut PaContext, *const c_char, c_int, *const c_void) -> c_int,
    context_get_state: unsafe extern "C" fn(*mut PaContext) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut PaContext),
    context_unref: unsafe extern "C" fn(*mut PaContext),
    stream_new: unsafe extern "C" fn(*mut PaContext, *const c_char, *const PaSampleSpec, *const c_void) -> *mut PaStream,
    stream_set_read_callback: unsafe extern "C" fn(*mut PaStream, Option<ReadCb>, *mut c_void),
    stream_connect_record: unsafe extern "C" fn(*mut PaStream, *const c_char, *const PaBufferAttr, c_int) -> c_int,
    stream_peek: unsafe extern "C" fn(*mut PaStream, *mut *const c_void, *mut usize) -> c_int,
    stream_drop: unsafe extern "C" fn(*mut PaStream) -> c_int,
    stream_disconnect: unsafe extern "C" fn(*mut PaStream) -> c_int,
    stream_unref: unsafe extern "C" fn(*mut PaStream),
}

unsafe impl Send for LibPulse {}
unsafe impl Sync for LibPulse {}

impl LibPulse {
    unsafe fn load() -> Option<Self> {
        let cname = CString::new("libpulse.so.0").ok()?;
        let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        macro_rules! sym {
            ($name:literal) => {{
                let s = CString::new($name).ok()?;
                let p = unsafe { libc::dlsym(handle, s.as_ptr()) };
                if p.is_null() {
                    return None;
                }
                unsafe { std::mem::transmute(p) }
            }};
        }
        Some(Self {
            _handle: handle,
            mainloop_new: sym!("pa_mainloop_new"),
            mainloop_get_api: sym!("pa_mainloop_get_api"),
            mainloop_iterate: sym!("pa_mainloop_iterate"),
            mainloop_free: sym!("pa_mainloop_free"),
            context_new: sym!("pa_context_new"),
            context_connect: sym!("pa_context_connect"),
            context_get_state: sym!("pa_context_get_state"),
            context_disconnect: sym!("pa_context_disconnect"),
            context_unref: sym!("pa_context_unref"),
            stream_new: sym!("pa_stream_new"),
            stream_set_read_callback: sym!("pa_stream_set_read_callback"),
            stream_connect_record: sym!("pa_stream_connect_record"),
            stream_peek: sym!("pa_stream_peek"),
            stream_drop: sym!("pa_stream_drop"),
            stream_disconnect: sym!("pa_stream_disconnect"),
            stream_unref: sym!("pa_stream_unref"),
        })
    }
}

struct StreamCtx {
    lp: *const LibPulse,
    channel: String,
    gain_comp: f64,
    peaks: Arc<Mutex<HashMap<String, (f64, Instant)>>>,
}

extern "C" fn read_callback(stream: *mut PaStream, _nbytes: usize, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let ctx = unsafe { &*(userdata as *const StreamCtx) };
    let lp = unsafe { &*ctx.lp };
    let mut data: *const c_void = std::ptr::null();
    let mut length: usize = 0;
    if unsafe { (lp.stream_peek)(stream, &mut data, &mut length) } < 0 {
        return;
    }
    if !data.is_null() && length >= 4 {
        let n = length / 4;
        let slice = unsafe { std::slice::from_raw_parts(data as *const f32, n) };
        let mut peak = 0.0f64;
        for &s in slice {
            let v = (s as f64).abs();
            if v > peak {
                peak = v;
            }
        }
        peak = (peak * ctx.gain_comp).min(1.0);
        if let Ok(mut map) = ctx.peaks.lock() {
            map.insert(ctx.channel.clone(), (peak, Instant::now()));
        }
    }
    if length > 0 {
        unsafe {
            (lp.stream_drop)(stream);
        }
    }
}

pub struct PeakMeter {
    peaks: Arc<Mutex<HashMap<String, (f64, Instant)>>>,
    stop: Arc<AtomicBool>,
}

impl PeakMeter {
    pub fn start(sources: Vec<(String, String, f64)>) -> Self {
        let peaks: Arc<Mutex<HashMap<String, (f64, Instant)>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let p_clone = peaks.clone();
        let s_clone = stop.clone();

        std::thread::Builder::new()
            .name("arctis-peak-meter".into())
            .spawn(move || {
                let Some(lp) = (unsafe { LibPulse::load() }) else {
                    return;
                };
                while !s_clone.load(Ordering::Relaxed) {
                    unsafe {
                        let ml = (lp.mainloop_new)();
                        if ml.is_null() {
                            std::thread::sleep(Duration::from_secs(2));
                            continue;
                        }
                        let api = (lp.mainloop_get_api)(ml);
                        let app_name = CString::new("arctis-rs-meter").unwrap();
                        let ctx = (lp.context_new)(api, app_name.as_ptr());
                        if ctx.is_null()
                            || (lp.context_connect)(ctx, std::ptr::null(), 0, std::ptr::null()) < 0
                        {
                            if !ctx.is_null() {
                                (lp.context_unref)(ctx);
                            }
                            (lp.mainloop_free)(ml);
                            std::thread::sleep(Duration::from_secs(2));
                            continue;
                        }

                        // Wait for context ready
                        let mut ready = false;
                        let mut ret: c_int = 0;
                        let start_t = Instant::now();
                        while !s_clone.load(Ordering::Relaxed) && start_t.elapsed() < Duration::from_secs(5) {
                            (lp.mainloop_iterate)(ml, 0, &mut ret);
                            let st = (lp.context_get_state)(ctx);
                            if st == PA_CONTEXT_READY {
                                ready = true;
                                break;
                            }
                            if st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(15));
                        }

                        if !ready {
                            (lp.context_disconnect)(ctx);
                            (lp.context_unref)(ctx);
                            (lp.mainloop_free)(ml);
                            std::thread::sleep(Duration::from_secs(2));
                            continue;
                        }

                        let spec = PaSampleSpec {
                            format: PA_SAMPLE_FLOAT32LE,
                            rate: 25,
                            channels: 1,
                        };
                        let attr = PaBufferAttr {
                            maxlength: u32::MAX,
                            tlength: u32::MAX,
                            prebuf: u32::MAX,
                            minreq: u32::MAX,
                            fragsize: 4,
                        };
                        let flags = PA_STREAM_PEAK_DETECT
                            | PA_STREAM_ADJUST_LATENCY
                            | PA_STREAM_DONT_INHIBIT_AUTO_SUSPEND;

                        let mut streams: Vec<(*mut PaStream, Box<StreamCtx>)> = Vec::new();
                        for (chan, src_name, gain_comp) in &sources {
                            let sname = CString::new(format!("Peak detect ({chan})")).unwrap();
                            let dev = CString::new(src_name.as_str()).unwrap();
                            let st = (lp.stream_new)(ctx, sname.as_ptr(), &spec, std::ptr::null());
                            if st.is_null() {
                                continue;
                            }
                            let mut boxed = Box::new(StreamCtx {
                                lp: &lp as *const LibPulse,
                                channel: chan.clone(),
                                gain_comp: *gain_comp,
                                peaks: p_clone.clone(),
                            });
                            let ptr = (&mut *boxed as *mut StreamCtx) as *mut c_void;
                            (lp.stream_set_read_callback)(st, Some(read_callback), ptr);
                            if (lp.stream_connect_record)(st, dev.as_ptr(), &attr, flags) == 0 {
                                streams.push((st, boxed));
                            } else {
                                (lp.stream_unref)(st);
                            }
                        }

                        while !s_clone.load(Ordering::Relaxed) {
                            let st = (lp.context_get_state)(ctx);
                            if st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED {
                                break;
                            }
                            let mut r: c_int = 0;
                            let rc = (lp.mainloop_iterate)(ml, 0, &mut r);
                            if rc < 0 {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(33));
                        }

                        for (st, _ctx) in streams {
                            (lp.stream_disconnect)(st);
                            (lp.stream_unref)(st);
                        }
                        (lp.context_disconnect)(ctx);
                        (lp.context_unref)(ctx);
                        (lp.mainloop_free)(ml);
                    }
                    if !s_clone.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            })
            .ok();

        Self { peaks, stop }
    }

    pub fn snapshot(&self) -> HashMap<String, MeterLevel> {
        let now = Instant::now();
        let map = self.peaks.lock().unwrap();
        let mut out = HashMap::new();
        for (ch, (pk, ts)) in map.iter() {
            if now.duration_since(*ts) > Duration::from_millis(700) || *pk <= 0.0005 {
                out.insert(ch.clone(), MeterLevel::default());
            } else {
                let db = (20.0 * pk.log10()).clamp(-60.0, 0.0);
                let pct = ((db + 60.0) / 60.0 * 100.0).clamp(0.0, 100.0);
                out.insert(
                    ch.clone(),
                    MeterLevel {
                        db: Some((db * 10.0).round() / 10.0),
                        pct: (pct * 10.0).round() / 10.0,
                        peak: *pk,
                    },
                );
            }
        }
        out
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for PeakMeter {
    fn drop(&mut self) {
        self.stop();
    }
}

// Keep unused import warning away if needed
const _: c_uint = 0;
