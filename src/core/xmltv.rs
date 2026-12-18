//! Streaming XMLTV parser (plain XML or gzip-compressed `.xml.gz`).
//! Keeps only programmes within a bounded window around `now` so large
//! multi-day provider guides stay compact in RAM.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;

use chrono::{FixedOffset, NaiveDateTime, TimeZone};
use flate2::read::MultiGzDecoder;

use super::model::{Channel, EpgEntry};

/// Keep 48 hours back (for catch-up) and 24 hours ahead.
const PAST_WINDOW_MS: i64 = 48 * 60 * 60 * 1000;
const FUTURE_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_PER_CHANNEL: usize = 120;
const MAX_CHANNELS: usize = 50_000;

#[derive(Default, Debug)]
pub struct XmltvGuide {
    /// Programmes keyed by lowercased XMLTV channel id.
    by_id: HashMap<String, Vec<EpgEntry>>,
    /// Lowercased `<display-name>` -> lowercased channel id.
    by_name: HashMap<String, String>,
}

impl XmltvGuide {
    pub fn lookup(&self, ch: &Channel, now_ms: i64, limit: usize) -> Vec<EpgEntry> {
        let key = ch
            .epg_channel_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .filter(|k| self.by_id.contains_key(k))
            .or_else(|| {
                let name = ch.name.trim().to_lowercase();
                if self.by_id.contains_key(&name) { Some(name) } else { self.by_name.get(&name).cloned() }
            });
        let Some(key) = key else { return Vec::new() };
        let Some(list) = self.by_id.get(&key) else { return Vec::new() };
        // Return programmes around `now` (recent past for catch-up + current + upcoming).
        let first_relevant = list.partition_point(|e| e.end <= now_ms);
        let past_keep = if ch.catchup_days.is_some_and(|d| d > 0) { 24 } else { 4 };
        let start = first_relevant.saturating_sub(past_keep);
        let end = (first_relevant + limit.max(8)).min(list.len());
        list[start..end].to_vec()
    }
}

/// Parse an XMLTV stream (auto-detecting gzip via the `0x1f 0x8b` magic bytes).
pub fn parse(mut reader: impl Read, now_ms: i64) -> Result<Arc<XmltvGuide>, String> {
    let mut head = [0u8; 2];
    let n = reader.read(&mut head).map_err(|e| format!("Failed reading EPG: {e}"))?;
    let chained = std::io::Cursor::new(head[..n].to_vec()).chain(reader);
    if n == 2 && head == [0x1f, 0x8b] {
        parse_xml(BufReader::with_capacity(64 * 1024, MultiGzDecoder::new(chained)), now_ms)
    } else {
        parse_xml(BufReader::with_capacity(64 * 1024, chained), now_ms)
    }
}

