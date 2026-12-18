//! Persistent app state (`state.json`), Xtream passwords in the OS keyring,
//! and per-source catalog caches (one JSON file each; lists are huge).

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::{Catalog, Category, Channel, Hwdec, Progress, Settings, Source, SourceInput, SourceSpec, StreamKind};
use super::url::{normalize_server_url, normalize_url};

const KEYRING_SERVICE: &str = "play-it-up";
const RECENT_CAP: usize = 200;
const PROGRESS_CAP: usize = 1000;
const KINDS: [StreamKind; 3] = [StreamKind::Live, StreamKind::Movie, StreamKind::Series];

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    sources: Vec<Source>,
    favorites: Vec<String>,
    /// Lightweight metadata for favorites so cross-source favorites stay visible.
    /// Xtream stream URLs are always blanked before saving.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    favorite_items: HashMap<String, Channel>,
    settings: Settings,
    recent: Vec<Channel>,
    /// Watch position per movie/episode id.
    progress: HashMap<String, Progress>,
}

struct Inner {
    /// In memory, Xtream passwords are always filled in.
    state: State,
    /// Source ids whose password lives in the keyring (blanked in state.json).
    in_keyring: HashSet<String>,
}

#[derive(Deserialize)]
struct LegacyCatalog {
    #[serde(default)]
    channels: Vec<Channel>,
    #[serde(default)]
    categories: Vec<Category>,
}

#[derive(Deserialize)]
struct LegacyCacheFile {
    ts: i64,
    catalog: LegacyCatalog,
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<Mutex<Inner>>,
    data_dir: Arc<PathBuf>,
    cache_dir: Arc<PathBuf>,
    use_keyring: bool,
}

