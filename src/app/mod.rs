//! The controller: UI-thread state, blocking work on threads, and rebuilding
//! the Slint view models whenever state changes.

mod images;
mod lazy;
mod views;
#[cfg(windows)]
mod win32;

pub use views::{clock, model};

use crate::core::catalog::Catalogs;
use crate::core::filters::{self, FilterOption, COUNTRY_OPTIONS, LANGUAGE_OPTIONS};
use crate::core::model::*;
use crate::core::store::Store;
use crate::core::updater::{self, UpdateCheck};
use crate::core::xtream;
use crate::player::{self, Player};
use crate::{App, AppWindow, Cat, Hero, Item, Listing, Movie, Opt, Page, Prefs, Rail, Series, SourceRow, UpdateView, Win};
use lazy::Lazy;
use slint::{ComponentHandle, SharedString};
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use views::{Rows, now_ms};

const KINDS: [StreamKind; 3] = [StreamKind::Live, StreamKind::Movie, StreamKind::Series];
const VERSION: &str = env!("CARGO_PKG_VERSION");

thread_local! {
    static CTL: OnceCell<Rc<Ctl>> = const { OnceCell::new() };
}

/// Run `f` with the controller on the UI thread; callable from any thread.
fn ui(f: impl FnOnce(&Ctl) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with(f));
}

fn with(f: impl FnOnce(&Ctl)) {
    if let Some(c) = CTL.with(|c| c.get().cloned()) {
        f(&c)
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
    // mpv draws into an OpenGL texture, so insist on Slint's OpenGL renderer.
    slint::BackendSelector::new().renderer_name("femtovg".into()).select()?;
    let win = AppWindow::new()?;
    let weak = win.as_weak();
    let w = weak.clone();
    win.global::<Win>().on_close(move || {
        if let Some(w) = w.upgrade() {
            let _ = w.hide();
        }
    });
    #[cfg(windows)]
    hook_window(win.as_weak(), 40);
    std::thread::spawn(move || {
        // Opening the store can wait on the OS keyring (an unlock prompt), so not on the UI thread.
        let store = Store::open();
        let catalogs = Catalogs::new(store.clone());
        let _ = weak.upgrade_in_event_loop(move |w| Ctl::attach(&w, store, catalogs));
    });
    win.run()?;
    // A downloaded update the user didn't install goes in on quit, without restarting the app.
    with(|c| {
        c.save_progress_sync();
        c.persist_volume_if_remembered();
        if let Some(path) = c.st.borrow_mut().update.path.take() {
            let _ = updater::install(&path, false);
        }
    });
    Ok(())
}

/// Hooks the native window once Slint has created it (after the event loop starts).
#[cfg(windows)]
fn hook_window(w: slint::Weak<AppWindow>, tries: u32) {
    slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
        if let Some(win) = w.upgrade()
            && !win32::hook(win.window())
            && tries > 0
        {
            hook_window(w, tries - 1);
        }
    });
}

type Epg = Rc<Lazy<Rc<Vec<EpgEntry>>, Channel, Vec<EpgEntry>>>;

struct SeriesState {
    show: Channel,
    info: Option<SeriesInfo>,
    seasons: Vec<(i64, String)>,
    season: usize,
    loading: bool,
    error: String,
}

struct MovieState {
    movie: Channel,
    info: Option<MovieInfo>,
    loading: bool,
}

#[derive(Default)]
struct UpdateState {
    state: i32,
    message: String,
    version: String,
    notes: String,
    url: String,
    name: String,
    expected_hash: Option<updater::ExpectedHash>,
    path: Option<PathBuf>,
    progress: f32,
}

/// Zero-copy filtered view over `raw[k]`: when `indices` is None, every entry
/// in `raw[k]` is shown directly without allocating an index vector.
#[derive(Default)]
struct Shown {
    indices: Option<Arc<Vec<u32>>>,
    categories: Option<Vec<Category>>,
}

enum ShownIndices<'a> {
    Range(std::ops::Range<u32>),
    Slice(std::slice::Iter<'a, u32>),
}

impl Iterator for ShownIndices<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            Self::Range(r) => r.next(),
            Self::Slice(s) => s.next().copied(),
        }
    }
}

#[derive(Default)]
struct State {
    sources: Vec<Source>,
    active: Option<Source>,
    /// Bumped when the active source changes, so late results for the old one are dropped.
    generation: u64,
    raw: [Arc<Catalog>; 3],
    /// After the country/language filter (zero-copy view into `raw`).
    shown: [Shown; 3],
    filtered: [bool; 3],
    /// The filter matched nothing in this list, so it is shown unfiltered.
    fallback: [bool; 3],
    loading: [bool; 3],
    errors: [String; 3],
    /// Selected category per kind ("" = all), the ids behind the listed rows, and the category filter text.
    cats: [String; 3],
    cat_ids: [Vec<String>; 3],
    cat_query: [String; 3],
    sort: i32,
    favorites: HashSet<String>,
    favorite_items: HashMap<String, Channel>,
    recent: Vec<Channel>,
    progress: HashMap<String, Progress>,
    /// When progress was last saved (ms), to save every half minute while playing.
    saved_at: i64,
    settings: Settings,
    query: String,
    /// `(kind, id)` of the Home hero so cross-kind numeric ids never collide.
    spotlight: Option<(usize, String)>,
    featured: [Option<String>; 3],
    series: Option<SeriesState>,
    movie: Option<MovieState>,
    /// The episodes of the show being played, in order, for previous/next and autoplay.
    queue: Vec<Channel>,
    /// Currently playing live channel (for last-channel toggle and auto-reconnect).
    current_live: Option<Channel>,
    /// Previously watched live channel for quick back-and-forth (`L`).
    last_live: Option<Channel>,
    /// True while playing a catch-up (timeshift) recording rather than live broadcast.
    playing_catchup: bool,
    /// Consecutive live reconnect attempts for the current stream.
    reconnect_tries: u8,
    /// Bumped on every play/stop so delayed reconnect timers ignore stale streams.
    play_seq: u64,
    /// Hours offset from current time in the Live TV guide (for catch-up browsing).
    guide_offset_hours: i32,
    /// Per source: (message, ok, busy).
    status: HashMap<String, (String, bool, bool)>,
    update: UpdateState,
    /// The live list as shown (positions in `raw[0]`, None = `0..raw[0].len()`), for previous/next channel.
    live_order: Option<Arc<Vec<u32>>>,
    libmpv: Option<Result<String, String>>,
    started_libmpv: Option<String>,
    /// Extra mpv options were edited during playback; restart mpv once playback stops.
    mpv_restart_pending: bool,
    /// Player volume changed during an active session; persisted on stop/quit if `remember_volume`.
    volume_dirty: bool,
    last_volume: u8,
    /// Feedback line in Settings › Privacy & data.
    data_status: String,
}

impl State {
    /// An entry of a known kind (`0` = live, `1` = movie, `2` = series) by id.
    #[inline]
    fn find_kind(&self, k: usize, id: &str) -> Option<EntryRef<'_>> {
        self.raw.get(k)?.find(id)
    }

    /// A channel, movie or show of the active source by id.
    fn find(&self, id: &str) -> Option<EntryRef<'_>> {
        self.raw.iter().find_map(|c| c.find(id))
    }

    #[inline]
    fn shown_len(&self, k: usize) -> usize {
        self.shown[k].indices.as_ref().map_or(self.raw[k].len(), |v| v.len())
    }

    #[inline]
    fn shown_categories(&self, k: usize) -> &[Category] {
        self.shown[k].categories.as_deref().unwrap_or(&self.raw[k].categories)
    }

    #[inline]
    fn shown_indices(&self, k: usize) -> ShownIndices<'_> {
        match &self.shown[k].indices {
            Some(v) => ShownIndices::Slice(v.iter()),
            None => ShownIndices::Range(0..self.raw[k].len() as u32),
        }
    }

    fn any_loading(&self) -> bool {
        self.loading.iter().any(|l| *l)
    }

    /// The watched fraction to show on a card, if started and not finished.
    fn watched(&self, id: &str) -> f32 {
        self.progress.get(id).filter(|p| !p.finished()).map_or(0.0, Progress::fraction)
    }
}

/// Six positions around `at` in a list of `len`, starting just before it.
fn around(len: usize, at: usize) -> std::ops::Range<usize> {
    let from = at.saturating_sub(1).min(len.saturating_sub(6));
    from..(from + 6).min(len)
}

/// An episode as the player shows it: "S1 · E2 · Title", with the show's art if it has none.
fn episode_channel(info: &SeriesInfo, show: &Channel, ep: &Episode) -> Channel {
    let mut ch = ep.channel.clone();
    let title = views::episode_title(&info.name, &ch.name);
    ch.name = match (ep.episode_num > 0, title) {
        (true, Some(t)) => format!("S{} · E{} · {t}", ep.season, ep.episode_num),
        (true, None) => format!("S{} · E{}", ep.season, ep.episode_num),
        (false, Some(t)) => t,
        (false, None) => ch.name,
    };
    if ch.logo.is_none() {
        ch.logo = ep.image.clone().or_else(|| info.cover.clone()).or_else(|| show.logo.clone());
    }
    ch
}

/// What the Play button on a show page plays: the episode to resume, else the one after the
/// last finished, else the first. Returns (position in `order`, resume).
fn next_up(order: &[&Episode], progress: &HashMap<String, Progress>) -> Option<(usize, bool)> {
    if order.is_empty() {
        return None;
    }
    let last = order.iter().enumerate().filter_map(|(i, e)| progress.get(&e.channel.id).map(|p| (p.at, i, *p))).max_by_key(|x| x.0);
    Some(match last {
        Some((_, i, p)) if p.resume_at().is_some() => (i, true),
        Some((_, i, p)) if p.finished() && i + 1 < order.len() => (i + 1, false),
        _ => (0, false),
    })
}

struct Ctl {
    win: slint::Weak<AppWindow>,
    store: Store,
    catalogs: Catalogs,
    st: RefCell<State>,
    images: images::Images,
    epg: Epg,
    player: Player,
    timers: [slint::Timer; 2],
}

fn bump(weak: &slint::Weak<AppWindow>, f: impl Fn(&App) -> i32 + 'static, set: impl Fn(&App, i32) + 'static) -> impl Fn() + 'static {
    let weak = weak.clone();
    move || {
        if let Some(w) = weak.upgrade() {
            let a = w.global::<App>();
            set(&a, f(&a) + 1);
        }
    }
}

/// Sort modes: 0 provider, 1 A–Z, 2 Z–A, 3 newest year, 4 highest rating.
fn sort_items(items: &mut [Item], sort: i32) {
    match sort {
        1 => items.sort_by_cached_key(|i| i.title.to_lowercase()),
        2 => items.sort_by_cached_key(|i| std::cmp::Reverse(i.title.to_lowercase())),
        3 => items.sort_by_cached_key(|i| {
            let y = i.sub.trim().get(..4).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
            (std::cmp::Reverse(y), i.title.to_lowercase())
        }),
        4 => items.sort_by_cached_key(|i| {
            let r = i.rating.trim().parse::<f32>().map_or(0u16, |v| (v * 10.0).round() as u16);
            (std::cmp::Reverse(r), i.title.to_lowercase())
        }),
        _ => {}
    }
}

fn set_hero(a: &App, k: usize, hero: Hero) {
    match k {
        1 => a.set_movies_hero(hero),
        2 => a.set_shows_hero(hero),
        _ => {}
    }
}

fn kind_of_page(p: Page) -> Option<usize> {
    match p {
        Page::Live => Some(0),
        Page::Movies => Some(1),
        Page::Shows => Some(2),
        _ => None,
    }
}

fn page_for_start(p: StartPage) -> Page {
    match p {
        StartPage::Home => Page::Home,
        StartPage::Live => Page::Live,
        StartPage::Movies => Page::Movies,
        StartPage::Shows => Page::Shows,
        StartPage::Favorites => Page::Favorites,
    }
}

const SEEK_STEPS: [u16; 4] = [5, 10, 15, 30];
const CACHE_SECS: [u16; 4] = [5, 10, 20, 30];

fn seek_step_index(secs: u16) -> i32 {
    SEEK_STEPS.iter().position(|&s| s == secs).unwrap_or(1) as i32
}

fn cache_mode_index(cache: bool, secs: u16) -> i32 {
    if !cache {
        0
    } else {
        (CACHE_SECS.iter().position(|&s| s == secs).unwrap_or(1) + 1) as i32
    }
}

fn count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn pick_random<T>(list: &[T]) -> Option<&T> {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as usize);
    (!list.is_empty()).then(|| &list[seed % list.len()])
}

/// Release notes arrive as HTML; show them as plain text.
fn plain_text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'");
    out.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

