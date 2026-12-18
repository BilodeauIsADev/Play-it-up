//! Turning core data into the structs the Slint UI shows.

use crate::core::model::{Catalog, Channel, EntryRef, EpgEntry, SeriesInfo, StreamKind, format_rating_x10};
use crate::{Hero, Item, NowInfo, Program};
use chrono::{Local, TimeZone};
use slint::{Color, Model, ModelRc, ModelTracker, VecModel};
use std::sync::Arc;

pub fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// A list page's rows, made into cards only when the UI shows them: a provider can have
/// 180,000 movies, and a card struct for each would cost tens of MB.
/// `idx: None` means all entries `0..cat.len()` directly (zero index vector allocation!).
pub struct Rows {
    pub cat: Arc<Catalog>,
    pub idx: Option<Arc<Vec<u32>>>,
    pub clean_titles: bool,
}

impl Model for Rows {
    type Data = Item;
    fn row_count(&self) -> usize {
        match &self.idx {
            Some(v) => v.len(),
            None => self.cat.len(),
        }
    }
    fn row_data(&self, row: usize) -> Option<Item> {
        let i = match &self.idx {
            Some(v) => *v.get(row)? as usize,
            None => row,
        };
        self.cat.get(i).map(|e| item_entry(e, self.clean_titles))
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &()
    }
}

/// A leading "EN - ", "|EN| ", "NF| " style provider tag; for live channels only "XX|" / "XX:".
/// Titles keep "XX:" ("CSI: Miami").
fn tag_prefix(t: &str, live: bool) -> Option<&str> {
    let (bracket, rest) = match t.strip_prefix(['|', '[', '(']) {
        Some(r) => (true, r),
        None => (false, t),
    };
    let n = rest.chars().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit()).count();
    let token = &rest[..n];
    if !(2..=3).contains(&n) || !token.chars().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    let mut after = &rest[n..];
    let closed = bracket && after.starts_with(['|', ']', ')']);
    if closed {
        after = &after[1..];
    } else if bracket {
        return None;
    }
    let trimmed = after.trim_start();
    let seps: &[char] = if live { &['|', ':'] } else { &['|', '-', '•', '◉'] };
    let rest = match trimmed.strip_prefix(seps) {
        Some(r) if r.starts_with(' ') || closed || live => r.trim_start(),
        _ if closed && after.starts_with(' ') => trimmed,
        _ => return None,
    };
    (!rest.is_empty()).then_some(rest)
}

/// Bracketed tags like "(FRENCH ONLY NO SUB)" or "[MULTI-SUB]": capitals, no year.
fn is_tag(inner: &str) -> bool {
    inner.chars().filter(|c| c.is_alphabetic()).count() >= 2 && !inner.chars().any(|c| c.is_lowercase())
}

/// The name to show: provider prefixes and shouty tags removed. "EN - Dune (4K)" -> "Dune".
pub fn clean_title(name: &str, live: bool) -> String {
    let mut t = name.trim();
    for _ in 0..2 {
        match tag_prefix(t, live) {
            Some(rest) => t = rest,
            None => break,
        }
    }
    if live {
        return t.to_string();
    }
    let mut out = String::with_capacity(t.len());
    let mut rest = t;
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest.as_bytes()[open] == b'(' { ')' } else { ']' };
        let Some(len) = rest[open + 1..].find(close) else { break };
        let inner = &rest[open + 1..open + 1 + len];
        out.push_str(&rest[..open]);
        if !is_tag(inner) {
            out.push_str(&rest[open..open + len + 2]);
        }
        rest = &rest[open + len + 2..];
    }
    out.push_str(rest);
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.is_empty() { name.trim().to_string() } else { out }
}

