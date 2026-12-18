//! Playback: one mpv instance drawing into a GL texture that Slint shows in
//! the player page and the mini player, so the UI can sit on top of video.

pub mod mpv;

use crate::core::model::{Deinterlace, Hwdec, Settings, SubtitleMode, SubtitleSize, VideoFit};
use crate::{AppWindow, Item, Player as PlayerUi, Track};
use slint::{ComponentHandle, GraphicsAPI, RenderingState};
use std::cell::RefCell;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use mpv::Event;

fn hwdec(h: Hwdec) -> &'static str {
    match h {
        Hwdec::Auto => "auto-copy-safe",
        Hwdec::Yes => "auto-safe",
        Hwdec::No => "no",
    }
}

fn deinterlace(d: Deinterlace) -> &'static str {
    match d {
        Deinterlace::Auto => "auto",
        Deinterlace::Yes => "yes",
        Deinterlace::No => "no",
    }
}

fn video_fit(v: VideoFit) -> (bool, &'static str) {
    match v {
        VideoFit::Fit => (true, "0.0"),
        VideoFit::Fill => (true, "1.0"),
        VideoFit::Stretch => (false, "0.0"),
    }
}

fn sid(m: SubtitleMode) -> &'static str {
    match m {
        SubtitleMode::Off => "no",
        SubtitleMode::Auto => "auto",
    }
}

fn sub_scale(s: SubtitleSize) -> &'static str {
    match s {
        SubtitleSize::Small => "0.75",
        SubtitleSize::Normal => "1.0",
        SubtitleSize::Large => "1.3",
        SubtitleSize::ExtraLarge => "1.65",
    }
}

#[derive(Default)]
struct Inner {
    mpv: Option<mpv::Mpv>,
    /// Why there is no video output, if it failed.
    error: Option<String>,
    renderer: Option<mpv::Renderer>,
    texture: Option<(NonZeroU32, (u32, u32))>,
    /// A URL asked for before the renderer existed (mpv needs it first).
    pending: Option<String>,
    /// The file asked for last has loaded; until then, events and frames are the old one's.
    loaded: bool,
    /// It has played its first moment (a position after loading).
    started: bool,
    second: i64,
    /// mpv plays in its own window; no renderer.
    own_window: bool,
    /// Coalesces mpv frame-ready callbacks so we post at most one redraw request per frame.
    redraw_pending: Arc<AtomicBool>,
    /// True when `mpv_render_context_render` drew a frame in `BeforeRendering`, so `AfterRendering` reports swap.
    frame_rendered: bool,
    /// Monotonic generation so slow track reads from an earlier stream never overwrite newer ones.
    track_gen: Arc<AtomicU64>,
}

#[derive(Clone)]
pub struct Player {
    win: slint::Weak<AppWindow>,
    inner: Rc<RefCell<Inner>>,
}

impl Player {
    /// Hook into the window's rendering; call before the window is shown.
    pub fn new(win: &AppWindow) -> Player {
        let p = Player { win: win.as_weak(), inner: Rc::default() };
        let (weak, inner) = (p.win.clone(), p.inner.clone());
        let res = win.window().set_rendering_notifier(move |state, api| match state {
            RenderingState::BeforeRendering => render(&weak, &inner, api),
            RenderingState::AfterRendering => {
                let mut i = inner.borrow_mut();
                if std::mem::take(&mut i.frame_rendered)
                    && let Some(r) = &i.renderer
                {
                    r.report_swap();
                }
            }
            RenderingState::RenderingTeardown => {
                let mut i = inner.borrow_mut();
                i.renderer = None;
                i.texture = None;
                i.frame_rendered = false;
            }
            _ => {}
        });
        if let Err(e) = res {
            p.inner.borrow_mut().error = Some(format!("This system can't show video: {e:?}"));
        }
        p
    }

