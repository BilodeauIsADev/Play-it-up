//! Minimal libmpv binding, loaded at runtime so no mpv headers or import
//! libraries are needed to build. Video goes through mpv's render API into an
//! OpenGL texture that Slint draws like any image, so UI can overlay it.

use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::path::PathBuf;
use std::sync::Arc;

#[repr(C)]
struct Handle {
    _p: [u8; 0],
}
#[repr(C)]
struct RenderCtx {
    _p: [u8; 0],
}
#[repr(C)]
struct RawEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}
#[repr(C)]
struct RawEventProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}
#[repr(C)]
struct RawEndFile {
    reason: c_int,
    error: c_int,
}
#[repr(C)]
struct RawClientMessage {
    num_args: c_int,
    args: *const *const c_char,
}
#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}
#[repr(C)]
struct GlInitParams {
    get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ctx: *mut c_void,
}
#[repr(C)]
struct GlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_START_FILE: c_int = 6;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_CLIENT_MESSAGE: c_int = 16;
const EVENT_PROPERTY_CHANGE: c_int = 22;
const END_REASON_EOF: c_int = 0;
const END_REASON_ERROR: c_int = 4;
const RENDER_API_TYPE: c_int = 1;
const RENDER_OPENGL_INIT: c_int = 2;
const RENDER_OPENGL_FBO: c_int = 3;
const RENDER_FLIP_Y: c_int = 4;
const RENDER_UPDATE_FRAME: u64 = 1;

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Api {
            _lib: Library,
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }
        impl Api {
            fn load(lib: Library) -> Result<Self, String> {
                unsafe {
                    $(let $name = *lib
                        .get::<unsafe extern "C" fn($($arg),*) $(-> $ret)?>(concat!(stringify!($name), "\0").as_bytes())
                        .map_err(|e| format!("libmpv is missing {}: {e}", stringify!($name)))?;)*
                    Ok(Self { _lib: lib, $($name,)* })
                }
            }
        }
    };
}

api! {
    mpv_client_api_version: fn() -> c_ulong;
    mpv_create: fn() -> *mut Handle;
    mpv_initialize: fn(*mut Handle) -> c_int;
    mpv_terminate_destroy: fn(*mut Handle);
    mpv_set_option_string: fn(*mut Handle, *const c_char, *const c_char) -> c_int;
    mpv_set_property_string: fn(*mut Handle, *const c_char, *const c_char) -> c_int;
    mpv_get_property_string: fn(*mut Handle, *const c_char) -> *mut c_char;
    mpv_free: fn(*mut c_void);
    mpv_command: fn(*mut Handle, *const *const c_char) -> c_int;
    mpv_observe_property: fn(*mut Handle, u64, *const c_char, c_int) -> c_int;
    mpv_wait_event: fn(*mut Handle, f64) -> *mut RawEvent;
    mpv_error_string: fn(c_int) -> *const c_char;
    mpv_render_context_create: fn(*mut *mut RenderCtx, *mut Handle, *mut RenderParam) -> c_int;
    mpv_render_context_set_update_callback: fn(*mut RenderCtx, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void);
    mpv_render_context_update: fn(*mut RenderCtx) -> u64;
    mpv_render_context_render: fn(*mut RenderCtx, *mut RenderParam) -> c_int;
    mpv_render_context_report_swap: fn(*mut RenderCtx);
    mpv_render_context_free: fn(*mut RenderCtx);
}

/// Places to look for libmpv, most specific first.
fn candidates(custom: Option<&str>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = custom.filter(|p| !p.trim().is_empty()).map(PathBuf::from).into_iter().collect();
    let names: &[&str] = if cfg!(windows) {
        &["libmpv-2.dll", "mpv-2.dll", "mpv-1.dll"]
    } else {
        &["libmpv.so.2", "libmpv.so.1", "libmpv.so"]
    };
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        for n in names {
            out.push(dir.join(n));
            out.push(dir.join("lib").join(n));
            // The AppImage keeps its bundled libmpv in usr/lib next to usr/bin.
            out.push(dir.join("../lib").join(n));
        }
    }
    // Bare names: let the OS loader search its usual paths.
    out.extend(names.iter().map(PathBuf::from));
    out
}