fn libmpv_help() -> &'static str {
    if cfg!(windows) {
        "Play It Up ships libmpv-2.dll next to the app. Reinstall it, or choose a libmpv-2.dll below."
    } else {
        "Install libmpv with your package manager: sudo apt install libmpv2 (Debian, Ubuntu), sudo dnf install mpv-libs (Fedora) or sudo pacman -S mpv (Arch). Or choose a libmpv.so file below."
    }
}

impl Ctl {
    fn attach(w: &AppWindow, store: Store, catalogs: Catalogs) {
        let weak = w.as_weak();
        let images = images::new(bump(&weak, |a| a.get_image_epoch(), |a, v| a.set_image_epoch(v)));
        let cats = catalogs.clone();
        let epg = Lazy::new(3, 400, move |ch: Channel| Some(cats.epg(&ch, 8)), Rc::new, bump(&weak, |a| a.get_epg_epoch(), |a, v| a.set_epg_epoch(v)));
        let settings = store.settings();
        let st = State {
            favorites: store.favorites().into_iter().collect(),
            favorite_items: store.favorite_items(),
            recent: store.recent(),
            progress: store.progress(),
            sort: settings.default_sort.to_i32(),
            started_libmpv: settings.libmpv_path.clone(),
            last_volume: settings.default_volume,
            settings: settings.clone(),
            ..Default::default()
        };
        let ctl = Rc::new(Ctl {
            win: weak,
            store,
            catalogs,
            st: RefCell::new(st),
            images,
            epg,
            player: Player::new(w),
            timers: Default::default(),
        });
        CTL.with(|c| {
            let _ = c.set(ctl.clone());
        });
        ctl.player.start(&settings, |e| ui(move |c| c.on_player_event(e)));
        ctl.wire(w);
        {
            let a = w.global::<App>();
            a.set_sort(settings.default_sort.to_i32());
            a.set_live_grid(settings.default_live_grid);
        }
        ctl.tick();
        ctl.timers[0].start(slint::TimerMode::Repeated, std::time::Duration::from_secs(15), || with(|c| c.tick()));
        // Guide data goes stale as programmes end; ask again every ten minutes.
        ctl.timers[1].start(slint::TimerMode::Repeated, std::time::Duration::from_secs(600), || {
            with(|c| c.reset_epg())
        });
        ctl.refresh_sources();
        if !ctl.st.borrow().sources.is_empty() {
            let start = page_for_start(settings.start_page);
            if start != Page::Home {
                ctl.navigate(start);
            }
        }
        ctl.render_prefs();
        ctl.probe_libmpv();
        if updater::can_self_update() && settings.auto_update_check {
            ctl.check_update(true);
        }
        w.global::<App>().set_ready(true);
    }

    fn w(&self) -> Option<AppWindow> {
        self.win.upgrade()
    }

    fn reset_epg(&self) {
        self.epg.clear();
        self.catalogs.clear_epg();
        if let Some(w) = self.w() {
            let a = w.global::<App>();
            a.set_epg_reset(a.get_epg_reset() + 1);
            a.set_epg_epoch(a.get_epg_epoch() + 1);
        }
    }

    fn wire(&self, w: &AppWindow) {
        let a = w.global::<App>();
        a.on_image(|url, _| CTL.with(|c| c.get().map(|c| images::get(&c.images, &url)).unwrap_or_default()));
        a.on_programs(|id, _, _| {
            let mut out = Vec::new();
            with(|c| {
                let now = now_ms();
                let (clock_24h, offset_h, catchup_days) = {
                    let st = c.st.borrow();
                    let cd = st.find_kind(0, &id).and_then(|e| e.catchup_days());
                    (st.settings.clock_24h, st.guide_offset_hours, cd)
                };
                let start = views::guide_start(now) + (offset_h as i64) * 3_600_000;
                out = views::programs(&c.epg_for(&id), start, now, clock_24h, catchup_days);
            });
            model(out)
        });
        a.on_now_on(|id, _, _| {
            let mut out = crate::NowInfo { progress: -1.0, ..Default::default() };
            with(|c| {
                let clock_24h = c.st.borrow().settings.clock_24h;
                out = views::now_info(&c.epg_for(&id), now_ms(), clock_24h);
            });
            out
        });
        a.on_shift_guide(|delta| with(|c| c.shift_guide(delta)));
        a.on_play_catchup(|id, slot| with(|c| c.play_catchup(&id, &slot)));
        a.on_hide_category(|name| with(|c| c.hide_category(&name)));
        a.on_cycle_source(|| with(|c| c.cycle_source()));
        a.on_mark_watched(|id, watched| with(|c| c.mark_watched(&id, watched)));
        a.on_remove_continue(|id| with(|c| c.remove_continue(&id)));
        a.on_is_fav(|id, _| {
            let mut on = false;
            with(|c| on = c.st.borrow().favorites.contains(id.as_str()));
            on
        });
        a.on_navigate(|p| with(|c| c.navigate(p)));
        a.on_activate(|it| with(|c| c.activate(&it.id, usize::try_from(it.kind).ok().filter(|&k| k < 3))));
        a.on_open(|it| with(|c| c.open(&it.id, usize::try_from(it.kind).ok().filter(|&k| k < 3))));
        a.on_close_movie(|| {
            with(|c| {
                c.st.borrow_mut().movie = None;
                c.rebuild_movie();
            })
        });
        a.on_play_movie(|from_start| with(|c| c.play_movie(from_start)));
        a.on_filter_cats(|p, q| {
            with(|c| {
                let Some(k) = kind_of_page(p) else { return };
                c.st.borrow_mut().cat_query[k] = q.to_string();
                c.rebuild_listing_cats(k);
            })
        });
        a.on_toggle_fav(|id| with(|c| c.toggle_fav(&id)));
        a.on_cycle_sort(|| {
            with(|c| {
                let sort = {
                    let mut st = c.st.borrow_mut();
                    st.sort = (st.sort + 1) % 5;
                    st.sort
                };
                if let Some(w) = c.w() {
                    w.global::<App>().set_sort(sort);
                }
                (0..3).for_each(|k| c.rebuild_listing(k));
                c.rebuild_favorites();
                c.rebuild_search();
            })
        });
        a.on_feature(|p, id| with(|c| c.feature(p, &id)));
        a.on_pick_cat(|p, i| {
            with(|c| {
                let Some(k) = kind_of_page(p) else { return };
                {
                    let mut st = c.st.borrow_mut();
                    st.cats[k] = st.cat_ids[k].get(i as usize).cloned().unwrap_or_default();
                }
                c.rebuild_listing(k);
            })
        });
        a.on_search(|q| {
            with(|c| {
                c.st.borrow_mut().query = q.to_string();
                c.rebuild_search();
            })
        });
        a.on_pick_season(|i| {
            with(|c| {
                if let Some(s) = c.st.borrow_mut().series.as_mut() {
                    s.season = i.max(0) as usize;
                }
                c.rebuild_series();
            })
        });
        a.on_close_series(|| {
            with(|c| {
                c.st.borrow_mut().series = None;
                c.rebuild_series();
            })
        });
        a.on_play_episode(|id| with(|c| c.play_episode(&id)));

        let p = w.global::<crate::Player>();
        p.on_toggle(|| with(|c| c.player.toggle()));
        p.on_stop(|| with(|c| c.stop()));
        // The playing item is always in recents, so activate can find it again.
        p.on_retry(|| with(|c| {
            if let Some(it) = c.w().map(|w| w.global::<crate::Player>().get_item()) {
                c.activate(&it.id, usize::try_from(it.kind).ok().filter(|&k| k < 3));
            }
        }));
        p.on_seek(|v| with(|c| c.player.seek(v)));
        p.on_seek_by(|v| with(|c| c.player.seek_by(v)));
        p.on_set_volume(|v| with(|c| c.player.set_volume(v)));
        p.on_set_speed(|v| with(|c| c.player.set_speed(v)));
        p.on_set_audio_delay(|v| with(|c| c.player.set_audio_delay(v)));
        p.on_set_sub_delay(|v| with(|c| c.player.set_sub_delay(v)));
        p.on_toggle_mute(|| with(|c| c.player.toggle_mute()));
        p.on_toggle_subs(|| with(|c| c.player.toggle_subs()));
        p.on_swap_last_channel(|| with(|c| c.swap_last_channel()));
        p.on_set_fullscreen(|on| with(|c| c.player.set_fullscreen(on)));
        p.on_minimize(|| {
            with(|c| {
                c.player.set_fullscreen(false);
                if let Some(w) = c.w() {
                    w.global::<crate::Player>().set_mini(true);
                }
                c.save_progress();
                c.persist_volume_if_remembered();
                c.rebuild_watched();
            })
        });
        p.on_expand(|| {
            with(|c| {
                if let Some(w) = c.w() {
                    w.global::<crate::Player>().set_mini(false);
                    w.invoke_focus_keys();
                }
            })
        });
        p.on_step(|d| with(|c| c.step(d)));
        p.on_pick_audio(|id| with(|c| c.player.pick("aid", &id)));
        p.on_pick_sub(|id| with(|c| c.player.pick("sid", &id)));

        let s = w.global::<Prefs>();
        s.on_save_source(|| with(|c| c.save_source()));
        s.on_edit_source(|id| with(|c| c.edit_source(&id)));
        s.on_use_source(|id| with(|c| c.use_source(&id)));
        s.on_test_source(|id| with(|c| c.test_source(id.to_string())));
        s.on_refresh_source(|id| with(|c| c.refresh_source(id.to_string())));
        s.on_remove_source(|id| with(|c| c.remove_source(&id)));
        s.on_browse_m3u(|| {
            std::thread::spawn(|| {
                let pick = rfd::FileDialog::new()
                    .set_title("Choose M3U playlist")
                    .add_filter("M3U Playlists", &["m3u", "m3u8"])
                    .pick_file();
                if let Some(path) = pick {
                    let path = path.display().to_string();
                    ui(move |c| {
                        if let Some(w) = c.w() {
                            w.global::<Prefs>().set_form_url(path.into());
                        }
                    });
                }
            });
        });
        s.on_set_password(|id, pw| with(|c| c.set_password(id.to_string(), pw.to_string())));
        s.on_set_subtitles(|i| {
            with(|c| {
                let mode = [SubtitleMode::Off, SubtitleMode::Auto][i.clamp(0, 1) as usize];
                c.edit_settings(|s| s.subtitles = mode);
                c.player.apply_subtitles(mode);
            })
        });
        s.on_set_subtitle_size(|i| {
            with(|c| {
                let size = [SubtitleSize::Small, SubtitleSize::Normal, SubtitleSize::Large, SubtitleSize::ExtraLarge][i.clamp(0, 3) as usize];
                c.edit_settings(|s| s.subtitle_size = size);
            })
        });
        s.on_set_audio_lang(|t| {
            with(|c| {
                let t = t.trim().to_string();
                if c.st.borrow().settings.audio_lang != t {
                    c.edit_settings(|s| s.audio_lang = t);
                }
            })
        });
        s.on_set_sub_lang(|t| {
            with(|c| {
                let t = t.trim().to_string();
                if c.st.borrow().settings.sub_lang != t {
                    c.edit_settings(|s| s.sub_lang = t);
                }
            })
        });
        s.on_set_volume(|v| {
            with(|c| {
                let v = v.clamp(0, 100) as u8;
                {
                    let mut st = c.st.borrow_mut();
                    st.volume_dirty = false;
                    st.last_volume = v;
                }
                c.edit_settings(|s| s.default_volume = v);
                c.player.apply_default_volume(v);
            })
        });
        s.on_set_remember_volume(|on| with(|c| c.edit_settings(|s| s.remember_volume = on)));
        s.on_set_start_fullscreen(|on| with(|c| c.edit_settings(|s| s.start_fullscreen = on)));
        s.on_set_seek_step(|i| {
            with(|c| {
                let secs = SEEK_STEPS[i.clamp(0, 3) as usize];
                c.edit_settings(|s| s.seek_secs = secs);
            })
        });
        s.on_set_resume_playback(|on| {
            with(|c| {
                c.edit_settings(|s| s.resume_playback = on);
                c.rebuild_watched();
            })
        });
        s.on_set_autoplay_next(|on| with(|c| c.edit_settings(|s| s.autoplay_next = on)));
        s.on_set_live_format(|i| {
            with(|c| {
                let fmt = if i == 1 { LiveFormat::Ts } else { LiveFormat::Hls };
                c.edit_settings(|s| s.live_format = fmt);
            })
        });
        s.on_set_live_auto_reconnect(|on| with(|c| c.edit_settings(|s| s.live_auto_reconnect = on)));
        s.on_set_start_page(|i| {
            with(|c| {
                let page = [StartPage::Home, StartPage::Live, StartPage::Movies, StartPage::Shows, StartPage::Favorites][i.clamp(0, 4) as usize];
                c.edit_settings(|s| s.start_page = page);
            })
        });
        s.on_set_default_live_grid(|on| {
            with(|c| {
                c.edit_settings(|s| s.default_live_grid = on);
                if let Some(w) = c.w() {
                    w.global::<App>().set_live_grid(on);
                }
            })
        });
        s.on_set_default_sort(|i| {
            with(|c| {
                let order = SortOrder::from_i32(i);
                c.edit_settings(|s| s.default_sort = order);
                c.st.borrow_mut().sort = order.to_i32();
                if let Some(w) = c.w() {
                    w.global::<App>().set_sort(order.to_i32());
                }
                (0..3).for_each(|k| c.rebuild_listing(k));
                c.rebuild_favorites();
                c.rebuild_search();
            })
        });
        s.on_set_clock_24h(|on| {
            with(|c| {
                c.edit_settings(|s| s.clock_24h = on);
                c.refresh_clock_views();
            })
        });
        s.on_set_clean_titles(|on| {
            with(|c| {
                c.edit_settings(|s| s.clean_titles = on);
                c.rebuild_all();
            })
        });
        s.on_set_hide_adult(|on| {
            with(|c| {
                c.edit_filter(|s| s.hide_adult = on);
            })
        });
        s.on_unhide_category(|key| {
            with(|c| {
                c.edit_filter(|s| s.hidden_categories.retain(|h| h != key.as_str()));
            })
        });
        s.on_clear_hidden_categories(|| {
            with(|c| {
                let prefix = c.st.borrow().active.as_ref().map(|a| format!("{}:", a.id));
                c.edit_filter(|s| match prefix.as_deref() {
                    Some(p) => s.hidden_categories.retain(|h| !h.starts_with(p)),
                    None => s.hidden_categories.clear(),
                });
            })
        });
        s.on_set_hwdec(|i| {
            with(|c| {
                c.edit_settings(|s| s.hardware_decoding = [Hwdec::Auto, Hwdec::Yes, Hwdec::No][i.clamp(0, 2) as usize]);
            })
        });
        s.on_set_deinterlace(|i| {
            with(|c| {
                c.edit_settings(|s| s.deinterlace = [Deinterlace::Auto, Deinterlace::Yes, Deinterlace::No][i.clamp(0, 2) as usize]);
            })
        });
        s.on_set_video_fit(|i| {
            with(|c| {
                c.edit_settings(|s| s.video_fit = [VideoFit::Fit, VideoFit::Fill, VideoFit::Stretch][i.clamp(0, 2) as usize]);
            })
        });
        s.on_set_cache_mode(|i| {
            with(|c| {
                c.edit_settings(|s| {
                    if i <= 0 {
                        s.cache = false;
                    } else {
                        s.cache = true;
                        s.cache_secs = CACHE_SECS[(i - 1).clamp(0, 3) as usize];
                    }
                });
            })
        });
        s.on_set_own_window(|on| {
            with(|c| {
                c.st.borrow_mut().mpv_restart_pending = false;
                c.edit_settings(|s| s.own_window = on);
                // The video output is fixed when mpv starts, so start a new one.
                c.player.stop();
                c.player.start(&c.st.borrow().settings, |e| ui(move |c| c.on_player_event(e)));
            })
        });
        s.on_set_libmpv_path(|p| {
            with(|c| {
                let next = Some(p.trim().to_string()).filter(|p| !p.is_empty());
                if c.st.borrow().settings.libmpv_path == next {
                    return;
                }
                c.edit_settings(|s| s.libmpv_path = next);
                c.probe_libmpv();
            })
        });
        s.on_set_extra_args(|raw| with(|c| c.set_extra_args(&raw)));
        s.on_set_auto_update_check(|on| with(|c| c.edit_settings(|s| s.auto_update_check = on)));
        s.on_clear_history(|| with(|c| c.clear_history()));
        s.on_clear_cache(|| with(|c| c.clear_cache()));
        s.on_reset_preferences(|| with(|c| c.reset_preferences()));
        s.on_browse_libmpv(|| {
            std::thread::spawn(|| {
                let pick = rfd::FileDialog::new().set_title("Choose libmpv").pick_file();
                if let Some(path) = pick {
                    let path = path.display().to_string();
                    ui(move |c| {
                        c.edit_settings(|s| s.libmpv_path = Some(path));
                        c.probe_libmpv();
                    });
                }
            });
        });
        s.on_reprobe(|| with(|c| c.probe_libmpv()));
        s.on_toggle_country(|code| with(|c| c.edit_filter(|s| toggle(&mut s.country_filter, &code))));
        s.on_toggle_language(|code| with(|c| c.edit_filter(|s| toggle(&mut s.language_filter, &code))));
        s.on_clear_filters(|| {
            with(|c| {
                c.edit_filter(|s| {
                    s.country_filter.clear();
                    s.language_filter.clear();
                })
            })
        });
        s.on_check_update(|| with(|c| c.check_update(false)));
        s.on_download_update(|| with(|c| c.download_update()));
        s.on_install_update(|| with(|c| c.install_update()));
    }