fn parse_xml(mut reader: impl BufRead, now_ms: i64) -> Result<Arc<XmltvGuide>, String> {
    let min_end = now_ms - PAST_WINDOW_MS;
    let max_start = now_ms + FUTURE_WINDOW_MS;
    let mut guide = XmltvGuide::default();

    let mut cur_chan_id: Option<String> = None;
    let mut cur_display_name = String::new();
    let mut cur_prog: Option<PendingProg> = None;
    let mut in_text_tag: Option<TextTag> = None;
    let mut tag_buf = String::with_capacity(256);
    let mut text_buf = String::with_capacity(256);

    loop {
        text_buf.clear();
        let n = read_until_byte(&mut reader, b'<', &mut text_buf).map_err(|e| format!("Failed reading EPG: {e}"))?;
        if n == 0 {
            break;
        }
        // Strip the trailing '<' delimiter if we hit one.
        let hit_tag = text_buf.ends_with('<');
        if hit_tag {
            text_buf.pop();
        }
        if let Some(kind) = in_text_tag {
            append_decoded(&text_buf, &mut cur_display_name, &mut cur_prog, kind);
        }
        if !hit_tag {
            break;
        }
        // Peek for CDATA or comments inside `<...`.
        tag_buf.clear();
        let tn = read_tag(&mut reader, &mut tag_buf).map_err(|e| format!("Failed reading EPG: {e}"))?;
        if tn == 0 {
            break;
        }
        if let Some(cdata) = tag_buf.strip_prefix("![CDATA[").and_then(|s| s.strip_suffix("]]")) {
            if let Some(kind) = in_text_tag {
                push_raw_text(cdata, &mut cur_display_name, &mut cur_prog, kind);
            }
            continue;
        }
        if tag_buf.starts_with('!') || tag_buf.starts_with('?') {
            continue;
        }
        let trimmed = tag_buf.trim();
        if let Some(closing) = trimmed.strip_prefix('/') {
            let name = tag_name(closing);
            if name == "display-name" {
                in_text_tag = None;
                let dn = cur_display_name.trim().to_lowercase();
                if let Some(id) = cur_chan_id.as_deref()
                    && !dn.is_empty()
                    && guide.by_name.len() <= MAX_CHANNELS * 2
                {
                    guide.by_name.entry(dn).or_insert_with(|| id.to_string());
                }
                cur_display_name.clear();
            } else if matches!(name, "title" | "desc") {
                in_text_tag = None;
            } else if name == "channel" {
                cur_chan_id = None;
                cur_display_name.clear();
                in_text_tag = None;
            } else if name == "programme" {
                in_text_tag = None;
                if let Some(p) = cur_prog.take()
                    && p.end > p.start
                    && p.end >= min_end
                    && p.start <= max_start
                    && guide.by_id.len() <= MAX_CHANNELS
                {
                    let slot = guide.by_id.entry(p.channel).or_default();
                    if slot.len() < MAX_PER_CHANNEL {
                        slot.push(EpgEntry {
                            channel_id: String::new(),
                            title: p.title.trim().to_string(),
                            description: {
                                let d = p.desc.trim();
                                (!d.is_empty()).then(|| d.to_string())
                            },
                            start: p.start,
                            end: p.end,
                        });
                    }
                }
            }
            continue;
        }

        let self_closing = trimmed.ends_with('/');
        let inner = trimmed.strip_suffix('/').unwrap_or(trimmed);
        let name = tag_name(inner);
        match name {
            "channel" if !self_closing => {
                cur_chan_id = attr(inner, "id").map(|s| decode_entities(&s).trim().to_lowercase()).filter(|s| !s.is_empty());
                cur_display_name.clear();
            }
            "display-name" if !self_closing && cur_chan_id.is_some() => {
                cur_display_name.clear();
                in_text_tag = Some(TextTag::DisplayName);
            }
            "programme" if !self_closing => {
                let channel = attr(inner, "channel").map(|s| decode_entities(&s).trim().to_lowercase()).filter(|s| !s.is_empty());
                let start = attr(inner, "start").and_then(|s| parse_xmltv_time(&s));
                let end = attr(inner, "stop").and_then(|s| parse_xmltv_time(&s));
                if let (Some(channel), Some(start), Some(end)) = (channel, start, end)
                    && end > start
                    && end >= min_end
                    && start <= max_start
                {
                    cur_prog = Some(PendingProg { channel, start, end, title: String::new(), desc: String::new(), got_title: false, got_desc: false });
                } else {
                    cur_prog = None;
                }
            }
            "title" if !self_closing && cur_prog.as_ref().is_some_and(|p| !p.got_title) => {
                if let Some(p) = cur_prog.as_mut() {
                    p.got_title = true;
                }
                in_text_tag = Some(TextTag::Title);
            }
            "desc" if !self_closing && cur_prog.as_ref().is_some_and(|p| !p.got_desc) => {
                if let Some(p) = cur_prog.as_mut() {
                    p.got_desc = true;
                }
                in_text_tag = Some(TextTag::Desc);
            }
            _ => {}
        }
    }

    for list in guide.by_id.values_mut() {
        list.sort_by_key(|e| e.start);
        list.shrink_to_fit();
    }
    guide.by_id.shrink_to_fit();
    guide.by_name.shrink_to_fit();
    Ok(Arc::new(guide))
}

#[derive(Clone, Copy)]
enum TextTag {
    DisplayName,
    Title,
    Desc,
}

struct PendingProg {
    channel: String,
    start: i64,
    end: i64,
    title: String,
    desc: String,
    got_title: bool,
    got_desc: bool,
}

fn append_decoded(raw: &str, display_name: &mut String, prog: &mut Option<PendingProg>, kind: TextTag) {
    if raw.trim().is_empty() {
        return;
    }
    let decoded = decode_entities(raw);
    push_raw_text(&decoded, display_name, prog, kind);
}

fn push_raw_text(text: &str, display_name: &mut String, prog: &mut Option<PendingProg>, kind: TextTag) {
    match kind {
        TextTag::DisplayName => display_name.push_str(text),
        TextTag::Title => {
            if let Some(p) = prog.as_mut() {
                p.title.push_str(text);
            }
        }
        TextTag::Desc => {
            if let Some(p) = prog.as_mut() {
                p.desc.push_str(text);
            }
        }
    }
}

fn read_until_byte(reader: &mut impl BufRead, delim: u8, out: &mut String) -> std::io::Result<usize> {
    let mut buf = Vec::new();
    let n = reader.read_until(delim, &mut buf)?;
    if n > 0 {
        out.push_str(&String::from_utf8_lossy(&buf));
    }
    Ok(n)
}

/// Read through the closing `>` of a tag, respecting comments (`<!-- ... -->`) and CDATA (`<![CDATA[ ... ]]>`).
fn read_tag(reader: &mut impl BufRead, out: &mut String) -> std::io::Result<usize> {
    let mut raw = Vec::new();
    let mut total = 0;
    loop {
        let mut chunk = Vec::new();
        let n = reader.read_until(b'>', &mut chunk)?;
        if n == 0 {
            break;
        }
        total += n;
        raw.extend_from_slice(&chunk);
        if raw.starts_with(b"![CDATA[") && !raw.ends_with(b"]]>") {
            continue;
        }
        if raw.starts_with(b"!--") && !raw.ends_with(b"-->") {
            continue;
        }
        break;
    }
    if raw.ends_with(b">") {
        raw.pop();
    }
    out.push_str(&String::from_utf8_lossy(&raw));
    Ok(total)
}