/// "Arena Sports 1" -> "AS1", "US: ESPN HD" -> "EH": initials after any "XX:" / "XX |" prefix.
pub fn monogram(name: &str) -> String {
    let name = name.rsplit(['|', ':']).next().unwrap_or(name);
    let mut words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    // "24/7 BATMAN" is about Batman: skip leading number-only words when others follow.
    if let Some(first) = words.iter().position(|w| w.chars().any(char::is_alphabetic)) {
        words.drain(..first);
    }
    let mono: String = match words.as_slice() {
        [] => String::new(),
        [one] => one.chars().take(3).collect(),
        many => many.iter().take(3).filter_map(|w| w.chars().next()).collect(),
    };
    mono.to_uppercase()
}

const TINTS: [u32; 10] = [0x0a7a3d, 0xb3261e, 0x8a5a00, 0x6d28d9, 0x0369a1, 0x0f766e, 0x7c3aed, 0xbe185d, 0x1d4ed8, 0x9a3412];

pub fn tint(name: &str) -> Color {
    let h = name.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    Color::from_argb_encoded(0xff000000 | TINTS[(h % TINTS.len() as u64) as usize])
}

fn year(date: &Option<String>) -> Option<String> {
    let d = date.as_deref()?.trim();
    (d.len() >= 4 && d[..4].chars().all(|c| c.is_ascii_digit())).then(|| d[..4].to_string())
}

pub fn rating(r: &Option<String>) -> String {
    match r.as_deref().and_then(|r| r.trim().parse::<f32>().ok()) {
        Some(v) if v > 0.0 => format!("{v:.1}"),
        _ => String::new(),
    }
}

pub fn kind_of(ch: &Channel) -> i32 {
    match ch.kind {
        StreamKind::Live => 0,
        StreamKind::Movie => 1,
        StreamKind::Series if ch.is_show() => 2,
        StreamKind::Series => 3,
    }
}

pub fn kind_of_entry(e: EntryRef<'_>) -> i32 {
    match e.kind() {
        StreamKind::Live => 0,
        StreamKind::Movie => 1,
        StreamKind::Series if e.is_show() => 2,
        StreamKind::Series => 3,
    }
}

/// The title shown on a card or hero, optionally stripping provider prefixes/tags.
pub fn display_title(name: &str, live: bool, clean: bool) -> String {
    if clean { clean_title(name, live) } else { name.trim().to_string() }
}

pub fn item_entry(e: EntryRef<'_>, clean: bool) -> Item {
    let kind = kind_of_entry(e);
    let fallback = match kind {
        0 => "Live",
        1 => "Movie",
        2 => "TV Show",
        _ => "Episode",
    };
    let live = e.kind() == StreamKind::Live;
    let sub_owned: Option<String> = match e.kind() {
        StreamKind::Live => None,
        _ if kind == 3 => e.group().map(|g| display_title(g, false, clean)),
        _ => e.year().map(|y| y.to_string()),
    };
    let sub = sub_owned
        .as_deref()
        .or_else(|| if kind != 3 { e.group() } else { None })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback);
    let title = if kind == 3 { e.name().to_string() } else { display_title(e.name(), live, clean) };
    Item {
        id: e.id_string().into(),
        mono: monogram(&title).into(),
        title: title.into(),
        sub: sub.into(),
        art: e.logo().unwrap_or_default().trim().into(),
        tint: tint(e.name()),
        kind,
        rating: e.rating_x10().map(format_rating_x10).unwrap_or_default().into(),
        num: e.number().map(|n| n.to_string()).unwrap_or_default().into(),
        progress: 0.0,
        source_tag: "".into(),
        continuing: false,
        watched: false,
        catchup: e.catchup_days().is_some_and(|d| d > 0),
    }
}

