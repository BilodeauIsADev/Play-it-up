//! Data types shared by the core services and the UI layer.
//! Field names follow the old Electron app's JSON so its store can be imported.

use std::collections::HashMap;
use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SourceSpec {
    #[serde(rename_all = "camelCase")]
    Xtream {
        server_url: String,
        username: String,
        /// Kept in the OS keyring; empty in the JSON store unless the keyring is unavailable.
        #[serde(default)]
        password: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epg_url: Option<String>,
    },
    #[serde(rename = "m3u-url", rename_all = "camelCase")]
    M3uUrl {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epg_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_agent: Option<String>,
    },
    #[serde(rename = "m3u-file", rename_all = "camelCase")]
    M3uFile {
        file_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epg_url: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    #[serde(flatten)]
    pub spec: SourceSpec,
}

impl Source {
    pub fn is_xtream(&self) -> bool {
        matches!(self.spec, SourceSpec::Xtream { .. })
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum StreamKind {
    Live = 0,
    Movie = 1,
    Series = 2,
}

impl StreamKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamKind::Live => "live",
            StreamKind::Movie => "movie",
            StreamKind::Series => "series",
        }
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(StreamKind::Live),
            1 => Some(StreamKind::Movie),
            2 => Some(StreamKind::Series),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    /// Stable id within a source: `{sourceId}:{streamId}` (episodes: `{sourceId}:ep:{id}`).
    pub id: String,
    pub source_id: String,
    pub provider_id: String,
    pub kind: StreamKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Playable URL for M3U entries. Empty for Xtream: those URLs carry the password, so
    /// they are built at play time (`xtream::play_url`) and never saved.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epg_channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catchup_days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_extension: Option<String>,
}

impl Channel {
    /// A series entry from the catalog (not an episode): opens the show page.
    pub fn is_show(&self) -> bool {
        self.kind == StreamKind::Series && !self.is_episode()
    }

    pub fn is_episode(&self) -> bool {
        self.kind == StreamKind::Series && self.id.contains(":ep:")
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Category {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub count: usize,
}

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;
const BIN_MAGIC: &[u8; 8] = b"PIUCAT04";
const MAX_BIN_ENTRIES: usize = 5_000_000;
const MAX_BIN_STRINGS: usize = 512 << 20;

#[inline]
pub fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(FNV_OFFSET, |h, b| (h ^ b as u64).wrapping_mul(FNV_PRIME))
}

/// FNV-1a of `"{a}{sep}{b}"` without allocating.
#[inline]
pub fn fnv1a_pair(a: &str, sep: u8, b: &str) -> u64 {
    let h = a.bytes().fold(FNV_OFFSET, |h, x| (h ^ x as u64).wrapping_mul(FNV_PRIME));
    let h = (h ^ sep as u64).wrapping_mul(FNV_PRIME);
    b.bytes().fold(h, |h, x| (h ^ x as u64).wrapping_mul(FNV_PRIME))
}

pub fn parse_year(date: &str) -> u16 {
    let d = date.trim();
    if d.len() >= 4 && d.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        d[..4].parse().unwrap_or(0)
    } else {
        0
    }
}

pub fn parse_rating_x10(s: &str) -> u16 {
    match s.trim().parse::<f32>() {
        Ok(v) if v.is_finite() && v > 0.0 => (v * 10.0).round().clamp(1.0, u16::MAX as f32) as u16,
        _ => 0,
    }
}

pub fn format_rating_x10(r: u16) -> String {
    if r == 0 { String::new() } else { format!("{}.{}", r / 10, r % 10) }
}

/// Byte offset and length into `Catalog::strings`. `len == 0` means empty/absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Span {
    off: u32,
    len: u16,
}

impl Span {
    #[inline]
    fn get(self, arena: &str) -> &str {
        if self.len == 0 {
            ""
        } else {
            let start = self.off as usize;
            &arena[start..start + self.len as usize]
        }
    }

    fn valid(self, arena: &str) -> bool {
        if self.len == 0 {
            return true;
        }
        let start = self.off as usize;
        let Some(end) = start.checked_add(self.len as usize) else { return false };
        end <= arena.len() && arena.is_char_boundary(start) && arena.is_char_boundary(end)
    }
}

fn push_span(arena: &mut String, s: &str) -> Span {
    if s.is_empty() {
        return Span::default();
    }
    let mut len = s.len().min(u16::MAX as usize);
    while !s.is_char_boundary(len) {
        len -= 1;
    }
    let Ok(off) = u32::try_from(arena.len()) else {
        return Span::default();
    };
    arena.push_str(&s[..len]);
    Span { off, len: len as u16 }
}

