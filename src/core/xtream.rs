//! Xtream Codes `player_api.php` client. The big lists (tens of MB) parse into
//! typed, lenient structs so a load doesn't build a whole JSON tree in memory;
//! the small responses map from `serde_json::Value` because panels are loose with types.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

use base64::Engine;
use serde::de::{DeserializeOwned, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;

use super::m3u::is_separator;
use super::model::{Catalog, Category, Channel, EpgEntry, Episode, MovieInfo, Season, SeriesInfo, Source, SourceSpec, StreamKind};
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

/// GET a panel API URL; login refusals get a message people can act on.
fn api<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    get_json(url).map_err(|e| match e.as_str() {
        "HTTP 401" | "HTTP 403" | "HTTP 513" => {
            format!("The provider refused the login ({e}). Check the username and password, and that the account is active.")
        }
        _ => e,
    })
}

fn stream_url(c: &Creds, segment: &str, id: &str, ext: &str) -> String {
    format!(
        "{}/{segment}/{}/{}/{id}.{ext}",
        c.base,
        urlencoding::encode(c.username),
        urlencoding::encode(c.password)
    )
}

/// The stream URL for a live channel, movie or episode, built when it plays so that
/// nothing saved to disk holds the password. None for a show (it has episodes instead).
pub fn play_url(src: &Source, ch: &Channel) -> Option<String> {
    let c = creds(src).ok()?;
    let ext = ch.container_extension.as_deref().filter(|e| !e.trim().is_empty()).unwrap_or("mp4");
    let (segment, ext) = match ch.kind {
        StreamKind::Live => ("live", "m3u8"),
        StreamKind::Movie => ("movie", ext),
        StreamKind::Series if ch.is_episode() => ("series", ext),
        StreamKind::Series => return None,
    };
    Some(stream_url(&c, segment, &ch.provider_id, ext))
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

fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim();
    s.parse().ok().or_else(|| s.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f as i64))
}

/// Numbers or numeric strings as an integer.
fn int_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => parse_int(s),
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

/// Any JSON scalar as text; null, objects and arrays as None.
#[derive(Default, Debug)]
struct Lax(Option<String>);

impl Lax {
    fn text(&self) -> Option<String> {
        self.0.clone().filter(|s| !s.trim().is_empty())
    }

    fn int(&self) -> Option<i64> {
        self.0.as_deref().and_then(parse_int)
    }
}

