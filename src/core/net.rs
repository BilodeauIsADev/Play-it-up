//! Blocking HTTP helpers on one shared agent. Errors never contain the URL
//! (Xtream URLs carry the password).

use std::io::{Read, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use serde::de::DeserializeOwned;
use ureq::Agent;

const UA: &str = "VLC/3.0.20 LibVLC/3.0.20";

static AGENT: LazyLock<Agent> = LazyLock::new(|| {
    Agent::config_builder()
        .user_agent(UA)
        .accept("application/json, text/plain, */*")
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        // Whole-body budget: big catalogs and update downloads take a while.
        .timeout_recv_body(Some(Duration::from_secs(600)))
        .build()
        .into()
});

fn describe(e: ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(code) => format!("HTTP {code}"),
        ureq::Error::BadUri(_) => "Invalid URL".into(),
        e => e.to_string(),
    }
}

fn get_bytes(url: &str, user_agent: Option<&str>) -> Result<Vec<u8>, ureq::Error> {
    let mut req = AGENT.get(url);
    if let Some(ua) = user_agent {
        req = req.header("User-Agent", ua);
    }
    req.call()?.body_mut().with_config().limit(u64::MAX).read_to_vec()
}

/// GET + JSON decode, 3 attempts; retries network/parse errors, 429 and 5xx.
pub fn get_json<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        let retry = match get_bytes(url, None) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    last = format!("Invalid response from server: {e}");
                    true
                }
            },
            Err(e) => {
                let retry = match e {
                    ureq::Error::StatusCode(c) => c == 429 || c >= 500,
                    _ => true,
                };
                last = describe(e);
                retry
            }
        };
        if attempt == 2 || !retry {
            break;
        }
        std::thread::sleep(Duration::from_millis(250 * (attempt + 1)));
    }
    Err(last)
}

pub fn get_text(url: &str, user_agent: Option<&str>) -> Result<String, String> {
    let bytes = get_bytes(url, user_agent).map_err(describe)?;
    Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

pub fn head_status(url: &str) -> Result<u16, String> {
    let res = AGENT
        .head(url)
        .config()
        .http_status_as_error(false)
        .build()
        .call()
        .map_err(describe)?;
    Ok(res.status().as_u16())
}

pub fn download_to(
    url: &str,
    dest: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), String> {
    let mut res = AGENT.get(url).call().map_err(describe)?;
    let total = res.body().content_length();
    let mut reader = res.body_mut().with_config().limit(u64::MAX).reader();
    let mut file = std::fs::File::create(dest).map_err(|e| format!("Can't write update file: {e}"))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("Download failed: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| format!("Can't write update file: {e}"))?;
        done += n as u64;
        progress(done, total);
    }
    file.sync_all().map_err(|e| format!("Can't write update file: {e}"))
}
