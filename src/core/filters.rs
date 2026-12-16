//! Country / language content filter over provider category names
//! ("US | Sports", "EN ◉ Anime", …).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use super::model::{Catalog, Category, Channel};

pub struct FilterOption {
    pub code: &'static str,
    pub label: &'static str,
    pub aliases: &'static [&'static str],
}

const fn opt(code: &'static str, label: &'static str, aliases: &'static [&'static str]) -> FilterOption {
    FilterOption { code, label, aliases }
}

/// Common IPTV country group prefixes; order is display order in Settings.
pub static COUNTRY_OPTIONS: &[FilterOption] = &[
    opt("US", "United States", &["USA", "UNITED STATES"]),
    opt("CA", "Canada", &["CANADA"]),
    opt("UK", "United Kingdom", &["GB", "GREAT BRITAIN", "ENGLAND"]),
    opt("AU", "Australia", &["AUSTRALIA"]),
    opt("DE", "Germany", &["GERMANY", "DEUTSCHLAND"]),
    opt("FR", "France", &["FRANCE"]),
    opt("IT", "Italy", &["ITALY"]),
    opt("ES", "Spain", &["SPAIN", "ESPAÑA"]),
    opt("PT", "Portugal", &["PORTUGAL"]),
    opt("NL", "Netherlands", &["HOLLAND"]),
    opt("BE", "Belgium", &["BELGIUM", "BELGIË"]),
    opt("CH", "Switzerland", &["SWITZERLAND", "SUISSE"]),
    opt("AT", "Austria", &["AUSTRIA", "ÖSTERREICH"]),
    opt("IE", "Ireland", &["IRISH"]),
    opt("NZ", "New Zealand", &["NEW ZEALAND"]),
    opt("MX", "Mexico", &["MEXICO"]),
    opt("BR", "Brazil", &["BRAZIL", "BRASIL"]),
    opt("AR", "Argentina", &["ARGENTINA"]),
    opt("IN", "India", &["INDIAN"]),
    opt("PK", "Pakistan", &["PAKISTANI"]),
    opt("AE", "UAE", &["UNITED ARAB EMIRATES", "DUBAI"]),
    opt("SA", "Saudi Arabia", &["SAUDI", "KSA"]),
    opt("TR", "Turkey", &["TURKEY", "TURKIYE"]),
    opt("IL", "Israel", &["ISRAEL"]),
    opt("GR", "Greece", &["GREECE"]),
    opt("PL", "Poland", &["POLAND"]),
    opt("RO", "Romania", &["ROMANIA"]),
    opt("RU", "Russia", &["RUSSIA"]),
    opt("UA", "Ukraine", &["UKRAINE"]),
    opt("SE", "Sweden", &["SWEDEN"]),
    opt("NO", "Norway", &["NORWAY"]),
    opt("DK", "Denmark", &["DENMARK"]),
    opt("FI", "Finland", &["FINLAND"]),
    opt("ZA", "South Africa", &["SOUTH AFRICAN"]),
    opt("PH", "Philippines", &["FILIPINO"]),
    opt("KR", "South Korea", &["KOREA"]),
    opt("JP", "Japan", &["JAPAN"]),
    opt("CN", "China", &["CHINA"]),
];

