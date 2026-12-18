//! Extended M3U (#EXTM3U) playlist parser.

use super::model::{Catalog, CatalogBuilder, EntryInput, StreamKind};
use super::url::normalize_url;

struct ExtInf<'a> {
    name: &'a str,
    logo: Option<&'a str>,
    epg_channel_id: Option<&'a str>,
    group: Option<&'a str>,
    number: Option<i64>,
}

/// Extract the few `#EXTINF` attributes we use without allocating a `HashMap` per line.
fn parse_extinf<'a>(head: &'a str, title: &'a str) -> ExtInf<'a> {
    let mut tvg_id: Option<&str> = None;
    let mut tvg_name: Option<&str> = None;
    let mut logo: Option<&str> = None;
    let mut group: Option<&str> = None;
    let mut number: Option<i64> = None;

    let mut pos = 0;
    while let Some(rel) = head[pos..].find("=\"") {
        let eq = pos + rel;
        let key_start = head[pos..eq]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .map_or(pos, |i| pos + i + 1);
        let Some(close) = head[eq + 2..].find('"') else { break };
        let value_end = eq + 2 + close;
        if key_start < eq {
            let key = &head[key_start..eq];
            let val = &head[eq + 2..value_end];
            if key.eq_ignore_ascii_case("tvg-id") {
                tvg_id = Some(val);
            } else if key.eq_ignore_ascii_case("tvg-name") {
                tvg_name = Some(val);
            } else if key.eq_ignore_ascii_case("tvg-logo") {
                logo = Some(val);
            } else if key.eq_ignore_ascii_case("group-title") {
                group = Some(val);
            } else if key.eq_ignore_ascii_case("tvg-chno") && !val.is_empty() {
                number = val.trim().parse().ok();
            }
            pos = value_end + 1;
        } else {
            pos = eq + 1;
        }
    }
    let epg_channel_id = tvg_id.filter(|s| !s.is_empty()).or(tvg_name);
    ExtInf { name: title, logo, epg_channel_id, group, number }
}

pub fn parse_m3u(text: &str, source_id: &str) -> Catalog {
    let mut builder = CatalogBuilder::new(source_id, Vec::new());
    let mut pending: Option<ExtInf<'_>> = None;
    let mut counter = 0usize;
    let mut id_buf = String::with_capacity(64);
    let mut pid_buf = String::with_capacity(32);

    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("#EXTM3U") {
            continue;
        }
        if line.starts_with("#EXTINF") {
            let (head, title) = match line.find(',') {
                Some(i) => (&line[..i], line[i + 1..].trim()),
                None => (line, "Unknown"),
            };
            pending = Some(parse_extinf(head, title));
            continue;
        }
        if line.starts_with("#EXTGRP") {
            if let Some(p) = pending.as_mut() {
                p.group = Some(line.get(8..).unwrap_or("").trim());
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some(p) = pending.take() else { continue };
        if is_separator(p.name) {
            continue;
        }
        let idx = counter;
        counter += 1;
        if let Some(g) = p.group.filter(|g| !g.is_empty()) {
            builder.ensure_category(g);
        }
        // The counter keeps ids unique when two entries share a tvg-id.
        id_buf.clear();
        use std::fmt::Write as _;
        let _ = write!(&mut id_buf, "{source_id}:{}:{idx}", p.epg_channel_id.unwrap_or("row"));
        let provider_id = match p.epg_channel_id {
            Some(epg) => epg,
            None => {
                pid_buf.clear();
                let _ = write!(&mut pid_buf, "{idx}");
                pid_buf.as_str()
            }
        };
        let logo = p.logo.and_then(normalize_url);
        let url = normalize_url(line);
        builder.push(EntryInput {
            provider_id,
            custom_id: Some(&id_buf),
            kind: StreamKind::Live,
            name: p.name,
            logo: logo.as_deref(),
            group_id: p.group.filter(|g| !g.is_empty()),
            url: url.as_deref().unwrap_or(line),
            plot: None,
            epg_channel_id: p.epg_channel_id,
            number: p.number,
            catchup_days: None,
            year: 0,
            rating_x10: 0,
            ext: None,
        });
    }

    builder.finish()
}

/// Providers pad lists with fake entries like "##### ENGLISH #####" as headings.
pub fn is_separator(name: &str) -> bool {
    let t = name.trim();
    let Some(c) = t.chars().next().filter(|c| !c.is_alphanumeric() && !c.is_whitespace()) else { return false };
    t.chars().take_while(|x| *x == c).count() >= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sample() {
        let text = "#EXTM3U\r\n\
#EXTINF:-1 tvg-id=\"cnn.us\" tvg-logo=\"logo.example/cnn.png\" group-title=\"News\" tvg-chno=\"5\",CNN, Live\r\n\
http://example.com/cnn.m3u8\r\n\
#EXTINF:-1 tvg-name=\"Bee\",BBC\n\
#EXTGRP:UK | General\n\
#EXTVLCOPT:http-user-agent=Foo\n\
stream.example/bbc\n\
\n\
#EXTINF:-1 group-title=\"news\",Dup\n\
http://example.com/dup\n\
http://example.com/orphan\n";
        let c = parse_m3u(text, "s1");
        assert_eq!(c.len(), 3);
        let cnn = c.get(0).unwrap();
        assert_eq!(cnn.id_string(), "s1:cnn.us:0");
        assert_eq!(cnn.name(), "CNN, Live");
        assert_eq!(cnn.logo(), Some("http://logo.example/cnn.png"));
        assert_eq!(cnn.number(), Some(5));
        assert_eq!(cnn.group(), Some("News"));
        let bbc = c.get(1).unwrap();
        assert_eq!(bbc.id_string(), "s1:Bee:1");
        assert_eq!(bbc.provider_id(), "Bee");
        assert_eq!(bbc.group(), Some("UK | General"));
        assert_eq!(bbc.url(), "http://stream.example/bbc");
        assert_eq!(c.get(2).unwrap().id_string(), "s1:row:2");
        assert_eq!(c.get(2).unwrap().provider_id(), "2");
        let names: Vec<_> = c.categories.iter().map(|c| (c.name.as_str(), c.count)).collect();
        assert_eq!(names, [("News", 1), ("UK | General", 1), ("news", 1)]);
    }

    #[test]
    fn spots_separators() {
        assert!(is_separator("##### ENGLISH #####"));
        assert!(is_separator(" ===== Sports"));
        assert!(is_separator("★★★ UK ★★★"));
        assert!(!is_separator("#1 Hits"));
        assert!(!is_separator("CNN"));
        assert!(!is_separator(""));
        let c = parse_m3u("#EXTM3U\n#EXTINF:-1,----- NEWS -----\nhttp://x/sep\n#EXTINF:-1,BBC\nhttp://x/bbc\n", "s");
        assert_eq!(c.len(), 1);
    }
}