    /// Start mpv with the saved settings, replacing a running one; `on_event` runs on mpv's thread.
    pub fn start(&self, s: &Settings, on_event: impl Fn(Event) + Send + 'static) {
        let (keepaspect, panscan) = video_fit(s.video_fit);
        let alang = mpv::expand_lang_list(&s.audio_lang);
        let slang = mpv::expand_lang_list(&s.sub_lang);
        let opts = mpv::Options {
            own_window: s.own_window,
            fullscreen: s.start_fullscreen,
            hwdec: hwdec(s.hardware_decoding),
            deinterlace: deinterlace(s.deinterlace),
            keepaspect,
            panscan,
            cache: s.cache,
            cache_secs: s.cache_secs,
            volume: s.default_volume,
            sid: sid(s.subtitles),
            sub_scale: sub_scale(s.subtitle_size),
            alang: &alang,
            slang: &slang,
            extra_args: &s.extra_args,
        };
        let mut i = self.inner.borrow_mut();
        // The old renderer goes in the next render pass, where its GL context is current.
        i.mpv = None;
        i.error = None;
        i.own_window = s.own_window;
        match mpv::Mpv::new(s.libmpv_path.as_deref(), opts, on_event) {
            Ok(m) => i.mpv = Some(m),
            Err(e) => i.error = Some(e),
        }
        drop(i);
        if let Some(w) = self.win.upgrade() {
            w.global::<PlayerUi>().set_volume(s.default_volume as f32);
            w.global::<PlayerUi>().set_own_window(s.own_window);
            w.window().request_redraw();
        }
    }

    /// Settings that mpv can change while running.
    pub fn apply(&self, s: &Settings) {
        if let Some(m) = &self.inner.borrow().mpv {
            let (keepaspect, panscan) = video_fit(s.video_fit);
            let cs = s.cache_secs.clamp(5, 60);
            m.set("hwdec", hwdec(s.hardware_decoding));
            let d = deinterlace(s.deinterlace);
            if !m.set_checked("deinterlace", d) && d == "auto" {
                m.set("deinterlace", "no");
            }
            m.set("keepaspect", if keepaspect { "yes" } else { "no" });
            m.set("panscan", panscan);
            m.set("cache", if s.cache { "yes" } else { "no" });
            m.set("cache-secs", &cs.to_string());
            m.set("demuxer-readahead-secs", &cs.saturating_mul(2).max(20).to_string());
            m.set("demuxer-max-bytes", if cs >= 30 { "64MiB" } else { "32MiB" });
            m.set("sub-scale", sub_scale(s.subtitle_size));
            m.set("alang", &mpv::expand_lang_list(&s.audio_lang));
            m.set("slang", &mpv::expand_lang_list(&s.sub_lang));
            if s.own_window {
                m.set("fullscreen", if s.start_fullscreen { "yes" } else { "no" });
            }
        }
    }

    /// Apply a change to the default subtitle setting immediately to the running player.
    pub fn apply_subtitles(&self, mode: SubtitleMode) {
        if let Some(m) = self.mpv() {
            m.set("sid", sid(mode));
        }
        self.refresh_tracks();
    }

    /// Apply a change to the default volume setting.
    pub fn apply_default_volume(&self, v: u8) {
        let v = v.min(100);
        if let Some(m) = self.mpv() {
            m.set("volume", &v.to_string());
        }
        if let Some(w) = self.ui() {
            w.global::<PlayerUi>().set_volume(v as f32);
        }
    }

    fn ui(&self) -> Option<AppWindow> {
        self.win.upgrade()
    }

    fn mpv(&self) -> Option<mpv::Mpv> {
        self.inner.borrow().mpv.clone()
    }

