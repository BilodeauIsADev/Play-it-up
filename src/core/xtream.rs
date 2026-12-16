//! Xtream Codes `player_api.php` client. JSON→model mapping lives in pure
//! functions over `serde_json::Value` because panels are loose with types.

use std::collections::{BTreeMap, HashMap, HashSet};

use base64::Engine;
use serde_json::Value;

use super::m3u::sort_categories;
use super::model::{Catalog, Category, Channel, EpgEntry, Episode, Season, SeriesInfo, Source, SourceSpec, StreamKind};
use super::net::get_json;
use super::url::{normalize_server_url, normalize_url};

struct Creds<'a> {
    base: String,
    username: &'a str,
    password: &'a str,
}

fn creds(src: &Source) -> Result<Creds<'_>, String> {
    let SourceSpec::Xtream { server_url, username, password, .. } = &src.spec else {
        return Err("Not an Xtream source".into());
    };
    let base = normalize_server_url(server_url);
    // Users sometimes paste the full player_api.php URL as the server address.
    let base = match base.len().checked_sub("/player_api.php".len()) {
        Some(cut) if base[cut..].eq_ignore_ascii_case("/player_api.php") => base[..cut].to_string(),
        _ => base,
    };
    Ok(Creds { base, username, password })
}

fn api_url(c: &Creds, params: &[(&str, &str)]) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("username", c.username).append_pair("password", c.password);
    for (k, v) in params {
        q.append_pair(k, v);
    }
    format!("{}/player_api.php?{}", c.base, q.finish())
}

fn stream_url(c: &Creds, segment: &str, id: &str, ext: &str) -> String {
    format!(
        "{}/{segment}/{}/{}/{id}.{ext}",
        c.base,
        urlencoding::encode(c.username),
        urlencoding::encode(c.password)
    )
}

/// Strings or numbers as a string (ids come both ways).
fn str_of(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn non_empty(v: Option<&Value>) -> Option<String> {
    str_of(v).filter(|s| !s.trim().is_empty())
}

/// Numbers or numeric strings as an integer.
fn int_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let s = s.trim();
            s.parse().ok().or_else(|| s.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f as i64))
        }
        _ => None,
    }
}

/// Xtream returns arrays; some panels key the items by id in an object instead.
pub fn parse_xtream_list(data: Value) -> Vec<Value> {
    match data {
        Value::Array(a) => a,
        Value::Object(o) if !o.is_empty() && o.values().all(|v| v.is_object() || v.is_array()) => {
            o.into_iter().map(|(_, v)| v).collect()
        }
        _ => Vec::new(),
    }
}

fn base_channel(src: &Source, id: String, kind: StreamKind, s: &Value) -> Channel {
    Channel {
        id: format!("{}:{id}", src.id),
        source_id: src.id.clone(),
        provider_id: id,
        kind,
        name: str_of(s.get("name")).unwrap_or_default(),
        logo: None,
        group: None,
        group_id: non_empty(s.get("category_id")),
        url: String::new(),
        epg_channel_id: None,
        number: int_of(s.get("num")),
        catchup_days: None,
        rating: None,
        release_date: None,
        plot: None,
        container_extension: None,
    }
}

/// Shared tail of live/vod/series mapping: dedupe, group names, category counts.
fn finish(cats: Vec<Value>, mut channels: Vec<Channel>) -> Catalog {
    let cats: Vec<(String, String)> = cats
        .iter()
        .filter_map(|c| Some((str_of(c.get("category_id"))?, str_of(c.get("category_name")).unwrap_or_default())))
        .collect();
    let names: HashMap<&str, &str> = cats.iter().map(|(id, n)| (id.as_str(), n.as_str())).collect();
    let mut seen = HashSet::new();
    channels.retain(|c| seen.insert(c.id.clone()));
    let mut counts: HashMap<String, usize> = HashMap::new();
    for c in &mut channels {
        if let Some(gid) = &c.group_id {
            c.group = names.get(gid.as_str()).map(|n| n.to_string());
            *counts.entry(gid.clone()).or_default() += 1;
        }
    }
    let mut categories: Vec<Category> = cats
        .iter()
        .map(|(id, name)| Category { id: id.clone(), name: name.clone(), count: counts.get(id).copied().unwrap_or(0) })
        .collect();
    sort_categories(&mut categories);
    Catalog { channels, categories }
}