    // ---- lookups ----

    fn lookup(&self, id: &str, kind: Option<usize>) -> Option<Channel> {
        let st = self.st.borrow();
        if let Some(k) = kind
            && let Some(e) = st.find_kind(k, id)
        {
            return Some(e.to_channel());
        }
        if let Some(e) = st.find(id) {
            return Some(e.to_channel());
        }
        if let Some(ch) = st.queue.iter().chain(&st.recent).find(|c| c.id == id) {
            return Some(ch.clone());
        }
        if let Some(ch) = st.favorite_items.get(id) {
            return Some(ch.clone());
        }
        if let Some(m) = st.movie.as_ref().filter(|m| m.movie.id == id) {
            return Some(m.movie.clone());
        }
        let info = st.series.as_ref()?.info.as_ref()?;
        info.episodes.values().flatten().find(|e| e.channel.id == id).map(|e| e.channel.clone())
    }

    /// Guide entries for a live channel (XMLTV when `epg_url` is set, else Xtream short_epg).
    fn epg_for(&self, id: &str) -> Rc<Vec<EpgEntry>> {
        if id.is_empty() {
            return Rc::default();
        }
        let input = || {
            let st = self.st.borrow();
            let active = st.active.as_ref()?;
            let has_epg_url = match &active.spec {
                SourceSpec::Xtream { epg_url, .. } | SourceSpec::M3uUrl { epg_url, .. } | SourceSpec::M3uFile { epg_url, .. } => {
                    epg_url.as_deref().is_some_and(|u| !u.trim().is_empty())
                }
            };
            if !active.is_xtream() && !has_epg_url {
                return None;
            }
            st.find_kind(0, id).map(EntryRef::to_channel)
        };
        self.epg.get(id, input).unwrap_or_default()
    }

    // ---- navigation & playback ----

    fn navigate(&self, p: Page) {
        let Some(w) = self.w() else { return };
        let closed = {
            let mut st = self.st.borrow_mut();
            (st.series.take().is_some(), st.movie.take().is_some())
        };
        if closed.0 {
            self.rebuild_series();
        }
        if closed.1 {
            self.rebuild_movie();
        }
        let a = w.global::<App>();
        a.set_page_scrolled(false);
        a.set_page(p);
        if p == Page::Settings {
            if !a.get_update_nudge().is_empty() {
                a.set_update_nudge("".into());
            }
            if !self.st.borrow().data_status.is_empty() {
                self.st.borrow_mut().data_status.clear();
                self.render_prefs();
            }
        }
    }

    /// Play it, or open the show's episodes.
    fn activate(&self, id: &str, kind: Option<usize>) {
        let Some(ch) = self.lookup(id, kind) else { return };
        if ch.is_show() { self.open_series(ch) } else { self.play(ch) }
    }

    /// A poster was clicked: movies open their details page.
    fn open(&self, id: &str, kind: Option<usize>) {
        match self.lookup(id, kind) {
            Some(ch) if ch.kind == StreamKind::Movie => self.open_movie(ch),
            Some(ch) if ch.is_show() => self.open_series(ch),
            Some(ch) => self.play(ch),
            None => {}
        }
    }

    fn play(&self, ch: Channel) {
        let live_format = self.st.borrow().settings.live_format;
        let Some(url) = self.catalogs.stream_url(&ch, live_format) else { return };
        self.play_with_url(ch, &url, false, None);
    }

    fn play_with_url(&self, ch: Channel, url: &str, is_catchup: bool, title_override: Option<String>) {
        // Keep where the previous title got to before switching.
        self.save_progress();
        if !is_catchup {
            self.store.push_recent(ch.clone());
        }
        let was_full = self.w().is_some_and(|w| {
            let p = w.global::<crate::Player>();
            p.get_active() && !p.get_mini()
        });
        let live = ch.kind == StreamKind::Live && !is_catchup;
        let ua = self.catalogs.stream_user_agent(&ch);
        let (start, clean, default_subs, start_fullscreen, own_window, has_last) = {
            let mut st = self.st.borrow_mut();
            st.play_seq += 1;
            st.reconnect_tries = 0;
            st.playing_catchup = is_catchup;
            if live {
                if let Some(prev) = st.current_live.take()
                    && prev.id != ch.id
                {
                    st.last_live = Some(prev);
                }
                st.current_live = Some(ch.clone());
            } else if !is_catchup {
                st.current_live = None;
            }
            if !is_catchup {
                st.recent = self.store.recent();
            }
            if !st.queue.iter().any(|q| q.id == ch.id) {
                st.queue.clear();
            }
            st.saved_at = now_ms();
            let start = if live || is_catchup || !st.settings.resume_playback {
                None
            } else {
                st.progress.get(&ch.id).and_then(Progress::resume_at)
            };
            (
                start,
                st.settings.clean_titles,
                st.settings.subtitles,
                st.settings.start_fullscreen,
                st.settings.own_window,
                st.last_live.is_some(),
            )
        };
        let mut item = views::item(&ch, clean);
        if let Some(t) = title_override {
            item.title = t.into();
        }
        self.player.play(item, url, live, start, default_subs, ua.as_deref());
        if !was_full && start_fullscreen && !own_window {
            self.player.set_fullscreen(true);
        }
        if let Some(w) = self.w() {
            let st = self.st.borrow();
            let pl = w.global::<crate::Player>();
            let strip: Vec<Item> = if live {
                let raw = &st.raw[0];
                let raw_i = raw.find_idx(&ch.id);
                let (len, at) = match &st.live_order {
                    Some(order) => (order.len(), raw_i.and_then(|ri| order.iter().position(|&i| i as usize == ri))),
                    None => (raw.len(), raw_i),
                };
                if let Some(at) = at {
                    // The Live TV page highlights what plays, also after previous/next.
                    w.global::<App>().set_live_hot(at as i32);
                }
                around(len, at.unwrap_or(0))
                    .filter_map(|j| {
                        let ri = match &st.live_order {
                            Some(order) => order[j] as usize,
                            None => j,
                        };
                        raw.get(ri).map(|e| views::item_entry(e, clean))
                    })
                    .collect()
            } else {
                let at = st.queue.iter().position(|q| q.id == ch.id);
                at.map(|at| {
                    around(st.queue.len(), at)
                        .map(|j| Item { progress: st.watched(&st.queue[j].id), ..views::item(&st.queue[j], clean) })
                        .collect()
                })
                .unwrap_or_default()
            };
            let at = st.queue.iter().position(|q| q.id == ch.id);
            pl.set_strip(model(strip));
            pl.set_episodes(at.is_some());
            pl.set_has_prev(at.is_some_and(|i| i > 0));
            pl.set_has_next(at.is_some_and(|i| i + 1 < st.queue.len()));
            pl.set_has_last(has_last);
            drop(st);
            w.invoke_focus_keys();
        }
        self.rebuild_home();
    }

    fn play_catchup(&self, channel_id: &str, slot: &str) {
        let Some((s, e)) = slot.split_once(':') else { return };
        let (Ok(start_ms), Ok(end_ms)) = (s.parse::<i64>(), e.parse::<i64>()) else { return };
        let Some(ch) = self.lookup(channel_id, Some(0)) else { return };
        let live_format = self.st.borrow().settings.live_format;
        let Some(url) = self.catalogs.catchup_url(&ch, start_ms, end_ms, live_format) else { return };
        let prog_title = self
            .epg_for(channel_id)
            .iter()
            .find(|p| p.start == start_ms && p.end == end_ms)
            .map(|p| format!("{} · {}", p.title, ch.name));
        self.play_with_url(ch, &url, true, prog_title);
    }

    fn swap_last_channel(&self) {
        let target = self.st.borrow().last_live.clone();
        if let Some(ch) = target {
            self.play(ch);
        }
    }