impl<'de> Deserialize<'de> for Lax {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Lax;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_str<E>(self, v: &str) -> Result<Lax, E> {
                Ok(Lax(Some(v.to_string())))
            }
            fn visit_string<E>(self, v: String) -> Result<Lax, E> {
                Ok(Lax(Some(v)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Lax, E> {
                Ok(Lax(Some(v.to_string())))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Lax, E> {
                Ok(Lax(Some(v.to_string())))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Lax, E> {
                Ok(Lax(Some(v.to_string())))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Lax, E> {
                Ok(Lax(None))
            }
            fn visit_unit<E>(self) -> Result<Lax, E> {
                Ok(Lax(None))
            }
            fn visit_none<E>(self) -> Result<Lax, E> {
                Ok(Lax(None))
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Lax, D::Error> {
                d.deserialize_any(V)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Lax, A::Error> {
                while a.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Lax(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Lax, A::Error> {
                while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Lax(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// One list item: an object becomes `T`; anything else is skipped.
struct Elem<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Elem<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Elem<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a list item")
            }
            fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<Elem<T>, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(a)).map(|t| Elem(Some(t)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Elem<T>, A::Error> {
                while a.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Elem(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Elem<T>, E> {
                Ok(Elem(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Elem<T>, E> {
                Ok(Elem(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Elem<T>, E> {
                Ok(Elem(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Elem<T>, E> {
                Ok(Elem(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Elem<T>, E> {
                Ok(Elem(None))
            }
            fn visit_unit<E>(self) -> Result<Elem<T>, E> {
                Ok(Elem(None))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

/// An Xtream list: an array, or an object keyed by id (its values are the items).
struct List<T>(Vec<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for List<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = List<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a list")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<List<T>, A::Error> {
                let mut out = Vec::with_capacity(a.size_hint().unwrap_or(0));
                while let Some(Elem(e)) = a.next_element::<Elem<T>>()? {
                    out.extend(e);
                }
                Ok(List(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<List<T>, A::Error> {
                let mut out = Vec::new();
                while let Some((_, Elem(e))) = a.next_entry::<IgnoredAny, Elem<T>>()? {
                    out.extend(e);
                }
                Ok(List(out))
            }
            fn visit_str<E>(self, _: &str) -> Result<List<T>, E> {
                Ok(List(Vec::new()))
            }
            fn visit_i64<E>(self, _: i64) -> Result<List<T>, E> {
                Ok(List(Vec::new()))
            }
            fn visit_u64<E>(self, _: u64) -> Result<List<T>, E> {
                Ok(List(Vec::new()))
            }
            fn visit_f64<E>(self, _: f64) -> Result<List<T>, E> {
                Ok(List(Vec::new()))
            }
            fn visit_bool<E>(self, _: bool) -> Result<List<T>, E> {
                Ok(List(Vec::new()))
            }
            fn visit_unit<E>(self) -> Result<List<T>, E> {
                Ok(List(Vec::new()))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct RawCat {
    category_id: Lax,
    category_name: Lax,
}

/// The fields Play It Up reads from live, VOD and series list items.
#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct RawStream {
    num: Lax,
    name: Lax,
    stream_id: Lax,
    series_id: Lax,
    stream_icon: Lax,
    cover: Lax,
    epg_channel_id: Lax,
    category_id: Lax,
    tv_archive: Lax,
    tv_archive_duration: Lax,
    rating: Lax,
    #[serde(rename = "releaseDate")]
    release_date: Lax,
    plot: Lax,
    container_extension: Lax,
}

fn base_channel(src: &Source, id: String, kind: StreamKind, s: &RawStream) -> Channel {
    Channel {
        id: format!("{}:{id}", src.id),
        source_id: src.id.clone(),
        provider_id: id,
        kind,
        name: s.name.0.clone().unwrap_or_default(),
        logo: None,
        group: None,
        group_id: s.category_id.text(),
        url: String::new(),
        epg_channel_id: None,
        number: s.num.int(),
        catchup_days: None,
        rating: None,
        release_date: None,
        plot: None,
        container_extension: None,
    }
}

/// Shared tail of live/vod/series mapping: drop separators and duplicates, group names,
/// category counts. Categories keep the provider's order.
fn finish(cats: Vec<RawCat>, mut channels: Vec<Channel>) -> Catalog {
    let cats: Vec<(String, String)> =
        cats.into_iter().filter_map(|c| Some((c.category_id.0?, c.category_name.0.unwrap_or_default()))).collect();
    let names: HashMap<&str, &str> = cats.iter().map(|(id, n)| (id.as_str(), n.as_str())).collect();
    let mut seen = HashSet::new();
    channels.retain(|c| !is_separator(&c.name) && seen.insert(c.id.clone()));
    let mut counts: HashMap<String, usize> = HashMap::new();
    for c in &mut channels {
        if let Some(gid) = &c.group_id {
            c.group = names.get(gid.as_str()).map(|n| n.to_string());
            *counts.entry(gid.clone()).or_default() += 1;
        }
    }
    let categories = cats
        .iter()
        .map(|(id, name)| Category { id: id.clone(), name: name.clone(), count: counts.get(id).copied().unwrap_or(0) })
        .collect();
    Catalog { channels, categories }
}

pub fn map_live(src: &Source, cats: Vec<RawCat>, streams: Vec<RawStream>) -> Catalog {
    let channels = streams
        .iter()
        .filter_map(|s| {
            let id = s.stream_id.0.clone()?;
            let mut ch = base_channel(src, id, StreamKind::Live, s);
            ch.logo = s.stream_icon.0.as_deref().and_then(normalize_url);
            ch.epg_channel_id = s.epg_channel_id.text();
            if s.tv_archive.int() == Some(1) {
                ch.catchup_days = s.tv_archive_duration.int();
            }
            Some(ch)
        })
        .collect();
    finish(cats, channels)
}

pub fn map_vod(src: &Source, cats: Vec<RawCat>, streams: Vec<RawStream>) -> Catalog {
    let channels = streams
        .iter()
        .filter_map(|s| {
            let id = s.stream_id.0.clone()?;
            let mut ch = base_channel(src, id, StreamKind::Movie, s);
            ch.logo = s.stream_icon.0.as_deref().and_then(normalize_url);
            ch.rating = s.rating.0.clone();
            ch.release_date = s.release_date.0.clone();
            ch.plot = s.plot.0.clone();
            ch.container_extension = Some(s.container_extension.text().unwrap_or_else(|| "mp4".into()));
            Some(ch)
        })
        .collect();
    finish(cats, channels)
}

pub fn map_series(src: &Source, cats: Vec<RawCat>, streams: Vec<RawStream>) -> Catalog {
    let channels = streams
        .iter()
        .filter_map(|s| {
            let id = s.series_id.0.clone()?;
            let mut ch = base_channel(src, id, StreamKind::Series, s);
            ch.logo = s.cover.0.as_deref().and_then(normalize_url);
            ch.rating = s.rating.0.clone();
            ch.release_date = s.release_date.0.clone();
            ch.plot = s.plot.0.clone();
            Some(ch)
        })
        .collect();
    finish(cats, channels)
}

pub fn map_series_info(src: &Source, series_id: &str, raw: &Value) -> SeriesInfo {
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
                    url: String::new(),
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

    SeriesInfo {
        series_id: series_id.to_string(),
        name: show_name.unwrap_or_else(|| "Series".into()),
        cover: str_of(meta.get("cover")).and_then(|l| normalize_url(&l)),
        plot: str_of(meta.get("plot")),
        rating: str_of(meta.get("rating")),
        release_date: str_of(meta.get("releaseDate")),
        genre: str_of(meta.get("genre")),
        seasons,
        episodes,
    }
}

/// `get_vod_info`: some panels answer `"info": []` when they have nothing.
pub fn map_vod_info(raw: &Value) -> MovieInfo {
    let info = raw.get("info").filter(|i| i.is_object());
    let f = |k: &str| non_empty(info.and_then(|i| i.get(k))).map(|s| s.trim().to_string());
    MovieInfo {
        plot: f("plot").or_else(|| f("description")),
        genre: f("genre"),
        cast: f("cast").or_else(|| f("actors")),
        director: f("director"),
        release_date: f("releasedate").or_else(|| f("release_date")),
        rating: f("rating"),
        duration_secs: int_of(info.and_then(|i| i.get("duration_secs"))).filter(|d| *d > 0),
        poster: f("movie_image").or_else(|| f("cover_big")).and_then(|l| normalize_url(&l)),
    }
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

/// Checks the login; on success, a one-line account summary.
pub fn authenticate(src: &Source) -> Result<String, String> {
    let c = creds(src)?;
    let info: Value = api(&api_url(&c, &[]))?;
    let user = info.get("user_info");
    let field = |k: &str| user.and_then(|u| u.get(k));
    if int_of(field("auth")) != Some(1) {
        return Err(non_empty(field("message"))
            .unwrap_or_else(|| "Wrong username or password, or the account is no longer active.".into()));
    }
    let mut parts = vec![format!("Connected as {}", c.username)];
    parts.extend(non_empty(field("status")));
    if let Some(day) = int_of(field("exp_date")).filter(|t| *t > 0).and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
        parts.push(format!("expires {}", day.format("%b %-d, %Y")));
    }
    if let Some(n) = int_of(field("max_connections")).filter(|n| *n > 0) {
        parts.push(if n == 1 { "1 connection at a time".into() } else { format!("{n} connections at a time") });
    }
    Ok(parts.join(" · ") + ".")
}

/// Categories (optional on some panels: failure → empty) and streams, fetched in parallel.
fn fetch_pair(src: &Source, cat_action: &str, list_action: &str) -> Result<(Vec<RawCat>, Vec<RawStream>), String> {
    let c = creds(src)?;
    let (cat_url, list_url) = (api_url(&c, &[("action", cat_action)]), api_url(&c, &[("action", list_action)]));
    std::thread::scope(|s| {
        let cats = s.spawn(|| api::<List<RawCat>>(&cat_url).map(|l| l.0).unwrap_or_default());
        let streams = api::<List<RawStream>>(&list_url)?.0;
        Ok((cats.join().unwrap_or_default(), streams))
    })
}

pub fn fetch_live(src: &Source) -> Result<Catalog, String> {
    let (cats, streams) = fetch_pair(src, "get_live_categories", "get_live_streams")?;
    Ok(map_live(src, cats, streams))
}

pub fn fetch_vod(src: &Source) -> Result<Catalog, String> {
    let (cats, streams) = fetch_pair(src, "get_vod_categories", "get_vod_streams")?;
    Ok(map_vod(src, cats, streams))
}

pub fn fetch_series(src: &Source) -> Result<Catalog, String> {
    let (cats, streams) = fetch_pair(src, "get_series_categories", "get_series")?;
    Ok(map_series(src, cats, streams))
}

pub fn fetch_series_info(src: &Source, series_id: &str) -> Result<SeriesInfo, String> {
    let c = creds(src)?;
    let raw: Value = api(&api_url(&c, &[("action", "get_series_info"), ("series_id", series_id)]))?;
    Ok(map_series_info(src, series_id, &raw))
}

pub fn fetch_vod_info(src: &Source, vod_id: &str) -> Result<MovieInfo, String> {
    let c = creds(src)?;
    let raw: Value = api(&api_url(&c, &[("action", "get_vod_info"), ("vod_id", vod_id)]))?;
    Ok(map_vod_info(&raw))
}

pub fn short_epg(src: &Source, stream_id: &str, limit: u32) -> Result<Vec<EpgEntry>, String> {
    let c = creds(src)?;
    let limit = limit.to_string();
    let raw: Value = api(&api_url(&c, &[("action", "get_short_epg"), ("stream_id", stream_id), ("limit", &limit)]))?;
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

    fn list<T: DeserializeOwned>(v: Value) -> Vec<T> {
        serde_json::from_value::<List<T>>(v).unwrap().0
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
        let cats = json!([{"category_id": 2, "category_name": "US | News"}, {"category_id": "1", "category_name": "Empty"}, "junk"]);
        let streams = json!({
            "a": {"num": "3", "name": "CNN", "stream_id": "10", "stream_icon": "", "epg_channel_id": "cnn",
                  "category_id": "2", "tv_archive": "1", "tv_archive_duration": "7", "extra": {"deep": [1, 2]}},
            "b": {"name": "CNN dup", "stream_id": 10, "category_id": "2"},
            "c": {"name": "No id"},
            "d": {"name": "##### NEWS #####", "stream_id": 11, "category_id": "2"},
            "e": 5
        });
        let cat = map_live(&src(), list(cats), list(streams));
        assert_eq!(cat.channels.len(), 1);
        let ch = &cat.channels[0];
        assert_eq!(ch.id, "s:10");
        assert_eq!(ch.number, Some(3));
        assert_eq!(ch.group.as_deref(), Some("US | News"));
        assert_eq!(ch.catchup_days, Some(7));
        assert_eq!(ch.logo, None);
        assert_eq!(ch.url, "");
        assert_eq!(play_url(&src(), ch).unwrap(), "http://host:8080/live/u%20ser/p%26w/10.m3u8");
        // Provider order, not alphabetical.
        assert_eq!(cat.categories[0].name, "US | News");
        assert_eq!(cat.categories[0].count, 1);
        assert_eq!(cat.categories[1].count, 0);
    }

    #[test]
    fn maps_vod() {
        let cat = map_vod(&src(), Vec::new(), list(json!([{"name": "M", "stream_id": 5, "rating": 7.5, "container_extension": "mkv"}])));
        assert_eq!(play_url(&src(), &cat.channels[0]).unwrap(), "http://host:8080/movie/u%20ser/p%26w/5.mkv");
        assert_eq!(cat.channels[0].rating.as_deref(), Some("7.5"));
        assert!(cat.categories.is_empty());
        let info = map_vod_info(&json!({"info": {"plot": " Heist ", "movie_image": "i.example/p.jpg", "duration_secs": "5400", "cast": ""}}));
        assert_eq!((info.plot.as_deref(), info.duration_secs, info.cast), (Some("Heist"), Some(5400), None));
        assert_eq!(info.poster.as_deref(), Some("http://i.example/p.jpg"));
        assert_eq!(map_vod_info(&json!({"info": []})), MovieInfo::default());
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
        let info = map_series_info(&src(), "9", &raw);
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
        assert!(s1[1].channel.is_episode() && !s1[1].channel.is_show());
        assert_eq!(play_url(&src(), &s1[1].channel).unwrap(), "http://host:8080/series/u%20ser/p%26w/102.mkv");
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
