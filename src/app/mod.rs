//! The controller: UI-thread state, blocking work on threads, and rebuilding
//! the Slint view models whenever state changes.

mod images;
mod lazy;
mod views;

pub use views::{clock, model};

use crate::core::catalog::Catalogs;
use crate::core::filters::{self, FilterOption, COUNTRY_OPTIONS, LANGUAGE_OPTIONS};
use crate::core::model::*;
use crate::core::store::Store;
use crate::core::updater::{self, UpdateCheck};
use crate::player::{self, Player};
use crate::{App, AppWindow, Cat, Hero, Item, Listing, Opt, Page, Prefs, Rail, Series, SourceRow, UpdateView, Win};
use lazy::Lazy;
use slint::{ComponentHandle, SharedString};
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use views::now_ms;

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
    std::thread::spawn(move || {
        // Opening the store can wait on the OS keyring (an unlock prompt), so not on the UI thread.
        let store = Store::open();
        let catalogs = Catalogs::new(store.clone());
        let _ = weak.upgrade_in_event_loop(move |w| Ctl::attach(&w, store, catalogs));
    });
    win.run()?;
    // A downloaded update the user didn't install goes in on quit, without restarting the app.
    with(|c| {
        if let Some(path) = c.st.borrow_mut().update.path.take() {
            let _ = updater::install(&path, false);
        }
    });
    Ok(())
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

#[derive(Default)]
struct UpdateState {
    state: i32,
    message: String,
    version: String,
    notes: String,
    url: String,
    name: String,
    path: Option<PathBuf>,
    progress: f32,
}