pub fn map_live(src: &Source, cats: Value, streams: Value) -> Result<Catalog, String> {
    let c = creds(src)?;
    let channels = parse_xtream_list(streams)
        .iter()
        .filter_map(|s| {
            let id = str_of(s.get("stream_id"))?;
            let mut ch = base_channel(src, id.clone(), StreamKind::Live, s);
            ch.logo = str_of(s.get("stream_icon")).and_then(|l| normalize_url(&l));
            ch.url = stream_url(&c, "live", &id, "m3u8");
            ch.epg_channel_id = non_empty(s.get("epg_channel_id"));
            if int_of(s.get("tv_archive")) == Some(1) {
                ch.catchup_days = int_of(s.get("tv_archive_duration"));
            }
            Some(ch)
        })
        .collect();
    Ok(finish(parse_xtream_list(cats), channels))
}

pub fn map_vod(src: &Source, cats: Value, streams: Value) -> Result<Catalog, String> {
    let c = creds(src)?;
    let channels = parse_xtream_list(streams)
        .iter()
        .filter_map(|s| {
            let id = str_of(s.get("stream_id"))?;
            let ext = non_empty(s.get("container_extension")).unwrap_or_else(|| "mp4".into());
            let mut ch = base_channel(src, id.clone(), StreamKind::Movie, s);
            ch.logo = str_of(s.get("stream_icon")).and_then(|l| normalize_url(&l));
            ch.url = stream_url(&c, "movie", &id, &ext);
            ch.rating = str_of(s.get("rating"));
            ch.release_date = str_of(s.get("releaseDate"));
            ch.plot = str_of(s.get("plot"));
            ch.container_extension = Some(ext);
            Some(ch)
        })
        .collect();
    Ok(finish(parse_xtream_list(cats), channels))
}

pub fn map_series(src: &Source, cats: Value, streams: Value) -> Result<Catalog, String> {
    creds(src)?;
    let channels = parse_xtream_list(streams)
        .iter()
        .filter_map(|s| {
            let id = str_of(s.get("series_id"))?;
            let mut ch = base_channel(src, id, StreamKind::Series, s);
            ch.logo = str_of(s.get("cover")).and_then(|l| normalize_url(&l));
            ch.rating = str_of(s.get("rating"));
            ch.release_date = str_of(s.get("releaseDate"));
            ch.plot = str_of(s.get("plot"));
            Some(ch)
        })
        .collect();
    Ok(finish(parse_xtream_list(cats), channels))
}

pub fn map_series_info(src: &Source, series_id: &str, raw: &Value) -> Result<SeriesInfo, String> {
    let c = creds(src)?;
    let meta = raw.get("info").cloned().unwrap_or(Value::Null);
    let show_name = str_of(meta.get("name"));

    let season_lists: Vec<(String, Value)> = match raw.get("episodes") {
        Some(Value::Object(o)) => o.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(Value::Array(a)) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect(),
        _ => Vec::new(),
    };
    let mut episodes: BTreeMap<i64, Vec<Episode>> = BTreeMap::new();
    for (key, eps) in season_lists {
        let season_num = key.trim().parse().unwrap_or(0);
        let list = episodes.entry(season_num).or_default();
        for ep in parse_xtream_list(eps) {
            let Some(ep_id) = str_of(ep.get("id")) else { continue };
            let ext = non_empty(ep.get("container_extension")).unwrap_or_else(|| "mp4".into());
            let episode_num = int_of(ep.get("episode_num")).unwrap_or(0);
            let title = non_empty(ep.get("title")).map(|t| t.trim().to_string()).unwrap_or_else(|| {
                format!("Episode {}", if episode_num != 0 { episode_num.to_string() } else { ep_id.clone() })
            });
            let info = ep.get("info");
            let info_field = |k: &str| info.and_then(|i| i.get(k));
            list.push(Episode {
                channel: Channel {
                    id: format!("{}:ep:{ep_id}", src.id),
                    source_id: src.id.clone(),
                    url: stream_url(&c, "series", &ep_id, &ext),
                    provider_id: ep_id,
                    kind: StreamKind::Series,
                    name: title,
                    logo: None,
                    group: show_name.clone(),
                    group_id: None,
                    epg_channel_id: None,
                    number: None,
                    catchup_days: None,
                    rating: None,
                    release_date: None,
                    plot: None,
                    container_extension: Some(ext),
                },
                season: int_of(ep.get("season")).unwrap_or(season_num),
                episode_num,
                image: str_of(info_field("movie_image")).and_then(|l| normalize_url(&l)),
                plot: non_empty(info_field("plot")),
                duration_secs: int_of(info_field("duration_secs")),
            });
        }
        list.sort_by_key(|e| e.episode_num);
    }

    let mut seasons: Vec<Season> = raw
        .get("seasons")
        .cloned()
        .map(parse_xtream_list)
        .unwrap_or_default()
        .iter()
        .filter_map(|s| {
            let n = int_of(s.get("season_number"))?;
            Some(Season { season_number: n, name: non_empty(s.get("name")), episode_count: episodes.get(&n).map_or(0, Vec::len) })
        })
        .collect();
    for (n, list) in &episodes {
        if !seasons.iter().any(|s| s.season_number == *n) {
            seasons.push(Season { season_number: *n, name: None, episode_count: list.len() });
        }
    }
    seasons.sort_by_key(|s| s.season_number);

    Ok(SeriesInfo {
        series_id: series_id.to_string(),
        name: show_name.unwrap_or_else(|| "Series".into()),
        cover: str_of(meta.get("cover")).and_then(|l| normalize_url(&l)),
        plot: str_of(meta.get("plot")),
        rating: str_of(meta.get("rating")),
        release_date: str_of(meta.get("releaseDate")),
        genre: str_of(meta.get("genre")),
        seasons,
        episodes,
    })
}