/// Language prefixes commonly used in IPTV category names (EN ◉ …, DE | …).
pub static LANGUAGE_OPTIONS: &[FilterOption] = &[
    opt("EN", "English", &["ENGLISH", "ENG"]),
    opt("DE", "German", &["DEUTSCH", "GERMAN"]),
    opt("FR", "French", &["FRANCAIS", "FRANÇAIS", "FRENCH"]),
    opt("ES", "Spanish", &["SPANISH", "ESPAÑOL", "ESPANOL"]),
    opt("IT", "Italian", &["ITALIAN", "ITALIANO"]),
    opt("PT", "Portuguese", &["PORTUGUESE", "PORTUGUÊS"]),
    opt("NL", "Dutch", &["DUTCH", "NEDERLANDS"]),
    opt("PL", "Polish", &["POLISH", "POLSKI"]),
    opt("RU", "Russian", &["RUSSIAN", "RUSSKIY"]),
    opt("AR", "Arabic", &["ARABIC", "ARAB"]),
    opt("TR", "Turkish", &["TURKISH", "TURKCE"]),
    opt("HI", "Hindi", &["HINDI"]),
    opt("UR", "Urdu", &["URDU"]),
    opt("HE", "Hebrew", &["HEBREW"]),
    opt("EL", "Greek", &["GREEK"]),
    opt("SV", "Swedish", &["SWEDISH", "SVENSKA"]),
    opt("NO", "Norwegian", &["NORWEGIAN", "NORSK"]),
    opt("DA", "Danish", &["DANISH", "DANSK"]),
    opt("FI", "Finnish", &["FINNISH", "SUOMI"]),
    opt("RO", "Romanian", &["ROMANIAN", "ROMÂNĂ"]),
    opt("BG", "Bulgarian", &["BULGARIAN"]),
    opt("HR", "Croatian", &["CROATIAN"]),
    opt("CS", "Czech", &["CZECH", "ČEŠTINA"]),
    opt("SK", "Slovak", &["SLOVAK"]),
    opt("HU", "Hungarian", &["HUNGARIAN", "MAGYAR"]),
    opt("SR", "Serbian", &["SERBIAN"]),
    opt("UK", "Ukrainian", &["UKRAINIAN", "UKR"]),
    opt("JA", "Japanese", &["JAPANESE"]),
    opt("KO", "Korean", &["KOREAN"]),
    opt("ZH", "Chinese", &["CHINESE", "MANDARIN", "CANTONESE"]),
    opt("TH", "Thai", &["THAI"]),
    opt("VI", "Vietnamese", &["VIETNAMESE"]),
    opt("ID", "Indonesian", &["INDONESIAN"]),
    opt("MS", "Malay", &["MALAY"]),
    opt("FA", "Persian", &["PERSIAN", "FARSI"]),
    opt("AL", "Albanian", &["ALBANIAN", "SHQIP"]),
    opt("LT", "Lithuanian", &["LITHUANIAN"]),
    opt("LV", "Latvian", &["LATVIAN"]),
    opt("ET", "Estonian", &["ESTONIAN"]),
];

type DetectCache = LazyLock<Mutex<HashMap<String, Vec<&'static str>>>>;
static COUNTRY_CACHE: DetectCache = LazyLock::new(Default::default);
static LANGUAGE_CACHE: DetectCache = LazyLock::new(Default::default);

