//! Xtream Codes `player_api.php` client. The big lists (tens of MB) parse into
//! typed, lenient structs so a load doesn't build a whole JSON tree in memory;
//! the small responses map from `serde_json::Value` because panels are loose with types.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use base64::Engine;
use serde::de::{DeserializeOwned, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;

use super::m3u::is_separator;
use super::model::{
    Catalog, CatalogBuilder, Channel, EntryInput, EpgEntry, Episode, LiveFormat, MovieInfo, Season, SeriesInfo, Source, SourceSpec, StreamKind,
    parse_rating_x10, parse_year,
};
use super::net::{get_json, get_json_seed};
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
fn map_login_err(e: String) -> String {
    match e.as_str() {
        "HTTP 401" | "HTTP 403" | "HTTP 513" => {
            format!("The provider refused the login ({e}). Check the username and password, and that the account is active.")
        }
        _ => e,
    }
}

fn api<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    get_json(url).map_err(map_login_err)
}

fn api_seed<S, T>(url: &str, make_seed: impl FnMut() -> S) -> Result<T, String>
where
    S: for<'de> DeserializeSeed<'de, Value = T>,
{
    get_json_seed(url, make_seed).map_err(map_login_err)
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
pub fn play_url(src: &Source, ch: &Channel, live_format: LiveFormat) -> Option<String> {
    let c = creds(src).ok()?;
    let ext = ch.container_extension.as_deref().filter(|e| !e.trim().is_empty()).unwrap_or("mp4");
    let (segment, ext) = match ch.kind {
        StreamKind::Live => ("live", live_format.ext()),
        StreamKind::Movie => ("movie", ext),
        StreamKind::Series if ch.is_episode() => ("series", ext),
        StreamKind::Series => return None,
    };
    Some(stream_url(&c, segment, &ch.provider_id, ext))
}

/// Xtream timeshift (catch-up) URL for a past programme on a channel with `catchup_days > 0`.
pub fn catchup_url(src: &Source, ch: &Channel, start_ms: i64, end_ms: i64, live_format: LiveFormat) -> Option<String> {
    if ch.kind != StreamKind::Live || !ch.catchup_days.is_some_and(|d| d > 0) || end_ms <= start_ms {
        return None;
    }
    let c = creds(src).ok()?;
    let dur_min = ((end_ms - start_ms) + 59_999) / 60_000;
    let start = chrono::DateTime::from_timestamp_millis(start_ms)?;
    let start_str = start.format("%Y-%m-%d:%H-%M").to_string();
    Some(format!(
        "{}/timeshift/{}/{}/{dur_min}/{start_str}/{}.{}",
        c.base,
        urlencoding::encode(c.username),
        urlencoding::encode(c.password),
        ch.provider_id,
        live_format.ext()
    ))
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
    category_id: Lax,
    epg_channel_id: Lax,
    tv_archive: Lax,
    tv_archive_duration: Lax,
    rating: Lax,
    #[serde(rename = "releaseDate")]
    release_date: Lax,
    plot: Lax,
    container_extension: Lax,
}

fn push_raw(builder: &mut CatalogBuilder, kind: StreamKind, s: &RawStream) {
    let provider_id = match kind {
        StreamKind::Series => s.series_id.0.as_deref(),
        _ => s.stream_id.0.as_deref(),
    };
    let Some(provider_id) = provider_id else { return };
    let name = s.name.0.as_deref().unwrap_or("");
    if is_separator(name) {
        return;
    }
    let logo_raw = match kind {
        StreamKind::Series => s.cover.0.as_deref(),
        _ => s.stream_icon.0.as_deref(),
    };
    let logo = logo_raw.and_then(normalize_url);
    let group_id = s.category_id.0.as_deref().filter(|g| !g.trim().is_empty());
    let catchup_days = if kind == StreamKind::Live && s.tv_archive.int() == Some(1) {
        s.tv_archive_duration.int()
    } else {
        None
    };
    let (year, rating_x10, plot, ext) = match kind {
        StreamKind::Live => (0, 0, None, None),
        StreamKind::Movie => (
            s.release_date.0.as_deref().map_or(0, parse_year),
            s.rating.0.as_deref().map_or(0, parse_rating_x10),
            s.plot.0.as_deref(),
            Some(s.container_extension.0.as_deref().filter(|e| !e.trim().is_empty()).unwrap_or("mp4")),
        ),
        StreamKind::Series => (
            s.release_date.0.as_deref().map_or(0, parse_year),
            s.rating.0.as_deref().map_or(0, parse_rating_x10),
            s.plot.0.as_deref(),
            None,
        ),
    };
    builder.push(EntryInput {
        provider_id,
        custom_id: None,
        kind,
        name,
        logo: logo.as_deref(),
        group_id,
        url: "",
        plot,
        epg_channel_id: (kind == StreamKind::Live).then_some(s.epg_channel_id.0.as_deref()).flatten(),
        number: s.num.int(),
        catchup_days,
        year,
        rating_x10,
        ext,
    });
}

fn raw_cats(cats: Vec<RawCat>) -> Vec<(String, String)> {
    cats.into_iter().filter_map(|c| Some((c.category_id.0?, c.category_name.0.unwrap_or_default()))).collect()
}

/// Streams a JSON array or id-keyed object of `RawStream` directly into a compact `Catalog`,
/// dropping each `RawStream` immediately after writing into the string arena.
struct CatalogSeed<'a> {
    source_id: &'a str,
    kind: StreamKind,
    cats: &'a [(String, String)],
}