fn decode_b64(s: String) -> String {
    match base64::engine::general_purpose::STANDARD_PAD_INDIFFERENT.decode(s.trim()) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => s,
    }
}

pub fn map_short_epg(raw: Value) -> Vec<EpgEntry> {
    let listings = raw.get("epg_listings").cloned().map(parse_xtream_list).unwrap_or_default();
    let mut out: Vec<EpgEntry> = listings
        .iter()
        .filter_map(|e| {
            Some(EpgEntry {
                channel_id: str_of(e.get("channel_id")).unwrap_or_default(),
                title: str_of(e.get("title")).map(decode_b64).unwrap_or_default(),
                description: non_empty(e.get("description")).map(decode_b64),
                start: int_of(e.get("start_timestamp"))? * 1000,
                end: int_of(e.get("stop_timestamp"))? * 1000,
            })
        })
        .collect();
    out.sort_by_key(|e| e.start);
    out
}

pub fn authenticate(src: &Source) -> Result<String, String> {
    let c = creds(src)?;
    let info: Value = get_json(&api_url(&c, &[]))?;
    let user = info.get("user_info");
    let status = str_of(user.and_then(|u| u.get("status"))).unwrap_or_else(|| "unknown".into());
    if int_of(user.and_then(|u| u.get("auth"))) != Some(1) {
        return Err(str_of(user.and_then(|u| u.get("message")))
            .unwrap_or_else(|| format!("Authentication failed (status: {status}).")));
    }
    Ok(format!("Connected as {} ({status}).", c.username))
}

/// Categories (optional on some panels: failure → empty) and streams, fetched in parallel.
fn fetch_pair(src: &Source, cat_action: &str, list_action: &str) -> Result<(Value, Value), String> {
    let c = creds(src)?;
    let (cat_url, list_url) = (api_url(&c, &[("action", cat_action)]), api_url(&c, &[("action", list_action)]));
    std::thread::scope(|s| {
        let cats = s.spawn(|| get_json::<Value>(&cat_url).unwrap_or(Value::Null));
        let streams = get_json::<Value>(&list_url)?;
        Ok((cats.join().unwrap_or(Value::Null), streams))
    })
}

pub fn fetch_live(src: &Source) -> Result<Catalog, String> {
    let (cats, streams) = fetch_pair(src, "get_live_categories", "get_live_streams")?;
    map_live(src, cats, streams)
}

pub fn fetch_vod(src: &Source) -> Result<Catalog, String> {
    let (cats, streams) = fetch_pair(src, "get_vod_categories", "get_vod_streams")?;
    map_vod(src, cats, streams)
}

pub fn fetch_series(src: &Source) -> Result<Catalog, String> {
    let (cats, streams) = fetch_pair(src, "get_series_categories", "get_series")?;
    map_series(src, cats, streams)
}

pub fn fetch_series_info(src: &Source, series_id: &str) -> Result<SeriesInfo, String> {
    let c = creds(src)?;
    let raw: Value = get_json(&api_url(&c, &[("action", "get_series_info"), ("series_id", series_id)]))?;
    map_series_info(src, series_id, &raw)
}