/// Uppercased name split on common IPTV separators.
fn segments(upper: &str) -> Vec<&str> {
    upper
        .split(['|', '◉', '·', '•', '/', '-', '–', '—'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Port of `(?:^|[\s|[(/\-–—])TERM(?:$|[\s|\])\-–—])`.
fn bounded(text: &str, term: &str) -> bool {
    let left_ok = |c: char| c.is_whitespace() || "|[(/-–—".contains(c);
    let right_ok = |c: char| c.is_whitespace() || "|])-–—".contains(c);
    text.char_indices().any(|(i, _)| {
        text[i..].starts_with(term)
            && text[..i].chars().next_back().is_none_or(left_ok)
            && text[i + term.len()..].chars().next().is_none_or(right_ok)
    })
}

fn matches_option(text: &str, segs: &[&str], option: &FilterOption, language: bool) -> bool {
    let terms = || std::iter::once(option.code).chain(option.aliases.iter().copied()).map(str::to_uppercase);
    if language {
        let first = segs.first().copied().unwrap_or("");
        if terms().any(|t| first == t || first.starts_with(&format!("{t} "))) {
            return true;
        }
        if let Some(rest) = text.strip_prefix(option.code)
            && rest.chars().next().is_some_and(|c| c.is_whitespace() || "◉·•|-/–—".contains(c))
        {
            return true;
        }
    }
    terms().any(|t| {
        segs.iter().any(|s| *s == t || s.starts_with(&format!("{t} "))) || bounded(text, &t)
    })
}

fn detect(group: &str, options: &'static [FilterOption], cache: &DetectCache, language: bool) -> Vec<&'static str> {
    if group.trim().is_empty() {
        return Vec::new();
    }
    if let Some(hit) = cache.lock().unwrap().get(group) {
        return hit.clone();
    }
    let text = group.to_uppercase();
    let segs = segments(&text);
    let found: Vec<&'static str> = options
        .iter()
        .filter(|o| matches_option(&text, &segs, o, language))
        .map(|o| o.code)
        .collect();
    cache.lock().unwrap().insert(group.to_string(), found.clone());
    found
}

/// Country codes embedded in a provider category/group name.
pub fn detect_countries(group: &str) -> Vec<&'static str> {
    detect(group, COUNTRY_OPTIONS, &COUNTRY_CACHE, false)
}

/// Language codes embedded in a provider category/group name.
pub fn detect_languages(group: &str) -> Vec<&'static str> {
    detect(group, LANGUAGE_OPTIONS, &LANGUAGE_CACHE, true)
}

/// No selection → everything matches. Both selected → either may match.
pub fn group_matches(group: Option<&str>, countries: &[String], languages: &[String]) -> bool {
    if countries.is_empty() && languages.is_empty() {
        return true;
    }
    let Some(group) = group.filter(|g| !g.trim().is_empty()) else { return false };
    let country_hit = !countries.is_empty() && detect_countries(group).iter().any(|c| countries.iter().any(|s| s == c));
    let language_hit = !languages.is_empty() && detect_languages(group).iter().any(|c| languages.iter().any(|s| s == c));
    country_hit || language_hit
}

/// Filtered catalog and whether a filter is active. Categories keep only those
/// with visible channels, recounted.
pub fn apply_content_filter(catalog: &Catalog, countries: &[String], languages: &[String]) -> (Catalog, bool) {
    if countries.is_empty() && languages.is_empty() {
        return (catalog.clone(), false);
    }
    let mut by_group: HashMap<Option<&str>, bool> = HashMap::new();
    let channels: Vec<Channel> = catalog
        .channels
        .iter()
        .filter(|c| *by_group.entry(c.group.as_deref()).or_insert_with(|| group_matches(c.group.as_deref(), countries, languages)))
        .cloned()
        .collect();

    // A channel counts toward a category when groupId == id, group == name or group == id.
    let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, cat) in catalog.categories.iter().enumerate() {
        by_id.entry(&cat.id).or_default().push(i);
        by_name.entry(&cat.name).or_default().push(i);
    }
    let mut counts = vec![0usize; catalog.categories.len()];
    for ch in &channels {
        let mut hit = HashSet::new();
        let lookups = [(&by_id, ch.group_id.as_deref()), (&by_name, ch.group.as_deref()), (&by_id, ch.group.as_deref())];
        for (index, key) in lookups {
            if let Some(list) = key.and_then(|k| index.get(k)) {
                hit.extend(list.iter().copied());
            }
        }
        for i in hit {
            counts[i] += 1;
        }
    }
    let categories: Vec<Category> = catalog
        .categories
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .map(|(c, count)| Category { count, ..c.clone() })
        .collect();
    (Catalog { channels, categories }, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::StreamKind;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn detects() {
        assert!(group_matches(Some("US | Sports"), &s(&["US"]), &[]));
        assert!(group_matches(Some("EN ◉ Anime"), &[], &s(&["EN"])));
        assert!(!group_matches(Some("DE | Netflix"), &s(&["US"]), &[]));
        assert!(group_matches(Some("DE | Netflix"), &s(&["US"]), &s(&["DE"])));
        assert!(group_matches(Some("Sports [USA]"), &s(&["US"]), &[]));
        assert!(!group_matches(Some("BUSINESS"), &s(&["US"]), &[]));
        assert!(!group_matches(None, &s(&["US"]), &[]));
        assert!(group_matches(None, &[], &[]));
        assert_eq!(detect_languages("ENGLISH - Movies"), ["EN"]);
        assert_eq!(detect_countries("ESPAÑA: Deportes"), Vec::<&str>::new());
        assert_eq!(detect_countries("ESPAÑA | Deportes"), ["ES"]);
    }

    #[test]
    fn filters_catalog() {
        let ch = |id: &str, gid: &str, g: &str| Channel {
            id: id.into(),
            source_id: "s".into(),
            provider_id: id.into(),
            kind: StreamKind::Live,
            name: id.into(),
            logo: None,
            group: Some(g.into()),
            group_id: Some(gid.into()),
            url: String::new(),
            epg_channel_id: None,
            number: None,
            catchup_days: None,
            rating: None,
            release_date: None,
            plot: None,
            container_extension: None,
        };
        let cat = |id: &str, name: &str| Category { id: id.into(), name: name.into(), count: 9 };
        let catalog = Catalog {
            channels: vec![ch("a", "1", "US | News"), ch("b", "1", "US | News"), ch("c", "2", "DE | News")],
            categories: vec![cat("1", "US | News"), cat("2", "DE | News")],
        };
        let (out, active) = apply_content_filter(&catalog, &s(&["US"]), &[]);
        assert!(active);
        assert_eq!(out.channels.len(), 2);
        assert_eq!(out.categories, [Category { id: "1".into(), name: "US | News".into(), count: 2 }]);
        assert!(!apply_content_filter(&catalog, &[], &[]).1);
    }
}