pub fn hero_entry(e: EntryRef<'_>, clean: bool) -> Hero {
    let kind = kind_of_entry(e);
    let mut meta: Vec<String> = Vec::new();
    if let Some(y) = e.year() {
        meta.push(y.to_string());
    }
    if let Some(g) = e.group().filter(|g| !g.trim().is_empty()) {
        meta.push(g.to_string());
    }
    if let Some(r) = e.rating_x10() {
        meta.push(format!("★ {}", format_rating_x10(r)));
    }
    Hero {
        show: true,
        item: item_entry(e, clean),
        eyebrow: match kind {
            0 => "ON NOW",
            1 => "FEATURED MOVIE",
            _ => "FEATURED SERIES",
        }
        .into(),
        meta: meta.join("  ·  ").into(),
        plot: e.plot().unwrap_or_default().trim().into(),
        cta: match kind {
            0 => "Watch Live",
            2 => "View Episodes",
            _ => "Watch Now",
        }
        .into(),
    }
}

pub fn item(ch: &Channel, clean: bool) -> Item {
    let fallback = match kind_of(ch) {
        0 => "Live",
        1 => "Movie",
        2 => "TV Show",
        _ => "Episode",
    };
    let live = ch.kind == StreamKind::Live;
    let sub = match ch.kind {
        StreamKind::Live => ch.group.clone(),
        // An episode's group is its show's name, as raw as the provider sent it.
        _ if kind_of(ch) == 3 => ch.group.as_deref().map(|g| display_title(g, false, clean)),
        _ => year(&ch.release_date).or_else(|| ch.group.clone()),
    };
    // Episodes are already named "S1 · E2 · Title" for the player.
    let title = if kind_of(ch) == 3 { ch.name.clone() } else { display_title(&ch.name, live, clean) };
    Item {
        id: ch.id.as_str().into(),
        mono: monogram(&title).into(),
        title: title.into(),
        sub: sub.filter(|s| !s.trim().is_empty()).as_deref().unwrap_or(fallback).into(),
        art: ch.logo.as_deref().unwrap_or_default().trim().into(),
        tint: tint(&ch.name),
        kind: kind_of(ch),
        rating: rating(&ch.rating).into(),
        num: ch.number.map(|n| n.to_string()).unwrap_or_default().into(),
        progress: 0.0,
        source_tag: "".into(),
        continuing: false,
        watched: false,
        catchup: ch.catchup_days.is_some_and(|d| d > 0),
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn hhmm(ms: i64, clock_24h: bool) -> String {
    let fmt = if clock_24h { "%H:%M" } else { "%-I:%M %p" };
    Local.timestamp_millis_opt(ms).single().map(|t| t.format(fmt).to_string()).unwrap_or_default()
}

/// "43 min left", "2 h 5 min left".
pub fn left_text(ms: i64) -> String {
    let min = (ms.max(0) + 59_999) / 60_000;
    if min >= 60 { format!("{} h {} min left", min / 60, min % 60) } else { format!("{min} min left") }
}

pub fn now_info(entries: &[EpgEntry], now: i64, clock_24h: bool) -> NowInfo {
    match entries.iter().find(|e| e.start <= now && now < e.end) {
        Some(e) => NowInfo {
            title: e.title.as_str().into(),
            time: format!("{} – {}", hhmm(e.start, clock_24h), hhmm(e.end, clock_24h)).into(),
            left: left_text(e.end - now).into(),
            desc: e.description.as_deref().unwrap_or_default().into(),
            progress: (now - e.start) as f32 / (e.end - e.start).max(1) as f32,
        },
        None => NowInfo { progress: -1.0, ..Default::default() },
    }
}

pub const GUIDE_SPAN_MS: i64 = 2 * 60 * 60 * 1000;
const HALF_HOUR_MS: i64 = 30 * 60 * 1000;

/// The guide shows two hours from the last half hour; local half hours line up with UTC ones
/// except in rare 15/45-minute-offset zones, where labels still read correctly.
pub fn guide_start(now: i64) -> i64 {
    now - now.rem_euclid(HALF_HOUR_MS)
}

pub fn guide_times(start: i64, clock_24h: bool) -> Vec<slint::SharedString> {
    (0..4).map(|i| hhmm(start + i * HALF_HOUR_MS, clock_24h).into()).collect()
}

pub fn programs(entries: &[EpgEntry], start: i64, now: i64, clock_24h: bool, catchup_days: Option<i64>) -> Vec<Program> {
    let end = start + GUIDE_SPAN_MS;
    let catchup_floor = catchup_days.filter(|d| *d > 0).map(|d| now - d * 24 * 60 * 60 * 1000);
    entries
        .iter()
        .filter(|e| e.end > start && e.start < end && e.end > e.start)
        .map(|e| {
            let (a, b) = (e.start.max(start), e.end.min(end));
            let on = e.start <= now && now < e.end;
            let past = e.end <= now;
            let catchup = past && catchup_floor.is_some_and(|floor| e.start >= floor);
            Program {
                title: e.title.as_str().into(),
                time: format!("{} – {}", hhmm(e.start, clock_24h), hhmm(e.end, clock_24h)).into(),
                x: (a - start) as f32 / GUIDE_SPAN_MS as f32,
                w: (b - a) as f32 / GUIDE_SPAN_MS as f32,
                now: on,
                past,
                catchup,
                slot: format!("{}:{}", e.start, e.end).into(),
                done: if on { (now - a) as f32 / (b - a).max(1) as f32 } else { 0.0 },
            }
        })
        .collect()
}

/// Regular seasons ascending, then specials; with the label to show.
pub fn seasons(info: &SeriesInfo) -> Vec<(i64, String)> {
    let mut list: Vec<(bool, i64, String)> = info
        .seasons
        .iter()
        .map(|s| {
            let label = s.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("Season {}", s.season_number));
            let special = s.season_number <= 0 || label.to_lowercase().contains("special");
            (special, s.season_number, label)
        })
        .collect();
    list.sort_by_key(|(special, n, _)| (*special, *n));
    list.into_iter().map(|(_, n, l)| (n, l)).collect()
}

/// Season 1 if there is one, else the first regular season, else the first.
pub fn default_season(list: &[(i64, String)]) -> usize {
    list.iter().position(|(n, _)| *n == 1).unwrap_or(0)
}

/// Providers often name episodes "Show – S01E02 – Title"; keep just "Title".
/// None when nothing is left but the show name and episode code.
pub fn episode_title(show: &str, title: &str) -> Option<String> {
    let sep = |c: char| !c.is_alphanumeric();
    let mut t = title.trim();
    if let Some(rest) = t.get(..show.len()).filter(|p| !show.is_empty() && p.eq_ignore_ascii_case(show)).map(|_| &t[show.len()..])
        && rest.starts_with(sep)
    {
        t = rest.trim_start_matches(sep);
    }
    // A leading "S01E02" / "s1 e2" token.
    let b = t.as_bytes();
    let digits = |i: usize| b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    if b.len() > 3 && b[0].eq_ignore_ascii_case(&b'S') && digits(1) > 0 {
        let mut i = 1 + digits(1);
        while i < b.len() && b[i] == b' ' {
            i += 1;
        }
        if i < b.len() && b[i].eq_ignore_ascii_case(&b'E') && digits(i + 1) > 0 {
            t = t[i + 1 + digits(i + 1)..].trim_start_matches(sep);
        }
    }
    let t = clean_title(t, false);
    (!t.is_empty() && !t.eq_ignore_ascii_case(show.trim())).then_some(t)
}

/// "4:05", "1:02:03".
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::Season;

    #[test]
    fn monograms() {
        assert_eq!(monogram("Arena Sports 1"), "AS1");
        assert_eq!(monogram("US: ESPN HD"), "EH");
        assert_eq!(monogram("CNN"), "CNN");
        assert_eq!(monogram("|UK| bbc one"), "BO");
        assert_eq!(monogram("24/7 BATMAN"), "BAT");
        assert_eq!(monogram("24 7"), "27");
        assert_eq!(monogram(""), "");
    }

    #[test]
    fn cleans_titles() {
        assert_eq!(clean_title("EN - The Batman", false), "The Batman");
        assert_eq!(clean_title("NF - Stranger Things (FRENCH ONLY NO SUB)", false), "Stranger Things");
        assert_eq!(clean_title("|EN| Breaking Bad [MULTI-SUB]", false), "Breaking Bad");
        assert_eq!(clean_title("EN| Dune (2021)", false), "Dune (2021)");
        assert_eq!(clean_title("[EN] Heat", false), "Heat");
        assert_eq!(clean_title("24 - Live Another Day", false), "24 - Live Another Day");
        assert_eq!(clean_title("X-MEN - Apocalypse", false), "X-MEN - Apocalypse");
        assert_eq!(clean_title("Up (Disney)", false), "Up (Disney)");
        assert_eq!(clean_title("EN - ", false), "EN -");
        assert_eq!(clean_title("CA| CBC TORONTO", true), "CBC TORONTO");
        assert_eq!(clean_title("US: ESPN HD", true), "ESPN HD");
        assert_eq!(clean_title("BBC - One", true), "BBC - One");
        assert_eq!(clean_title("CSI: Miami", false), "CSI: Miami");
    }

    #[test]
    fn guide_geometry() {
        let start = guide_start(1_700_000_000_000);
        assert_eq!(start % HALF_HOUR_MS, 0);
        let min = 60_000;
        let e = |a: i64, b: i64| EpgEntry { channel_id: "c".into(), title: "t".into(), description: None, start: start + a * min, end: start + b * min };
        // Starts before the window, runs into it, and is on now.
        let p = programs(&[e(-30, 60), e(60, 200), e(300, 400)], start, start + 45 * min, true, Some(3));
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].x, p[0].w), (0.0, 0.5));
        assert!(p[0].now && !p[0].past && !p[0].catchup && (p[0].done - 0.75).abs() < 1e-6);
        assert_eq!((p[1].x, p[1].w), (0.5, 0.5));
        assert!(!p[1].now);
        let past_p = programs(&[e(0, 30)], start, start + 60 * min, true, Some(3));
        assert_eq!(past_p.len(), 1);
        assert!(past_p[0].past && past_p[0].catchup);
        assert_eq!(now_info(&[e(30, 90)], start + 60 * min, true).left, "30 min left");
        assert!(now_info(&[], 0, true).progress < 0.0);
        let t12 = hhmm(start, false);
        assert!(t12.ends_with(" AM") || t12.ends_with(" PM"), "12h clock: {t12}");
        assert_eq!(display_title("EN - Breaking Bad [MULTI-SUB]", false, false), "EN - Breaking Bad [MULTI-SUB]");
        assert_eq!(display_title("EN - Breaking Bad [MULTI-SUB]", false, true), "Breaking Bad");
    }

    #[test]
    fn season_order_and_text() {
        let s = |n, name: Option<&str>| Season { season_number: n, name: name.map(Into::into), episode_count: 1 };
        let info = SeriesInfo {
            series_id: "1".into(),
            name: "x".into(),
            cover: None,
            plot: None,
            rating: None,
            release_date: None,
            genre: None,
            seasons: vec![s(2, None), s(0, Some("Specials")), s(1, Some(""))],
            episodes: Default::default(),
        };
        let list = seasons(&info);
        assert_eq!(list.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [1, 2, 0]);
        assert_eq!(list[0].1, "Season 1");
        assert_eq!(default_season(&list), 0);
        assert_eq!(episode_title("Glasshouse", "Glasshouse – S01E01 – Chapter 1").unwrap(), "Chapter 1");
        assert_eq!(episode_title("X", "s2 e10 - The End").unwrap(), "The End");
        assert_eq!(episode_title("Glass", "Glasshouse").unwrap(), "Glasshouse");
        assert_eq!(episode_title("Show", "Show - S01E01"), None);
        assert_eq!(episode_title("Show", "Show"), None);
        assert_eq!(episode_title("", "Pilot").unwrap(), "Pilot");
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(clock(65.0), "1:05");
        assert_eq!(left_text(3_900_000), "1 h 5 min left");
    }
}
