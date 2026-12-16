//! Data types shared by the core services and the UI layer.
//! Field names follow the old Electron app's JSON so its store can be imported.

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
pub enum StreamKind {
    Live,
    Movie,
    Series,
}

impl StreamKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamKind::Live => "live",
            StreamKind::Movie => "movie",
            StreamKind::Series => "series",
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub channels: Vec<Channel>,
    pub categories: Vec<Category>,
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub hardware_decoding: Hwdec,
    pub default_volume: u8,
    /// Network cache on (`--cache=yes`) or off.
    pub cache: bool,
    /// Custom libmpv location (file). None = bundled, then system.
    pub libmpv_path: Option<String>,
    /// Play in mpv's own window (with its own controls) instead of inside the app.
    pub own_window: bool,
    pub extra_args: Vec<String>,
    pub country_filter: Vec<String>,
    pub language_filter: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hardware_decoding: Hwdec::Auto,
            default_volume: 80,
            cache: true,
            libmpv_path: None,
            own_window: false,
            extra_args: Vec::new(),
            country_filter: Vec::new(),
            language_filter: Vec::new(),
        }
    }
}

/// What the user typed in the "add source" form (no id yet).
#[derive(Clone, Debug)]
pub struct SourceInput {
    pub name: String,
    pub spec: SourceSpec,
}