fn open(custom: Option<&str>) -> Result<(Api, String), String> {
    let mut tried = Vec::new();
    for path in candidates(custom) {
        // SAFETY: loading libmpv runs its initializers, which have no preconditions.
        match unsafe { Library::new(&path) } {
            Ok(lib) => return Api::load(lib).map(|api| (api, path.display().to_string())),
            Err(_) => tried.push(path.display().to_string()),
        }
    }
    Err(format!("libmpv not found (tried {})", tried.join(", ")))
}

/// Result of looking for libmpv, for the Settings screen.
pub struct Probe {
    pub path: String,
    pub api_version: String,
}

pub fn probe(custom: Option<&str>) -> Result<Probe, String> {
    let (api, path) = open(custom)?;
    let v = unsafe { (api.mpv_client_api_version)() };
    Ok(Probe { path, api_version: format!("{}.{}", v >> 16, v & 0xffff) })
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Something the player reports back; delivered on mpv's event thread.
#[derive(Debug, Clone)]
pub enum Event {
    Loading,
    Loaded,
    /// The file finished (`error: None`) or failed. Not sent when a new load replaces it.
    Ended { error: Option<String> },
    Pause(bool),
    Buffering(bool),
    Position(f64),
    Duration(f64),
    Volume(f64),
    Mute(bool),
    TracksChanged,
    /// The user closed mpv's own window.
    Closed,
}

struct Shared {
    api: Api,
    handle: *mut Handle,
}
// SAFETY: the mpv client API is thread-safe for a single handle.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Drop for Shared {
    fn drop(&mut self) {
        unsafe { (self.api.mpv_terminate_destroy)(self.handle) };
    }
}

#[derive(Clone)]
pub struct Mpv {
    inner: Arc<Shared>,
}

/// Default User-Agent sent to IPTV servers (many reject mpv's default).
pub const DEFAULT_UA: &str = "VLC/3.0.20 LibVLC/3.0.20";

pub struct Options<'a> {
    pub own_window: bool,
    pub fullscreen: bool,
    pub hwdec: &'a str,
    pub deinterlace: &'a str,
    pub keepaspect: bool,
    pub panscan: &'a str,
    pub cache: bool,
    pub cache_secs: u16,
    pub volume: u8,
    pub sid: &'a str,
    pub sub_scale: &'a str,
    pub alang: &'a str,
    pub slang: &'a str,
    pub extra_args: &'a [String],
}