    fn mark_watched(&self, id: &str, watched: bool) {
        if watched {
            let dur = self.st.borrow().progress.get(id).map_or(1.0, |p| p.dur.max(1.0));
            self.write_progress(id, dur, dur, false);
        } else {
            self.st.borrow_mut().progress.remove(id);
            let store = self.store.clone();
            let id = id.to_string();
            std::thread::spawn(move || store.remove_progress(&id));
        }
        self.rebuild_watched();
    }

    fn remove_continue(&self, id: &str) {
        self.store.remove_recent(id);
        self.store.remove_progress(id);
        {
            let mut st = self.st.borrow_mut();
            st.recent.retain(|c| c.id != id);
            st.progress.remove(id);
        }
        self.rebuild_watched();
    }

    fn play_episode(&self, id: &str) {
        let queue: Vec<Channel> = {
            let st = self.st.borrow();
            let Some(s) = st.series.as_ref() else { return };
            let Some(info) = s.info.as_ref() else { return };
            s.seasons.iter().filter_map(|(n, _)| info.episodes.get(n)).flatten().map(|e| episode_channel(info, &s.show, e)).collect()
        };
        let Some(ch) = queue.iter().find(|c| c.id == id).cloned() else { return };
        self.st.borrow_mut().queue = queue;
        self.play(ch);
    }

    fn play_movie(&self, from_start: bool) {
        let Some(ch) = self.st.borrow().movie.as_ref().map(|m| m.movie.clone()) else { return };
        if from_start && let Some(p) = self.st.borrow().progress.get(&ch.id).copied() {
            self.set_progress(&ch.id, 0.0, p.dur);
        }
        self.play(ch);
    }

    /// Previous/next channel when live, else previous/next episode.
    fn step(&self, d: i32) {
        let Some(w) = self.w() else { return };
        let p = w.global::<crate::Player>();
        let current = p.get_item().id;
        let next = {
            let st = self.st.borrow();
            if p.get_live() {
                let raw = &st.raw[0];
                let Some(raw_i) = raw.find_idx(current.as_str()) else { return };
                match &st.live_order {
                    Some(order) if !order.is_empty() => {
                        let Some(at) = order.iter().position(|&i| i as usize == raw_i) else { return };
                        let next_i = order[(at as i64 + d as i64).rem_euclid(order.len() as i64) as usize] as usize;
                        let Some(e) = raw.get(next_i) else { return };
                        e.to_channel()
                    }
                    None if !raw.is_empty() => {
                        let next_i = (raw_i as i64 + d as i64).rem_euclid(raw.len() as i64) as usize;
                        let Some(e) = raw.get(next_i) else { return };
                        e.to_channel()
                    }
                    _ => return,
                }
            } else {
                let Some(at) = st.queue.iter().position(|q| q.id == current.as_str()) else { return };
                let Some(ch) = at.checked_add_signed(d as isize).and_then(|i| st.queue.get(i)) else { return };
                ch.clone()
            }
        };
        self.play(next);
    }

    fn stop(&self) {
        self.save_progress();
        self.persist_volume_if_remembered();
        {
            let mut st = self.st.borrow_mut();
            st.play_seq += 1;
            st.reconnect_tries = 0;
            st.playing_catchup = false;
            st.current_live = None;
        }
        self.player.stop();
        self.apply_pending_mpv_restart();
        self.rebuild_watched();
    }