pub fn short_epg(src: &Source, stream_id: &str, limit: u32) -> Result<Vec<EpgEntry>, String> {
    let c = creds(src)?;
    let limit = limit.to_string();
    let raw: Value = get_json(&api_url(&c, &[("action", "get_short_epg"), ("stream_id", stream_id), ("limit", &limit)]))?;
    Ok(map_short_epg(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn src() -> Source {
        Source {
            id: "s".into(),
            name: "X".into(),
            created_at: 0,
            spec: SourceSpec::Xtream {
                server_url: "host:8080/player_api.php/".into(),
                username: "u ser".into(),
                password: "p&w".into(),
                epg_url: None,
            },
        }
    }

    #[test]
    fn builds_urls() {
        let s = src();
        let c = creds(&s).unwrap();
        assert_eq!(c.base, "http://host:8080");
        assert_eq!(api_url(&c, &[("action", "x")]), "http://host:8080/player_api.php?username=u+ser&password=p%26w&action=x");
    }

    #[test]
    fn maps_live_from_object_list_with_string_ids() {
        let cats = json!([{"category_id": 2, "category_name": "US | News"}, {"category_id": "1", "category_name": "Empty"}]);
        let streams = json!({
            "a": {"num": "3", "name": "CNN", "stream_id": "10", "stream_icon": "", "epg_channel_id": "cnn",
                  "category_id": "2", "tv_archive": "1", "tv_archive_duration": "7"},
            "b": {"name": "CNN dup", "stream_id": 10, "category_id": "2"},
            "c": {"name": "No id"}
        });
        let cat = map_live(&src(), cats, streams).unwrap();
        assert_eq!(cat.channels.len(), 1);
        let ch = &cat.channels[0];
        assert_eq!(ch.id, "s:10");
        assert_eq!(ch.number, Some(3));
        assert_eq!(ch.group.as_deref(), Some("US | News"));
        assert_eq!(ch.catchup_days, Some(7));
        assert_eq!(ch.logo, None);
        assert_eq!(ch.url, "http://host:8080/live/u%20ser/p%26w/10.m3u8");
        assert_eq!(cat.categories[0].name, "Empty");
        assert_eq!(cat.categories[1].count, 1);
    }

    #[test]
    fn maps_vod() {
        let cat = map_vod(&src(), Value::Null, json!([{"name": "M", "stream_id": 5, "rating": 7.5, "container_extension": "mkv"}])).unwrap();
        assert_eq!(cat.channels[0].url, "http://host:8080/movie/u%20ser/p%26w/5.mkv");
        assert_eq!(cat.channels[0].rating.as_deref(), Some("7.5"));
        assert!(cat.categories.is_empty());
    }

    #[test]
    fn maps_series_info() {
        let raw = json!({
            "info": {"name": "Show", "cover": "img.example/c.jpg"},
            "seasons": [{"season_number": "1", "name": "Season 1"}],
            "episodes": {
                "1": [
                    {"id": "102", "episode_num": "2", "title": " ", "container_extension": "mkv"},
                    {"id": 101, "episode_num": 1, "title": "Pilot",
                     "info": {"movie_image": "http://i/1.jpg", "plot": "Begins", "duration_secs": "1500"}}
                ],
                "2": [{"id": "201", "episode_num": 1, "title": "Back"}]
            }
        });
        let info = map_series_info(&src(), "9", &raw).unwrap();
        assert_eq!(info.name, "Show");
        assert_eq!(info.cover.as_deref(), Some("http://img.example/c.jpg"));
        let seasons: Vec<_> = info.seasons.iter().map(|s| (s.season_number, s.episode_count, s.name.is_some())).collect();
        assert_eq!(seasons, [(1, 2, true), (2, 1, false)]);
        let s1 = &info.episodes[&1];
        assert_eq!(s1[0].channel.name, "Pilot");
        assert_eq!(s1[0].channel.group.as_deref(), Some("Show"));
        assert_eq!(s1[0].duration_secs, Some(1500));
        assert_eq!(s1[0].plot.as_deref(), Some("Begins"));
        assert_eq!(s1[1].channel.name, "Episode 2");
        assert_eq!(s1[1].channel.id, "s:ep:102");
        assert_eq!(s1[1].channel.url, "http://host:8080/series/u%20ser/p%26w/102.mkv");
    }

    #[test]
    fn maps_short_epg() {
        let raw = json!({"epg_listings": [
            {"channel_id": "c", "title": "TGF0ZXI=", "start_timestamp": "200", "stop_timestamp": "300"},
            {"channel_id": "c", "title": "Tm93", "description": "RGVzYw==", "start_timestamp": 100, "stop_timestamp": "200"}
        ]});
        let e = map_short_epg(raw);
        assert_eq!(e[0].title, "Now");
        assert_eq!(e[0].description.as_deref(), Some("Desc"));
        assert_eq!(e[0].start, 100_000);
        assert_eq!(e[1].title, "Later");
    }
}