/// Expand user-entered language codes or names (e.g. "en, fr") into mpv's
/// comma-separated ISO 639-1 / 639-2 code list so both 2- and 3-letter tags match.
pub fn expand_lang_list(raw: &str) -> String {
    const MAP: &[(&[&str], &[&str])] = &[
        (&["en", "eng", "english"], &["en", "eng"]),
        (&["fr", "fre", "fra", "french", "français", "francais"], &["fr", "fre", "fra"]),
        (&["de", "deu", "ger", "german", "deutsch"], &["de", "deu", "ger"]),
        (&["es", "spa", "spanish", "español", "espanol"], &["es", "spa"]),
        (&["pt", "por", "portuguese", "português", "portugues"], &["pt", "por"]),
        (&["it", "ita", "italian", "italiano"], &["it", "ita"]),
        (&["nl", "nld", "dut", "dutch", "nederlands"], &["nl", "nld", "dut"]),
        (&["pl", "pol", "polish", "polski"], &["pl", "pol"]),
        (&["ru", "rus", "russian"], &["ru", "rus"]),
        (&["ar", "ara", "arabic"], &["ar", "ara"]),
        (&["tr", "tur", "turkish"], &["tr", "tur"]),
        (&["hi", "hin", "hindi"], &["hi", "hin"]),
        (&["ur", "urd", "urdu"], &["ur", "urd"]),
        (&["he", "heb", "hebrew"], &["he", "heb"]),
        (&["el", "ell", "gre", "greek"], &["el", "ell", "gre"]),
        (&["sv", "swe", "swedish", "svenska"], &["sv", "swe"]),
        (&["no", "nor", "nob", "nno", "norwegian", "norsk"], &["no", "nor", "nob", "nno"]),
        (&["da", "dan", "danish", "dansk"], &["da", "dan"]),
        (&["fi", "fin", "finnish", "suomi"], &["fi", "fin"]),
        (&["ro", "ron", "rum", "romanian"], &["ro", "ron", "rum"]),
        (&["bg", "bul", "bulgarian"], &["bg", "bul"]),
        (&["hr", "hrv", "croatian"], &["hr", "hrv"]),
        (&["cs", "ces", "cze", "czech"], &["cs", "ces", "cze"]),
        (&["sk", "slk", "slo", "slovak"], &["sk", "slk", "slo"]),
        (&["hu", "hun", "hungarian", "magyar"], &["hu", "hun"]),
        (&["sr", "srp", "serbian"], &["sr", "srp"]),
        (&["uk", "ukr", "ukrainian"], &["uk", "ukr"]),
        (&["ja", "jpn", "japanese"], &["ja", "jpn"]),
        (&["ko", "kor", "korean"], &["ko", "kor"]),
        (&["zh", "zho", "chi", "chinese", "mandarin", "cantonese"], &["zh", "zho", "chi"]),
        (&["th", "tha", "thai"], &["th", "tha"]),
        (&["vi", "vie", "vietnamese"], &["vi", "vie"]),
        (&["id", "ind", "indonesian"], &["id", "ind"]),
        (&["ms", "msa", "may", "malay"], &["ms", "msa", "may"]),
        (&["fa", "fas", "per", "persian", "farsi"], &["fa", "fas", "per"]),
        (&["sq", "sqi", "alb", "albanian"], &["sq", "sqi", "alb"]),
    ];
    let mut out: Vec<String> = Vec::new();
    let mut push = |code: &str| {
        if !out.iter().any(|existing| existing == code) {
            out.push(code.to_string());
        }
    };
    for part in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let tok = part.trim().to_lowercase();
        if tok.is_empty() {
            continue;
        }
        if let Some((_, codes)) = MAP.iter().find(|(keys, _)| keys.iter().any(|k| *k == tok)) {
            for &c in *codes {
                push(c);
            }
        } else {
            push(&tok);
        }
    }
    out.join(",")
}