fn password_mut(src: &mut Source) -> Option<&mut String> {
    match &mut src.spec {
        SourceSpec::Xtream { password, .. } => Some(password),
        _ => None,
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("Bad path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| format!("Can't save {}: {e}", path.display()))
}

fn base36(mut n: u64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

fn normalize(spec: SourceSpec) -> SourceSpec {
    match spec {
        SourceSpec::Xtream { server_url, username, password, epg_url } => SourceSpec::Xtream {
            server_url: normalize_server_url(&server_url),
            username,
            password,
            epg_url: epg_url.and_then(|u| normalize_url(&u)),
        },
        SourceSpec::M3uUrl { url, epg_url, user_agent } => SourceSpec::M3uUrl {
            url: normalize_url(&url).unwrap_or(url),
            epg_url: epg_url.and_then(|u| normalize_url(&u)),
            user_agent,
        },
        SourceSpec::M3uFile { file_path, epg_url } => SourceSpec::M3uFile { file_path, epg_url: epg_url.and_then(|u| normalize_url(&u)) },
    }
}

impl Store {
    pub fn open() -> Store {
        let data = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("play-it-up");
        let cache = dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("play-it-up").join("catalog");
        let legacy = dirs::config_dir().map(|d| d.join("Play It Up").join("playitup.json"));
        Self::open_with(data, cache, true, legacy)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open_at(data_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>, use_keyring: bool) -> Store {
        Self::open_with(data_dir.into(), cache_dir.into(), use_keyring, None)
    }

    fn open_with(data_dir: PathBuf, cache_dir: PathBuf, use_keyring: bool, legacy: Option<PathBuf>) -> Store {
        let file = data_dir.join("state.json");
        let mut imported = false;
        let state = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                eprintln!("state.json is unreadable ({e}); starting fresh, old copy kept as state.json.bak");
                let _ = std::fs::copy(&file, data_dir.join("state.json.bak"));
                State::default()
            }),
            Err(_) => match legacy.as_deref().and_then(|p| std::fs::read(p).ok()) {
                Some(bytes) => {
                    imported = true;
                    import_legacy(&bytes, legacy.as_deref().and_then(Path::parent).unwrap_or(Path::new("")))
                }
                None => State::default(),
            },
        };
        let store = Store {
            inner: Arc::new(Mutex::new(Inner { state, in_keyring: HashSet::new() })),
            data_dir: Arc::new(data_dir),
            cache_dir: Arc::new(cache_dir),
            use_keyring,
        };
        {
            let mut g = store.lock();
            let Inner { state, in_keyring } = &mut *g;
            for src in &mut state.sources {
                let id = src.id.clone();
                let Some(pw) = password_mut(src) else { continue };
                if pw.is_empty() {
                    if let Some(saved) = store.keyring_get(&id) {
                        *pw = saved;
                        in_keyring.insert(id);
                    }
                } else if imported && store.keyring_set(&id, pw) {
                    in_keyring.insert(id);
                }
            }
            // Before 0.4.1, Xtream stream URLs (with the password) were saved with each recent.
            let xtream: HashSet<String> = state.sources.iter().filter(|s| s.is_xtream()).map(|s| s.id.clone()).collect();
            let mut scrubbed = false;
            for ch in state.recent.iter_mut().chain(state.favorite_items.values_mut()).filter(|c| !c.url.is_empty() && xtream.contains(&c.source_id)) {
                ch.url.clear();
                scrubbed = true;
            }
            if imported || scrubbed {
                store.save(&g);
            }
            drop(g);
            store.migrate_caches(&xtream);
        }
        store
    }

    /// Old catalog caches held Xtream stream URLs with the password (or huge v2 JSON):
    /// convert pre-0.4.1 caches into compact scrubbed binary caches and remove old JSON files.
    fn migrate_caches(&self, xtream: &HashSet<String>) {
        for id in self.sources().iter().map(|s| s.id.clone()) {
            for kind in KINDS {
                let old = self.cache_dir.join(format!("{id}_{}.json", kind.as_str()));
                if let Ok(file) = std::fs::File::open(&old) {
                    let reader = BufReader::with_capacity(64 * 1024, file);
                    if let Ok(mut f) = serde_json::from_reader::<_, LegacyCacheFile>(reader) {
                        if xtream.contains(&id) {
                            f.catalog.channels.iter_mut().for_each(|c| c.url.clear());
                        }
                        let cat = Catalog::from_channels(&id, f.catalog.channels, f.catalog.categories);
                        self.write_catalog_cache_at(&id, kind, f.ts, &cat);
                    }
                    let _ = std::fs::remove_file(&old);
                }
                let old_v2 = self.cache_dir.join(format!("{id}_{}.v2.json", kind.as_str()));
                let _ = std::fs::remove_file(&old_v2);
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, inner: &Inner) {
        let mut sources = inner.state.sources.clone();
        for src in &mut sources {
            if inner.in_keyring.contains(&src.id)
                && let Some(pw) = password_mut(src)
            {
                pw.clear();
            }
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct SaveState<'a> {
            sources: &'a [Source],
            favorites: &'a [String],
            #[serde(skip_serializing_if = "HashMap::is_empty")]
            favorite_items: &'a HashMap<String, Channel>,
            settings: &'a Settings,
            recent: &'a [Channel],
            progress: &'a HashMap<String, Progress>,
        }
        let out = SaveState {
            sources: &sources,
            favorites: &inner.state.favorites,
            favorite_items: &inner.state.favorite_items,
            settings: &inner.state.settings,
            recent: &inner.state.recent,
            progress: &inner.state.progress,
        };
        let bytes = serde_json::to_vec_pretty(&out).unwrap_or_default();
        if let Err(e) = write_atomic(&self.data_dir.join("state.json"), &bytes) {
            eprintln!("{e}");
        }
    }

    fn keyring_get(&self, id: &str) -> Option<String> {
        if !self.use_keyring {
            return None;
        }
        keyring::Entry::new(KEYRING_SERVICE, id).and_then(|e| e.get_password()).ok()
    }

    /// True when stored in the keyring; false means keep it in state.json.
    fn keyring_set(&self, id: &str, password: &str) -> bool {
        if !self.use_keyring {
            return false;
        }
        match keyring::Entry::new(KEYRING_SERVICE, id).and_then(|e| e.set_password(password)) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("warning: OS keyring unavailable ({e}); storing the password in state.json");
                false
            }
        }
    }

    fn keyring_delete(&self, id: &str) {
        if self.use_keyring
            && let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, id)
        {
            let _ = e.delete_credential();
        }
    }

    fn store_password(&self, inner: &mut Inner, id: &str, password: &str) {
        if !password.is_empty() && self.keyring_set(id, password) {
            inner.in_keyring.insert(id.to_string());
        } else {
            if password.is_empty() {
                self.keyring_delete(id);
            }
            inner.in_keyring.remove(id);
        }
    }

    // ---------- Sources ----------

    pub fn sources(&self) -> Vec<Source> {
        self.lock().state.sources.clone()
    }

    pub fn source(&self, id: &str) -> Option<Source> {
        self.lock().state.sources.iter().find(|s| s.id == id).cloned()
    }

    /// The spec as it will be saved (URLs normalized), e.g. to check a login first.
    pub fn normalized(spec: SourceSpec) -> SourceSpec {
        normalize(spec)
    }

    pub fn add_source(&self, input: SourceInput) -> Result<Source, String> {
        let spec = normalize(input.spec);
        let now = now_ms();
        let rand = RandomState::new().hash_one(now) % 36u64.pow(6);
        let src = Source { id: format!("src_{}_{}", base36(now as u64), base36(rand)), name: input.name, created_at: now, spec };
        let mut g = self.lock();
        if let SourceSpec::Xtream { password, .. } = &src.spec {
            self.store_password(&mut g, &src.id, password);
        }
        g.state.sources.push(src.clone());
        self.save(&g);
        Ok(src)
    }

    /// Replace a source's name and settings; an empty Xtream password keeps the saved one.
    pub fn update_source(&self, id: &str, input: SourceInput) -> Result<Source, String> {
        let mut g = self.lock();
        let at = g.state.sources.iter().position(|s| s.id == id).ok_or("Source not found")?;
        let mut spec = normalize(input.spec);
        if let (SourceSpec::Xtream { password: new, .. }, SourceSpec::Xtream { password: old, .. }) = (&mut spec, &g.state.sources[at].spec)
            && new.is_empty()
        {
            new.clone_from(old);
        }
        let changed = g.state.sources[at].spec != spec;
        let src = Source { name: input.name, spec, ..g.state.sources[at].clone() };
        if let SourceSpec::Xtream { password, .. } = &src.spec {
            self.store_password(&mut g, id, password);
        }
        g.state.sources[at] = src.clone();
        self.save(&g);
        drop(g);
        if changed {
            self.clear_source_caches(id);
        }
        Ok(src)
    }

    /// True when this source's password sits in state.json because no OS keyring was available.
    pub fn password_in_file(&self, id: &str) -> bool {
        let g = self.lock();
        g.state.sources.iter().any(|s| s.id == id && matches!(&s.spec, SourceSpec::Xtream { password, .. } if !password.is_empty()))
            && !g.in_keyring.contains(id)
    }

    pub fn set_source_password(&self, id: &str, password: &str) -> Result<(), String> {
        let mut g = self.lock();
        let src = g.state.sources.iter_mut().find(|s| s.id == id).ok_or("Source not found")?;
        let pw = password_mut(src).ok_or("Only Xtream sources have a password")?;
        *pw = password.to_string();
        self.store_password(&mut g, id, password);
        self.save(&g);
        Ok(())
    }

    pub fn remove_source(&self, id: &str) {
        let mut g = self.lock();
        g.state.sources.retain(|s| s.id != id);
        g.state.favorite_items.retain(|_, ch| ch.source_id != id);
        if g.state.settings.active_source_id.as_deref() == Some(id) {
            g.state.settings.active_source_id = None;
        }
        g.in_keyring.remove(id);
        self.keyring_delete(id);
        self.save(&g);
        drop(g);
        self.clear_source_caches(id);
    }

    // ---------- Favorites ----------

    pub fn favorites(&self) -> Vec<String> {
        self.lock().state.favorites.clone()
    }

    pub fn favorite_items(&self) -> HashMap<String, Channel> {
        self.lock().state.favorite_items.clone()
    }

    /// Toggle favorite status; saves display metadata (with Xtream URLs stripped) for cross-source favorites.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn toggle_favorite(&self, id: &str) -> bool {
        self.toggle_favorite_with(id, None)
    }

    pub fn toggle_favorite_with(&self, id: &str, meta: Option<Channel>) -> bool {
        let mut g = self.lock();
        let is_xtream = meta.as_ref().is_some_and(|ch| g.state.sources.iter().any(|s| s.id == ch.source_id && s.is_xtream()));
        let now_fav = match g.state.favorites.iter().position(|f| f == id) {
            Some(i) => {
                g.state.favorites.remove(i);
                g.state.favorite_items.remove(id);
                false
            }
            None => {
                g.state.favorites.push(id.to_string());
                if let Some(mut ch) = meta {
                    if is_xtream {
                        ch.url.clear();
                    }
                    g.state.favorite_items.insert(id.to_string(), ch);
                }
                true
            }
        };
        self.save(&g);
        now_fav
    }

    // ---------- Settings ----------

    pub fn settings(&self) -> Settings {
        self.lock().state.settings.clone()
    }

    pub fn set_settings(&self, settings: Settings) {
        let mut g = self.lock();
        g.state.settings = settings;
        self.save(&g);
    }

    // ---------- Recently played ----------

    pub fn recent(&self) -> Vec<Channel> {
        self.lock().state.recent.clone()
    }

    pub fn push_recent(&self, channel: Channel) {
        let mut g = self.lock();
        let recent = &mut g.state.recent;
        recent.retain(|c| c.id != channel.id);
        recent.insert(0, channel);
        recent.truncate(RECENT_CAP);
        self.save(&g);
    }

    pub fn remove_recent(&self, id: &str) {
        let mut g = self.lock();
        g.state.recent.retain(|c| c.id != id);
        self.save(&g);
    }

    // ---------- Watch progress ----------

    pub fn progress(&self) -> HashMap<String, Progress> {
        self.lock().state.progress.clone()
    }

    pub fn set_progress(&self, id: &str, p: Progress) {
        let mut g = self.lock();
        let map = &mut g.state.progress;
        map.insert(id.to_string(), p);
        if map.len() > PROGRESS_CAP {
            let mut by_age: Vec<(i64, String)> = map.iter().map(|(k, v)| (v.at, k.clone())).collect();
            by_age.sort_unstable();
            for (_, k) in by_age.into_iter().take(map.len() - PROGRESS_CAP) {
                map.remove(&k);
            }
        }
        self.save(&g);
    }

    pub fn remove_progress(&self, id: &str) {
        let mut g = self.lock();
        g.state.progress.remove(id);
        self.save(&g);
    }

    /// Clear Continue Watching and all saved playback positions.
    pub fn clear_history(&self) {
        let mut g = self.lock();
        g.state.recent.clear();
        g.state.progress.clear();
        self.save(&g);
    }

    // ---------- Catalog caches ----------

    fn cache_path(&self, source_id: &str, kind: StreamKind) -> PathBuf {
        self.cache_dir.join(format!("{source_id}_{}.v3.bin", kind.as_str()))
    }

    pub fn read_catalog_cache(&self, source_id: &str, kind: StreamKind) -> Option<(i64, Catalog)> {
        let file = std::fs::File::open(self.cache_path(source_id, kind)).ok()?;
        let reader = BufReader::with_capacity(64 * 1024, file);
        Catalog::read_binary(reader)
    }

    pub fn write_catalog_cache(&self, source_id: &str, kind: StreamKind, catalog: &Catalog) {
        self.write_catalog_cache_at(source_id, kind, now_ms(), catalog);
    }

    fn write_catalog_cache_at(&self, source_id: &str, kind: StreamKind, ts: i64, catalog: &Catalog) {
        let path = self.cache_path(source_id, kind);
        let res = (|| -> Result<(), String> {
            let dir = path.parent().ok_or("Bad path")?;
            std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
            let tmp = path.with_extension("bin.tmp");
            {
                let file = std::fs::File::create(&tmp).map_err(|e| format!("Can't save {}: {e}", path.display()))?;
                let mut w = BufWriter::with_capacity(64 * 1024, file);
                catalog.write_binary(ts, &mut w).and_then(|()| w.flush()).map_err(|e| format!("Can't save {}: {e}", path.display()))?;
            }
            std::fs::rename(&tmp, &path).map_err(|e| format!("Can't save {}: {e}", path.display()))
        })();
        if let Err(e) = res {
            eprintln!("catalog cache: {e}");
        }
    }

    pub fn clear_catalog_cache(&self, source_id: &str, kind: StreamKind) {
        let _ = std::fs::remove_file(self.cache_path(source_id, kind));
        let _ = std::fs::remove_file(self.cache_dir.join(format!("{source_id}_{}.v2.json", kind.as_str())));
    }

    pub fn clear_source_caches(&self, source_id: &str) {
        for kind in KINDS {
            self.clear_catalog_cache(source_id, kind);
        }
    }

    pub fn clear_all_caches(&self) {
        for id in self.sources().into_iter().map(|s| s.id) {
            self.clear_source_caches(&id);
        }
    }
}

