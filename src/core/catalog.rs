//! Catalog loading with memory + disk caches (port of loadChannelsForSource).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::m3u::parse_m3u;
use super::model::{Catalog, Channel, EpgEntry, MovieInfo, SeriesInfo, SourceSpec, StreamKind};
use super::store::{Store, now_ms};
use super::{net, xtream};

const CACHE_TTL_MS: i64 = 10 * 60 * 1000;
const EPG_TTL: Duration = Duration::from_secs(5 * 60);

/// Catalogs are shared, not copied: they run to hundreds of MB for big providers.
type MemCache = HashMap<(String, StreamKind), (i64, Arc<Catalog>)>;

#[derive(Clone)]
pub struct Catalogs {
    store: Store,
    mem: Arc<Mutex<MemCache>>,
    epg: Arc<Mutex<HashMap<String, (Instant, Vec<EpgEntry>)>>>,
}

/// An empty VOD list is almost always a failed fetch, so it isn't kept.
fn usable(kind: StreamKind, c: &Catalog) -> bool {
    kind == StreamKind::Live || !c.channels.is_empty()
}

impl Catalogs {
    pub fn new(store: Store) -> Catalogs {
        Catalogs { store, mem: Default::default(), epg: Default::default() }
    }

    fn read_cache(&self, source_id: &str, kind: StreamKind, allow_expired: bool) -> Option<Arc<Catalog>> {
        let fresh = |ts: i64| allow_expired || now_ms() - ts < CACHE_TTL_MS;
        let key = (source_id.to_string(), kind);
        if let Some((ts, c)) = self.mem.lock().unwrap().get(&key)
            && fresh(*ts)
            && usable(kind, c)
        {
            return Some(c.clone());
        }
        let (ts, c) = self.store.read_catalog_cache(source_id, kind)?;
        if !fresh(ts) || !usable(kind, &c) {
            return None;
        }
        let c = Arc::new(c);
        self.mem.lock().unwrap().insert(key, (ts, c.clone()));
        Some(c)
    }

    fn fetch(&self, source_id: &str, kind: StreamKind) -> Result<Catalog, String> {
        let src = self.store.source(source_id).ok_or("Source not found")?;
        let mut catalog = match (&src.spec, kind) {
            (SourceSpec::Xtream { .. }, StreamKind::Live) => xtream::fetch_live(&src)?,
            (SourceSpec::Xtream { .. }, StreamKind::Movie) => xtream::fetch_vod(&src)?,
            (SourceSpec::Xtream { .. }, StreamKind::Series) => xtream::fetch_series(&src)?,
            (_, StreamKind::Movie | StreamKind::Series) => Catalog::default(),
            (SourceSpec::M3uUrl { url, user_agent, .. }, _) => parse_m3u(&net::get_text(url, user_agent.as_deref())?, source_id),
            (SourceSpec::M3uFile { file_path, .. }, _) => {
                let bytes = std::fs::read(file_path).map_err(|e| format!("Can't read {file_path}: {e}"))?;
                parse_m3u(&String::from_utf8_lossy(&bytes), source_id)
            }
        };
        let mut seen = HashSet::new();
        catalog.channels.retain(|c| seen.insert(c.id.clone()));
        Ok(catalog)
    }

    pub fn load(&self, source_id: &str, kind: StreamKind, force_refresh: bool) -> Result<Arc<Catalog>, String> {
        if !force_refresh && let Some(c) = self.read_cache(source_id, kind, false) {
            return Ok(c);
        }
        match self.fetch(source_id, kind) {
            Ok(catalog) => {
                if usable(kind, &catalog) {
                    self.store.write_catalog_cache(source_id, kind, &catalog);
                } else {
                    self.store.clear_catalog_cache(source_id, kind);
                }
                let catalog = Arc::new(catalog);
                self.mem.lock().unwrap().insert((source_id.to_string(), kind), (now_ms(), catalog.clone()));
                Ok(catalog)
            }
            Err(e) => match self.read_cache(source_id, kind, true) {
                Some(stale) => {
                    eprintln!("Using cached {} list for source {source_id} after fetch failed: {e}", kind.as_str());
                    Ok(stale)
                }
                None => Err(e),
            },
        }
    }

    /// Force-refreshes live, movies and series in parallel; errors joined with "; ".
    pub fn refresh_all(&self, source_id: &str) -> Result<(), String> {
        let errors: Vec<String> = std::thread::scope(|s| {
            [StreamKind::Live, StreamKind::Movie, StreamKind::Series]
                .map(|kind| s.spawn(move || self.load(source_id, kind, true)))
                .into_iter()
                .filter_map(|h| h.join().unwrap_or_else(|_| Err("Refresh crashed".into())).err())
                .collect()
        });
        if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
    }

    /// Drops in-memory caches for a removed source (disk caches go with `Store::remove_source`).
    pub fn forget_source(&self, source_id: &str) {
        self.mem.lock().unwrap().retain(|(id, _), _| id != source_id);
        let prefix = format!("{source_id}:");
        self.epg.lock().unwrap().retain(|id, _| !id.starts_with(&prefix));
    }

    pub fn test_source(&self, source_id: &str) -> Result<String, String> {
        let src = self.store.source(source_id).ok_or("Source not found")?;
        match &src.spec {
            SourceSpec::Xtream { .. } => xtream::authenticate(&src),
            SourceSpec::M3uUrl { url, .. } => match net::head_status(url)? {
                code @ 200..=299 => Ok(format!("Reachable (HTTP {code})")),
                code => Err(format!("HTTP {code}")),
            },
            SourceSpec::M3uFile { file_path, .. } => std::fs::metadata(file_path)
                .map(|_| "File accessible".to_string())
                .map_err(|e| e.to_string()),
        }
    }

    /// Upcoming programmes for an Xtream live channel; empty for anything else or on failure.
    pub fn epg(&self, channel: &Channel, limit: u32) -> Vec<EpgEntry> {
        if channel.kind != StreamKind::Live {
            return Vec::new();
        }
        if let Some((at, list)) = self.epg.lock().unwrap().get(&channel.id)
            && at.elapsed() < EPG_TTL
        {
            return list.clone();
        }
        let Some(src) = self.store.source(&channel.source_id).filter(|s| s.is_xtream()) else {
            return Vec::new();
        };
        match xtream::short_epg(&src, &channel.provider_id, limit) {
            Ok(list) => {
                self.epg.lock().unwrap().insert(channel.id.clone(), (Instant::now(), list.clone()));
                list
            }
            Err(_) => Vec::new(),
        }
    }

    /// Where to stream `ch` from: its own URL (M3U), or one built from its Xtream source.
    pub fn stream_url(&self, ch: &Channel) -> Option<String> {
        if !ch.url.is_empty() {
            return Some(ch.url.clone());
        }
        xtream::play_url(&self.store.source(&ch.source_id)?, ch)
    }

    pub fn vod_info(&self, source_id: &str, vod_id: &str) -> Result<MovieInfo, String> {
        let src = self.store.source(source_id).filter(|s| s.is_xtream()).ok_or("Movie details require an Xtream source")?;
        xtream::fetch_vod_info(&src, vod_id)
    }

    pub fn series_info(&self, source_id: &str, series_id: &str) -> Result<SeriesInfo, String> {
        let src = self
            .store
            .source(source_id)
            .filter(|s| s.is_xtream())
            .ok_or("Series info requires an Xtream source")?;
        xtream::fetch_series_info(&src, series_id)
    }
}