fn tag_name(s: &str) -> &str {
    s.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("")
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(eq) = rest.find('=') {
        let left = rest[..eq].trim_end();
        let key_start = left.rfind(|c: char| c.is_whitespace()).map_or(0, |i| i + 1);
        let key = &left[key_start..];
        let after = rest[eq + 1..].trim_start();
        let (quote, val_rest) = match after.chars().next() {
            Some(q @ ('"' | '\'')) => (q, &after[1..]),
            _ => {
                rest = after;
                continue;
            }
        };
        let end = val_rest.find(quote)?;
        let val = &val_rest[..end];
        if key == name {
            return Some(val.to_string());
        }
        rest = &val_rest[end + 1..];
    }
    None
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let ent = &after[..semi];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                s if let Some(hex) = s.strip_prefix("#x").or_else(|| s.strip_prefix("#X")) => {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                }
                s if let Some(dec) = s.strip_prefix('#') => dec.parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(c) = ch {
                out.push(c);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Parse XMLTV timestamps like `"20261218143000 +0000"`, `"20261218143000 -0500"`, or `"20261218143000"`.
pub fn parse_xmltv_time(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let mut parts = s.split_whitespace();
    let dt_str = parts.next()?;
    if dt_str.len() < 12 || !dt_str.bytes().take(12).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let padded = if dt_str.len() >= 14 { &dt_str[..14] } else { &format!("{}00", &dt_str[..12]) };
    let naive = NaiveDateTime::parse_from_str(padded, "%Y%m%d%H%M%S").ok()?;
    let offset_secs = match parts.next() {
        Some(tz) if tz.len() == 5 && (tz.starts_with('+') || tz.starts_with('-')) => {
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            let hh: i32 = tz[1..3].parse().ok()?;
            let mm: i32 = tz[3..5].parse().ok()?;
            sign * (hh * 3600 + mm * 60)
        }
        _ => 0,
    };
    let offset = FixedOffset::east_opt(offset_secs)?;
    offset.from_local_datetime(&naive).single().map(|dt| dt.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::StreamKind;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    fn ch(name: &str, epg_id: Option<&str>) -> Channel {
        Channel {
            id: "s:1".into(),
            source_id: "s".into(),
            provider_id: "1".into(),
            kind: StreamKind::Live,
            name: name.into(),
            logo: None,
            group: None,
            group_id: None,
            url: String::new(),
            epg_channel_id: epg_id.map(str::to_string),
            number: None,
            catchup_days: Some(3),
            rating: None,
            release_date: None,
            plot: None,
            container_extension: None,
        }
    }

    #[test]
    fn parses_xmltv_plain_and_gzip() {
        let now = parse_xmltv_time("20261218120000 +0000").unwrap();
        assert_eq!(parse_xmltv_time("20261218070000 -0500"), Some(now));
        assert_eq!(parse_xmltv_time("20261218173000 +0530"), Some(now));
        assert_eq!(parse_xmltv_time("bad"), None);

        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<tv>
  <channel id="cnn.us"><display-name>CNN HD</display-name></channel>
  <!-- comment with > inside -->
  <programme start="20261218100000 +0000" stop="20261218110000 +0000" channel="cnn.us">
    <title>Earlier &amp; Live</title>
    <desc><![CDATA[Past show <with tags>]]></desc>
  </programme>
  <programme start="20261218113000 +0000" stop="20261218123000 +0000" channel="CNN.US">
    <title>News &#x2014; Now</title>
    <desc>Headlines &amp; weather</desc>
  </programme>
  <programme start="20261201113000 +0000" stop="20261201123000 +0000" channel="cnn.us">
    <title>Too old</title>
  </programme>
</tv>"#;
        let g = parse(xml.as_bytes(), now).unwrap();
        let by_id = g.lookup(&ch("Other", Some("cnn.us")), now, 8);
        assert_eq!(by_id.len(), 2);
        assert_eq!(by_id[0].title, "Earlier & Live");
        assert_eq!(by_id[0].description.as_deref(), Some("Past show <with tags>"));
        assert_eq!(by_id[1].title, "News — Now");
        // Display-name fallback works when epg_channel_id is missing.
        let by_name = g.lookup(&ch("CNN HD", None), now, 8);
        assert_eq!(by_name.len(), 2);

        // Gzip auto-detection works transparently.
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(xml.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        let g2 = parse(gz.as_slice(), now).unwrap();
        assert_eq!(g2.lookup(&ch("CNN HD", None), now, 8).len(), 2);
    }
}