/// Split space-separated mpv flags, honoring single and double quotes.
pub fn parse_extra_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in raw.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Render `extra_args` back into a single editable line.
pub fn format_extra_args(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.chars().any(char::is_whitespace) {
                format!("\"{}\"", a.replace('"', ""))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl Mpv {
    /// Create and start mpv; `on_event` runs on a background thread.
    pub fn new(custom_lib: Option<&str>, opts: Options, on_event: impl Fn(Event) + Send + 'static) -> Result<Self, String> {
        let (api, _) = open(custom_lib)?;
        let handle = unsafe { (api.mpv_create)() };
        if handle.is_null() {
            return Err("mpv_create failed".into());
        }
        let inner = Arc::new(Shared { api, handle });
        let mpv = Mpv { inner };
        let volume = opts.volume.to_string();
        let cs = opts.cache_secs.clamp(5, 60);
        let cache_secs = cs.to_string();
        let readahead_secs = cs.saturating_mul(2).max(20).to_string();
        let max_bytes = if cs >= 30 { "64MiB" } else { "32MiB" };
        let mut set: Vec<(&str, &str)> = vec![
            ("config", "no"),
            ("terminal", "no"),
            ("idle", "yes"),
            ("keep-open", "no"),
            ("hwdec", opts.hwdec),
            ("keepaspect", if opts.keepaspect { "yes" } else { "no" }),
            ("panscan", opts.panscan),
            ("cache", if opts.cache { "yes" } else { "no" }),
            ("cache-secs", &cache_secs),
            ("demuxer-readahead-secs", &readahead_secs),
            // Bound mpv's demuxer cache (defaults are 150 MiB forward + 50 MiB back).
            ("demuxer-max-bytes", max_bytes),
            ("demuxer-max-back-bytes", "16MiB"),
            ("network-timeout", "20"),
            // Many IPTV panels reject mpv's default user agent.
            ("user-agent", DEFAULT_UA),
            ("volume", &volume),
            ("sid", opts.sid),
            ("sub-scale", opts.sub_scale),
        ];
        // `deinterlace=auto` was added in mpv 0.39; older libmpv (e.g. Ubuntu 22.04's libmpv1)
        // only accepts `yes`/`no`, so fall back quietly when `auto` is rejected.
        let deint_rc = unsafe { (mpv.inner.api.mpv_set_option_string)(handle, c"deinterlace".as_ptr(), cstr(opts.deinterlace).as_ptr()) };
        if deint_rc < 0 && opts.deinterlace == "auto" {
            unsafe { (mpv.inner.api.mpv_set_option_string)(handle, c"deinterlace".as_ptr(), c"no".as_ptr()) };
        } else if deint_rc < 0 {
            eprintln!("mpv: option deinterlace={} rejected: {}", opts.deinterlace, mpv.error_string(deint_rc));
        }
        if !opts.alang.is_empty() {
            set.push(("alang", opts.alang));
        }
        if !opts.slang.is_empty() {
            set.push(("slang", opts.slang));
        }
        if opts.own_window {
            // mpv opens its own window, with its on-screen controller and keys.
            set.extend([("input-default-bindings", "yes"), ("input-vo-keyboard", "yes"), ("osc", "yes"), ("title", "${media-title} · Play It Up")]);
            if opts.fullscreen {
                set.push(("fullscreen", "yes"));
            }
        } else {
            // Embedded GL mode uses our own controls; skip mpv's built-in Lua scripts and OSD.
            set.extend([
                ("vo", "libmpv"),
                ("input-default-bindings", "no"),
                ("load-scripts", "no"),
                ("ytdl", "no"),
                ("osc", "no"),
                ("osd-level", "0"),
            ]);
            // Built-in Lua script toggles vary slightly by libmpv version; ignore unsupported ones quietly.
            for opt in [
                "load-stats-overlay",
                "load-console",
                "load-select",
                "load-positioning",
                "load-commands",
                "load-context-menu",
                "load-auto-profiles",
            ] {
                unsafe { (mpv.inner.api.mpv_set_option_string)(handle, cstr(opt).as_ptr(), c"no".as_ptr()) };
            }
        }
        let extra: Vec<(String, String)> = opts
            .extra_args
            .iter()
            .filter_map(|a| {
                let a = a.trim().trim_start_matches("--");
                let (k, v) = a.split_once('=').unwrap_or((a, "yes"));
                (!k.is_empty()).then(|| (k.to_string(), v.to_string()))
            })
            .collect();
        set.extend(extra.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        for (k, v) in set {
            let rc = unsafe { (mpv.inner.api.mpv_set_option_string)(handle, cstr(k).as_ptr(), cstr(v).as_ptr()) };
            if rc < 0 {
                eprintln!("mpv: option {k}={v} rejected: {}", mpv.error_string(rc));
            }
        }
        let rc = unsafe { (mpv.inner.api.mpv_initialize)(handle) };
        if rc < 0 {
            return Err(format!("mpv failed to start: {}", mpv.error_string(rc)));
        }
        if opts.own_window {
            // Closing mpv's window, or q, ends playback instead of shutting mpv down.
            let close = "CLOSE_WIN script-message playitup-closed\nq script-message playitup-closed\nQ script-message playitup-closed";
            mpv.command(&["define-section", "playitup", close, "force"]);
            mpv.command(&["enable-section", "playitup"]);
        }
        for (i, (name, fmt)) in [
            ("pause", FORMAT_FLAG),
            ("paused-for-cache", FORMAT_FLAG),
            ("time-pos", FORMAT_DOUBLE),
            ("duration", FORMAT_DOUBLE),
            ("volume", FORMAT_DOUBLE),
            ("mute", FORMAT_FLAG),
            ("track-list/count", FORMAT_DOUBLE),
        ]
        .iter()
        .enumerate()
        {
            unsafe { (mpv.inner.api.mpv_observe_property)(handle, i as u64, cstr(name).as_ptr(), *fmt) };
        }
        let weak = Arc::downgrade(&mpv.inner);
        std::thread::Builder::new()
            .name("mpv-events".into())
            .spawn(move || event_loop(weak, on_event))
            .map_err(|e| e.to_string())?;
        Ok(mpv)
    }

    fn error_string(&self, rc: c_int) -> String {
        unsafe { CStr::from_ptr((self.inner.api.mpv_error_string)(rc)) }.to_string_lossy().into_owned()
    }

    pub fn command(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let rc = unsafe { (self.inner.api.mpv_command)(self.inner.handle, ptrs.as_ptr()) };
        if rc < 0 {
            eprintln!("mpv: {} failed: {}", args.first().unwrap_or(&""), self.error_string(rc));
        }
    }

    pub fn set(&self, name: &str, value: &str) {
        let _ = self.set_checked(name, value);
    }

    pub fn set_checked(&self, name: &str, value: &str) -> bool {
        unsafe { (self.inner.api.mpv_set_property_string)(self.inner.handle, cstr(name).as_ptr(), cstr(value).as_ptr()) >= 0 }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let p = unsafe { (self.inner.api.mpv_get_property_string)(self.inner.handle, cstr(name).as_ptr()) };
        if p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { (self.inner.api.mpv_free)(p.cast()) };
        Some(s)
    }

    pub fn load(&self, url: &str) {
        self.command(&["loadfile", url, "replace"]);
        self.set("pause", "no");
    }

    /// Audio and subtitle tracks: (id, kind "audio"|"sub", label, selected).
    pub fn tracks(&self) -> Vec<(String, String, String, bool)> {
        let n: usize = self.get("track-list/count").and_then(|s| s.parse().ok()).unwrap_or(0);
        (0..n)
            .filter_map(|i| {
                let p = |k: &str| self.get(&format!("track-list/{i}/{k}"));
                let kind = p("type")?;
                if kind != "audio" && kind != "sub" {
                    return None;
                }
                let id = p("id")?;
                let label = track_label(
                    &id,
                    &kind,
                    &p("lang").unwrap_or_default(),
                    &p("title").unwrap_or_default(),
                    &p("codec").unwrap_or_default(),
                    p("demux-channel-count").and_then(|n| n.parse().ok()),
                );
                Some((id, kind, label, p("selected").as_deref() == Some("yes")))
            })
            .collect()
    }

    /// Create the OpenGL renderer. Call with the GL context current
    /// (Slint's rendering-setup notification).
    pub fn create_renderer(
        &self,
        get_proc_address: &dyn Fn(&CStr) -> *const c_void,
        on_frame: impl Fn() + Send + Sync + 'static,
    ) -> Result<Renderer, String> {
        unsafe extern "C" fn gpa(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
            let f = unsafe { &*(ctx as *const &dyn Fn(&CStr) -> *const c_void) };
            f(unsafe { CStr::from_ptr(name) }) as *mut c_void
        }
        unsafe extern "C" fn update(ctx: *mut c_void) {
            let f = unsafe { &*(ctx as *const Box<dyn Fn() + Send + Sync>) };
            f();
        }
        let gl = unsafe { glow::Context::from_loader_function_cstr(|n| get_proc_address(n)) };
        // Under software GL (llvmpipe and friends) mpv's multi-pass renderer comes out black on
        // some launches; its single-pass mode is reliable there and far cheaper on the CPU.
        let gl_renderer = unsafe { glow::HasContext::get_parameter_string(&gl, glow::RENDERER) };
        if is_software_gl(&gl_renderer) {
            self.set("gpu-dumb-mode", "yes");
        }
        let mut gpa_ref: &dyn Fn(&CStr) -> *const c_void = get_proc_address;
        let mut init = GlInitParams { get_proc_address: gpa, ctx: (&mut gpa_ref as *mut &dyn Fn(&CStr) -> *const c_void).cast() };
        let api_type = c"opengl";
        let mut params = [
            RenderParam { kind: RENDER_API_TYPE, data: api_type.as_ptr() as *mut c_void },
            RenderParam { kind: RENDER_OPENGL_INIT, data: (&mut init as *mut GlInitParams).cast() },
            RenderParam { kind: 0, data: std::ptr::null_mut() },
        ];
        let mut ctx: *mut RenderCtx = std::ptr::null_mut();
        let rc = unsafe { (self.inner.api.mpv_render_context_create)(&mut ctx, self.inner.handle, params.as_mut_ptr()) };
        if rc < 0 {
            return Err(format!("mpv video output failed: {}", self.error_string(rc)));
        }
        let cb: Box<Box<dyn Fn() + Send + Sync>> = Box::new(Box::new(on_frame));
        let cb_ptr = Box::into_raw(cb);
        unsafe { (self.inner.api.mpv_render_context_set_update_callback)(ctx, Some(update), cb_ptr.cast()) };
        Ok(Renderer { mpv: self.clone(), ctx, cb: cb_ptr, gl, fbo: None, tex: None, size: (0, 0) })
    }
}

/// GL_RENDERER names of CPU rasterizers (Mesa, Google, Windows' fallback).
fn is_software_gl(renderer: &str) -> bool {
    ["llvmpipe", "softpipe", "SwiftShader", "GDI Generic"].iter().any(|s| renderer.contains(s))
}

fn event_loop(weak: std::sync::Weak<Shared>, on_event: impl Fn(Event)) {
    let mut last_sec: i64 = i64::MIN;
    loop {
        let Some(inner) = weak.upgrade() else { return };
        let ev = unsafe { &*(inner.api.mpv_wait_event)(inner.handle, 0.5) };
        match ev.event_id {
            EVENT_SHUTDOWN => return,
            EVENT_START_FILE => {
                last_sec = i64::MIN;
                on_event(Event::Loading);
            }
            EVENT_FILE_LOADED => {
                last_sec = i64::MIN;
                on_event(Event::Loaded);
            }
            EVENT_CLIENT_MESSAGE => {
                let m = unsafe { &*(ev.data as *const RawClientMessage) };
                if m.num_args > 0 && unsafe { CStr::from_ptr(*m.args) }.to_bytes() == b"playitup-closed" {
                    on_event(Event::Closed);
                }
            }
            EVENT_END_FILE => {
                last_sec = i64::MIN;
                let end = unsafe { &*(ev.data as *const RawEndFile) };
                if end.reason != END_REASON_EOF && end.reason != END_REASON_ERROR {
                    continue;
                }
                let error = (end.reason == END_REASON_ERROR).then(|| {
                    unsafe { CStr::from_ptr((inner.api.mpv_error_string)(end.error)) }.to_string_lossy().into_owned()
                });
                on_event(Event::Ended { error });
            }
            EVENT_PROPERTY_CHANGE => {
                let p = unsafe { &*(ev.data as *const RawEventProperty) };
                if p.data.is_null() {
                    continue;
                }
                let name = unsafe { CStr::from_ptr(p.name) }.to_bytes();
                let flag = || unsafe { *(p.data as *const c_int) != 0 };
                let num = || unsafe { *(p.data as *const f64) };
                let e = match (name, p.format) {
                    (b"pause", FORMAT_FLAG) => Event::Pause(flag()),
                    (b"paused-for-cache", FORMAT_FLAG) => Event::Buffering(flag()),
                    (b"time-pos", FORMAT_DOUBLE) => {
                        // Throttle to whole-second transitions here so we don't wake the UI thread 30–60×/s.
                        let t = num();
                        let sec = t.floor() as i64;
                        if sec == last_sec {
                            continue;
                        }
                        last_sec = sec;
                        Event::Position(t)
                    }
                    (b"duration", FORMAT_DOUBLE) => Event::Duration(num()),
                    (b"volume", FORMAT_DOUBLE) => Event::Volume(num()),
                    (b"mute", FORMAT_FLAG) => Event::Mute(flag()),
                    (b"track-list/count", _) => Event::TracksChanged,
                    _ => continue,
                };
                on_event(e);
            }
            _ => {}
        }
    }
}

/// "ENG · AAC 5.1"; IPTV tracks often have no language or title, so the format tells them apart.
fn track_label(id: &str, kind: &str, lang: &str, title: &str, codec: &str, channels: Option<u32>) -> String {
    let name = match (lang.is_empty(), title.is_empty()) {
        (false, false) => format!("{} · {title}", lang.to_uppercase()),
        (false, true) => lang.to_uppercase(),
        (true, false) => title.to_string(),
        (true, true) => format!("{} {id}", if kind == "audio" { "Track" } else { "Subtitles" }),
    };
    if kind != "audio" {
        return name;
    }
    let layout = channels.map(|n| match n {
        1 => "Mono".to_string(),
        2 => "Stereo".to_string(),
        6 => "5.1".to_string(),
        8 => "7.1".to_string(),
        n => format!("{n} ch"),
    });
    let detail: Vec<String> = [Some(codec.to_uppercase()).filter(|c| !c.is_empty()), layout].into_iter().flatten().collect();
    if detail.is_empty() { name } else { format!("{name} · {}", detail.join(" ")) }
}

/// Draws mpv frames into a GL texture. Lives on the UI (GL) thread.
pub struct Renderer {
    mpv: Mpv,
    ctx: *mut RenderCtx,
    cb: *mut Box<dyn Fn() + Send + Sync>,
    gl: glow::Context,
    fbo: Option<glow::Framebuffer>,
    tex: Option<glow::Texture>,
    size: (i32, i32),
}

impl Renderer {
    /// Whether this renderer draws `mpv` (not an mpv instance since replaced).
    pub fn is_for(&self, mpv: &Mpv) -> bool {
        Arc::ptr_eq(&self.mpv.inner, &mpv.inner)
    }

    /// Render the latest frame at `w`×`h` if needed; returns `(texture, size, rendered_frame)`.
    pub fn render(&mut self, w: u32, h: u32) -> Option<(std::num::NonZeroU32, (u32, u32), bool)> {
        use glow::HasContext;
        let (w, h) = (w.max(2) as i32, h.max(2) as i32);
        let gl = &self.gl;
        let resized = self.size != (w, h);
        let rendered;
        unsafe {
            let prev_fbo = gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
            let prev_tex = gl.get_parameter_i32(glow::TEXTURE_BINDING_2D);
            if resized {
                if let Some(t) = self.tex.take() {
                    gl.delete_texture(t);
                }
                if let Some(f) = self.fbo.take() {
                    gl.delete_framebuffer(f);
                }
                let tex = gl.create_texture().ok()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                let fbo = gl.create_framebuffer().ok()?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
                self.tex = Some(tex);
                self.fbo = Some(fbo);
                self.size = (w, h);
            }
            let flags = (self.mpv.inner.api.mpv_render_context_update)(self.ctx);
            rendered = resized || flags & RENDER_UPDATE_FRAME != 0;
            if rendered {
                let mut fbo = GlFbo { fbo: self.fbo?.0.get() as c_int, w, h, internal_format: 0 };
                let mut flip: c_int = 0;
                let mut params = [
                    RenderParam { kind: RENDER_OPENGL_FBO, data: (&mut fbo as *mut GlFbo).cast() },
                    RenderParam { kind: RENDER_FLIP_Y, data: (&mut flip as *mut c_int).cast() },
                    RenderParam { kind: 0, data: std::ptr::null_mut() },
                ];
                (self.mpv.inner.api.mpv_render_context_render)(self.ctx, params.as_mut_ptr());
            }
            // Hand GL state back to Slint's renderer as we found it.
            gl.bind_framebuffer(glow::FRAMEBUFFER, std::num::NonZeroU32::new(prev_fbo as u32).map(glow::NativeFramebuffer));
            gl.bind_texture(glow::TEXTURE_2D, std::num::NonZeroU32::new(prev_tex as u32).map(glow::NativeTexture));
        }
        Some((self.tex?.0, (w as u32, h as u32), rendered))
    }

    pub fn has_buffers(&self) -> bool {
        self.tex.is_some() || self.fbo.is_some()
    }

    /// Delete the offscreen video texture and FBO when idle (GL context must be current).
    pub fn release_buffers(&mut self) {
        use glow::HasContext;
        if !self.has_buffers() {
            return;
        }
        unsafe {
            if let Some(t) = self.tex.take() {
                self.gl.delete_texture(t);
            }
            if let Some(f) = self.fbo.take() {
                self.gl.delete_framebuffer(f);
            }
        }
        self.size = (0, 0);
    }

    /// Tell mpv that the rendered frame was presented, keeping frame timing accurate.
    pub fn report_swap(&self) {
        unsafe { (self.mpv.inner.api.mpv_render_context_report_swap)(self.ctx) };
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        use glow::HasContext;
        unsafe {
            (self.mpv.inner.api.mpv_render_context_free)(self.ctx);
            drop(Box::from_raw(self.cb));
            if let Some(t) = self.tex.take() {
                self.gl.delete_texture(t);
            }
            if let Some(f) = self.fbo.take() {
                self.gl.delete_framebuffer(f);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels_tracks() {
        assert_eq!(super::track_label("1", "audio", "", "", "aac", Some(6)), "Track 1 · AAC 5.1");
        assert_eq!(super::track_label("2", "audio", "eng", "", "", None), "ENG");
        assert_eq!(super::track_label("3", "sub", "", "", "subrip", None), "Subtitles 3");
    }

    #[test]
    fn spots_software_gl() {
        assert!(super::is_software_gl("llvmpipe (LLVM 21.1.8, 256 bits)"));
        assert!(!super::is_software_gl("AMD Radeon Graphics (radeonsi, gfx1103_r1, LLVM 21.1.8, DRM 3.64)"));
    }

    #[test]
    fn expands_languages_and_parses_extra_args() {
        assert_eq!(super::expand_lang_list(""), "");
        assert_eq!(super::expand_lang_list("en, fr"), "en,eng,fr,fre,fra");
        assert_eq!(super::expand_lang_list("English; eng, pt-BR"), "en,eng,pt-br");
        assert_eq!(super::expand_lang_list("de, ja"), "de,deu,ger,ja,jpn");

        let parsed = super::parse_extra_args(r#"--audio-channels=stereo --osd-font="DejaVu Sans" --profile=fast"#);
        assert_eq!(parsed, ["--audio-channels=stereo", "--osd-font=DejaVu Sans", "--profile=fast"]);
        assert_eq!(super::format_extra_args(&parsed), r#"--audio-channels=stereo "--osd-font=DejaVu Sans" --profile=fast"#);
        assert_eq!(super::parse_extra_args(&super::format_extra_args(&parsed)), parsed);
    }

    #[test]
    fn mpv_accepts_preference_options() {
        let Ok(_) = super::probe(None) else { return };
        let mpv = super::Mpv::new(
            None,
            super::Options {
                own_window: false,
                fullscreen: false,
                hwdec: "auto-copy-safe",
                deinterlace: "auto",
                keepaspect: true,
                panscan: "1.0",
                cache: true,
                cache_secs: 20,
                volume: 75,
                sid: "no",
                sub_scale: "1.3",
                alang: "en,eng",
                slang: "fr,fre,fra",
                extra_args: &[],
            },
            |_| {},
        )
        .expect("mpv should start with preference options");
        assert_eq!(mpv.get("sid").as_deref(), Some("no"));
        assert_eq!(mpv.get("deinterlace").as_deref(), Some("auto"));
        assert_eq!(mpv.get("keepaspect").as_deref(), Some("yes"));
        assert_eq!(mpv.get("alang").as_deref(), Some("en,eng"));
        assert_eq!(mpv.get("slang").as_deref(), Some("fr,fre,fra"));
        assert!(mpv.get("sub-scale").as_deref().is_some_and(|v| v.starts_with("1.3")));
        assert!(mpv.get("panscan").as_deref().is_some_and(|v| v.starts_with("1")));
        // Runtime updates should also take effect cleanly.
        mpv.set("sid", "auto");
        assert_eq!(mpv.get("sid").as_deref(), Some("auto"));
        mpv.set("keepaspect", "no");
        assert_eq!(mpv.get("keepaspect").as_deref(), Some("no"));
    }
}