/// Compact fixed-size record (60 bytes) pointing into `Catalog`'s single string arena.
/// Offset and length fields are stored flat so 2-byte padding never inflates `Entry` past 64 bytes.
#[derive(Clone, Copy, Debug)]
struct Entry {
    name_off: u32,
    logo_off: u32,
    provider_id_off: u32,
    /// Non-empty only when the channel's id isn't `{source_id}:{provider_id}` (M3U).
    id_off: u32,
    /// Non-empty only for M3U; Xtream stream URLs are built at play time.
    url_off: u32,
    plot_off: u32,
    epg_channel_id_off: u32,
    /// `i32::MIN` = None.
    number: i32,
    /// `< categories.len()` indexes `categories`; `>= categories.len()` (and `!= u32::MAX`)
    /// indexes `extra_group_ids[idx - categories.len()]`.
    cat_idx: u32,
    name_len: u16,
    logo_len: u16,
    provider_id_len: u16,
    id_len: u16,
    url_len: u16,
    plot_len: u16,
    epg_channel_id_len: u16,
    /// 4-digit year; 0 = None.
    year: u16,
    /// Rating × 10 rounded; 0 = None.
    rating_x10: u16,
    /// `-1` = None.
    catchup_days: i16,
    /// `0` = None; `1..` indexes `exts[ext_idx - 1]`.
    ext_idx: u8,
    kind: StreamKind,
}

impl Entry {
    #[inline] fn name(self) -> Span { Span { off: self.name_off, len: self.name_len } }
    #[inline] fn logo(self) -> Span { Span { off: self.logo_off, len: self.logo_len } }
    #[inline] fn provider_id(self) -> Span { Span { off: self.provider_id_off, len: self.provider_id_len } }
    #[inline] fn id(self) -> Span { Span { off: self.id_off, len: self.id_len } }
    #[inline] fn url(self) -> Span { Span { off: self.url_off, len: self.url_len } }
    #[inline] fn plot(self) -> Span { Span { off: self.plot_off, len: self.plot_len } }
    #[inline] fn epg_channel_id(self) -> Span { Span { off: self.epg_channel_id_off, len: self.epg_channel_id_len } }
}

/// Arena-packed catalog: 250k items live in ~35 MB across a few contiguous allocations
/// instead of ~350 MB across millions of per-field heap allocations.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub source_id: String,
    pub categories: Vec<Category>,
    extra_group_ids: Vec<String>,
    exts: Vec<String>,
    strings: String,
    entries: Vec<Entry>,
    index: HashMap<u64, u32>,
}

/// Borrowed, zero-allocation view of one catalog entry.
#[derive(Clone, Copy)]
pub struct EntryRef<'a> {
    cat: &'a Catalog,
    idx: usize,
}

impl<'a> EntryRef<'a> {
    #[inline]
    fn e(self) -> &'a Entry {
        &self.cat.entries[self.idx]
    }

    #[inline]
    pub fn index(self) -> usize {
        self.idx
    }

    #[inline]
    pub fn provider_id(self) -> &'a str {
        self.e().provider_id().get(&self.cat.strings)
    }

    #[inline]
    pub fn kind(self) -> StreamKind {
        self.e().kind
    }

    #[inline]
    pub fn is_episode(self) -> bool {
        let e = self.e();
        e.kind == StreamKind::Series && e.id_len > 0 && e.id().get(&self.cat.strings).contains(":ep:")
    }

    #[inline]
    pub fn is_show(self) -> bool {
        self.e().kind == StreamKind::Series && !self.is_episode()
    }

    #[inline]
    pub fn name(self) -> &'a str {
        self.e().name().get(&self.cat.strings)
    }

    #[inline]
    pub fn logo(self) -> Option<&'a str> {
        let s = self.e().logo().get(&self.cat.strings);
        (!s.is_empty()).then_some(s)
    }

    #[inline]
    pub fn cat_idx(self) -> Option<usize> {
        let i = self.e().cat_idx as usize;
        (i < self.cat.categories.len()).then_some(i)
    }

    #[inline]
    pub fn group(self) -> Option<&'a str> {
        self.cat_idx().map(|i| self.cat.categories[i].name.as_str())
    }

    #[inline]
    pub fn group_id(self) -> Option<&'a str> {
        let raw = self.e().cat_idx;
        if raw == u32::MAX {
            return None;
        }
        let i = raw as usize;
        if let Some(c) = self.cat.categories.get(i) {
            Some(c.id.as_str())
        } else {
            self.cat.extra_group_ids.get(i - self.cat.categories.len()).map(String::as_str)
        }
    }

    #[inline]
    pub fn url(self) -> &'a str {
        self.e().url().get(&self.cat.strings)
    }

    #[inline]
    pub fn plot(self) -> Option<&'a str> {
        let s = self.e().plot().get(&self.cat.strings);
        (!s.is_empty()).then_some(s)
    }

    #[inline]
    pub fn epg_channel_id(self) -> Option<&'a str> {
        let s = self.e().epg_channel_id().get(&self.cat.strings);
        (!s.is_empty()).then_some(s)
    }

    #[inline]
    pub fn number(self) -> Option<i64> {
        let n = self.e().number;
        (n != i32::MIN).then_some(n as i64)
    }

    #[inline]
    pub fn catchup_days(self) -> Option<i64> {
        let n = self.e().catchup_days;
        (n >= 0).then_some(n as i64)
    }

    #[inline]
    pub fn year(self) -> Option<u16> {
        let y = self.e().year;
        (y != 0).then_some(y)
    }

    #[inline]
    pub fn rating_x10(self) -> Option<u16> {
        let r = self.e().rating_x10;
        (r != 0).then_some(r)
    }

    #[inline]
    pub fn container_extension(self) -> Option<&'a str> {
        let i = self.e().ext_idx as usize;
        (i > 0).then(|| self.cat.exts[i - 1].as_str())
    }

    #[inline]
    pub fn id_eq(self, other: &str) -> bool {
        let e = self.e();
        if e.id_len > 0 {
            e.id().get(&self.cat.strings) == other
        } else {
            other
                .strip_prefix(self.cat.source_id.as_str())
                .and_then(|r| r.strip_prefix(':'))
                .is_some_and(|pid| pid == e.provider_id().get(&self.cat.strings))
        }
    }

    pub fn id_string(self) -> String {
        let e = self.e();
        if e.id_len > 0 {
            e.id().get(&self.cat.strings).to_string()
        } else {
            let pid = e.provider_id().get(&self.cat.strings);
            let mut s = String::with_capacity(self.cat.source_id.len() + 1 + pid.len());
            s.push_str(&self.cat.source_id);
            s.push(':');
            s.push_str(pid);
            s
        }
    }

    /// Materialize a full owned `Channel` (for playback, recents, details overlays).
    pub fn to_channel(self) -> Channel {
        Channel {
            id: self.id_string(),
            source_id: self.cat.source_id.clone(),
            provider_id: self.provider_id().to_string(),
            kind: self.kind(),
            name: self.name().to_string(),
            logo: self.logo().map(str::to_string),
            group: self.group().map(str::to_string),
            group_id: self.group_id().map(str::to_string),
            url: self.url().to_string(),
            epg_channel_id: self.epg_channel_id().map(str::to_string),
            number: self.number(),
            catchup_days: self.catchup_days(),
            rating: self.rating_x10().map(format_rating_x10),
            release_date: self.year().map(|y| y.to_string()),
            plot: self.plot().map(str::to_string),
            container_extension: self.container_extension().map(str::to_string),
        }
    }
}

