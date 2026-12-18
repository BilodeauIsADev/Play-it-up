//! Catalog loading with bounded memory + compact disk caches.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::m3u::parse_m3u;
use super::model::{Catalog, Channel, EpgEntry, LiveFormat, MovieInfo, SeriesInfo, Source, SourceSpec, StreamKind};
use super::store::{Store, now_ms};
use super::xmltv::{self, XmltvGuide};
use super::{net, xtream};

const CACHE_TTL_MS: i64 = 10 * 60 * 1000;
const EPG_TTL: Duration = Duration::from_secs(5 * 60);
const XMLTV_TTL: Duration = Duration::from_secs(30 * 60);
const XMLTV_FAIL_TTL: Duration = Duration::from_secs(2 * 60);
const XMLTV_MAX_BYTES: u64 = 128 << 20;
const MAX_EPG_ENTRIES: usize = 400;

/// Catalogs are shared, not copied; only the active source is retained in RAM.
type MemCache = HashMap<(String, StreamKind), (i64, Arc<Catalog>)>;
type EpgCache = HashMap<String, (Instant, Vec<EpgEntry>)>;
type XmltvEntry = (Instant, Option<Arc<XmltvGuide>>, String);

#[derive(Clone)]
pub struct Catalogs {
    store: Store,
    mem: Arc<Mutex<MemCache>>,
    epg: Arc<Mutex<EpgCache>>,
    xmltv: Arc<Mutex<HashMap<String, XmltvEntry>>>,
    /// Serializes XMLTV fetches so multiple visible guide rows never download the same file in parallel.
    xmltv_fetch_lock: Arc<Mutex<()>>,
}

/// An empty VOD list is almost always a failed fetch, so it isn't kept.
fn usable(kind: StreamKind, c: &Catalog) -> bool {
    kind == StreamKind::Live || !c.is_empty()
}

impl Catalogs {
    pub fn new(store: Store) -> Catalogs {
        Catalogs {
            store,
            mem: Default::default(),
            epg: Default::default(),
            xmltv: Default::default(),
            xmltv_fetch_lock: Default::default(),
        }
    }

    fn insert_mem(&self, source_id: &str, kind: StreamKind, ts: i64, c: Arc<Catalog>) {
        let mut mem = self.mem.lock().unwrap();
        // Keep only the active source in RAM so switching sources never retains old catalogs.
        mem.retain(|(id, _), _| id == source_id);
        mem.insert((source_id.to_string(), kind), (ts, c));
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
        self.insert_mem(source_id, kind, ts, c.clone());
        Some(c)
    }