    /// Play `url`, from `start` seconds if given.
    pub fn play(
        &self,
        item: Item,
        url: &str,
        live: bool,
        start: Option<f64>,
        default_subs: SubtitleMode,
        user_agent: Option<&str>,
    ) {
        let Some(w) = self.ui() else { return };
        let p = w.global::<PlayerUi>();
        // No last frame of the previous stream while this one loads.
        p.set_video(Default::default());
        p.set_item(item);
        p.set_live(live);
        p.set_active(true);
        p.set_mini(false);
        p.set_paused(false);
        p.set_position(0.0);
        p.set_duration(0.0);
        p.set_pos_text("0:00".into());
        p.set_dur_text("".into());
        p.set_audio(Default::default());
        p.set_subs(Default::default());
        p.set_audio_delay(0.0);
        p.set_sub_delay(0.0);
        if live {
            p.set_speed(1.0);
        }
        let mut i = self.inner.borrow_mut();
        i.track_gen.fetch_add(1, Ordering::AcqRel);
        let Some(mpv) = i.mpv.clone() else {
            let why = i.error.clone().unwrap_or_else(|| "The player is still starting.".into());
            p.set_error(why.into());
            p.set_buffering(false);
            return;
        };
        p.set_error("".into());
        p.set_buffering(true);
        i.loaded = false;
        i.started = false;
        i.texture = None;
        i.second = -1;
        // Names mpv's window and on-screen title; IPTV URLs end in bare stream ids.
        mpv.set("force-media-title", &p.get_item().title);
        // `start`, `aid`, `sid`, `user-agent`, and delays carry over across loads, so reset them each time.
        mpv.set("start", &start.map_or("none".to_string(), |t| format!("{t:.0}")));
        mpv.set("aid", "auto");
        mpv.set("sid", sid(default_subs));
        mpv.set("user-agent", user_agent.filter(|u| !u.trim().is_empty()).unwrap_or(mpv::DEFAULT_UA));
        mpv.set("audio-delay", "0");
        mpv.set("sub-delay", "0");
        if live {
            mpv.set("speed", "1.0");
        }
        if i.renderer.is_some() || i.own_window {
            mpv.load(url);
        } else if let Some(e) = i.error.clone() {
            p.set_error(e.into());
            p.set_buffering(false);
        } else {
            i.pending = Some(url.to_string());
        }
        drop(i);
        w.window().request_redraw();
    }

    pub fn stop(&self) {
        if let Some(m) = self.mpv() {
            m.command(&["stop"]);
        }
        {
            let mut i = self.inner.borrow_mut();
            i.track_gen.fetch_add(1, Ordering::AcqRel);
            i.pending = None;
            i.loaded = false;
            i.started = false;
            i.texture = None;
            i.second = -1;
        }
        if let Some(w) = self.ui() {
            let p = w.global::<PlayerUi>();
            p.set_video(Default::default());
            p.set_active(false);
            self.set_fullscreen(false);
            // Trigger one render pass so `BeforeRendering` deletes the idle GL texture & FBO.
            w.window().request_redraw();
        }
    }

    /// The current file is playing (not loading, not a previous file's leftovers).
    pub fn started(&self) -> bool {
        self.inner.borrow().started
    }

    pub fn toggle(&self) {
        if let Some(m) = self.mpv() {
            m.command(&["cycle", "pause"]);
        }
    }

    pub fn seek(&self, secs: f32) {
        if let Some(m) = self.mpv() {
            m.command(&["seek", &secs.to_string(), "absolute"]);
        }
    }

    pub fn seek_by(&self, secs: f32) {
        if let Some(m) = self.mpv() {
            m.command(&["seek", &secs.to_string(), "relative"]);
        }
    }

    pub fn set_volume(&self, v: f32) {
        if let Some(m) = self.mpv() {
            m.set("volume", &v.round().clamp(0.0, 100.0).to_string());
            if v > 0.0 {
                m.set("mute", "no");
            }
        }
    }

    pub fn set_speed(&self, speed: f32) {
        let s = speed.clamp(0.5, 2.0);
        if let Some(m) = self.mpv() {
            m.set("speed", &format!("{s:.2}"));
        }
        if let Some(w) = self.ui() {
            w.global::<PlayerUi>().set_speed(s);
        }
    }

    pub fn set_audio_delay(&self, secs: f32) {
        let d = (secs * 10.0).round() / 10.0;
        let d = d.clamp(-5.0, 5.0);
        if let Some(m) = self.mpv() {
            m.set("audio-delay", &format!("{d:.1}"));
        }
        if let Some(w) = self.ui() {
            w.global::<PlayerUi>().set_audio_delay(d);
        }
    }