impl Catalog {
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<EntryRef<'_>> {
        (idx < self.entries.len()).then_some(EntryRef { cat: self, idx })
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = EntryRef<'_>> {
        (0..self.entries.len()).map(move |idx| EntryRef { cat: self, idx })
    }

    #[inline]
    pub fn find_idx(&self, id: &str) -> Option<usize> {
        let &i = self.index.get(&fnv1a(id))?;
        let e = self.get(i as usize)?;
        e.id_eq(id).then_some(i as usize)
    }

    #[inline]
    pub fn find(&self, id: &str) -> Option<EntryRef<'_>> {
        self.find_idx(id).and_then(|i| self.get(i))
    }

    /// Build a compact catalog from legacy `Channel` records (tests & pre-0.4.1 cache migration).
    pub fn from_channels(source_id: &str, channels: Vec<Channel>, categories: Vec<Category>) -> Catalog {
        let mut b = CatalogBuilder::new(source_id, categories.into_iter().map(|c| (c.id, c.name)).collect());
        for ch in channels {
            let expected = ch
                .id
                .strip_prefix(source_id)
                .and_then(|r| r.strip_prefix(':'))
                .is_some_and(|p| p == ch.provider_id);
            let custom_id = (!expected).then_some(ch.id.as_str());
            let year = ch.release_date.as_deref().map_or(0, parse_year);
            let rating_x10 = ch.rating.as_deref().map_or(0, parse_rating_x10);
            b.push(EntryInput {
                provider_id: &ch.provider_id,
                custom_id,
                kind: ch.kind,
                name: &ch.name,
                logo: ch.logo.as_deref(),
                group_id: ch.group_id.as_deref().or(ch.group.as_deref()),
                url: &ch.url,
                plot: ch.plot.as_deref(),
                epg_channel_id: ch.epg_channel_id.as_deref(),
                number: ch.number,
                catchup_days: ch.catchup_days,
                year,
                rating_x10,
                ext: ch.container_extension.as_deref(),
            });
        }
        b.finish()
    }

    /// Stream this catalog into a compact binary file with zero large intermediate allocations.
    pub fn write_binary(&self, ts: i64, mut w: impl Write) -> io::Result<()> {
        fn w_u32(w: &mut impl Write, v: u32) -> io::Result<()> {
            w.write_all(&v.to_le_bytes())
        }
        fn w_str(w: &mut impl Write, s: &str) -> io::Result<()> {
            w_u32(w, u32::try_from(s.len()).map_err(|_| io::ErrorKind::InvalidInput)?)?;
            w.write_all(s.as_bytes())
        }
        w.write_all(BIN_MAGIC)?;
        w.write_all(&ts.to_le_bytes())?;
        w_str(&mut w, &self.source_id)?;
        w_u32(&mut w, self.categories.len() as u32)?;
        for c in &self.categories {
            w_str(&mut w, &c.id)?;
            w_str(&mut w, &c.name)?;
            w_u32(&mut w, c.count as u32)?;
        }
        w_u32(&mut w, self.extra_group_ids.len() as u32)?;
        for g in &self.extra_group_ids {
            w_str(&mut w, g)?;
        }
        w_u32(&mut w, self.exts.len() as u32)?;
        for x in &self.exts {
            w_str(&mut w, x)?;
        }
        w_str(&mut w, &self.strings)?;
        w_u32(&mut w, self.entries.len() as u32)?;
        let mut rec = [0u8; 58];
        for e in &self.entries {
            rec[0..4].copy_from_slice(&e.name_off.to_le_bytes());
            rec[4..6].copy_from_slice(&e.name_len.to_le_bytes());
            rec[6..10].copy_from_slice(&e.logo_off.to_le_bytes());
            rec[10..12].copy_from_slice(&e.logo_len.to_le_bytes());
            rec[12..16].copy_from_slice(&e.provider_id_off.to_le_bytes());
            rec[16..18].copy_from_slice(&e.provider_id_len.to_le_bytes());
            rec[18..22].copy_from_slice(&e.id_off.to_le_bytes());
            rec[22..24].copy_from_slice(&e.id_len.to_le_bytes());
            rec[24..28].copy_from_slice(&e.url_off.to_le_bytes());
            rec[28..30].copy_from_slice(&e.url_len.to_le_bytes());
            rec[30..34].copy_from_slice(&e.plot_off.to_le_bytes());
            rec[34..36].copy_from_slice(&e.plot_len.to_le_bytes());
            rec[36..40].copy_from_slice(&e.epg_channel_id_off.to_le_bytes());
            rec[40..42].copy_from_slice(&e.epg_channel_id_len.to_le_bytes());
            rec[42..46].copy_from_slice(&e.number.to_le_bytes());
            rec[46..50].copy_from_slice(&e.cat_idx.to_le_bytes());
            rec[50..52].copy_from_slice(&e.year.to_le_bytes());
            rec[52..54].copy_from_slice(&e.rating_x10.to_le_bytes());
            let cd = (e.catchup_days as u16).to_le_bytes();
            rec[54] = cd[0];
            rec[55] = cd[1];
            rec[56] = e.ext_idx;
            rec[57] = e.kind as u8;
            w.write_all(&rec)?;
        }
        Ok(())
    }

    /// Stream a compact binary cache back from disk, validating all offsets and UTF-8.
    pub fn read_binary(mut r: impl Read) -> Option<(i64, Catalog)> {
        fn r_u32(r: &mut impl Read) -> Option<u32> {
            let mut b = [0u8; 4];
            r.read_exact(&mut b).ok()?;
            Some(u32::from_le_bytes(b))
        }
        fn r_str(r: &mut impl Read, max: usize) -> Option<String> {
            let len = r_u32(r)? as usize;
            if len > max {
                return None;
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf).ok()?;
            String::from_utf8(buf).ok()
        }
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).ok()?;
        if &magic != BIN_MAGIC {
            return None;
        }
        let mut ts_b = [0u8; 8];
        r.read_exact(&mut ts_b).ok()?;
        let ts = i64::from_le_bytes(ts_b);
        let source_id = r_str(&mut r, 4096)?;
        let n_cats = r_u32(&mut r)? as usize;
        if n_cats > 500_000 {
            return None;
        }
        let mut categories = Vec::with_capacity(n_cats);
        for _ in 0..n_cats {
            let id = r_str(&mut r, 4096)?;
            let name = r_str(&mut r, 4096)?;
            let count = r_u32(&mut r)? as usize;
            categories.push(Category { id, name, count });
        }
        let n_extra = r_u32(&mut r)? as usize;
        if n_extra > 500_000 {
            return None;
        }
        let mut extra_group_ids = Vec::with_capacity(n_extra);
        for _ in 0..n_extra {
            extra_group_ids.push(r_str(&mut r, 4096)?);
        }
        let n_exts = r_u32(&mut r)? as usize;
        if n_exts > 255 {
            return None;
        }
        let mut exts = Vec::with_capacity(n_exts);
        for _ in 0..n_exts {
            exts.push(r_str(&mut r, 256)?);
        }
        let strings = r_str(&mut r, MAX_BIN_STRINGS)?;
        let n_entries = r_u32(&mut r)? as usize;
        if n_entries > MAX_BIN_ENTRIES {
            return None;
        }
        let max_cat = categories.len().checked_add(extra_group_ids.len())?;
        let mut entries = Vec::with_capacity(n_entries);
        let mut index = HashMap::with_capacity(n_entries);
        let mut buf = [0u8; 58];
        for i in 0..n_entries {
            r.read_exact(&mut buf).ok()?;
            let span = |at: usize| Span {
                off: u32::from_le_bytes(buf[at..at + 4].try_into().unwrap()),
                len: u16::from_le_bytes(buf[at + 4..at + 6].try_into().unwrap()),
            };
            let name = span(0);
            let logo = span(6);
            let provider_id = span(12);
            let id = span(18);
            let url = span(24);
            let plot = span(30);
            let epg_channel_id = span(36);
            if !(name.valid(&strings)
                && logo.valid(&strings)
                && provider_id.valid(&strings)
                && id.valid(&strings)
                && url.valid(&strings)
                && plot.valid(&strings)
                && epg_channel_id.valid(&strings))
            {
                return None;
            }
            let number = i32::from_le_bytes(buf[42..46].try_into().unwrap());
            let cat_idx = u32::from_le_bytes(buf[46..50].try_into().unwrap());
            if cat_idx != u32::MAX && (cat_idx as usize) >= max_cat {
                return None;
            }
            let year = u16::from_le_bytes(buf[50..52].try_into().unwrap());
            let rating_x10 = u16::from_le_bytes(buf[52..54].try_into().unwrap());
            let catchup_days = i16::from_le_bytes(buf[54..56].try_into().unwrap());
            let ext_idx = buf[56];
            if ext_idx as usize > exts.len() {
                return None;
            }
            let kind = StreamKind::from_u8(buf[57])?;
            let hash = if id.len > 0 { fnv1a(id.get(&strings)) } else { fnv1a_pair(&source_id, b':', provider_id.get(&strings)) };
            index.entry(hash).or_insert(i as u32);
            entries.push(Entry {
                name_off: name.off,
                name_len: name.len,
                logo_off: logo.off,
                logo_len: logo.len,
                provider_id_off: provider_id.off,
                provider_id_len: provider_id.len,
                id_off: id.off,
                id_len: id.len,
                url_off: url.off,
                url_len: url.len,
                plot_off: plot.off,
                plot_len: plot.len,
                epg_channel_id_off: epg_channel_id.off,
                epg_channel_id_len: epg_channel_id.len,
                number,
                cat_idx,
                year,
                rating_x10,
                catchup_days,
                ext_idx,
                kind,
            });
        }
        Some((ts, Catalog { source_id, categories, extra_group_ids, exts, strings, entries, index }))
    }
}

