//! Extended M3U (#EXTM3U) playlist parser.

use std::collections::HashMap;

use super::model::{Catalog, Category, Channel, StreamKind};
use super::url::normalize_url;

/// `key="value"` pairs (key = `[\w-]+`, lowercased), like the old regex.
fn parse_attributes(head: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut pos = 0;
    while let Some(rel) = head[pos..].find("=\"") {
        let eq = pos + rel;
        let key_start = head[pos..eq]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .map_or(pos, |i| pos + i + 1);
        let Some(close) = head[eq + 2..].find('"') else { break };
        let value_end = eq + 2 + close;
        if key_start < eq {
            out.insert(head[key_start..eq].to_ascii_lowercase(), head[eq + 2..value_end].to_string());
            pos = value_end + 1;
        } else {
            pos = eq + 1;
        }
    }
    out
}

struct Pending {
    name: String,
    logo: Option<String>,
    epg_channel_id: Option<String>,
    group: Option<String>,
    number: Option<i64>,
}

pub fn parse_m3u(text: &str, source_id: &str) -> Catalog {
    let mut channels = Vec::new();
    let mut group_counts: HashMap<String, usize> = HashMap::new();
    let mut pending: Option<Pending> = None;
    let mut counter = 0usize;

    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("#EXTM3U") {
            continue;
        }
        if line.starts_with("#EXTINF") {
            let (head, title) = match line.find(',') {
                Some(i) => (&line[..i], line[i + 1..].trim()),
                None => (line, "Unknown"),
            };
            let mut attrs = parse_attributes(head);
            let epg_channel_id = match attrs.remove("tvg-id").filter(|s| !s.is_empty()) {
                Some(id) => Some(id),
                None => attrs.remove("tvg-name"),
            };
            pending = Some(Pending {
                name: title.to_string(),
                logo: attrs.get("tvg-logo").and_then(|l| normalize_url(l)),
                epg_channel_id,
                number: attrs
                    .get("tvg-chno")
                    .filter(|s| !s.is_empty())
                    .and_then(|s| s.trim().parse().ok()),
                group: attrs.remove("group-title"),
            });
            continue;
        }
        if line.starts_with("#EXTGRP") {
            if let Some(p) = pending.as_mut() {
                p.group = Some(line.get(8..).unwrap_or("").trim().to_string());
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some(p) = pending.take() else { continue };
        let idx = counter;
        counter += 1;
        // The counter keeps ids unique when two entries share a tvg-id.
        let id = format!("{source_id}:{}:{idx}", p.epg_channel_id.as_deref().unwrap_or("row"));
        if let Some(g) = p.group.as_ref().filter(|g| !g.is_empty()) {
            *group_counts.entry(g.clone()).or_default() += 1;
        }
        channels.push(Channel {
            id,
            source_id: source_id.to_string(),
            provider_id: p.epg_channel_id.clone().unwrap_or_else(|| idx.to_string()),
            kind: StreamKind::Live,
            name: p.name,
            logo: p.logo,
            group_id: p.group.clone(),
            group: p.group,
            url: normalize_url(line).unwrap_or_else(|| line.to_string()),
            epg_channel_id: p.epg_channel_id,
            number: p.number,
            catchup_days: None,
            rating: None,
            release_date: None,
            plot: None,
            container_extension: None,
        });
    }

    let mut categories: Vec<Category> = group_counts
        .into_iter()
        .map(|(name, count)| Category { id: name.clone(), name, count })
        .collect();
    sort_categories(&mut categories);
    Catalog { channels, categories }
}

/// Approximates JS `localeCompare`: case-insensitive first, raw as tie-break.
pub(crate) fn sort_categories(cats: &mut [Category]) {
    cats.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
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
        assert_eq!(c.channels.len(), 3);
        let cnn = &c.channels[0];
        assert_eq!(cnn.id, "s1:cnn.us:0");
        assert_eq!(cnn.name, "CNN, Live");
        assert_eq!(cnn.logo.as_deref(), Some("http://logo.example/cnn.png"));
        assert_eq!(cnn.number, Some(5));
        assert_eq!(cnn.group.as_deref(), Some("News"));
        let bbc = &c.channels[1];
        assert_eq!(bbc.id, "s1:Bee:1");
        assert_eq!(bbc.provider_id, "Bee");
        assert_eq!(bbc.group.as_deref(), Some("UK | General"));
        assert_eq!(bbc.url, "http://stream.example/bbc");
        assert_eq!(c.channels[2].id, "s1:row:2");
        assert_eq!(c.channels[2].provider_id, "2");
        let names: Vec<_> = c.categories.iter().map(|c| (c.name.as_str(), c.count)).collect();
        assert_eq!(names, [("News", 1), ("news", 1), ("UK | General", 1)]);
    }
}