    fn persist_volume_if_remembered(&self) {
        let updated = {
            let mut st = self.st.borrow_mut();
            if st.settings.remember_volume && st.volume_dirty {
                st.volume_dirty = false;
                if st.settings.default_volume != st.last_volume {
                    st.settings.default_volume = st.last_volume;
                    Some(st.settings.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(s) = updated {
            self.store.set_settings(s);
            self.render_prefs();
        }
    }

    fn apply_pending_mpv_restart(&self) {
        let restart = {
            let mut st = self.st.borrow_mut();
            if st.mpv_restart_pending {
                st.mpv_restart_pending = false;
                Some(st.settings.clone())
            } else {
                None
            }
        };
        if let Some(s) = restart {
            self.player.start(&s, |e| ui(move |c| c.on_player_event(e)));
            self.render_prefs();
        }
    }

    /// Views that show watch progress.
    fn rebuild_watched(&self) {
        self.rebuild_home();
        self.rebuild_series();
        self.rebuild_movie();
    }

    fn set_progress(&self, id: &str, pos: f64, dur: f64) {
        self.write_progress(id, pos, dur, false);
    }

    fn write_progress(&self, id: &str, pos: f64, dur: f64, sync: bool) {
        let p = Progress { pos, dur, at: now_ms() };
        {
            let mut st = self.st.borrow_mut();
            st.progress.insert(id.to_string(), p);
            st.saved_at = p.at;
        }
        if sync {
            self.store.set_progress(id, p);
        } else {
            let store = self.store.clone();
            let id = id.to_string();
            std::thread::spawn(move || store.set_progress(&id, p));
        }
    }

    /// Remember how far the playing movie or episode got (non-blocking disk write).
    fn save_progress(&self) {
        self.save_progress_inner(false);
    }

    /// Flush progress synchronously before exiting.
    fn save_progress_sync(&self) {
        self.save_progress_inner(true);
    }

    fn save_progress_inner(&self, sync: bool) {
        let Some(w) = self.w() else { return };
        let p = w.global::<crate::Player>();
        if !p.get_active() || p.get_live() || !self.player.started() || p.get_position() < 1.0 {
            return;
        }
        self.write_progress(&p.get_item().id, p.get_position() as f64, p.get_duration() as f64, sync);
    }

    fn on_player_event(&self, e: player::Event) {
        if let player::Event::Volume(v) = e
            && self.w().is_some_and(|w| w.global::<crate::Player>().get_active())
        {
            let mut st = self.st.borrow_mut();
            st.last_volume = v.round().clamp(0.0, 100.0) as u8;
            st.volume_dirty = true;
        }
        let tick = matches!(e, player::Event::Position(_));
        let ended_live = matches!(e, player::Event::Ended { .. })
            && self.w().is_some_and(|w| {
                let p = w.global::<crate::Player>();
                p.get_active() && p.get_live()
            });
        if tick {
            self.st.borrow_mut().reconnect_tries = 0;
        }
        if self.player.handle(e) {
            self.finished();
        } else if ended_live {
            self.maybe_reconnect_live();
        } else if tick && now_ms() - self.st.borrow().saved_at > 30_000 {
            self.save_progress();
        }
    }

    fn maybe_reconnect_live(&self) {
        const DELAYS_MS: [u64; 3] = [1500, 3000, 5000];
        let retry = {
            let mut st = self.st.borrow_mut();
            if !st.settings.live_auto_reconnect || st.playing_catchup || st.reconnect_tries as usize >= DELAYS_MS.len() {
                None
            } else if let Some(ch) = st.current_live.clone() {
                let attempt = st.reconnect_tries;
                st.reconnect_tries += 1;
                Some((st.play_seq, DELAYS_MS[attempt as usize], attempt + 1, ch))
            } else {
                None
            }
        };
        let Some((seq, delay_ms, attempt, ch)) = retry else { return };
        if let Some(w) = self.w() {
            let p = w.global::<crate::Player>();
            p.set_error("".into());
            p.set_buffering(true);
        }
        let catalogs = self.catalogs.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            ui(move |c| {
                let (live_format, still_same) = {
                    let st = c.st.borrow();
                    let active = c.w().is_some_and(|w| w.global::<crate::Player>().get_active());
                    (st.settings.live_format, active && st.play_seq == seq && st.current_live.as_ref().is_some_and(|cur| cur.id == ch.id))
                };
                if !still_same {
                    return;
                }
                let Some(url) = catalogs.stream_url(&ch, live_format) else { return };
                let ua = catalogs.stream_user_agent(&ch);
                let (clean, default_subs) = {
                    let st = c.st.borrow();
                    (st.settings.clean_titles, st.settings.subtitles)
                };
                eprintln!("live reconnect attempt {attempt} for {}", ch.name);
                c.player.play(views::item(&ch, clean), &url, true, None, default_subs, ua.as_deref());
            });
        });
    }

    /// A movie or episode played to the end: mark it watched and go on to the next episode.
    fn finished(&self) {
        let Some(w) = self.w() else { return };
        self.persist_volume_if_remembered();
        let p = w.global::<crate::Player>();
        let id = p.get_item().id.to_string();
        let dur = (p.get_duration() as f64).max(1.0);
        self.set_progress(&id, dur, dur);
        let next = {
            let st = self.st.borrow();
            if st.settings.autoplay_next {
                st.queue.iter().position(|q| q.id == id).and_then(|i| st.queue.get(i + 1)).cloned()
            } else {
                None
            }
        };
        match next {
            Some(ch) => self.play(ch),
            None => {
                self.player.stop();
                self.apply_pending_mpv_restart();
                self.rebuild_watched();
            }
        }
    }

    fn toggle_fav(&self, id: &str) {
        let meta = self.lookup(id, None);
        let on = self.store.toggle_favorite_with(id, meta.clone());
        {
            let mut st = self.st.borrow_mut();
            if on {
                st.favorites.insert(id.to_string());
                if let Some(ch) = meta {
                    st.favorite_items.insert(id.to_string(), ch);
                }
            } else {
                st.favorites.remove(id);
                st.favorite_items.remove(id);
            }
        }
        if let Some(w) = self.w() {
            let a = w.global::<App>();
            a.set_fav_epoch(a.get_fav_epoch() + 1);
        }
        self.rebuild_favorites();
        self.rebuild_home();
    }

    fn open_movie(&self, movie: Channel) {
        let (source, vod_id, id) = (movie.source_id.clone(), movie.provider_id.clone(), movie.id.clone());
        let xtream = self.store.source(&source).is_some_and(|s| s.is_xtream());
        self.st.borrow_mut().movie = Some(MovieState { movie, info: None, loading: xtream });
        self.rebuild_movie();
        if !xtream {
            return;
        }
        let cats = self.catalogs.clone();
        std::thread::spawn(move || {
            // The page works without details (title, poster, play), so a failure just ends loading.
            let info = cats.vod_info(&source, &vod_id).ok();
            ui(move |c| {
                if let Some(m) = c.st.borrow_mut().movie.as_mut().filter(|m| m.movie.id == id) {
                    m.loading = false;
                    m.info = info;
                }
                c.rebuild_movie();
            });
        });
    }

    fn open_series(&self, show: Channel) {
        let (source, series_id, show_id) = (show.source_id.clone(), show.provider_id.clone(), show.id.clone());
        self.st.borrow_mut().series = Some(SeriesState { show, info: None, seasons: Vec::new(), season: 0, loading: true, error: String::new() });
        self.rebuild_series();
        let cats = self.catalogs.clone();
        std::thread::spawn(move || {
            let res = cats.series_info(&source, &series_id);
            ui(move |c| {
                {
                    let mut st = c.st.borrow_mut();
                    let Some(s) = st.series.as_mut().filter(|s| s.show.id == show_id) else { return };
                    s.loading = false;
                    match res {
                        Ok(info) => {
                            s.seasons = views::seasons(&info);
                            s.season = views::default_season(&s.seasons);
                            s.info = Some(info);
                        }
                        Err(e) => s.error = e,
                    }
                }
                c.rebuild_series();
            });
        });
    }

    // ---- sources & catalogs ----

    fn refresh_sources(&self) {
        let sources = self.store.sources();
        let selected_id = self.st.borrow().settings.active_source_id.clone();
        let target = selected_id
            .as_deref()
            .and_then(|id| sources.iter().find(|s| s.id == id))
            .or_else(|| sources.first())
            .cloned();
        let changed = {
            let mut st = self.st.borrow_mut();
            let changed = st.active.as_ref().map(|s| (&s.id, &s.spec)) != target.as_ref().map(|s| (&s.id, &s.spec));
            st.sources = sources;
            if changed {
                st.generation += 1;
                st.active = target;
                st.raw = Default::default();
                st.shown = Default::default();
                st.fallback = Default::default();
                st.live_order = None;
                st.errors = Default::default();
                st.cats = Default::default();
                st.cat_ids = Default::default();
                st.cat_query = Default::default();
                st.spotlight = None;
                st.featured = Default::default();
                st.guide_offset_hours = 0;
            }
            changed
        };
        if let Some(w) = self.w() {
            let st = self.st.borrow();
            let a = w.global::<App>();
            a.set_has_sources(!st.sources.is_empty());
            a.set_has_xtream(st.active.as_ref().is_some_and(Source::is_xtream));
            a.set_source_count(st.sources.len() as i32);
            a.set_active_source_name(st.active.as_ref().map(|s| s.name.as_str()).unwrap_or_default().into());
            a.set_guide_offset_hours(st.guide_offset_hours);
        }
        self.render_sources();
        if changed {
            self.reset_epg();
            self.tick_inner(true);
            self.rebuild_all();
            self.load(0, false, true);
        }
    }

    fn use_source(&self, id: &str) {
        if !self.st.borrow().sources.iter().any(|s| s.id == id) {
            return;
        }
        self.edit_settings(|s| s.active_source_id = Some(id.to_string()));
        self.refresh_sources();
    }

    fn cycle_source(&self) {
        let next = {
            let st = self.st.borrow();
            if st.sources.len() < 2 {
                return;
            }
            let cur = st.active.as_ref().and_then(|a| st.sources.iter().position(|s| s.id == a.id)).unwrap_or(0);
            st.sources[(cur + 1) % st.sources.len()].id.clone()
        };
        self.use_source(&next);
    }

    /// Load one list of the active source; when `chain` is true, loads Live -> Movies -> Series
    /// sequentially so peak RAM never stacks two fetches and single-connection providers stay happy.
    fn load(&self, k: usize, force: bool, chain: bool) {
        let (id, generation) = {
            let mut st = self.st.borrow_mut();
            let Some(src) = st.active.clone() else { return };
            if k > 0 && !src.is_xtream() {
                return;
            }
            st.loading[k] = true;
            st.errors[k].clear();
            (src.id, st.generation)
        };
        self.rebuild_listing(k);
        self.rebuild_home();
        let cats = self.catalogs.clone();
        std::thread::spawn(move || {
            let res = cats.load(&id, KINDS[k], force);
            ui(move |c| c.loaded(k, generation, res, force, chain));
        });
    }

    fn loaded(&self, k: usize, generation: u64, res: Result<Arc<Catalog>, String>, force: bool, chain: bool) {
        {
            let mut st = self.st.borrow_mut();
            if st.generation != generation {
                return;
            }
            st.loading[k] = false;
            match res {
                Ok(cat) => st.raw[k] = cat,
                Err(e) => st.errors[k] = e,
            }
            filter_kind(&mut st, k);
        }
        if chain && k < 2 {
            self.load(k + 1, force, true);
        }
        self.rebuild_listing(k);
        self.rebuild_home();
        self.rebuild_favorites();
        self.rebuild_search();
    }

    fn validate(kind: &str, server: &str, user: &str, url: &str) -> Result<(), &'static str> {
        // normalize_url adds a scheme to anything, so also require something that parses with a host.
        let valid = |s: &str| {
            crate::core::url::normalize_url(s).and_then(|u| url::Url::parse(&u).ok()).is_some_and(|u| u.host_str().is_some_and(|h| !h.is_empty()))
        };
        if kind == "xtream" {
            if !valid(server) {
                return Err("Enter the server URL your provider gave you, like http://provider.example:8080.");
            }
            if user.trim().is_empty() {
                return Err("Enter your username.");
            }
        } else if kind == "m3u" && !valid(url) {
            return Err("Enter the playlist URL, like https://example.com/playlist.m3u.");
        }
        Ok(())
    }

    /// Fill the source form with a saved source to edit it.
    fn edit_source(&self, id: &str) {
        let (Some(w), Some(src)) = (self.w(), self.store.source(id)) else { return };
        let p = w.global::<Prefs>();
        let (kind, server, user, url, epg, ua) = match src.spec {
            SourceSpec::Xtream { server_url, username, epg_url, .. } => (0, server_url, username, String::new(), epg_url, None),
            SourceSpec::M3uUrl { url, epg_url, user_agent } => (1, String::new(), String::new(), url, epg_url, user_agent),
            SourceSpec::M3uFile { file_path, epg_url } => (2, String::new(), String::new(), file_path, epg_url, None),
        };
        p.set_editing(id.into());
        p.set_form_kind(kind);
        p.set_form_name(src.name.into());
        p.set_form_server(server.into());
        p.set_form_user(user.into());
        p.set_form_pass("".into());
        p.set_form_url(url.into());
        p.set_form_epg(epg.unwrap_or_default().into());
        p.set_form_ua(ua.unwrap_or_default().into());
        p.set_form_error("".into());
        p.set_adding(true);
    }

    /// Save the source form: a new source, or changes to `Prefs.editing`. Xtream logins are checked first.
    fn save_source(&self) {
        let Some(w) = self.w() else { return };
        let prefs = w.global::<Prefs>();
        let editing = prefs.get_editing().to_string();
        let existing = Some(editing.as_str()).filter(|e| !e.is_empty()).and_then(|id| self.store.source(id));
        let kind = match prefs.get_form_kind() {
            0 => "xtream",
            2 => "file",
            _ => "m3u",
        };
        let (name, server, user, pass, url, epg, ua) = (
            prefs.get_form_name().trim().to_string(),
            prefs.get_form_server().trim().trim_end_matches('/').to_string(),
            prefs.get_form_user().trim().to_string(),
            prefs.get_form_pass().to_string(),
            prefs.get_form_url().trim().to_string(),
            prefs.get_form_epg().trim().to_string(),
            prefs.get_form_ua().trim().to_string(),
        );
        if let Err(e) = Self::validate(kind, &server, &user, &url) {
            prefs.set_form_error(e.into());
            return;
        }
        if kind == "file" && url.is_empty() {
            prefs.set_form_error("Choose an M3U playlist file.".into());
            return;
        }
        if kind == "xtream" && pass.is_empty() && !matches!(existing.as_ref().map(|s| &s.spec), Some(SourceSpec::Xtream { .. })) {
            prefs.set_form_error("Enter your password.".into());
            return;
        }
        let epg_url = Some(epg).filter(|e| !e.is_empty());
        let user_agent = Some(ua).filter(|u| !u.is_empty());
        let (spec, fallback) = match kind {
            "xtream" => {
                let fallback = format!("{user} @ {server}");
                (SourceSpec::Xtream { server_url: server, username: user, password: pass, epg_url }, fallback)
            }
            "file" => (SourceSpec::M3uFile { file_path: url.clone(), epg_url }, url),
            _ => (SourceSpec::M3uUrl { url: url.clone(), epg_url, user_agent }, url),
        };
        let input = SourceInput { name: if name.is_empty() { fallback } else { name }, spec };
        prefs.set_form_error("".into());
        prefs.set_saving(true);
        let store = self.store.clone();
        std::thread::spawn(move || {
            let check = match &input.spec {
                SourceSpec::Xtream { password, .. } => {
                    // Editing with the password left empty keeps the saved one.
                    let mut spec = Store::normalized(input.spec.clone());
                    if let (true, Some(SourceSpec::Xtream { password: old, .. }), SourceSpec::Xtream { password: new, .. }) =
                        (password.is_empty(), existing.as_ref().map(|s| &s.spec), &mut spec)
                    {
                        new.clone_from(old);
                    }
                    let probe = Source { id: String::new(), name: String::new(), created_at: 0, spec };
                    xtream::authenticate(&probe).map(drop).map_err(|e| format!("Couldn't sign in: {e}"))
                }
                _ => Ok(()),
            };
            let res = check.and_then(|()| if editing.is_empty() { store.add_source(input) } else { store.update_source(&editing, input) });
            ui(move |c| {
                if let Some(w) = c.w() {
                    let prefs = w.global::<Prefs>();
                    prefs.set_saving(false);
                    match &res {
                        Err(e) => prefs.set_form_error(e.as_str().into()),
                        Ok(_) => prefs.set_adding(false),
                    }
                }
                if res.is_ok() {
                    c.refresh_sources();
                }
            });
        });
    }

    fn set_status(&self, id: &str, msg: &str, ok: bool, busy: bool) {
        self.st.borrow_mut().status.insert(id.to_string(), (msg.to_string(), ok, busy));
        self.render_sources();
    }

    fn test_source(&self, id: String) {
        self.set_status(&id, "", false, true);
        let cats = self.catalogs.clone();
        std::thread::spawn(move || {
            let res = cats.test_source(&id);
            ui(move |c| match res {
                Ok(m) => c.set_status(&id, &m, true, false),
                Err(e) => c.set_status(&id, &e, false, false),
            });
        });
    }

    fn refresh_source(&self, id: String) {
        self.set_status(&id, "", false, true);
        let cats = self.catalogs.clone();
        std::thread::spawn(move || {
            let res = cats.refresh_all(&id);
            ui(move |c| {
                match &res {
                    Ok(()) => c.set_status(&id, "Refreshed.", true, false),
                    Err(e) => c.set_status(&id, e, false, false),
                }
                if c.st.borrow().active.as_ref().is_some_and(|s| s.id == id) {
                    c.reset_epg();
                    c.load(0, false, true);
                }
            });
        });
    }

    fn remove_source(&self, id: &str) {
        self.store.remove_source(id);
        self.catalogs.forget_source(id);
        self.st.borrow_mut().status.remove(id);
        self.refresh_sources();
    }

    fn set_password(&self, id: String, pw: String) {
        if pw.is_empty() {
            return;
        }
        self.set_status(&id, "", false, true);
        let store = self.store.clone();
        std::thread::spawn(move || {
            let res = store.set_source_password(&id, &pw);
            ui(move |c| {
                match res {
                    Ok(()) => c.set_status(&id, "Password saved.", true, false),
                    Err(e) => c.set_status(&id, &e, false, false),
                }
                let active = c.st.borrow().active.as_ref().is_some_and(|s| s.id == id);
                c.refresh_sources();
                if active {
                    // Same id and settings otherwise, so refresh_sources won't reload; do it here.
                    let fresh = c.store.source(&id);
                    c.st.borrow_mut().active = fresh;
                    c.load(0, true, true);
                }
            });
        });
    }

    // ---- settings ----

    fn edit_settings(&self, f: impl FnOnce(&mut Settings)) {
        let s = {
            let mut st = self.st.borrow_mut();
            f(&mut st.settings);
            st.settings.clone()
        };
        self.store.set_settings(s.clone());
        self.player.apply(&s);
        self.render_prefs();
    }

    fn edit_filter(&self, f: impl FnOnce(&mut Settings)) {
        self.edit_settings(f);
        {
            let mut st = self.st.borrow_mut();
            (0..3).for_each(|k| filter_kind(&mut st, k));
            st.spotlight = None;
            st.featured = Default::default();
        }
        self.rebuild_all();
    }

    fn set_extra_args(&self, raw: &str) {
        let parsed = player::mpv::parse_extra_args(raw);
        let changed = self.st.borrow().settings.extra_args != parsed;
        if !changed {
            self.render_prefs();
            return;
        }
        let active = self.w().is_some_and(|w| w.global::<crate::Player>().get_active());
        let s = {
            let mut st = self.st.borrow_mut();
            st.settings.extra_args = parsed;
            st.mpv_restart_pending = active;
            st.settings.clone()
        };
        self.store.set_settings(s.clone());
        if !active {
            self.player.start(&s, |e| ui(move |c| c.on_player_event(e)));
        }
        self.render_prefs();
    }

    fn clear_history(&self) {
        self.store.clear_history();
        {
            let mut st = self.st.borrow_mut();
            st.recent.clear();
            st.progress.clear();
            st.data_status = "Watch history cleared.".into();
        }
        self.rebuild_watched();
        self.render_prefs();
    }

    fn clear_cache(&self) {
        self.catalogs.clear_all();
        self.images.clear();
        images::clear_disk_cache();
        self.reset_epg();
        if let Some(w) = self.w() {
            let a = w.global::<App>();
            a.set_image_epoch(a.get_image_epoch() + 1);
        }
        let has_active = {
            let mut st = self.st.borrow_mut();
            let active = st.active.is_some();
            st.data_status = if active {
                "Cached catalogs, guide and artwork cleared. Reloading active source…".into()
            } else {
                "Cached catalogs, guide and artwork cleared.".into()
            };
            active
        };
        self.render_prefs();
        if has_active {
            self.load(0, true, true);
        }
    }

    fn reset_preferences(&self) {
        let (s, needs_restart, live_grid, sort) = {
            let mut st = self.st.borrow_mut();
            let prev_own = st.settings.own_window;
            let prev_extra = st.settings.extra_args.clone();
            st.settings.reset_preferences();
            let restart = prev_own != st.settings.own_window || prev_extra != st.settings.extra_args;
            st.sort = st.settings.default_sort.to_i32();
            st.volume_dirty = false;
            st.last_volume = st.settings.default_volume;
            st.mpv_restart_pending = false;
            st.data_status = "Preferences reset to defaults.".into();
            (st.settings.clone(), restart, st.settings.default_live_grid, st.sort)
        };
        self.store.set_settings(s.clone());
        if let Some(w) = self.w() {
            let a = w.global::<App>();
            a.set_live_grid(live_grid);
            a.set_sort(sort);
        }
        if needs_restart {
            self.player.stop();
            self.player.start(&s, |e| ui(move |c| c.on_player_event(e)));
        } else {
            self.player.apply(&s);
            self.player.apply_subtitles(s.subtitles);
            self.player.apply_default_volume(s.default_volume);
        }
        self.refresh_clock_views();
        self.rebuild_all();
        self.render_prefs();
    }

    fn refresh_clock_views(&self) {
        self.tick_inner(true);
        if let Some(w) = self.w() {
            let a = w.global::<App>();
            a.set_epg_reset(a.get_epg_reset() + 1);
            a.set_epg_epoch(a.get_epg_epoch() + 1);
        }
    }

    fn probe_libmpv(&self) {
        let path = self.st.borrow().settings.libmpv_path.clone();
        std::thread::spawn(move || {
            let res = player::mpv::probe(path.as_deref()).map(|p| format!("Found {} (client API {}).", p.path, p.api_version));
            ui(move |c| {
                c.st.borrow_mut().libmpv = Some(res);
                c.render_prefs();
            });
        });
    }

    fn check_update(&self, quiet: bool) {
        if !updater::can_self_update() {
            return;
        }
        self.st.borrow_mut().update.state = 1;
        self.render_prefs();
        std::thread::spawn(move || {
            let res = updater::check(VERSION);
            ui(move |c| {
                {
                    let mut st = c.st.borrow_mut();
                    let u = &mut st.update;
                    u.state = 0;
                    match res {
                        Ok(UpdateCheck::Available { version, notes, asset_url, asset_name, expected_hash }) => {
                            u.state = 2;
                            u.message = format!("Version {version} is available.");
                            u.notes = plain_text(&notes);
                            (u.version, u.url, u.name, u.expected_hash) = (version, asset_url, asset_name, expected_hash);
                        }
                        Ok(UpdateCheck::UpToDate { latest }) => {
                            u.message = match latest {
                                Some(v) => format!("You're on the latest version ({v} on GitHub)."),
                                None => "You're on the latest version.".into(),
                            }
                        }
                        Err(e) if !quiet => u.message = e,
                        Err(_) => {}
                    }
                }
                let st = c.st.borrow();
                if quiet
                    && st.update.state == 2
                    && let Some(w) = c.w()
                {
                    w.global::<App>().set_update_nudge(st.update.version.as_str().into());
                }
                drop(st);
                c.render_prefs();
            });
        });
    }

    fn download_update(&self) {
        let (url, name, expected_hash) = {
            let mut st = self.st.borrow_mut();
            st.update.state = 3;
            st.update.progress = 0.0;
            st.update.message = "Downloading…".into();
            (st.update.url.clone(), st.update.name.clone(), st.update.expected_hash.clone())
        };
        self.render_prefs();
        std::thread::spawn(move || {
            let mut last = 0.0f32;
            let res = updater::download(&url, &name, expected_hash.as_ref(), &mut |done, total| {
                let p = total.map_or(0.0, |t| done as f32 / t.max(1) as f32);
                if p - last >= 0.01 {
                    last = p;
                    ui(move |c| {
                        c.st.borrow_mut().update.progress = p;
                        c.render_prefs();
                    });
                }
            });
            ui(move |c| {
                {
                    let mut st = c.st.borrow_mut();
                    match res {
                        Ok(path) => {
                            st.update.state = 4;
                            st.update.message = "The update is ready. Restart to install it now, or it installs when you quit.".into();
                            st.update.path = Some(path);
                        }
                        Err(e) => {
                            st.update.state = 2;
                            st.update.message = format!("Download failed: {e}");
                        }
                    }
                }
                c.render_prefs();
            });
        });
    }

    fn install_update(&self) {
        let Some(path) = self.st.borrow().update.path.clone() else { return };
        match updater::install(&path, true) {
            Ok(()) => {
                self.st.borrow_mut().update.path = None;
                self.player.stop();
                let _ = slint::quit_event_loop();
            }
            Err(e) => {
                self.st.borrow_mut().update.message = e;
                self.render_prefs();
            }
        }
    }

    // ---- views ----

    /// Every minute: move the guide's time ruler and now-line.
    fn tick(&self) {
        self.tick_inner(false);
    }

    fn tick_inner(&self, force: bool) {
        let Some(w) = self.w() else { return };
        let a = w.global::<App>();
        let now = now_ms();
        let minute = (now / 60_000) as i32;
        if !force && a.get_clock() == minute {
            return;
        }
        let (clock_24h, offset_h) = {
            let st = self.st.borrow();
            (st.settings.clock_24h, st.guide_offset_hours)
        };
        let start = views::guide_start(now) + (offset_h as i64) * 3_600_000;
        a.set_clock(minute);
        a.set_guide_times(model(views::guide_times(start, clock_24h)));
        a.set_guide_now((now - start) as f32 / views::GUIDE_SPAN_MS as f32);
        a.set_guide_now_text(views::hhmm(now, clock_24h).into());
        a.set_guide_offset_hours(offset_h);
    }

    fn shift_guide(&self, delta_hours: i32) {
        {
            let mut st = self.st.borrow_mut();
            st.guide_offset_hours = if delta_hours == 0 {
                0
            } else {
                (st.guide_offset_hours + delta_hours).clamp(-48, 12)
            };
        }
        self.tick_inner(true);
        if let Some(w) = self.w() {
            let a = w.global::<App>();
            a.set_guide_epoch(a.get_guide_epoch() + 1);
        }
    }

    fn hide_category(&self, name: &str) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(src_id) = self.st.borrow().active.as_ref().map(|s| s.id.clone()) else { return };
        let key = format!("{src_id}:{trimmed}");
        self.edit_filter(|s| {
            if !s.hidden_categories.iter().any(|h| h == &key) {
                s.hidden_categories.push(key);
            }
        });
    }