pub struct EntryInput<'a> {
    pub provider_id: &'a str,
    /// Only needed when the channel id isn't `{source_id}:{provider_id}` (M3U).
    pub custom_id: Option<&'a str>,
    pub kind: StreamKind,
    pub name: &'a str,
    pub logo: Option<&'a str>,
    pub group_id: Option<&'a str>,
    pub url: &'a str,
    pub plot: Option<&'a str>,
    pub epg_channel_id: Option<&'a str>,
    pub number: Option<i64>,
    pub catchup_days: Option<i64>,
    pub year: u16,
    pub rating_x10: u16,
    pub ext: Option<&'a str>,
}

/// Builds an arena-packed `Catalog` in a single streaming pass with inline deduplication.
pub struct CatalogBuilder {
    source_id: String,
    categories: Vec<Category>,
    cat_by_id: HashMap<String, u32>,
    extra_group_ids: Vec<String>,
    extra_by_id: HashMap<String, u32>,
    exts: Vec<String>,
    strings: String,
    entries: Vec<Entry>,
    index: HashMap<u64, u32>,
}

impl CatalogBuilder {
    pub fn new(source_id: &str, cats: Vec<(String, String)>) -> Self {
        let mut categories = Vec::with_capacity(cats.len());
        let mut cat_by_id = HashMap::with_capacity(cats.len());
        for (id, name) in cats {
            let idx = categories.len() as u32;
            cat_by_id.entry(id.clone()).or_insert(idx);
            categories.push(Category { id, name, count: 0 });
        }
        Self {
            source_id: source_id.to_string(),
            categories,
            cat_by_id,
            extra_group_ids: Vec::new(),
            extra_by_id: HashMap::new(),
            exts: Vec::new(),
            strings: String::new(),
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// Ensure a category exists (used by M3U playlists where groups arrive inline).
    pub fn ensure_category(&mut self, name: &str) -> u32 {
        if let Some(&idx) = self.cat_by_id.get(name) {
            return idx;
        }
        let idx = self.categories.len() as u32;
        self.cat_by_id.insert(name.to_string(), idx);
        self.categories.push(Category { id: name.to_string(), name: name.to_string(), count: 0 });
        idx
    }

    fn resolve_cat(&mut self, group_id: Option<&str>) -> u32 {
        let Some(gid) = group_id.filter(|g| !g.is_empty()) else {
            return u32::MAX;
        };
        if let Some(&idx) = self.cat_by_id.get(gid) {
            self.categories[idx as usize].count += 1;
            return idx;
        }
        if let Some(&idx) = self.extra_by_id.get(gid) {
            return self.categories.len() as u32 + idx;
        }
        let idx = self.extra_group_ids.len() as u32;
        self.extra_by_id.insert(gid.to_string(), idx);
        self.extra_group_ids.push(gid.to_string());
        self.categories.len() as u32 + idx
    }

    fn resolve_ext(&mut self, ext: Option<&str>) -> u8 {
        let Some(ext) = ext.filter(|e| !e.is_empty()) else {
            return 0;
        };
        if let Some(pos) = self.exts.iter().position(|x| x == ext) {
            return (pos + 1) as u8;
        }
        if self.exts.len() >= 255 {
            return 0;
        }
        self.exts.push(ext.to_string());
        self.exts.len() as u8
    }

    fn id_eq_at(&self, at: usize, custom_id: Option<&str>, provider_id: &str) -> bool {
        let e = &self.entries[at];
        match custom_id {
            Some(cid) => {
                if e.id_len > 0 {
                    e.id().get(&self.strings) == cid
                } else {
                    cid.strip_prefix(self.source_id.as_str())
                        .and_then(|r| r.strip_prefix(':'))
                        .is_some_and(|pid| pid == e.provider_id().get(&self.strings))
                }
            }
            None => {
                if e.id_len == 0 {
                    e.provider_id().get(&self.strings) == provider_id
                } else {
                    e.id().get(&self.strings)
                        .strip_prefix(self.source_id.as_str())
                        .and_then(|r| r.strip_prefix(':'))
                        .is_some_and(|pid| pid == provider_id)
                }
            }
        }
    }

    /// Push one entry; returns false if it was a duplicate id.
    pub fn push(&mut self, input: EntryInput<'_>) -> bool {
        let hash = match input.custom_id {
            Some(cid) => fnv1a(cid),
            None => fnv1a_pair(&self.source_id, b':', input.provider_id),
        };
        if let Some(&prev) = self.index.get(&hash)
            && self.id_eq_at(prev as usize, input.custom_id, input.provider_id)
        {
            return false;
        }
        let cat_idx = self.resolve_cat(input.group_id);
        let ext_idx = self.resolve_ext(input.ext);
        let entry_idx = self.entries.len() as u32;
        self.index.entry(hash).or_insert(entry_idx);
        let name = push_span(&mut self.strings, input.name);
        let logo = input.logo.map_or(Span::default(), |s| push_span(&mut self.strings, s));
        let provider_id = push_span(&mut self.strings, input.provider_id);
        let id = input.custom_id.map_or(Span::default(), |s| push_span(&mut self.strings, s));
        let url = push_span(&mut self.strings, input.url);
        let plot = input.plot.map_or(Span::default(), |s| push_span(&mut self.strings, s));
        let epg_channel_id = input.epg_channel_id.map_or(Span::default(), |s| push_span(&mut self.strings, s));
        let e = Entry {
            name_off: name.off,
            name_len: name.len,
            logo_off: logo.off,
            logo_len: logo.len,
            provider_id_off: provider_id.off,
            provider_id_len: provider_id.len,
            id_off: id.off,
            id_len: id.len,
            url_off: url.off,
            url_len: url.len,
            plot_off: plot.off,
            plot_len: plot.len,
            epg_channel_id_off: epg_channel_id.off,
            epg_channel_id_len: epg_channel_id.len,
            number: input.number.and_then(|n| i32::try_from(n).ok()).filter(|&n| n != i32::MIN).unwrap_or(i32::MIN),
            cat_idx,
            year: input.year,
            rating_x10: input.rating_x10,
            catchup_days: input.catchup_days.and_then(|n| i16::try_from(n).ok()).filter(|&n| n >= 0).unwrap_or(-1),
            ext_idx,
            kind: input.kind,
        };
        self.entries.push(e);
        true
    }

    pub fn finish(mut self) -> Catalog {
        self.categories.shrink_to_fit();
        self.extra_group_ids.shrink_to_fit();
        self.exts.shrink_to_fit();
        self.strings.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.index.shrink_to_fit();
        Catalog {
            source_id: self.source_id,
            categories: self.categories,
            extra_group_ids: self.extra_group_ids,
            exts: self.exts,
            strings: self.strings,
            entries: self.entries,
            index: self.index,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EpgEntry {
    pub channel_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Unix milliseconds.
    pub start: i64,
    pub end: i64,
}

/// Extra details for a movie (Xtream `get_vod_info`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MovieInfo {
    pub plot: Option<String>,
    pub genre: Option<String>,
    pub cast: Option<String>,
    pub director: Option<String>,
    pub release_date: Option<String>,
    pub rating: Option<String>,
    pub duration_secs: Option<i64>,
    pub poster: Option<String>,
}

/// How far a movie or episode was watched, in seconds.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Progress {
    pub pos: f64,
    pub dur: f64,
    /// Unix milliseconds of the last update.
    pub at: i64,
}

impl Progress {
    pub fn finished(&self) -> bool {
        self.dur > 0.0 && self.pos >= self.dur * 0.95
    }

    /// Where to resume, if far enough in to be worth it and not finished.
    pub fn resume_at(&self) -> Option<f64> {
        (self.pos >= 30.0 && !self.finished()).then(|| (self.pos - 5.0).max(0.0))
    }

    pub fn fraction(&self) -> f32 {
        if self.dur > 0.0 { (self.pos / self.dur).clamp(0.0, 1.0) as f32 } else { 0.0 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Season {
    pub season_number: i64,
    pub name: Option<String>,
    pub episode_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesInfo {
    pub series_id: String,
    pub name: String,
    pub cover: Option<String>,
    pub plot: Option<String>,
    pub rating: Option<String>,
    pub release_date: Option<String>,
    pub genre: Option<String>,
    /// Sorted by season number.
    pub seasons: Vec<Season>,
    /// Episodes as playable channels (kind Series, id `{source}:ep:{id}`), grouped by season number,
    /// each list sorted by episode number. `group` holds the show name.
    pub episodes: std::collections::BTreeMap<i64, Vec<Episode>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    pub channel: Channel,
    pub season: i64,
    pub episode_num: i64,
    pub image: Option<String>,
    pub plot: Option<String>,
    /// Seconds, when the provider reports it.
    pub duration_secs: Option<i64>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Hwdec {
    #[default]
    Auto,
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleMode {
    /// Closed captions and subtitles stay off when a stream starts.
    #[default]
    Off,
    /// Auto-select the stream default or preferred subtitle language.
    Auto,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SubtitleSize {
    Small,
    #[default]
    Normal,
    Large,
    ExtraLarge,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Deinterlace {
    #[default]
    Auto,
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum VideoFit {
    #[default]
    Fit,
    Fill,
    Stretch,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum StartPage {
    #[default]
    Home,
    Live,
    Movies,
    Shows,
    Favorites,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum LiveFormat {
    #[default]
    Hls,
    Ts,
}

impl LiveFormat {
    pub fn ext(self) -> &'static str {
        match self {
            LiveFormat::Hls => "m3u8",
            LiveFormat::Ts => "ts",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortOrder {
    #[default]
    Provider,
    Asc,
    Desc,
    Year,
    Rating,
}

impl SortOrder {
    pub fn to_i32(self) -> i32 {
        match self {
            SortOrder::Provider => 0,
            SortOrder::Asc => 1,
            SortOrder::Desc => 2,
            SortOrder::Year => 3,
            SortOrder::Rating => 4,
        }
    }

    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => SortOrder::Asc,
            2 => SortOrder::Desc,
            3 => SortOrder::Year,
            4 => SortOrder::Rating,
            _ => SortOrder::Provider,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Selected source id; None falls back to the first configured source.
    pub active_source_id: Option<String>,
    pub hardware_decoding: Hwdec,
    pub deinterlace: Deinterlace,
    pub video_fit: VideoFit,
    pub live_format: LiveFormat,
    /// Automatically reconnect when an active live stream drops unexpectedly.
    pub live_auto_reconnect: bool,
    pub default_volume: u8,
    /// Persist volume adjustments made in the player back to `default_volume`.
    pub remember_volume: bool,
    /// Closed captions / subtitles on stream start.
    pub subtitles: SubtitleMode,
    pub subtitle_size: SubtitleSize,
    /// Preferred audio track language codes (e.g. "en, fr"). Empty = stream default.
    pub audio_lang: String,
    /// Preferred subtitle track language codes (e.g. "en, fr"). Empty = stream default.
    pub sub_lang: String,
    /// Open the player in full screen when starting playback.
    pub start_fullscreen: bool,
    /// Seconds to jump on skip buttons and arrow keys.
    pub seek_secs: u16,
    /// Pick up movies and episodes from their saved position.
    pub resume_playback: bool,
    /// Automatically start the next episode when one finishes.
    pub autoplay_next: bool,
    /// Network cache on (`--cache=yes`) or off.
    pub cache: bool,
    /// Seconds of stream to buffer when `cache` is on.
    pub cache_secs: u16,
    /// Custom libmpv location (file). None = bundled, then system.
    pub libmpv_path: Option<String>,
    /// Play in mpv's own window (with its own controls) instead of inside the app.
    pub own_window: bool,
    pub extra_args: Vec<String>,
    pub start_page: StartPage,
    /// Open Live TV as channel cards instead of the programme guide.
    pub default_live_grid: bool,
    pub default_sort: SortOrder,
    /// 24-hour clock in the guide and programme times (false = 12-hour AM/PM).
    pub clock_24h: bool,
    /// Strip provider prefixes/tags like "EN -" and "(4K)" from titles.
    pub clean_titles: bool,
    /// Check GitHub Releases automatically on startup.
    pub auto_update_check: bool,
    /// Hide adult/XXX categories across Live TV, Movies and TV Shows.
    pub hide_adult: bool,
    /// Per-source hidden categories (`"{source_id}:{category_name}"`).
    pub hidden_categories: Vec<String>,
    pub country_filter: Vec<String>,
    pub language_filter: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            active_source_id: None,
            hardware_decoding: Hwdec::Auto,
            deinterlace: Deinterlace::Auto,
            video_fit: VideoFit::Fit,
            live_format: LiveFormat::Hls,
            live_auto_reconnect: true,
            default_volume: 80,
            remember_volume: false,
            subtitles: SubtitleMode::Off,
            subtitle_size: SubtitleSize::Normal,
            audio_lang: String::new(),
            sub_lang: String::new(),
            start_fullscreen: false,
            seek_secs: 10,
            resume_playback: true,
            autoplay_next: true,
            cache: true,
            cache_secs: 10,
            libmpv_path: None,
            own_window: false,
            extra_args: Vec::new(),
            start_page: StartPage::Home,
            default_live_grid: false,
            default_sort: SortOrder::Provider,
            clock_24h: true,
            clean_titles: true,
            auto_update_check: true,
            hide_adult: false,
            hidden_categories: Vec::new(),
            country_filter: Vec::new(),
            language_filter: Vec::new(),
        }
    }
}

impl Settings {
    /// Reset playback, interface, player and update preferences while keeping
    /// the active source, filters and any custom libmpv path intact.
    pub fn reset_preferences(&mut self) {
        let keep_active = self.active_source_id.clone();
        let keep_libmpv = self.libmpv_path.clone();
        let keep_countries = std::mem::take(&mut self.country_filter);
        let keep_languages = std::mem::take(&mut self.language_filter);
        *self = Settings {
            active_source_id: keep_active,
            libmpv_path: keep_libmpv,
            country_filter: keep_countries,
            language_filter: keep_languages,
            ..Settings::default()
        };
    }
}

/// What the user typed in the "add source" form (no id yet).
#[derive(Clone, Debug)]
pub struct SourceInput {
    pub name: String,
    pub spec: SourceSpec,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_catalog_binary_round_trip() {
        assert!(std::mem::size_of::<Entry>() <= 64);
        let mut b = CatalogBuilder::new("src1", vec![("10".into(), "US | News".into()), ("20".into(), "Movies".into())]);
        b.push(EntryInput {
            provider_id: "100",
            custom_id: None,
            kind: StreamKind::Live,
            name: "CNN HD",
            logo: Some("https://img.example/cnn.png"),
            group_id: Some("10"),
            url: "",
            plot: None,
            epg_channel_id: Some("cnn.us"),
            number: Some(42),
            catchup_days: Some(3),
            year: 0,
            rating_x10: 0,
            ext: None,
        });
        // Duplicate provider_id must be dropped inline.
        b.push(EntryInput {
            provider_id: "100",
            custom_id: None,
            kind: StreamKind::Live,
            name: "CNN Duplicate",
            logo: None,
            group_id: Some("10"),
            url: "",
            plot: None,
            epg_channel_id: None,
            number: None,
            catchup_days: None,
            year: 0,
            rating_x10: 0,
            ext: None,
        });
        b.push(EntryInput {
            provider_id: "200",
            custom_id: Some("custom:200"),
            kind: StreamKind::Movie,
            name: "Dune",
            logo: Some("https://img.example/dune.jpg"),
            group_id: Some("20"),
            url: "http://stream.example/200.mkv",
            plot: Some("Desert planet."),
            epg_channel_id: None,
            number: None,
            catchup_days: None,
            year: 2021,
            rating_x10: 84,
            ext: Some("mkv"),
        });
        let cat = b.finish();
        assert_eq!(cat.len(), 2);
        assert_eq!(cat.categories[0].count, 1);
        assert_eq!(cat.categories[1].count, 1);

        let mut buf = Vec::new();
        cat.write_binary(1_700_000_000_000, &mut buf).unwrap();
        let (ts, loaded) = Catalog::read_binary(buf.as_slice()).unwrap();
        assert_eq!(ts, 1_700_000_000_000);
        assert_eq!(loaded.len(), 2);

        let e0 = loaded.find("src1:100").unwrap();
        assert_eq!(e0.name(), "CNN HD");
        assert_eq!(e0.group(), Some("US | News"));
        assert_eq!(e0.epg_channel_id(), Some("cnn.us"));
        assert_eq!(e0.number(), Some(42));
        assert_eq!(e0.catchup_days(), Some(3));

        let e1 = loaded.find("custom:200").unwrap();
        assert_eq!(e1.name(), "Dune");
        assert_eq!(e1.year(), Some(2021));
        assert_eq!(e1.rating_x10(), Some(84));
        assert_eq!(e1.container_extension(), Some("mkv"));
        assert_eq!(e1.plot(), Some("Desert planet."));
        assert_eq!(e1.to_channel().rating.as_deref(), Some("8.4"));

        // Corrupt magic or truncated bytes must fail cleanly, never panic.
        assert!(Catalog::read_binary(&b"BADMAGIC"[..]).is_none());
        assert!(Catalog::read_binary(&buf[..buf.len() / 2]).is_none());
    }

    #[test]
    fn settings_defaults_backcompat_and_reset() {
        // An older state.json missing the new fields must load cleanly with closed captions off by default.
        let old: Settings = serde_json::from_str(r#"{"hardwareDecoding":"yes","defaultVolume":65,"cache":true}"#).unwrap();
        assert_eq!(old.hardware_decoding, Hwdec::Yes);
        assert_eq!(old.default_volume, 65);
        assert_eq!(old.subtitles, SubtitleMode::Off);
        assert_eq!(old.subtitle_size, SubtitleSize::Normal);
        assert_eq!(old.deinterlace, Deinterlace::Auto);
        assert_eq!(old.video_fit, VideoFit::Fit);
        assert_eq!(old.seek_secs, 10);
        assert_eq!(old.cache_secs, 10);
        assert!(old.resume_playback);
        assert!(old.autoplay_next);
        assert!(old.clock_24h);
        assert!(old.clean_titles);
        assert!(old.auto_update_check);
        assert_eq!(old.live_format, LiveFormat::Hls);
        assert!(old.live_auto_reconnect);
        assert!(!old.hide_adult);
        assert!(old.active_source_id.is_none());

        // Resetting preferences keeps filters and any custom libmpv path.
        let mut s = Settings {
            subtitles: SubtitleMode::Auto,
            subtitle_size: SubtitleSize::ExtraLarge,
            audio_lang: "fr".into(),
            start_fullscreen: true,
            seek_secs: 30,
            clock_24h: false,
            clean_titles: false,
            libmpv_path: Some("/opt/libmpv.so".into()),
            country_filter: vec!["US".into()],
            language_filter: vec!["EN".into()],
            ..Settings::default()
        };
        s.reset_preferences();
        assert_eq!(s.subtitles, SubtitleMode::Off);
        assert_eq!(s.subtitle_size, SubtitleSize::Normal);
        assert_eq!(s.audio_lang, "");
        assert!(!s.start_fullscreen);
        assert_eq!(s.seek_secs, 10);
        assert!(s.clock_24h);
        assert!(s.clean_titles);
        assert_eq!(s.libmpv_path.as_deref(), Some("/opt/libmpv.so"));
        assert_eq!(s.country_filter, ["US"]);
        assert_eq!(s.language_filter, ["EN"]);
    }
}