impl<'de> DeserializeSeed<'de> for CatalogSeed<'_> {
    type Value = Catalog;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Catalog, D::Error> {
        struct V<'a> {
            builder: CatalogBuilder,
            kind: StreamKind,
            _m: PhantomData<&'a ()>,
        }
        impl<'de> Visitor<'de> for V<'_> {
            type Value = Catalog;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a stream list")
            }
            fn visit_seq<A: SeqAccess<'de>>(mut self, mut a: A) -> Result<Catalog, A::Error> {
                while let Some(Elem(e)) = a.next_element::<Elem<RawStream>>()? {
                    if let Some(raw) = e {
                        push_raw(&mut self.builder, self.kind, &raw);
                    }
                }
                Ok(self.builder.finish())
            }
            fn visit_map<A: MapAccess<'de>>(mut self, mut a: A) -> Result<Catalog, A::Error> {
                while let Some((_, Elem(e))) = a.next_entry::<IgnoredAny, Elem<RawStream>>()? {
                    if let Some(raw) = e {
                        push_raw(&mut self.builder, self.kind, &raw);
                    }
                }
                Ok(self.builder.finish())
            }
            fn visit_str<E>(self, _: &str) -> Result<Catalog, E> {
                Ok(self.builder.finish())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Catalog, E> {
                Ok(self.builder.finish())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Catalog, E> {
                Ok(self.builder.finish())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Catalog, E> {
                Ok(self.builder.finish())
            }
            fn visit_bool<E>(self, _: bool) -> Result<Catalog, E> {
                Ok(self.builder.finish())
            }
            fn visit_unit<E>(self) -> Result<Catalog, E> {
                Ok(self.builder.finish())
            }
        }
        let builder = CatalogBuilder::new(self.source_id, self.cats.to_vec());
        d.deserialize_any(V { builder, kind: self.kind, _m: PhantomData })
    }
}

#[cfg(test)]
pub fn map_live(src: &Source, cats: Vec<RawCat>, streams: Vec<RawStream>) -> Catalog {
    let mut b = CatalogBuilder::new(&src.id, raw_cats(cats));
    for s in &streams {
        push_raw(&mut b, StreamKind::Live, s);
    }
    b.finish()
}

#[cfg(test)]
pub fn map_vod(src: &Source, cats: Vec<RawCat>, streams: Vec<RawStream>) -> Catalog {
    let mut b = CatalogBuilder::new(&src.id, raw_cats(cats));
    for s in &streams {
        push_raw(&mut b, StreamKind::Movie, s);
    }
    b.finish()
}

#[cfg(test)]
#[allow(dead_code)]
pub fn map_series(src: &Source, cats: Vec<RawCat>, streams: Vec<RawStream>) -> Catalog {
    let mut b = CatalogBuilder::new(&src.id, raw_cats(cats));
    for s in &streams {
        push_raw(&mut b, StreamKind::Series, s);
    }
    b.finish()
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

/// Categories first (small), then stream the big list directly into a compact `Catalog`.
fn fetch_kind(src: &Source, cat_action: &str, list_action: &str, kind: StreamKind) -> Result<Catalog, String> {
    let c = creds(src)?;
    let cat_url = api_url(&c, &[("action", cat_action)]);
    let list_url = api_url(&c, &[("action", list_action)]);
    let cats = raw_cats(api::<List<RawCat>>(&cat_url).map(|l| l.0).unwrap_or_default());
    api_seed(&list_url, || CatalogSeed { source_id: &src.id, kind, cats: &cats })
}

pub fn fetch_live(src: &Source) -> Result<Catalog, String> {
    fetch_kind(src, "get_live_categories", "get_live_streams", StreamKind::Live)
}

pub fn fetch_vod(src: &Source) -> Result<Catalog, String> {
    fetch_kind(src, "get_vod_categories", "get_vod_streams", StreamKind::Movie)
}

pub fn fetch_series(src: &Source) -> Result<Catalog, String> {
    fetch_kind(src, "get_series_categories", "get_series", StreamKind::Series)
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
        assert_eq!(cat.len(), 1);
        let ch = cat.get(0).unwrap().to_channel();
        assert_eq!(ch.id, "s:10");
        assert_eq!(ch.number, Some(3));
        assert_eq!(ch.group.as_deref(), Some("US | News"));
        assert_eq!(ch.catchup_days, Some(7));
        assert_eq!(ch.logo, None);
        assert_eq!(ch.url, "");
        assert_eq!(play_url(&src(), &ch, LiveFormat::Hls).unwrap(), "http://host:8080/live/u%20ser/p%26w/10.m3u8");
        assert_eq!(play_url(&src(), &ch, LiveFormat::Ts).unwrap(), "http://host:8080/live/u%20ser/p%26w/10.ts");
        assert_eq!(ch.epg_channel_id.as_deref(), Some("cnn"));
        assert_eq!(
            catchup_url(&src(), &ch, 1_700_000_000_000, 1_700_003_600_000, LiveFormat::Ts).unwrap(),
            "http://host:8080/timeshift/u%20ser/p%26w/60/2023-11-14:22-13/10.ts"
        );
        // Provider order, not alphabetical.
        assert_eq!(cat.categories[0].name, "US | News");
        assert_eq!(cat.categories[0].count, 1);
        assert_eq!(cat.categories[1].count, 0);
    }

    #[test]
    fn maps_vod() {
        let cat = map_vod(&src(), Vec::new(), list(json!([{"name": "M", "stream_id": 5, "rating": 7.5, "container_extension": "mkv"}])));
        let ch = cat.get(0).unwrap().to_channel();
        assert_eq!(play_url(&src(), &ch, LiveFormat::Hls).unwrap(), "http://host:8080/movie/u%20ser/p%26w/5.mkv");
        assert_eq!(ch.rating.as_deref(), Some("7.5"));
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
        assert_eq!(play_url(&src(), &s1[1].channel, LiveFormat::Hls).unwrap(), "http://host:8080/series/u%20ser/p%26w/102.mkv");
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