#[derive(Default)]
struct State {
    sources: Vec<Source>,
    active: Option<Source>,
    /// Bumped when the active source changes, so late results for the old one are dropped.
    generation: u64,
    raw: [Catalog; 3],
    /// After the country/language filter.
    shown: [Catalog; 3],
    filtered: bool,
    loading: [bool; 3],
    errors: [String; 3],
    /// id -> (kind, position) in `raw`.
    index: HashMap<String, (usize, usize)>,
    /// Selected category per kind ("" = all) and the ids behind the listed pills.
    cats: [String; 3],
    cat_ids: [Vec<String>; 3],
    sort: i32,
    favorites: HashSet<String>,
    recent: Vec<Channel>,
    settings: Settings,
    query: String,
    spotlight: Option<String>,
    featured: [Option<String>; 3],
    series: Option<SeriesState>,
    /// Per source: (message, ok, busy).
    status: HashMap<String, (String, bool, bool)>,
    update: UpdateState,
    /// The live list as shown, for previous/next channel.
    live_ids: Vec<String>,
    libmpv: Option<Result<String, String>>,
    started_libmpv: Option<String>,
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

/// The top bar's Sort: 0 keeps the provider's order, 1 A–Z, 2 Z–A.
fn sort_items(items: &mut [Item], sort: i32) {
    match sort {
        1 => items.sort_by_cached_key(|i| i.title.to_lowercase()),
        2 => items.sort_by_cached_key(|i| std::cmp::Reverse(i.title.to_lowercase())),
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
        let epg = Lazy::new(4, 3000, move |ch: Channel| Some(cats.epg(&ch, 8)), Rc::new, bump(&weak, |a| a.get_epg_epoch(), |a, v| a.set_epg_epoch(v)));
        let settings = store.settings();
        let st = State {
            favorites: store.favorites().into_iter().collect(),
            recent: store.recent(),
            started_libmpv: settings.libmpv_path.clone(),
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
        ctl.tick();
        ctl.timers[0].start(slint::TimerMode::Repeated, std::time::Duration::from_secs(15), || with(|c| c.tick()));
        // Guide data goes stale as programmes end; ask again every ten minutes.
        ctl.timers[1].start(slint::TimerMode::Repeated, std::time::Duration::from_secs(600), || {
            with(|c| {
                c.epg.clear();
                c.bump_epg();
            })
        });
        ctl.refresh_sources();
        ctl.render_prefs();
        ctl.probe_libmpv();
        if updater::can_self_update() {
            ctl.check_update(true);
        }
        w.global::<App>().set_ready(true);
    }

    fn w(&self) -> Option<AppWindow> {
        self.win.upgrade()
    }

    fn bump_epg(&self) {
        if let Some(w) = self.w() {
            let a = w.global::<App>();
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
                out = views::programs(&c.epg_for(&id), views::guide_start(now), now);
            });
            model(out)
        });
        a.on_now_on(|id, _, _| {
            let mut out = crate::NowInfo { progress: -1.0, ..Default::default() };
            with(|c| out = views::now_info(&c.epg_for(&id), now_ms()));
            out
        });
        a.on_is_fav(|id, _| {
            let mut on = false;
            with(|c| on = c.st.borrow().favorites.contains(id.as_str()));
            on
        });
        a.on_navigate(|p| with(|c| c.navigate(p)));
        a.on_activate(|it| with(|c| c.activate(&it.id)));
        a.on_toggle_fav(|id| with(|c| c.toggle_fav(&id)));
        a.on_cycle_sort(|| {
            with(|c| {
                let sort = {
                    let mut st = c.st.borrow_mut();
                    st.sort = (st.sort + 1) % 3;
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
        a.on_play_episode(|id| {
            with(|c| {
                let ch = c.st.borrow().series.as_ref().and_then(|s| {
                    let info = s.info.as_ref()?;
                    let ep = info.episodes.values().flatten().find(|e| e.channel.id == id.as_str())?;
                    let mut ch = ep.channel.clone();
                    let title = views::episode_title(&info.name, &ch.name);
                    ch.name = if ep.episode_num > 0 { format!("S{} · E{} · {title}", ep.season, ep.episode_num) } else { title };
                    if ch.logo.is_none() {
                        ch.logo = ep.image.clone().or_else(|| info.cover.clone()).or_else(|| s.show.logo.clone());
                    }
                    Some(ch)
                });
                if let Some(ch) = ch {
                    c.play(ch);
                }
            })
        });

        let p = w.global::<crate::Player>();
        p.on_toggle(|| with(|c| c.player.toggle()));
        p.on_stop(|| with(|c| c.player.stop()));
        // The playing item is always in recents, so activate can find it again.
        p.on_retry(|| with(|c| {
            if let Some(id) = c.w().map(|w| w.global::<crate::Player>().get_item().id) {
                c.activate(&id);
            }
        }));
        p.on_seek(|v| with(|c| c.player.seek(v)));
        p.on_seek_by(|v| with(|c| c.player.seek_by(v)));
        p.on_set_volume(|v| with(|c| c.player.set_volume(v)));
        p.on_toggle_mute(|| with(|c| c.player.toggle_mute()));
        p.on_set_fullscreen(|on| with(|c| c.player.set_fullscreen(on)));
        p.on_minimize(|| {
            with(|c| {
                c.player.set_fullscreen(false);
                if let Some(w) = c.w() {
                    w.global::<crate::Player>().set_mini(true);
                }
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
        s.on_add_source(|kind, name, server, user, pass, url, epg| with(|c| c.add_source(&kind, &name, &server, &user, &pass, &url, &epg)));
        s.on_test_source(|id| with(|c| c.test_source(id.to_string())));
        s.on_refresh_source(|id| with(|c| c.refresh_source(id.to_string())));
        s.on_remove_source(|id| with(|c| c.remove_source(&id)));
        s.on_set_password(|id, pw| with(|c| c.set_password(id.to_string(), pw.to_string())));
        s.on_set_hwdec(|i| {
            with(|c| {
                c.edit_settings(|s| s.hardware_decoding = [Hwdec::Auto, Hwdec::Yes, Hwdec::No][i.clamp(0, 2) as usize]);
            })
        });
        s.on_set_cache(|on| with(|c| c.edit_settings(|s| s.cache = on)));
        s.on_set_own_window(|on| {
            with(|c| {
                c.edit_settings(|s| s.own_window = on);
                // The video output is fixed when mpv starts, so start a new one.
                c.player.stop();
                c.player.start(&c.st.borrow().settings, |e| ui(move |c| c.on_player_event(e)));
            })
        });
        s.on_set_volume(|v| with(|c| c.edit_settings(|s| s.default_volume = v.clamp(0, 100) as u8)));
        s.on_set_libmpv_path(|p| {
            with(|c| {
                c.edit_settings(|s| s.libmpv_path = Some(p.trim().to_string()).filter(|p| !p.is_empty()));
                c.probe_libmpv();
            })
        });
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

    fn lookup(&self, id: &str) -> Option<Channel> {
        let st = self.st.borrow();
        if let Some(&(k, i)) = st.index.get(id) {
            return st.raw[k].channels.get(i).cloned();
        }
        if let Some(ch) = st.recent.iter().find(|c| c.id == id) {
            return Some(ch.clone());
        }
        let info = st.series.as_ref()?.info.as_ref()?;
        info.episodes.values().flatten().find(|e| e.channel.id == id).map(|e| e.channel.clone())
    }

    /// Guide entries for a live channel of the active Xtream source (empty otherwise).
    fn epg_for(&self, id: &str) -> Rc<Vec<EpgEntry>> {
        if id.is_empty() {
            return Rc::default();
        }
        let input = || {
            let st = self.st.borrow();
            if !st.active.as_ref().is_some_and(Source::is_xtream) {
                return None;
            }
            let &(k, i) = st.index.get(id)?;
            (k == 0).then(|| st.raw[0].channels.get(i).cloned()).flatten()
        };
        self.epg.get(id, input).unwrap_or_default()
    }

    // ---- navigation & playback ----

    fn navigate(&self, p: Page) {
        let Some(w) = self.w() else { return };
        if self.st.borrow_mut().series.take().is_some() {
            self.rebuild_series();
        }
        let a = w.global::<App>();
        a.set_page(p);
        if p == Page::Settings && !a.get_update_nudge().is_empty() {
            a.set_update_nudge("".into());
        }
    }

    fn activate(&self, id: &str) {
        let Some(ch) = self.lookup(id) else { return };
        if ch.is_show() { self.open_series(ch) } else { self.play(ch) }
    }

    fn play(&self, ch: Channel) {
        if ch.url.is_empty() {
            return;
        }
        self.store.push_recent(ch.clone());
        self.st.borrow_mut().recent = self.store.recent();
        let live = ch.kind == StreamKind::Live;
        self.player.play(views::item(&ch), &ch.url, live);
        if let Some(w) = self.w() {
            w.global::<crate::Player>().set_strip(model(if live { self.strip(&ch.id) } else { Vec::new() }));
            w.invoke_focus_keys();
        }
        self.rebuild_home();
    }

    /// Six channels from the current live list, starting just before the playing one.
    fn strip(&self, id: &str) -> Vec<Item> {
        let ids = self.st.borrow().live_ids.clone();
        let at = ids.iter().position(|i| i == id).unwrap_or(0);
        let from = at.saturating_sub(1).min(ids.len().saturating_sub(6));
        ids[from..(from + 6).min(ids.len())].iter().filter_map(|i| self.lookup(i)).map(|c| views::item(&c)).collect()
    }

    fn step(&self, d: i32) {
        let Some(w) = self.w() else { return };
        let current = w.global::<crate::Player>().get_item().id;
        let next = {
            let st = self.st.borrow();
            let ids = &st.live_ids;
            let Some(at) = ids.iter().position(|i| *i == current.as_str()) else { return };
            ids[(at as i64 + d as i64).rem_euclid(ids.len() as i64) as usize].clone()
        };
        if let Some(ch) = self.lookup(&next) {
            self.play(ch);
        }
    }

    fn on_player_event(&self, e: player::Event) {
        if self.player.handle(e) {
            // A movie or episode played to the end.
            self.player.stop();
        }
    }

    fn toggle_fav(&self, id: &str) {
        let on = self.store.toggle_favorite(id);
        {
            let mut st = self.st.borrow_mut();
            if on {
                st.favorites.insert(id.to_string());
            } else {
                st.favorites.remove(id);
            }
        }
        if let Some(w) = self.w() {
            let a = w.global::<App>();
            a.set_fav_epoch(a.get_fav_epoch() + 1);
        }
        self.rebuild_favorites();
        self.rebuild_home();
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
        let first = sources.first().cloned();
        let changed = {
            let mut st = self.st.borrow_mut();
            let changed = st.active.as_ref().map(|s| (&s.id, &s.spec)) != first.as_ref().map(|s| (&s.id, &s.spec));
            st.sources = sources;
            if changed {
                st.generation += 1;
                st.active = first;
                st.raw = Default::default();
                st.shown = Default::default();
                st.index.clear();
                st.errors = Default::default();
                st.cats = Default::default();
                st.spotlight = None;
                st.featured = Default::default();
            }
            changed
        };
        if let Some(w) = self.w() {
            let st = self.st.borrow();
            let a = w.global::<App>();
            a.set_has_sources(!st.sources.is_empty());
            a.set_has_xtream(st.active.as_ref().is_some_and(Source::is_xtream));
        }
        self.render_sources();
        if changed {
            self.epg.clear();
            self.rebuild_all();
            self.load(0, false, true);
        }
    }

    /// Load one list of the active source; live first, then movies and series alongside.
    fn load(&self, k: usize, force: bool, then_vod: bool) {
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
            ui(move |c| c.loaded(k, generation, res, force, then_vod));
        });
    }

    fn loaded(&self, k: usize, generation: u64, res: Result<Catalog, String>, force: bool, then_vod: bool) {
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
            if k > 0 {
                st.spotlight = None;
            }
            let st = &mut *st;
            st.index.retain(|_, (kind, _)| *kind != k);
            for (i, ch) in st.raw[k].channels.iter().enumerate() {
                st.index.insert(ch.id.clone(), (k, i));
            }
        }
        if then_vod {
            self.load(1, force, false);
            self.load(2, force, false);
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
        } else if !valid(url) {
            return Err("Enter the playlist URL, like https://example.com/playlist.m3u.");
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn add_source(&self, kind: &str, name: &str, server: &str, user: &str, pass: &str, url: &str, epg: &str) {
        let Some(w) = self.w() else { return };
        let prefs = w.global::<Prefs>();
        if let Err(e) = Self::validate(kind, server, user, url) {
            prefs.set_form_error(e.into());
            return;
        }
        let epg_url = Some(epg.trim().to_string()).filter(|e| !e.is_empty());
        let (spec, fallback) = if kind == "xtream" {
            let server = server.trim().trim_end_matches('/').to_string();
            let fallback = format!("{} @ {server}", user.trim());
            (SourceSpec::Xtream { server_url: server, username: user.trim().into(), password: pass.into(), epg_url }, fallback)
        } else {
            (SourceSpec::M3uUrl { url: url.trim().into(), epg_url, user_agent: None }, url.trim().to_string())
        };
        let name = if name.trim().is_empty() { fallback } else { name.trim().to_string() };
        prefs.set_form_error("".into());
        prefs.set_saving(true);
        let store = self.store.clone();
        std::thread::spawn(move || {
            let res = store.add_source(SourceInput { name, spec });
            ui(move |c| {
                if let Some(w) = c.w() {
                    let prefs = w.global::<Prefs>();
                    prefs.set_saving(false);
                    if let Err(e) = &res {
                        prefs.set_form_error(e.as_str().into());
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
                    c.epg.clear();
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
                        Ok(UpdateCheck::Available { version, notes, asset_url, asset_name }) => {
                            u.state = 2;
                            u.message = format!("Version {version} is available.");
                            u.notes = plain_text(&notes);
                            (u.version, u.url, u.name) = (version, asset_url, asset_name);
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
        let (url, name) = {
            let mut st = self.st.borrow_mut();
            st.update.state = 3;
            st.update.progress = 0.0;
            st.update.message = "Downloading…".into();
            (st.update.url.clone(), st.update.name.clone())
        };
        self.render_prefs();
        std::thread::spawn(move || {
            let mut last = 0.0f32;
            let res = updater::download(&url, &name, &mut |done, total| {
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
        let Some(w) = self.w() else { return };
        let a = w.global::<App>();
        let now = now_ms();
        let minute = (now / 60_000) as i32;
        if a.get_clock() == minute {
            return;
        }
        let start = views::guide_start(now);
        a.set_clock(minute);
        a.set_guide_times(model(views::guide_times(start)));
        a.set_guide_now((now - start) as f32 / views::GUIDE_SPAN_MS as f32);
        a.set_guide_now_text(views::hhmm(now).into());
    }

    fn rebuild_all(&self) {
        (0..3).for_each(|k| self.rebuild_listing(k));
        self.rebuild_home();
        self.rebuild_favorites();
        self.rebuild_search();
        self.rebuild_series();
    }

    fn rebuild_listing(&self, k: usize) {
        let Some(w) = self.w() else { return };
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let shown = &st.shown[k];
        let sel = st.cats[k].clone();
        let mut chans: Vec<&Channel> = shown
            .channels
            .iter()
            .filter(|c| sel.is_empty() || c.group_id.as_deref() == Some(&sel) || c.group.as_deref() == Some(&sel))
            .collect();
        match st.sort {
            1 => chans.sort_by_cached_key(|c| c.name.to_lowercase()),
            2 => chans.sort_by_cached_key(|c| std::cmp::Reverse(c.name.to_lowercase())),
            _ => {}
        }
        let mut cats = vec![Cat { id: "".into(), name: ["All Channels", "All Movies", "All Shows"][k].into(), count: count(shown.channels.len()).into() }];
        cats.extend(shown.categories.iter().filter(|c| k == 0 || c.count > 0).map(|c| Cat {
            id: c.id.as_str().into(),
            name: c.name.as_str().into(),
            count: count(c.count).into(),
        }));
        st.cat_ids[k] = cats.iter().map(|c| c.id.to_string()).collect();
        let cat = cats.iter().position(|c| c.id == sel.as_str()).unwrap_or(0) as i32;
        let hero = if k == 0 {
            Hero::default()
        } else {
            // A random title with art from the top of the list, kept until it leaves the list.
            let keep = st.featured[k].as_ref().is_some_and(|id| shown.channels.iter().any(|c| &c.id == id));
            if !keep {
                let with_art: Vec<&Channel> = shown.channels.iter().take(12).filter(|c| c.logo.is_some()).collect();
                let pool: Vec<&Channel> = if with_art.is_empty() { shown.channels.iter().take(12).collect() } else { with_art };
                st.featured[k] = pick_random(&pool).map(|c| c.id.clone());
            }
            st.featured[k].as_ref().and_then(|id| shown.channels.iter().find(|c| &c.id == id)).map(views::hero).unwrap_or_default()
        };
        let items: Vec<Item> = chans.iter().map(|c| views::item(c)).collect();
        if k == 0 {
            st.live_ids = chans.iter().map(|c| c.id.clone()).collect();
        }
        let empty = if items.is_empty() { ["No channels in this category.", "No movies in this category.", "No shows in this category."][k] } else { "" };
        let listing = Listing {
            cats: model(cats),
            cat,
            items: model(items),
            loading: st.loading[k],
            error: st.errors[k].as_str().into(),
            empty: empty.into(),
            filtered: st.filtered,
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
        let Some(hero) = st.shown[k].channels.iter().find(|c| c.id == id).map(views::hero) else { return };
        st.featured[k] = Some(id.to_string());
        set_hero(&w.global::<App>(), k, hero);
    }

    fn rebuild_home(&self) {
        let Some(w) = self.w() else { return };
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let [live, movies, series] = &st.shown;
        let in_catalog = |id: &str| st.index.get(id).and_then(|&(k, i)| st.raw[k].channels.get(i));
        let all = || movies.channels.iter().chain(&series.channels).chain(&live.channels);
        if st.spotlight.as_ref().is_none_or(|id| in_catalog(id).is_none()) {
            let has_art = |c: &&Channel| c.logo.is_some();
            let vod_art: Vec<&Channel> = movies.channels.iter().take(24).chain(series.channels.iter().take(24)).filter(has_art).collect();
            let favs: Vec<&Channel> = all().filter(|c| st.favorites.contains(&c.id)).filter(has_art).collect();
            let pick = st
                .recent
                .iter()
                .filter_map(|r| in_catalog(&r.id))
                .find(|c| c.logo.is_some())
                .or_else(|| pick_random(&vod_art).copied())
                .or_else(|| st.recent.iter().find_map(|r| in_catalog(&r.id)))
                .or_else(|| pick_random(&favs).copied())
                .or_else(|| all().find(has_art))
                .or_else(|| all().next());
            st.spotlight = pick.map(|c| c.id.clone());
        }
        let hero = st.spotlight.as_deref().and_then(in_catalog).map(views::hero).unwrap_or_default();

        let items = |it: &mut dyn Iterator<Item = &Channel>, n: usize| model(it.take(n).map(views::item).collect::<Vec<_>>());
        let grouped = |words: &[&str]| -> Vec<Item> {
            live.channels
                .iter()
                .filter(|c| c.group.as_deref().is_some_and(|g| {
                    let g = g.to_lowercase();
                    words.iter().any(|w| g.contains(w))
                }))
                .take(14)
                .map(views::item)
                .collect()
        };
        let rail = |title: &str, link: &str, page: Page, kind: i32, items: slint::ModelRc<Item>| Rail { title: title.into(), link: link.into(), page, kind, items };
        let continuing: Vec<&Channel> = st.recent.iter().filter(|c| !c.is_show()).map(|r| in_catalog(&r.id).unwrap_or(r)).take(14).collect();
        let mut rails = Vec::new();
        if !continuing.is_empty() {
            rails.push(rail("Continue Watching", "", Page::Home, 0, items(&mut continuing.into_iter(), 14)));
        }
        if !movies.channels.is_empty() {
            rails.push(rail("Movies", "See all", Page::Movies, 1, items(&mut movies.channels.iter(), 16)));
        }
        if !series.channels.is_empty() {
            rails.push(rail("TV Shows", "See all", Page::Shows, 1, items(&mut series.channels.iter(), 16)));
        }
        if !live.channels.is_empty() {
            rails.push(rail("Live Now", "Open guide", Page::Live, 0, items(&mut live.channels.iter(), 16)));
        }
        for (title, words) in [("Sports", &["sport", "espn", "nfl", "nba"][..]), ("News", &["news", "cnn", "bbc", "fox"][..])] {
            let list = grouped(words);
            if !list.is_empty() {
                rails.push(rail(title, "Open guide", Page::Live, 0, model(list)));
            }
        }
        if st.recent.is_empty() {
            let favs: Vec<Item> = all().filter(|c| st.favorites.contains(&c.id)).take(14).map(views::item).collect();
            if !favs.is_empty() {
                rails.push(rail("Your Favorites", "See all", Page::Favorites, 0, model(favs)));
            }
        }
        let note = if st.loading.iter().any(|l| *l) {
            "Loading your playlist…".to_string()
        } else if let Some(e) = st.errors.iter().find(|e| !e.is_empty()) {
            e.clone()
        } else if st.filtered {
            "Nothing matches your country or language filter. Adjust it in Settings.".into()
        } else {
            "This source has no channels.".into()
        };
        let a = w.global::<App>();
        a.set_home_hero(hero);
        a.set_rails(model(rails));
        a.set_home_note(note.into());
    }

    fn rebuild_favorites(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        // Favorites ignore the country/language filter, like before.
        let favs = |k: usize| -> Vec<Item> { st.raw[k].channels.iter().filter(|c| st.favorites.contains(&c.id)).map(views::item).collect() };
        let (mut live, mut vod) = (favs(0), [favs(1), favs(2)].concat());
        sort_items(&mut live, st.sort);
        sort_items(&mut vod, st.sort);
        let a = w.global::<App>();
        a.set_fav_live(model(live));
        a.set_fav_vod(model(vod));
    }

    fn rebuild_search(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let q = st.query.trim().to_lowercase();
        let (mut live, mut vod) = (Vec::new(), Vec::new());
        if !q.is_empty() {
            let hits = st
                .shown
                .iter()
                .flat_map(|c| &c.channels)
                .filter(|c| c.name.to_lowercase().contains(&q) || c.group.as_deref().is_some_and(|g| g.to_lowercase().contains(&q)))
                .take(200);
            for c in hits {
                if c.kind == StreamKind::Live { live.push(views::item(c)) } else { vod.push(views::item(c)) }
            }
        }
        sort_items(&mut live, st.sort);
        sort_items(&mut vod, st.sort);
        let n = live.len() + vod.len();
        let note = match (q.is_empty(), n) {
            (true, _) => "Start typing to search across live TV, movies, and shows.".to_string(),
            (false, 0) => format!("Nothing matches “{}”.", st.query.trim()),
            (false, 1) => "1 result".into(),
            (false, n) if n >= 200 => "Showing the first 200 results".into(),
            (false, n) => format!("{n} results"),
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
                let episodes = s
                    .seasons
                    .get(s.season)
                    .and_then(|(n, _)| info?.episodes.get(n))
                    .map(|list| {
                        list.iter()
                            .map(|e| crate::Episode {
                                id: e.channel.id.as_str().into(),
                                title: {
                                    let t = views::episode_title(info.map_or("", |i| i.name.as_str()), &e.channel.name);
                                    if e.episode_num > 0 { format!("{} · {t}", e.episode_num) } else { t }
                                }
                                .into(),
                                sub: e.duration_secs.filter(|d| *d > 0).map(|d| format!("{} min", (d + 59) / 60)).unwrap_or_default().into(),
                                plot: e.plot.as_deref().unwrap_or_default().into(),
                                art: e.image.as_deref().unwrap_or(&cover).into(),
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let first = s.seasons.get(s.season).and_then(|(n, _)| info?.episodes.get(n)?.first());
                let cta = match first {
                    Some(e) if e.episode_num > 0 => format!("Play S{} · E{}", e.season, e.episode_num),
                    _ => "Play".into(),
                };
                let mut item = views::item(show);
                if let Some(name) = info.map(|i| i.name.clone()).filter(|n| !n.is_empty()) {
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
                    loading: s.loading,
                    error: s.error.as_str().into(),
                }
            }
        };
        w.global::<App>().set_series(view);
    }

    fn render_sources(&self) {
        let Some(w) = self.w() else { return };
        let st = self.st.borrow();
        let rows: Vec<SourceRow> = st
            .sources
            .iter()
            .map(|s| {
                let (kind, sub, needs) = match &s.spec {
                    SourceSpec::Xtream { server_url, username, password, .. } => ("X", format!("{server_url} · {username}"), password.is_empty()),
                    SourceSpec::M3uUrl { url, .. } => ("M3U", url.clone(), false),
                    SourceSpec::M3uFile { file_path, .. } => ("M3U", file_path.clone(), false),
                };
                let (status, ok, busy) = st.status.get(&s.id).cloned().unwrap_or_default();
                SourceRow { id: s.id.as_str().into(), name: s.name.as_str().into(), kind: kind.into(), sub: sub.into(), status: status.into(), ok, busy, needs_password: needs }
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
        p.set_hwdec(match s.hardware_decoding {
            Hwdec::Auto => 0,
            Hwdec::Yes => 1,
            Hwdec::No => 2,
        });
        p.set_cache(s.cache);
        p.set_own_window(s.own_window);
        p.set_volume(s.default_volume as i32);
        p.set_libmpv_path(s.libmpv_path.as_deref().unwrap_or_default().into());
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
                message: "In-app updates work in the Windows installer and the Linux AppImage. Get new versions from GitHub Releases.".into(),
                ..Default::default()
            }
        });
    }
}

fn filter_kind(st: &mut State, k: usize) {
    let (shown, on) = filters::apply_content_filter(&st.raw[k], &st.settings.country_filter, &st.settings.language_filter);
    st.shown[k] = shown;
    st.filtered = on;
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
    }
}