    pub fn set_sub_delay(&self, secs: f32) {
        let d = (secs * 10.0).round() / 10.0;
        let d = d.clamp(-5.0, 5.0);
        if let Some(m) = self.mpv() {
            m.set("sub-delay", &format!("{d:.1}"));
        }
        if let Some(w) = self.ui() {
            w.global::<PlayerUi>().set_sub_delay(d);
        }
    }

    pub fn toggle_mute(&self) {
        if let Some(m) = self.mpv() {
            m.command(&["cycle", "mute"]);
        }
    }

    pub fn pick(&self, prop: &str, id: &str) {
        if let Some(m) = self.mpv() {
            m.set(prop, id);
        }
        self.refresh_tracks();
    }

    /// Toggle closed captions / subtitles on or off for the current stream.
    pub fn toggle_subs(&self) {
        let (Some(m), Some(w)) = (self.mpv(), self.ui()) else { return };
        let gen_ref = self.inner.borrow().track_gen.clone();
        let epoch = gen_ref.fetch_add(1, Ordering::AcqRel) + 1;
        let weak = w.as_weak();
        std::thread::spawn(move || {
            let cur = m.get("sid").unwrap_or_else(|| "no".into());
            if cur == "no" || cur.is_empty() {
                m.set("sid", "auto");
                if m.get("sid").as_deref().is_none_or(|v| v == "no" || v.is_empty())
                    && let Some(first) = m.tracks().into_iter().find(|t| t.1 == "sub").map(|t| t.0)
                {
                    m.set("sid", &first);
                }
            } else {
                m.set("sid", "no");
            }
            refresh_tracks_on(m, weak, gen_ref, epoch);
        });
    }

    pub fn set_fullscreen(&self, on: bool) {
        if let Some(w) = self.ui() {
            w.window().set_fullscreen(on);
            w.global::<PlayerUi>().set_fullscreen(on);
        }
    }

    /// Track lists come from many property reads, so build them off the UI thread.
    fn refresh_tracks(&self) {
        let (Some(m), Some(w)) = (self.mpv(), self.ui()) else { return };
        let gen_ref = self.inner.borrow().track_gen.clone();
        let epoch = gen_ref.fetch_add(1, Ordering::AcqRel) + 1;
        let weak = w.as_weak();
        std::thread::spawn(move || refresh_tracks_on(m, weak, gen_ref, epoch));
    }

    /// Apply an mpv event to the UI. Returns true when playback ended on its own.
    pub fn handle(&self, e: Event) -> bool {
        let Some(w) = self.ui() else { return false };
        let p = w.global::<PlayerUi>();
        match e {
            Event::Loading => p.set_buffering(true),
            Event::Loaded => {
                self.inner.borrow_mut().loaded = true;
                self.refresh_tracks();
            }
            Event::TracksChanged => self.refresh_tracks(),
            Event::Pause(v) => p.set_paused(v),
            Event::Buffering(v) => p.set_buffering(v),
            Event::Position(t) => {
                let mut i = self.inner.borrow_mut();
                // Positions still in flight from the stream we switched away from.
                if !i.loaded {
                    return false;
                }
                if !i.started {
                    i.started = true;
                    p.set_buffering(false);
                    w.window().request_redraw();
                }
                // The UI only shows whole seconds; skip the other ~29 updates a second.
                if t.floor() as i64 != i.second {
                    i.second = t.floor() as i64;
                    p.set_position(t as f32);
                    p.set_pos_text(crate::app::clock(t).into());
                }
            }
            Event::Duration(d) => {
                if !self.inner.borrow().loaded {
                    return false;
                }
                p.set_duration(d as f32);
                p.set_dur_text(crate::app::clock(d).into());
            }
            Event::Volume(v) => p.set_volume(v as f32),
            Event::Mute(v) => p.set_muted(v),
            Event::Closed => return p.get_active(),
            Event::Ended { error } => {
                if !p.get_active() {
                    return false;
                }
                match error {
                    Some(e) => {
                        p.set_buffering(false);
                        p.set_error(format!("mpv reported: {e}.").into());
                    }
                    None if p.get_live() => {
                        p.set_buffering(false);
                        p.set_error("The stream ended. Try again, or pick another channel.".into());
                    }
                    None => return true,
                }
            }
        }
        false
    }
}

