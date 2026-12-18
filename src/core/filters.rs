//! Country / language content filter over provider category names
//! ("US | Sports", "EN ◉ Anime", …).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use super::model::{Catalog, Category};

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

const DETECT_CACHE_CAP: usize = 4096;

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
    let mut map = cache.lock().unwrap();
    if map.len() >= DETECT_CACHE_CAP {
        map.clear();
    }
    map.insert(group.to_string(), found.clone());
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

/// Zero-copy filtered view over a `Catalog`: stores only matching entry indices and
/// surviving categories, never cloning channel strings.
#[derive(Clone, Debug, Default)]
pub struct FilteredCatalog {
    pub indices: Vec<u32>,
    pub categories: Vec<Category>,
}

/// Detect common adult / XXX IPTV category names without tripping on places like "Essex".
pub fn is_adult_category(name: &str) -> bool {
    let upper = name.to_uppercase();
    if ["18+", "+18", "XXX", "NSFW", "PORN", "EROTIC", "HENTAI", "FOR ADULTS", "ADULT ONLY", "ADULTS ONLY"]
        .iter()
        .any(|t| upper.contains(t))
    {
        return true;
    }
    upper
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| matches!(tok, "ADULT" | "ADULTS" | "SEX" | "ONLYFANS" | "PLAYBOY"))
}

/// The matching entry indices and recounted categories, or None when no filter is set.
pub fn apply_content_filter(catalog: &Catalog, countries: &[String], languages: &[String]) -> Option<FilteredCatalog> {
    if countries.is_empty() && languages.is_empty() {
        return None;
    }
    let cat_ok: Vec<bool> = catalog
        .categories
        .iter()
        .map(|c| group_matches(Some(c.name.as_str()), countries, languages))
        .collect();
    Some(filter_by_mask(catalog, &cat_ok, false))
}

/// Exclude adult and/or explicitly hidden categories unconditionally (never falls back).
pub fn apply_hidden_filter(
    catalog: &Catalog,
    base: Option<FilteredCatalog>,
    source_id: &str,
    hide_adult: bool,
    hidden_categories: &[String],
) -> Option<FilteredCatalog> {
    let prefix = format!("{source_id}:");
    let has_hidden = hidden_categories.iter().any(|h| h.starts_with(&prefix));
    if !hide_adult && !has_hidden {
        return base;
    }
    let is_hidden = |name: &str| {
        (hide_adult && is_adult_category(name))
            || hidden_categories.iter().any(|h| h.strip_prefix(&prefix) == Some(name))
    };
    let blocked: Vec<bool> = catalog.categories.iter().map(|c| is_hidden(&c.name)).collect();
    if !blocked.iter().any(|b| *b) {
        return base;
    }
    match base {
        Some(f) => {
            let indices: Vec<u32> = f
                .indices
                .into_iter()
                .filter(|&i| catalog.get(i as usize).and_then(|e| e.cat_idx()).is_none_or(|ci| !blocked[ci]))
                .collect();
            let categories: Vec<Category> = f.categories.into_iter().filter(|c| !is_hidden(&c.name)).collect();
            Some(FilteredCatalog { indices, categories })
        }
        None => {
            let cat_ok: Vec<bool> = blocked.iter().map(|b| !b).collect();
            Some(filter_by_mask(catalog, &cat_ok, true))
        }
    }
}

fn filter_by_mask(catalog: &Catalog, cat_ok: &[bool], keep_uncategorized: bool) -> FilteredCatalog {
    let mut indices = Vec::new();
    let mut counts = vec![0usize; catalog.categories.len()];
    for entry in catalog.iter() {
        match entry.cat_idx() {
            Some(ci) if cat_ok[ci] => {
                indices.push(entry.index() as u32);
                counts[ci] += 1;
            }
            None if keep_uncategorized => indices.push(entry.index() as u32),
            _ => {}
        }
    }
    indices.shrink_to_fit();

    let categories: Vec<Category> = catalog
        .categories
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .map(|(c, count)| Category { count, ..c.clone() })
        .collect();
    FilteredCatalog { indices, categories }
}

/// Case-insensitive substring match without allocating for ASCII needles (`needle_lower` must be lowercased).
#[inline]
pub fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        let hb = haystack.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let first = nb[0];
        let first_upper = first.to_ascii_uppercase();
        let last_start = hb.len() - nb.len();
        let mut i = 0;
        while i <= last_start {
            let b = hb[i];
            if (b == first || b == first_upper) && hb[i..i + nb.len()].eq_ignore_ascii_case(nb) {
                return true;
            }
            i += 1;
        }
        false
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{Channel, StreamKind};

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
        assert!(contains_ignore_case("EN - The Batman (2022)", "batman"));
        assert!(!contains_ignore_case("EN - The Batman (2022)", "superman"));
        assert!(contains_ignore_case("Café Müller", "müller"));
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
        let catalog = Catalog::from_channels(
            "s",
            vec![ch("a", "1", "US | News"), ch("b", "1", "US | News"), ch("c", "2", "DE | News")],
            vec![cat("1", "US | News"), cat("2", "DE | News")],
        );
        let out = apply_content_filter(&catalog, &s(&["US"]), &[]).unwrap();
        assert_eq!(out.indices.len(), 2);
        assert_eq!(out.categories, [Category { id: "1".into(), name: "US | News".into(), count: 2 }]);
        assert!(apply_content_filter(&catalog, &[], &[]).is_none());
        assert!(is_adult_category("XXX | Movies"));
        assert!(is_adult_category("Adult 18+"));
        assert!(!is_adult_category("UK | Essex TV"));
        assert!(!is_adult_category("US | Classic Movies"));
        let hidden = apply_hidden_filter(&catalog, Some(out), "s", false, &s(&["s:US | News"])).unwrap();
        assert!(hidden.indices.is_empty());
        assert!(hidden.categories.is_empty());
    }
}