    fn fetch(&self, source_id: &str, kind: StreamKind) -> Result<Catalog, String> {
        let src = self.store.source(source_id).ok_or("Source not found")?;
        let catalog = match (&src.spec, kind) {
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
        Ok(catalog)
    }

    pub fn load(&self, source_id: &str, kind: StreamKind, force_refresh: bool) -> Result<Arc<Catalog>, String> {
        if !force_refresh && let Some(c) = self.read_cache(source_id, kind, false) {
            return Ok(c);
        }
        if force_refresh {
            // Release any prior in-memory reference before allocating the fresh catalog;
            // disk cache remains as fallback if the network fetch fails.
            self.mem.lock().unwrap().remove(&(source_id.to_string(), kind));
        }
        match self.fetch(source_id, kind) {
            Ok(catalog) => {
                if usable(kind, &catalog) {
                    self.store.write_catalog_cache(source_id, kind, &catalog);
                } else {
                    self.store.clear_catalog_cache(source_id, kind);
                }
                let catalog = Arc::new(catalog);
                self.insert_mem(source_id, kind, now_ms(), catalog.clone());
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

    /// Force-refreshes live, movies and series sequentially to keep peak RAM low; errors joined with "; ".
    pub fn refresh_all(&self, source_id: &str) -> Result<(), String> {
        let mut errors = Vec::new();
        for kind in [StreamKind::Live, StreamKind::Movie, StreamKind::Series] {
            if let Err(e) = self.load(source_id, kind, true) {
                errors.push(e);
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
    }

    /// Drops in-memory caches for a removed source (disk caches go with `Store::remove_source`).
    pub fn forget_source(&self, source_id: &str) {
        self.mem.lock().unwrap().retain(|(id, _), _| id != source_id);
        let prefix = format!("{source_id}:");
        self.epg.lock().unwrap().retain(|id, _| !id.starts_with(&prefix));
        self.xmltv.lock().unwrap().remove(source_id);
    }

    /// Drops all cached EPG entries (called on periodic EPG refresh and source switch).
    pub fn clear_epg(&self) {
        let mut epg = self.epg.lock().unwrap();
        epg.clear();
        epg.shrink_to(0);
        let mut xmltv = self.xmltv.lock().unwrap();
        xmltv.clear();
        xmltv.shrink_to(0);
    }

    /// Drops all cached catalogs (memory and disk) and EPG entries.
    pub fn clear_all(&self) {
        self.mem.lock().unwrap().clear();
        self.clear_epg();
        self.store.clear_all_caches();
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

    fn xmltv_for(&self, src: &Source, epg_url: &str) -> Option<Arc<XmltvGuide>> {
        let check = |map: &HashMap<String, XmltvEntry>| -> Option<Option<Arc<XmltvGuide>>> {
            let (at, guide, url) = map.get(&src.id)?;
            if url != epg_url {
                return None;
            }
            let ttl = if guide.is_some() { XMLTV_TTL } else { XMLTV_FAIL_TTL };
            (at.elapsed() < ttl).then(|| guide.clone())
        };
        if let Some(hit) = check(&self.xmltv.lock().unwrap()) {
            return hit;
        }
        let _guard = self.xmltv_fetch_lock.lock().unwrap();
        if let Some(hit) = check(&self.xmltv.lock().unwrap()) {
            return hit;
        }
        let ua = match &src.spec {
            SourceSpec::M3uUrl { user_agent, .. } => user_agent.as_deref(),
            _ => None,
        };
        let parsed = net::get_reader(epg_url, ua, XMLTV_MAX_BYTES)
            .and_then(|r| xmltv::parse(r, now_ms()))
            .inspect_err(|e| eprintln!("xmltv: {e}"))
            .ok();
        self.xmltv
            .lock()
            .unwrap()
            .insert(src.id.clone(), (Instant::now(), parsed.clone(), epg_url.to_string()));
        parsed
    }

    /// Programmes for a live channel: XMLTV when `epg_url` is set, else Xtream short_epg.
    pub fn epg(&self, channel: &Channel, limit: u32) -> Vec<EpgEntry> {
        if channel.kind != StreamKind::Live {
            return Vec::new();
        }
        if let Some((at, list)) = self.epg.lock().unwrap().get(&channel.id)
            && at.elapsed() < EPG_TTL
        {
            return list.clone();
        }
        let Some(src) = self.store.source(&channel.source_id) else {
            return Vec::new();
        };
        let epg_url = match &src.spec {
            SourceSpec::Xtream { epg_url, .. } | SourceSpec::M3uUrl { epg_url, .. } | SourceSpec::M3uFile { epg_url, .. } => {
                epg_url.as_deref().filter(|u| !u.trim().is_empty())
            }
        };
        if let Some(url) = epg_url
            && let Some(guide) = self.xmltv_for(&src, url)
        {
            let list = guide.lookup(channel, now_ms(), limit as usize);
            if !list.is_empty() || !src.is_xtream() {
                insert_epg(&mut self.epg.lock().unwrap(), channel.id.clone(), list.clone());
                return list;
            }
        }
        if !src.is_xtream() {
            return Vec::new();
        }
        match xtream::short_epg(&src, &channel.provider_id, limit) {
            Ok(list) => {
                insert_epg(&mut self.epg.lock().unwrap(), channel.id.clone(), list.clone());
                list
            }
            Err(_) => Vec::new(),
        }
    }

    /// Where to stream `ch` from: its own URL (M3U), or one built from its Xtream source.
    pub fn stream_url(&self, ch: &Channel, live_format: LiveFormat) -> Option<String> {
        if !ch.url.is_empty() {
            return Some(ch.url.clone());
        }
        xtream::play_url(&self.store.source(&ch.source_id)?, ch, live_format)
    }

    /// Xtream catch-up URL for a past programme when the channel supports timeshift.
    pub fn catchup_url(&self, ch: &Channel, start_ms: i64, end_ms: i64, live_format: LiveFormat) -> Option<String> {
        xtream::catchup_url(&self.store.source(&ch.source_id)?, ch, start_ms, end_ms, live_format)
    }

    /// Custom HTTP User-Agent configured on the channel's source (M3U URL), if any.
    pub fn stream_user_agent(&self, ch: &Channel) -> Option<String> {
        match self.store.source(&ch.source_id)?.spec {
            SourceSpec::M3uUrl { user_agent, .. } => user_agent.filter(|u| !u.trim().is_empty()),
            _ => None,
        }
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

fn insert_epg(map: &mut HashMap<String, (Instant, Vec<EpgEntry>)>, id: String, list: Vec<EpgEntry>) {
    if map.len() >= MAX_EPG_ENTRIES {
        map.retain(|_, (at, _)| at.elapsed() < EPG_TTL);
        if map.len() >= MAX_EPG_ENTRIES {
            let mut by_age: Vec<(Instant, String)> = map.iter().map(|(k, (at, _))| (*at, k.clone())).collect();
            by_age.sort_unstable_by_key(|(at, _)| *at);
            let drop_n = map.len() - MAX_EPG_ENTRIES * 3 / 4;
            for (_, k) in by_age.into_iter().take(drop_n) {
                map.remove(&k);
            }
        }
    }
    map.insert(id, (Instant::now(), list));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epg_cache_stays_bounded() {
        let mut map = HashMap::new();
        for i in 0..(MAX_EPG_ENTRIES + 150) {
            insert_epg(&mut map, format!("s:{i}"), Vec::new());
            assert!(map.len() <= MAX_EPG_ENTRIES);
        }
        assert!(map.len() <= MAX_EPG_ENTRIES);
        // Most recent entries survive eviction.
        assert!(map.contains_key(&format!("s:{}", MAX_EPG_ENTRIES + 149)));
    }
}