    fn rebuild_all(&self) {
        (0..3).for_each(|k| self.rebuild_listing(k));
        self.rebuild_home();
        self.rebuild_favorites();
        self.rebuild_search();
        self.rebuild_series();
    }

    fn build_cats(st: &mut State, k: usize) -> (slint::ModelRc<Cat>, i32) {
        let live = k == 0;
        let q = st.cat_query[k].trim().to_lowercase();
        let shown_len = st.shown_len(k);
        let mut cats: Vec<&Category> = st
            .shown_categories(k)
            .iter()
            .filter(|c| live || c.count > 0)
            .filter(|c| q.is_empty() || filters::contains_ignore_case(&c.name, &q))
            .collect();
        match st.sort {
            1 => cats.sort_by_cached_key(|c| c.name.to_lowercase()),
            2 => cats.sort_by_cached_key(|c| std::cmp::Reverse(c.name.to_lowercase())),
            _ => {}
        }
        let mut list = vec![Cat { id: "".into(), name: ["All Channels", "All Movies", "All Shows"][k].into(), count: count(shown_len).into() }];
        list.extend(cats.iter().map(|c| Cat { id: c.id.as_str().into(), name: c.name.as_str().into(), count: count(c.count).into() }));
        let sel = st.cats[k].as_str();
        let cat = list.iter().position(|c| c.id == sel).map_or(-1, |i| i as i32);
        st.cat_ids[k] = list.iter().map(|c| c.id.to_string()).collect();
        (model(list), cat)
    }

    /// Update only the category sidebar without re-filtering or re-sorting 180k items.
    fn rebuild_listing_cats(&self, k: usize) {
        let Some(w) = self.w() else { return };
        let (cats, cat, cat_query) = {
            let mut st = self.st.borrow_mut();
            let (cats, cat) = Self::build_cats(&mut st, k);
            (cats, cat, SharedString::from(st.cat_query[k].as_str()))
        };
        let a = w.global::<App>();
        match k {
            0 => {
                let mut cur = a.get_live();
                cur.cats = cats;
                cur.cat = cat;
                cur.cat_query = cat_query;
                a.set_live(cur);
            }
            1 => {
                let mut cur = a.get_movies();
                cur.cats = cats;
                cur.cat = cat;
                cur.cat_query = cat_query;
                a.set_movies(cur);
            }
            _ => {
                let mut cur = a.get_shows();
                cur.cats = cats;
                cur.cat = cat;
                cur.cat_query = cat_query;
                a.set_shows(cur);
            }
        }
    }

    fn rebuild_listing(&self, k: usize) {
        let Some(w) = self.w() else { return };
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let raw = st.raw[k].clone();
        let sel = st.cats[k].clone();
        let live = k == 0;
        let clean = st.settings.clean_titles;
        let (idx, is_empty) = if sel.is_empty() && st.sort == 0 {
            let idx = st.shown[k].indices.clone();
            let empty = st.shown_len(k) == 0;
            (idx, empty)
        } else {
            let mut v: Vec<u32> = if sel.is_empty() {
                st.shown_indices(k).collect()
            } else {
                st.shown_indices(k)
                    .filter(|&i| {
                        raw.get(i as usize).is_some_and(|e| e.group_id() == Some(sel.as_str()) || e.group() == Some(sel.as_str()))
                    })
                    .collect()
            };
            let name = |i: &u32| views::display_title(raw.get(*i as usize).map_or("", |e| e.name()), live, clean).to_lowercase();
            match st.sort {
                1 => v.sort_by_cached_key(name),
                2 => v.sort_by_cached_key(|i| std::cmp::Reverse(name(i))),
                3 if !live => v.sort_by_cached_key(|i| {
                    let y = raw.get(*i as usize).and_then(|e| e.year()).unwrap_or(0);
                    (std::cmp::Reverse(y), name(i))
                }),
                4 if !live => v.sort_by_cached_key(|i| {
                    let r = raw.get(*i as usize).and_then(|e| e.rating_x10()).unwrap_or(0);
                    (std::cmp::Reverse(r), name(i))
                }),
                _ => {}
            }
            v.shrink_to_fit();
            let empty = v.is_empty();
            (Some(Arc::new(v)), empty)
        };
        let (cats, cat) = Self::build_cats(st, k);
        let hero = if live {
            Hero::default()
        } else {
            // A random title with art from the top of the list, kept until it leaves the list.
            // Not while loading, so the hero doesn't change under the user when the list lands.
            let keep = st.featured[k].as_ref().is_some_and(|id| raw.find(id).is_some());
            if !keep && !st.loading[k] {
                let top: Vec<EntryRef<'_>> = st.shown_indices(k).take(12).filter_map(|i| raw.get(i as usize)).collect();
                let with_art: Vec<EntryRef<'_>> = top.iter().copied().filter(|e| e.logo().is_some()).collect();
                let pool = if with_art.is_empty() { &top } else { &with_art };
                st.featured[k] = pick_random(pool).map(|e| e.id_string());
            }
            st.featured[k].as_deref().and_then(|id| raw.find(id)).map(|e| views::hero_entry(e, clean)).unwrap_or_default()
        };
        if live {
            st.live_order = idx.clone();
        }
        let empty = if is_empty { ["No channels in this category.", "No movies in this category.", "No shows in this category."][k] } else { "" };
        let note = if st.fallback[k] { "Nothing here matches your country or language filter, so everything is shown." } else { "" };
        let listing = Listing {
            cats,
            cat,
            cat_query: st.cat_query[k].as_str().into(),
            items: slint::ModelRc::new(Rows { cat: raw, idx, clean_titles: clean }),
            loading: st.loading[k],
            error: st.errors[k].as_str().into(),
            empty: empty.into(),
            filtered: st.filtered[k] && !st.fallback[k],
            note: note.into(),
        };
        let a = w.global::<App>();
        match k {
            0 => a.set_live(listing),
            1 => a.set_movies(listing),
            _ => a.set_shows(listing),
        }
        set_hero(&a, k, hero);
    }

    /// Hovering a poster makes it the page hero, as the old app did.
    fn feature(&self, p: Page, id: &str) {
        let Some(k) = kind_of_page(p).filter(|&k| k > 0) else { return };
        let Some(w) = self.w() else { return };
        let mut st = self.st.borrow_mut();
        if st.featured[k].as_deref() == Some(id) {
            return;
        }
        let clean = st.settings.clean_titles;
        let Some(hero) = st.find_kind(k, id).map(|e| views::hero_entry(e, clean)) else { return };
        st.featured[k] = Some(id.to_string());
        set_hero(&w.global::<App>(), k, hero);
    }