fn refresh_tracks_on(m: mpv::Mpv, weak: slint::Weak<AppWindow>, gen_ref: Arc<AtomicU64>, epoch: u64) {
    let tracks = m.tracks();
    if gen_ref.load(Ordering::Acquire) != epoch {
        return;
    }
    let _ = weak.upgrade_in_event_loop(move |w| {
        if gen_ref.load(Ordering::Acquire) != epoch {
            return;
        }
        let pick = |kind: &str| -> Vec<Track> {
            tracks
                .iter()
                .filter(|t| t.1 == kind)
                .map(|(id, _, label, on)| Track { id: id.as_str().into(), label: label.as_str().into(), on: *on })
                .collect()
        };
        let mut subs = pick("sub");
        let any_on = subs.iter().any(|t| t.on);
        subs.insert(0, Track { id: "no".into(), label: "Off".into(), on: !any_on });
        let p = w.global::<PlayerUi>();
        p.set_audio(crate::app::model(pick("audio")));
        p.set_subs(crate::app::model(subs));
    });
}

fn render(weak: &slint::Weak<AppWindow>, inner: &Rc<RefCell<Inner>>, api: &GraphicsAPI) {
    let Some(w) = weak.upgrade() else { return };
    let mut i = inner.borrow_mut();
    let i = &mut *i;
    i.redraw_pending.store(false, Ordering::Release);
    // Drop a renderer for a replaced mpv, or when mpv has its own window; the GL context is current here.
    if i.renderer.as_ref().is_some_and(|r| i.own_window || !i.mpv.as_ref().is_some_and(|m| r.is_for(m))) {
        i.renderer = None;
        i.texture = None;
        i.frame_rendered = false;
        w.global::<PlayerUi>().set_video(Default::default());
    }
    if i.own_window {
        return;
    }
    if i.renderer.is_none() && i.error.is_none() {
        let (Some(mpv), GraphicsAPI::NativeOpenGL { get_proc_address }) = (i.mpv.clone(), api) else { return };
        let redraw = weak.clone();
        let pending = i.redraw_pending.clone();
        match mpv.create_renderer(get_proc_address, move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = redraw.upgrade_in_event_loop(|w| w.window().request_redraw());
            }
        }) {
            Ok(r) => {
                i.renderer = Some(r);
                if let Some(url) = i.pending.take() {
                    mpv.load(&url);
                }
            }
            Err(e) => {
                i.error = Some(e.clone());
                if i.pending.take().is_some() {
                    w.global::<PlayerUi>().set_error(e.into());
                }
                return;
            }
        }
    }
    let p = w.global::<PlayerUi>();
    if !p.get_active() {
        if let Some(r) = i.renderer.as_mut()
            && r.has_buffers()
        {
            p.set_video(Default::default());
            i.texture = None;
            r.release_buffers();
        }
        return;
    }
    // Render at the size the video is shown, so the mini player doesn't upload a full-window frame.
    let size = w.window().size();
    let (vw, vh) = if p.get_mini() {
        let s = w.window().scale_factor();
        ((380.0 * s) as u32, (380.0 * 9.0 / 16.0 * s) as u32)
    } else {
        (size.width, size.height)
    };
    let Some(r) = i.renderer.as_mut() else { return };
    // Keep taking frames (mpv waits on us), but show them only once the new file plays.
    if let Some((tex, sz, rendered)) = r.render(vw, vh) {
        i.frame_rendered = rendered;
        if i.started && i.texture != Some((tex, sz)) {
            i.texture = Some((tex, sz));
            // SAFETY: the texture lives until the renderer resizes, releases or drops it, and we replace
            // the image whenever that happens (the id/size check above).
            let img = unsafe { slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(tex, sz.into()).build() };
            p.set_video(img);
        }
    }
}