/// Electron store (`playitup.json`): sources, favorites, settings. Encrypted
/// (`enc:`) passwords are decrypted when possible, else they come in empty.
fn import_legacy(bytes: &[u8], dir: &Path) -> State {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        eprintln!("legacy store is unreadable; starting fresh");
        return State::default();
    };
    let sources = v["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let mut s = s.clone();
            if let Some(enc) = s["password"].as_str().and_then(|p| p.strip_prefix("enc:")) {
                s["password"] = Value::from(super::safe_storage::decrypt(enc, dir).unwrap_or_default());
            }
            serde_json::from_value::<Source>(s).ok()
        })
        .collect();
    let favorites = serde_json::from_value(v["favorites"].clone()).unwrap_or_default();
    let s = &v["settings"];
    let d = Settings::default();
    let strings = |key: &str| serde_json::from_value::<Vec<String>>(s[key].clone()).unwrap_or_default();
    let settings = Settings {
        hardware_decoding: serde_json::from_value::<Hwdec>(s["hardwareDecoding"].clone()).unwrap_or(d.hardware_decoding),
        default_volume: s["defaultVolume"].as_u64().map_or(d.default_volume, |n| n.min(100) as u8),
        cache: s["cache"].as_str().map_or(d.cache, |c| c != "no"),
        libmpv_path: None,
        own_window: s["playbackMode"].as_str() == Some("own-window"),
        extra_args: strings("extraArgs"),
        country_filter: strings("countryFilter"),
        language_filter: strings("languageFilter"),
        ..d
    };
    // 0.3.x kept the watch history in localStorage, not in playitup.json.
    let recent = super::local_storage::read(&dir.join("Local Storage").join("leveldb"), "play-it-up-recent-channels")
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .into_iter()
        .flatten()
        .filter_map(|c| serde_json::from_value::<Channel>(c).ok())
        .take(RECENT_CAP)
        .collect();
    State { sources, favorites, favorite_items: HashMap::new(), settings, recent, progress: HashMap::new() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::Category;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("piu-test-{tag}-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trip() {
        let dir = temp_dir("rt");
        let store = Store::open_at(dir.join("data"), dir.join("cache"), false);
        let src = store
            .add_source(SourceInput {
                name: "X".into(),
                spec: SourceSpec::Xtream { server_url: "host:80/".into(), username: "u".into(), password: "pw".into(), epg_url: None },
            })
            .unwrap();
        assert!(src.id.starts_with("src_"));
        assert!(store.toggle_favorite("a"));
        assert!(store.toggle_favorite("b"));
        assert!(!store.toggle_favorite("a"));
        store.set_settings(Settings { default_volume: 33, ..Settings::default() });
        let catalog = Catalog::from_channels(&src.id, vec![], vec![Category { id: "1".into(), name: "N".into(), count: 0 }]);
        store.write_catalog_cache(&src.id, StreamKind::Live, &catalog);

        let again = Store::open_at(dir.join("data"), dir.join("cache"), false);
        let s = again.source(&src.id).unwrap();
        assert_eq!(s.spec, SourceSpec::Xtream { server_url: "http://host:80".into(), username: "u".into(), password: "pw".into(), epg_url: None });
        assert_eq!(again.favorites(), ["b"]);
        assert_eq!(again.settings().default_volume, 33);
        assert_eq!(again.read_catalog_cache(&src.id, StreamKind::Live).unwrap().1.categories.len(), 1);

        let p = Progress { pos: 60.0, dur: 100.0, at: 1 };
        again.set_progress("m", p);
        let edited = again
            .update_source(&src.id, SourceInput {
                name: "Y".into(),
                spec: SourceSpec::Xtream { server_url: "host:81".into(), username: "u".into(), password: String::new(), epg_url: None },
            })
            .unwrap();
        assert_eq!(edited.name, "Y");
        assert!(matches!(&edited.spec, SourceSpec::Xtream { password, server_url, .. } if password == "pw" && server_url == "http://host:81"));
        assert!(again.read_catalog_cache(&src.id, StreamKind::Live).is_none(), "a changed server drops its caches");
        assert!(again.password_in_file(&src.id));
        let third = Store::open_at(dir.join("data"), dir.join("cache"), false);
        assert_eq!(third.progress()["m"], p);

        third.push_recent(Channel {
            id: "m".into(),
            source_id: src.id.clone(),
            provider_id: "1".into(),
            kind: StreamKind::Movie,
            name: "Movie".into(),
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
        });
        assert!(!third.recent().is_empty());
        third.clear_history();
        assert!(third.recent().is_empty());
        assert!(third.progress().is_empty());
        let fourth = Store::open_at(dir.join("data"), dir.join("cache"), false);
        assert!(fourth.recent().is_empty());
        assert!(fourth.progress().is_empty());
        assert_eq!(fourth.favorites(), ["b"]);

        let x_ch = Channel {
            id: format!("{}:99", src.id),
            source_id: src.id.clone(),
            provider_id: "99".into(),
            kind: StreamKind::Live,
            name: "Secret Stream".into(),
            logo: None,
            group: None,
            group_id: None,
            url: "http://host/live/u/pw/99.m3u8".into(),
            epg_channel_id: None,
            number: None,
            catchup_days: None,
            rating: None,
            release_date: None,
            plot: None,
            container_extension: None,
        };
        assert!(fourth.toggle_favorite_with(&x_ch.id, Some(x_ch.clone())));
        assert_eq!(fourth.favorite_items()[&x_ch.id].url, "", "Xtream favorite metadata must never store URL/password");
        fourth.push_recent(x_ch.clone());
        fourth.remove_recent(&x_ch.id);
        assert!(fourth.recent().is_empty());
        fourth.set_progress("p1", p);
        fourth.remove_progress("p1");
        assert!(fourth.progress().is_empty());

        again.remove_source(&src.id);
        assert!(again.sources().is_empty());
        assert!(again.read_catalog_cache(&src.id, StreamKind::Live).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scrubs_saved_stream_urls() {
        let dir = temp_dir("scrub");
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let ch = r#"{"id":"src_a:1","sourceId":"src_a","providerId":"1","kind":"live","name":"C","url":"http://h/live/u/secret/1.m3u8"}"#;
        std::fs::write(
            data.join("state.json"),
            format!(r#"{{"sources":[{{"id":"src_a","name":"A","createdAt":1,"kind":"xtream","serverUrl":"http://h","username":"u","password":"secret"}}],"recent":[{ch}]}}"#),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        std::fs::write(dir.join("cache/src_a_live.json"), format!(r#"{{"ts":5,"catalog":{{"channels":[{ch}],"categories":[]}}}}"#)).unwrap();
        let store = Store::open_at(&data, dir.join("cache"), false);
        assert_eq!(store.recent()[0].url, "");
        let (ts, cat) = store.read_catalog_cache("src_a", StreamKind::Live).unwrap();
        assert_eq!((ts, cat.get(0).unwrap().url()), (5, ""));
        assert!(!dir.join("cache/src_a_live.json").exists());
        let mut bin = std::fs::read(dir.join("cache/src_a_live.v3.bin")).unwrap();
        bin.extend_from_slice(&std::fs::read(data.join("state.json")).unwrap());
        let on_disk = String::from_utf8_lossy(&bin);
        assert!(!on_disk.contains("/live/u/secret"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn imports_legacy() {
        let dir = temp_dir("legacy");
        let legacy = dir.join("playitup.json");
        std::fs::write(
            &legacy,
            r#"{"sources":[
                {"id":"src_a","name":"A","createdAt":1,"kind":"xtream","serverUrl":"http://h","username":"u","password":"enc:AAAA"},
                {"id":"src_b","name":"B","createdAt":2,"kind":"m3u-url","url":"http://m/x.m3u","userAgent":"UA"},
                {"id":"src_c","name":"C","createdAt":3,"kind":"xtream","serverUrl":"http://h","username":"u","password":"enc:djEwWBhs+Iq9UVoc02r+LU2Tyg=="}
              ],
              "favorites":["src_b:1"],
              "settings":{"hardwareDecoding":"no","defaultVolume":50,"cache":"no","playbackMode":"web","mpvPath":"/x","countryFilter":["US"]},
              "channelCache":{"src_b:live":{"ts":1,"data":{}}}}"#,
        )
        .unwrap();
        let store = Store::open_with(dir.join("data"), dir.join("cache"), false, Some(legacy));
        let sources = store.sources();
        assert_eq!(sources.len(), 3);
        assert!(matches!(&sources[0].spec, SourceSpec::Xtream { password, .. } if password.is_empty()));
        // Linux safeStorage without a keyring ("v10"); Windows keeps its key elsewhere.
        #[cfg(not(windows))]
        assert!(matches!(&sources[2].spec, SourceSpec::Xtream { password, .. } if password == "hunter2"));
        assert_eq!(store.favorites(), ["src_b:1"]);
        let s = store.settings();
        assert_eq!((s.hardware_decoding, s.default_volume, s.cache), (Hwdec::No, 50, false));
        assert_eq!(s.country_filter, ["US"]);
        assert!(dir.join("data/state.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