    fn rebuild_home(&self) {
        let Some(w) = self.w() else { return };
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        // Picked once the lists have landed, so the hero doesn't swap as each one arrives.
        let keep_spot = st.spotlight.as_ref().is_some_and(|(k, id)| st.find_kind(*k, id).is_some());
        if !keep_spot && !st.any_loading() {
            let mut vod_art: Vec<(usize, EntryRef<'_>)> = Vec::new();
            for k in [1usize, 2] {
                for i in st.shown_indices(k).take(24) {
                    if let Some(e) = st.raw[k].get(i as usize).filter(|e| e.logo().is_some()) {
                        vod_art.push((k, e));
                    }
                }
            }
            let mut favs_art: Vec<(usize, EntryRef<'_>)> = Vec::new();
            if !st.favorites.is_empty() {
                for k in [1usize, 2, 0] {
                    for id in &st.favorites {
                        if let Some(e) = st.raw[k].find(id).filter(|e| e.logo().is_some()) {
                            favs_art.push((k, e));
                            if favs_art.len() >= 24 {
                                break;
                            }
                        }
                    }
                    if favs_art.len() >= 24 {
                        break;
                    }
                }
            }
            let first_with_art = || {
                [1usize, 2, 0].into_iter().find_map(|k| {
                    st.shown_indices(k)
                        .filter_map(|i| st.raw[k].get(i as usize))
                        .find(|e| e.logo().is_some())
                        .map(|e| (k, e))
                })
            };
            let first_any = || {
                [1usize, 2, 0]
                    .into_iter()
                    .find_map(|k| st.shown_indices(k).next().and_then(|i| st.raw[k].get(i as usize)).map(|e| (k, e)))
            };
            let find_recent = |r: &Channel| {
                let k = r.kind as usize;
                st.find_kind(k, &r.id).map(|e| (k, e)).or_else(|| {
                    (0..3).find_map(|kk| st.raw[kk].find(&r.id).map(|e| (kk, e)))
                })
            };
            let pick = st
                .recent
                .iter()
                .filter_map(find_recent)
                .find(|(_, e)| e.logo().is_some())
                .or_else(|| pick_random(&vod_art).copied())
                .or_else(|| st.recent.iter().find_map(find_recent))
                .or_else(|| pick_random(&favs_art).copied())
                .or_else(first_with_art)
                .or_else(first_any);
            st.spotlight = pick.map(|(k, e)| (k, e.id_string()));
        }
        let clean = st.settings.clean_titles;
        let hero = st
            .spotlight
            .as_ref()
            .and_then(|(k, id)| st.find_kind(*k, id))
            .map(|e| views::hero_entry(e, clean))
            .unwrap_or_default();

        let take_items = |k: usize, n: usize| {
            model(
                st.shown_indices(k)
                    .take(n)
                    .filter_map(|i| st.raw[k].get(i as usize).map(|e| views::item_entry(e, clean)))
                    .collect::<Vec<_>>(),
            )
        };
        let grouped = |words: &[&str]| -> Vec<Item> {
            let cat_ok: Vec<bool> = st.raw[0]
                .categories
                .iter()
                .map(|c| words.iter().any(|w| filters::contains_ignore_case(&c.name, w)))
                .collect();
            let mut out = Vec::new();
            for i in st.shown_indices(0) {
                let Some(e) = st.raw[0].get(i as usize) else { continue };
                if e.cat_idx().is_some_and(|ci| cat_ok[ci]) {
                    out.push(views::item_entry(e, clean));
                    if out.len() >= 14 {
                        break;
                    }
                }
            }
            out
        };
        let rail = |title: &str, link: &str, page: Page, kind: i32, items: slint::ModelRc<Item>| Rail { title: title.into(), link: link.into(), page, kind, items };
        // Finished movies and episodes leave Continue Watching.
        let continuing: Vec<Item> = st
            .recent
            .iter()
            .filter(|c| !c.is_show() && !st.progress.get(&c.id).is_some_and(Progress::finished))
            .map(|r| {
                let base = st
                    .find_kind(r.kind as usize, &r.id)
                    .map(|e| views::item_entry(e, clean))
                    .unwrap_or_else(|| views::item(r, clean));
                Item { progress: st.watched(&r.id), continuing: true, ..base }
            })
            .take(14)
            .collect();
        let mut rails = Vec::new();
        if !continuing.is_empty() {
            rails.push(rail("Continue Watching", "", Page::Home, 0, model(continuing)));
        }
        if st.shown_len(1) > 0 {
            rails.push(rail("Movies", "See all", Page::Movies, 1, take_items(1, 16)));
        }
        if st.shown_len(2) > 0 {
            rails.push(rail("TV Shows", "See all", Page::Shows, 1, take_items(2, 16)));
        }
        if st.shown_len(0) > 0 {
            rails.push(rail("Live Now", "Open guide", Page::Live, 0, take_items(0, 16)));
        }
        for (title, words) in [("Sports", &["sport", "espn", "nfl", "nba"][..]), ("News", &["news", "cnn", "bbc", "fox"][..])] {
            let list = grouped(words);
            if !list.is_empty() {
                rails.push(rail(title, "Open guide", Page::Live, 0, model(list)));
            }
        }
        if st.recent.is_empty() && !st.favorites.is_empty() {
            let mut favs = Vec::new();
            for k in [1usize, 2, 0] {
                let mut idxs: Vec<usize> = st.favorites.iter().filter_map(|id| st.raw[k].find_idx(id)).collect();
                idxs.sort_unstable();
                for i in idxs {
                    if let Some(e) = st.raw[k].get(i) {
                        favs.push(views::item_entry(e, clean));
                        if favs.len() >= 14 {
                            break;
                        }
                    }
                }
                if favs.len() >= 14 {
                    break;
                }
            }
            if !favs.is_empty() {
                rails.push(rail("Your Favorites", "See all", Page::Favorites, 0, model(favs)));
            }
        }
        let note = if st.any_loading() {
            "Loading your playlist…".to_string()
        } else if let Some(e) = st.errors.iter().find(|e| !e.is_empty()) {
            e.clone()
        } else if st.filtered.iter().any(|f| *f) {
            "Nothing matches your country or language filter. Adjust it in Settings.".into()
        } else {
            "This source has no channels.".into()
        };
        let busy = match st.loading {
            [true, ..] => "Loading channels…",
            [_, true, true] => "Loading movies and shows…",
            [_, true, _] => "Loading movies…",
            [_, _, true] => "Loading shows…",
            _ => "",
        };
        let a = w.global::<App>();
        a.set_home_hero(hero);
        a.set_rails(model(rails));
        a.set_home_note(note.into());
        a.set_busy(busy.into());
    }

    fn rebuild_favorites(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let clean = st.settings.clean_titles;
        let active_id = st.active.as_ref().map(|s| s.id.as_str());
        let source_name = |sid: &str| {
            st.sources.iter().find(|s| s.id == sid).map(|s| s.name.as_str()).unwrap_or("Saved")
        };
        // Favorites ignore the country/language filter and include saved items from other sources.
        let mut live = Vec::new();
        let mut vod = Vec::new();
        let mut seen = HashSet::new();
        for k in 0..3 {
            let mut idxs: Vec<usize> = st.favorites.iter().filter_map(|id| st.raw[k].find_idx(id)).collect();
            idxs.sort_unstable();
            for i in idxs {
                if let Some(e) = st.raw[k].get(i) {
                    let item = views::item_entry(e, clean);
                    seen.insert(item.id.to_string());
                    if k == 0 { live.push(item); } else { vod.push(item); }
                }
            }
        }
        // Include favorites saved from non-active sources (with a source badge).
        for id in &st.favorites {
            if seen.contains(id.as_str()) {
                continue;
            }
            if let Some(ch) = st.favorite_items.get(id)
                && st.sources.iter().any(|s| s.id == ch.source_id)
            {
                let mut item = views::item(ch, clean);
                if active_id != Some(ch.source_id.as_str()) {
                    item.source_tag = source_name(&ch.source_id).into();
                }
                if ch.kind == StreamKind::Live { live.push(item); } else { vod.push(item); }
            }
        }
        sort_items(&mut live, st.sort);
        sort_items(&mut vod, st.sort);
        let a = w.global::<App>();
        a.set_fav_live(model(live));
        a.set_fav_vod(model(vod));
    }

    fn rebuild_search(&self) {
        // Per kind, so a flood of channels doesn't hide every movie.
        const CAP: usize = 60;
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let clean = st.settings.clean_titles;
        let q = st.query.trim().to_lowercase();
        let mut found: [(Vec<Item>, usize); 3] = Default::default();
        if !q.is_empty() {
            for k in 0..3 {
                let raw = &st.raw[k];
                let cat_hit: Vec<bool> = raw.categories.iter().map(|c| filters::contains_ignore_case(&c.name, &q)).collect();
                for i in st.shown_indices(k) {
                    let Some(e) = raw.get(i as usize) else { continue };
                    let hit = e.cat_idx().is_some_and(|ci| cat_hit[ci]) || filters::contains_ignore_case(e.name(), &q);
                    if hit {
                        found[k].1 += 1;
                        if found[k].0.len() < CAP {
                            found[k].0.push(views::item_entry(e, clean));
                        }
                    }
                }
            }
        }
        let [(mut live, nl), (movies, nm), (shows, ns)] = found;
        let mut vod = [movies, shows].concat();
        sort_items(&mut live, st.sort);
        sort_items(&mut vod, st.sort);
        let plural = |n: usize, one: &str, many: &str| format!("{} {}", count(n), if n == 1 { one } else { many });
        let parts: Vec<String> = [(nl, "channel", "channels"), (nm, "movie", "movies"), (ns, "show", "shows")]
            .into_iter()
            .filter(|(n, ..)| *n > 0)
            .map(|(n, one, many)| plural(n, one, many))
            .collect();
        let note = if q.is_empty() {
            "Start typing to search across live TV, movies, and shows.".to_string()
        } else if parts.is_empty() {
            format!("Nothing matches “{}”.", st.query.trim())
        } else if [nl, nm, ns].iter().any(|n| *n > CAP) {
            format!("{} · showing the first {CAP} of each", parts.join(" · "))
        } else {
            parts.join(" · ")
        };
        let a = w.global::<App>();
        a.set_found_live(model(live));
        a.set_found_vod(model(vod));
        a.set_found_note(note.into());
    }

    fn rebuild_series(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let view = match &st.series {
            None => Series::default(),
            Some(s) => {
                let info = s.info.as_ref();
                let show = &s.show;
                let mut meta: Vec<String> = Vec::new();
                meta.extend(info.and_then(|i| i.release_date.clone()).or(show.release_date.clone()).filter(|d| d.len() >= 4).map(|d| d[..4].to_string()));
                meta.extend(info.and_then(|i| i.genre.clone()).filter(|g| !g.trim().is_empty()));
                let r = views::rating(&info.and_then(|i| i.rating.clone()).or(show.rating.clone()));
                if !r.is_empty() {
                    meta.push(format!("★ {r}"));
                }
                if !s.seasons.is_empty() {
                    meta.push(if s.seasons.len() == 1 { "1 season".into() } else { format!("{} seasons", s.seasons.len()) });
                }
                let cover = info.and_then(|i| i.cover.clone()).or(show.logo.clone()).unwrap_or_default();
                let show_name = info.map_or("", |i| i.name.as_str());
                let episodes = s
                    .seasons
                    .get(s.season)
                    .and_then(|(n, _)| info?.episodes.get(n))
                    .map(|list| {
                        list.iter()
                            .map(|e| crate::Episode {
                                id: e.channel.id.as_str().into(),
                                title: match (e.episode_num > 0, views::episode_title(show_name, &e.channel.name)) {
                                    (true, Some(t)) => format!("{} · {t}", e.episode_num),
                                    (true, None) => format!("Episode {}", e.episode_num),
                                    (false, t) => t.unwrap_or_else(|| e.channel.name.clone()),
                                }
                                .into(),
                                sub: e.duration_secs.filter(|d| *d > 0).map(|d| format!("{} min", (d + 59) / 60)).unwrap_or_default().into(),
                                plot: e.plot.as_deref().unwrap_or_default().into(),
                                art: e.image.as_deref().unwrap_or(&cover).into(),
                                progress: st.watched(&e.channel.id),
                                watched: st.progress.get(&e.channel.id).is_some_and(Progress::finished),
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let order: Vec<&Episode> = info.map(|i| s.seasons.iter().filter_map(|(n, _)| i.episodes.get(n)).flatten().collect()).unwrap_or_default();
                let up = next_up(&order, &st.progress);
                let clean = st.settings.clean_titles;
                let (cta, cta_id) = match up {
                    Some((i, resume)) => {
                        let e = order[i];
                        let verb = if resume && st.settings.resume_playback { "Resume" } else { "Play" };
                        let label = if e.episode_num > 0 { format!("{verb} S{} · E{}", e.season, e.episode_num) } else { verb.to_string() };
                        (label, e.channel.id.clone())
                    }
                    None => ("Play".into(), String::new()),
                };
                let mut item = views::item(show, clean);
                if let Some(name) = info.map(|i| views::display_title(&i.name, false, clean)).filter(|n| !n.is_empty()) {
                    item.title = name.into();
                }
                Series {
                    open: true,
                    item,
                    meta: meta.join("  ·  ").into(),
                    plot: info.and_then(|i| i.plot.clone()).or(show.plot.clone()).unwrap_or_default().trim().into(),
                    art: cover.as_str().into(),
                    seasons: model(s.seasons.iter().map(|(_, l)| SharedString::from(l.as_str())).collect()),
                    season: s.season as i32,
                    episodes: model(episodes),
                    cta: cta.into(),
                    cta_id: cta_id.into(),
                    loading: s.loading,
                    error: s.error.as_str().into(),
                }
            }
        };
        w.global::<App>().set_series(view);
    }

    fn rebuild_movie(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let view = match &st.movie {
            None => Movie::default(),
            Some(m) => {
                let info = m.info.clone().unwrap_or_default();
                let ch = &m.movie;
                let mut meta: Vec<String> = Vec::new();
                let date = info.release_date.clone().or(ch.release_date.clone());
                meta.extend(date.filter(|d| d.len() >= 4 && d[..4].chars().all(|c| c.is_ascii_digit())).map(|d| d[..4].to_string()));
                meta.extend(info.genre.clone());
                if let Some(d) = info.duration_secs {
                    let min = (d + 59) / 60;
                    meta.push(if min >= 60 { format!("{} h {} min", min / 60, min % 60) } else { format!("{min} min") });
                }
                let r = views::rating(&info.rating.clone().or(ch.rating.clone()));
                if !r.is_empty() {
                    meta.push(format!("★ {r}"));
                }
                let credits: Vec<String> = [("Starring", &info.cast), ("Director", &info.director)]
                    .into_iter()
                    .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}: {v}")))
                    .collect();
                let resume = if st.settings.resume_playback {
                    st.progress.get(&ch.id).and_then(Progress::resume_at)
                } else {
                    None
                };
                let watched = st.progress.get(&ch.id).is_some_and(Progress::finished);
                let mut item = views::item(ch, st.settings.clean_titles);
                item.progress = st.watched(&ch.id);
                item.watched = watched;
                Movie {
                    open: true,
                    item,
                    meta: meta.join("  ·  ").into(),
                    plot: info.plot.or(ch.plot.clone()).unwrap_or_default().trim().into(),
                    credits: credits.join("\n").into(),
                    art: info.poster.or(ch.logo.clone()).unwrap_or_default().into(),
                    cta: resume.map_or("Play".to_string(), |t| format!("Resume from {}", views::clock(t))).into(),
                    resume: resume.is_some(),
                    watched,
                    progress: st.watched(&ch.id),
                    loading: m.loading,
                }
            }
        };
        w.global::<App>().set_movie(view);
    }

    fn render_sources(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let active_id = st.active.as_ref().map(|a| a.id.as_str());
        let rows: Vec<SourceRow> = st
            .sources
            .iter()
            .map(|s| {
                let (kind, sub, needs) = match &s.spec {
                    SourceSpec::Xtream { server_url, username, password, .. } => ("X", format!("{server_url} · {username}"), password.is_empty()),
                    SourceSpec::M3uUrl { url, .. } => ("M3U", url.clone(), false),
                    SourceSpec::M3uFile { file_path, .. } => ("FILE", file_path.clone(), false),
                };
                let (status, ok, busy) = st.status.get(&s.id).cloned().unwrap_or_default();
                let warn = if self.store.password_in_file(&s.id) {
                    "No system keyring was available, so this password is saved in Play It Up's settings file on this computer."
                } else {
                    ""
                };
                SourceRow {
                    id: s.id.as_str().into(),
                    name: s.name.as_str().into(),
                    kind: kind.into(),
                    sub: sub.into(),
                    status: status.into(),
                    ok,
                    busy,
                    active: active_id == Some(s.id.as_str()),
                    needs_password: needs,
                    warn: warn.into(),
                }
            })
            .collect();
        w.global::<Prefs>().set_sources(model(rows));
    }

    fn render_prefs(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let p = w.global::<Prefs>();
        let s = &st.settings;
        p.set_version(VERSION.into());
        // Playback
        p.set_subtitles(match s.subtitles {
            SubtitleMode::Off => 0,
            SubtitleMode::Auto => 1,
        });
        p.set_subtitle_size(match s.subtitle_size {
            SubtitleSize::Small => 0,
            SubtitleSize::Normal => 1,
            SubtitleSize::Large => 2,
            SubtitleSize::ExtraLarge => 3,
        });
        p.set_audio_lang(s.audio_lang.as_str().into());
        p.set_sub_lang(s.sub_lang.as_str().into());
        p.set_volume(s.default_volume as i32);
        p.set_remember_volume(s.remember_volume);
        p.set_start_fullscreen(s.start_fullscreen);
        p.set_seek_step(seek_step_index(s.seek_secs));
        p.set_resume_playback(s.resume_playback);
        p.set_autoplay_next(s.autoplay_next);
        p.set_live_format(match s.live_format {
            LiveFormat::Hls => 0,
            LiveFormat::Ts => 1,
        });
        p.set_live_auto_reconnect(s.live_auto_reconnect);
        w.global::<crate::Player>().set_seek_step(s.seek_secs.clamp(1, 300) as i32);
        // Interface
        p.set_start_page(match s.start_page {
            StartPage::Home => 0,
            StartPage::Live => 1,
            StartPage::Movies => 2,
            StartPage::Shows => 3,
            StartPage::Favorites => 4,
        });
        p.set_default_live_grid(s.default_live_grid);
        p.set_default_sort(s.default_sort.to_i32());
        p.set_clock_24h(s.clock_24h);
        p.set_clean_titles(s.clean_titles);
        p.set_hide_adult(s.hide_adult);
        let active_prefix = st.active.as_ref().map(|a| format!("{}:", a.id));
        let hidden_for_active: Vec<Opt> = s
            .hidden_categories
            .iter()
            .filter_map(|h| {
                let label = match active_prefix.as_deref() {
                    Some(p) => h.strip_prefix(p)?,
                    None => h.as_str(),
                };
                Some(Opt { code: h.as_str().into(), label: label.into(), on: true })
            })
            .collect();
        p.set_hidden_categories(model(hidden_for_active));
        // Player engine
        p.set_hwdec(match s.hardware_decoding {
            Hwdec::Auto => 0,
            Hwdec::Yes => 1,
            Hwdec::No => 2,
        });
        p.set_deinterlace(match s.deinterlace {
            Deinterlace::Auto => 0,
            Deinterlace::Yes => 1,
            Deinterlace::No => 2,
        });
        p.set_video_fit(match s.video_fit {
            VideoFit::Fit => 0,
            VideoFit::Fill => 1,
            VideoFit::Stretch => 2,
        });
        p.set_cache_mode(cache_mode_index(s.cache, s.cache_secs));
        p.set_own_window(s.own_window);
        p.set_libmpv_path(s.libmpv_path.as_deref().unwrap_or_default().into());
        p.set_extra_args(player::mpv::format_extra_args(&s.extra_args).into());
        p.set_extra_args_note(if st.mpv_restart_pending {
            "Extra options will apply after playback stops.".into()
        } else {
            "".into()
        });
        // Updates & data
        p.set_auto_update_check(s.auto_update_check);
        p.set_data_status(st.data_status.as_str().into());
        let opts = |list: &[FilterOption], on: &[String]| {
            model(list.iter().map(|o| Opt { code: o.code.into(), label: o.label.into(), on: on.iter().any(|c| c == o.code) }).collect::<Vec<_>>())
        };
        p.set_countries(opts(COUNTRY_OPTIONS, &s.country_filter));
        p.set_languages(opts(LANGUAGE_OPTIONS, &s.language_filter));
        let (nc, nl) = (s.country_filter.len(), s.language_filter.len());
        p.set_filter_summary(if nc + nl == 0 {
            "".into()
        } else {
            format!("{nc} {}, {nl} {}", if nc == 1 { "country" } else { "countries" }, if nl == 1 { "language" } else { "languages" }).into()
        });
        match &st.libmpv {
            None => {
                p.set_libmpv_ok(true);
                p.set_libmpv_status("Looking for libmpv…".into());
            }
            Some(Ok(found)) => {
                p.set_libmpv_ok(true);
                let restart = if s.libmpv_path != st.started_libmpv { " Restart Play It Up to switch to it." } else { "" };
                p.set_libmpv_status(format!("{found}{restart}").into());
            }
            Some(Err(e)) => {
                p.set_libmpv_ok(false);
                p.set_libmpv_status(e.as_str().into());
            }
        }
        p.set_libmpv_help(libmpv_help().into());
        let u = &st.update;
        p.set_update(if updater::can_self_update() {
            UpdateView { state: u.state, message: u.message.as_str().into(), version: u.version.as_str().into(), notes: u.notes.as_str().into(), progress: u.progress }
        } else {
            UpdateView {
                state: 5,
                message: "This copy can't update itself; in-app updates work in the Windows installer and the Linux AppImage.".into(),
                ..Default::default()
            }
        });
    }
}

fn filter_kind(st: &mut State, k: usize) {
    let raw = &st.raw[k];
    let filtered = filters::apply_content_filter(raw, &st.settings.country_filter, &st.settings.language_filter);
    st.filtered[k] = filtered.is_some();
    // Movie and show categories often name no country or language; an empty page helps no one.
    st.fallback[k] = k > 0 && filtered.as_ref().is_some_and(|f| f.indices.is_empty()) && !raw.is_empty();
    let base = match filtered {
        Some(f) if !st.fallback[k] => Some(f),
        _ => None,
    };
    let source_id = st.active.as_ref().map_or("", |s| s.id.as_str());
    let final_filter = filters::apply_hidden_filter(raw, base, source_id, st.settings.hide_adult, &st.settings.hidden_categories);
    st.shown[k] = match final_filter {
        Some(f) => Shown {
            indices: Some(Arc::new(f.indices)),
            categories: Some(f.categories),
        },
        None => Shown::default(),
    };
}

fn toggle(list: &mut Vec<String>, code: &str) {
    if let Some(i) = list.iter().position(|c| c == code) {
        list.remove(i);
    } else {
        list.push(code.to_string());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn helpers() {
        assert_eq!(super::count(1284), "1,284");
        assert_eq!(super::count(12), "12");
        assert_eq!(super::count(1_000_000), "1,000,000");
        assert_eq!(super::plain_text("<p>Fixes &amp; <b>speed</b></p>\n<ul><li>one</li></ul>"), "Fixes &  speed\none");
        assert!(super::Ctl::validate("xtream", "", "u", "").is_err());
        assert!(super::Ctl::validate("xtream", "http://a.b:8080", " ", "").is_err());
        assert!(super::Ctl::validate("xtream", "http://a.b:8080", "u", "").is_ok());
        assert!(super::Ctl::validate("m3u", "", "", "not a url").is_err());
        assert!(super::Ctl::validate("file", "", "", "/home/me/list.m3u").is_ok());
        assert_eq!(super::around(3, 2), 0..3);
        assert_eq!(super::around(20, 0), 0..6);
        assert_eq!(super::around(20, 10), 9..15);
        assert_eq!(super::around(20, 19), 14..20);
    }

    #[test]
    fn next_episode_to_play() {
        use crate::core::model::{Channel, Episode, Progress, StreamKind};
        let ep = |n: i64| Episode {
            channel: Channel {
                id: format!("s:ep:{n}"),
                source_id: "s".into(),
                provider_id: n.to_string(),
                kind: StreamKind::Series,
                name: String::new(),
                logo: None,
                group: None,
                group_id: None,
                url: String::new(),
                epg_channel_id: None,
                number: None,
                catchup_days: None,
                rating: None,
                release_date: None,
                plot: None,
                container_extension: None,
            },
            season: 1,
            episode_num: n,
            image: None,
            plot: None,
            duration_secs: None,
        };
        let eps = [ep(1), ep(2), ep(3)];
        let order: Vec<&Episode> = eps.iter().collect();
        let mut p = std::collections::HashMap::new();
        assert_eq!(super::next_up(&order, &p), Some((0, false)));
        p.insert("s:ep:1".to_string(), Progress { pos: 100.0, dur: 100.0, at: 1 });
        assert_eq!(super::next_up(&order, &p), Some((1, false)));
        p.insert("s:ep:2".to_string(), Progress { pos: 40.0, dur: 100.0, at: 2 });
        assert_eq!(super::next_up(&order, &p), Some((1, true)));
        p.insert("s:ep:3".to_string(), Progress { pos: 100.0, dur: 100.0, at: 3 });
        assert_eq!(super::next_up(&order, &p), Some((0, false)));
        assert_eq!(super::next_up(&[], &p), None);
    }
}
