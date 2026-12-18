//! Self-update from GitHub releases (prereleases included, drafts skipped).

use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};

use aws_lc_rs::digest;
use base64::Engine;
use serde_json::Value;

use super::net;

const RELEASES_URL: &str = "https://api.github.com/repos/BilodeauIsADev/Play-it-up/releases";

#[derive(Clone, Debug, PartialEq)]
pub enum ExpectedHash {
    Sha512Base64(String),
    Sha256Hex(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateCheck {
    UpToDate { latest: Option<String> },
    Available {
        version: String,
        notes: String,
        asset_url: String,
        asset_name: String,
        expected_hash: Option<ExpectedHash>,
    },
}

type Version = ((u64, u64, u64), Option<String>);

/// `major[.minor[.patch]][-prerelease][+build]`, leading v/V allowed.
fn parse_version(s: &str) -> Option<Version> {
    let s = s.trim();
    let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
    let s = s.split('+').next()?;
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (s, None),
    };
    let mut nums = core.split('.').map(|n| n.parse::<u64>());
    let major = nums.next()?.ok()?;
    let minor = nums.next().unwrap_or(Ok(0)).ok()?;
    let patch = nums.next().unwrap_or(Ok(0)).ok()?;
    if nums.next().is_some() {
        return None;
    }
    Some(((major, minor, patch), pre))
}

fn cmp_pre(a: &str, b: &str) -> Ordering {
    let mut ai = a.split('.');
    let mut bi = b.split('.');
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    _ => x.cmp(y),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// None when either side isn't a version.
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a, b) = (parse_version(a)?, parse_version(b)?);
    Some(a.0.cmp(&b.0).then_with(|| match (&a.1, &b.1) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => cmp_pre(x, y),
    }))
}

fn pick_asset(release: &Value) -> Option<(String, String, Option<ExpectedHash>)> {
    let raw = release["assets"].as_array()?;
    let assets: Vec<(String, String, Option<String>)> = raw
        .iter()
        .filter_map(|a| {
            Some((
                a["name"].as_str()?.to_string(),
                a["browser_download_url"].as_str()?.to_string(),
                a["digest"].as_str().map(str::to_string),
            ))
        })
        .collect();
    let lower = |n: &str| n.to_lowercase();
    let (found, feed_name) = if cfg!(windows) {
        (
            assets
                .iter()
                .find(|(n, ..)| lower(n).ends_with(".exe") && lower(n).contains("setup"))
                .or_else(|| assets.iter().find(|(n, ..)| lower(n).ends_with(".exe"))),
            "latest.yml",
        )
    } else if cfg!(target_os = "linux") {
        (assets.iter().find(|(n, ..)| lower(n).ends_with(".appimage")), "latest-linux.yml")
    } else {
        (None, "")
    };
    let (name, url, digest) = found?;
    let from_feed = assets
        .iter()
        .find(|(n, ..)| lower(n) == feed_name)
        .and_then(|(_, feed_url, _)| net::get_text(feed_url, None).ok())
        .and_then(|yaml| parse_feed_sha512(&yaml, name))
        .map(ExpectedHash::Sha512Base64);
    let expected = from_feed.or_else(|| digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).map(|h| ExpectedHash::Sha256Hex(h.to_lowercase())));
    Some((url.clone(), name.clone(), expected))
}

/// Extract the `sha512:` base64 digest for `asset_name` from an electron-updater YAML feed.
fn parse_feed_sha512(yaml: &str, asset_name: &str) -> Option<String> {
    let mut matched = false;
    let mut top_sha512: Option<String> = None;
    let mut top_path: Option<String> = None;
    for line in yaml.lines() {
        let t = line.trim();
        let t = t.strip_prefix("- ").unwrap_or(t);
        if let Some(v) = t.strip_prefix("url:").or_else(|| t.strip_prefix("path:")) {
            let v = v.trim().trim_matches('"').trim_matches('\'');
            matched = v == asset_name;
            if t.starts_with("path:") {
                top_path = Some(v.to_string());
            }
        } else if let Some(v) = t.strip_prefix("sha512:") {
            let v = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if matched {
                return (!v.is_empty()).then_some(v);
            }
            if top_sha512.is_none() && !v.is_empty() {
                top_sha512 = Some(v);
            }
        }
    }
    if top_path.as_deref() == Some(asset_name) { top_sha512 } else { None }
}

/// Verify `path` against `expected`. Returns `Ok(())` if `expected` is None or matches.
pub fn verify_file(path: &Path, expected: Option<&ExpectedHash>) -> Result<(), String> {
    let Some(expected) = expected else { return Ok(()) };
    let algo = match expected {
        ExpectedHash::Sha512Base64(_) => &digest::SHA512,
        ExpectedHash::Sha256Hex(_) => &digest::SHA256,
    };
    let mut file = std::fs::File::open(path).map_err(|e| format!("Can't read downloaded update: {e}"))?;
    let mut ctx = digest::Context::new(algo);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("Can't verify update: {e}"))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let got = ctx.finish();
    let ok = match expected {
        ExpectedHash::Sha512Base64(b64) => base64::engine::general_purpose::STANDARD.encode(got.as_ref()) == b64.trim(),
        ExpectedHash::Sha256Hex(hex) => {
            let mut h = String::with_capacity(got.as_ref().len() * 2);
            for b in got.as_ref() {
                use std::fmt::Write as _;
                let _ = write!(&mut h, "{b:02x}");
            }
            h.eq_ignore_ascii_case(hex.trim())
        }
    };
    if ok {
        Ok(())
    } else {
        let _ = std::fs::remove_file(path);
        Err("Update checksum verification failed; the download was discarded.".into())
    }
}

pub fn check(current_version: &str) -> Result<UpdateCheck, String> {
    let releases: Vec<Value> = net::get_json(RELEASES_URL)?;
    let latest = releases
        .iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(false))
        .filter_map(|r| Some((r, r["tag_name"].as_str()?)))
        .filter(|(_, tag)| parse_version(tag).is_some())
        .max_by(|a, b| compare_versions(a.1, b.1).unwrap_or(Ordering::Equal));
    let Some((release, tag)) = latest else {
        return Ok(UpdateCheck::UpToDate { latest: None });
    };
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if compare_versions(tag, current_version) != Some(Ordering::Greater) {
        return Ok(UpdateCheck::UpToDate { latest: Some(version) });
    }
    let (asset_url, asset_name, expected_hash) =
        pick_asset(release).ok_or_else(|| format!("Version {version} has no download for this platform."))?;
    Ok(UpdateCheck::Available {
        version,
        notes: release["body"].as_str().unwrap_or("").to_string(),
        asset_url,
        asset_name,
        expected_hash,
    })
}

pub fn can_self_update() -> bool {
    (cfg!(windows) && !cfg!(debug_assertions))
        || (cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty()))
}

pub fn download(
    asset_url: &str,
    asset_name: &str,
    expected_hash: Option<&ExpectedHash>,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("play-it-up-update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    // Only the file name: the asset name comes from the network.
    let name = Path::new(asset_name).file_name().ok_or("Bad asset name")?;
    let dest = dir.join(name);
    net::download_to(asset_url, &dest, u64::MAX, progress)?;
    verify_file(&dest, expected_hash)?;
    Ok(dest)
}

/// Installs the new version and, with `relaunch`, starts it; the caller should exit right after.
pub fn install(path: &Path, relaunch: bool) -> Result<(), String> {
    if cfg!(windows) {
        // Without a relaunch the installer runs silently, so quitting doesn't open a wizard.
        let args: &[&str] = if relaunch { &[] } else { &["/S"] };
        std::process::Command::new(path).args(args).spawn().map_err(|e| format!("Can't start the installer: {e}"))?;
        return Ok(());
    }
    let appimage = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or("Self-update only works when running the AppImage.")?;
    let mut tmp = appimage.clone().into_os_string();
    tmp.push(".update");
    let tmp = PathBuf::from(tmp);
    let fail = |e: std::io::Error| format!("Can't replace {}: {e}", appimage.display());
    std::fs::copy(path, &tmp).map_err(fail)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(fail)?;
    }
    std::fs::rename(&tmp, &appimage).map_err(fail)?;
    if relaunch {
        std::process::Command::new(&appimage).spawn().map_err(|e| format!("Can't start the new version: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        use Ordering::*;
        assert_eq!(compare_versions("v0.4.1", "0.4.0"), Some(Greater));
        assert_eq!(compare_versions("0.4.0", "V0.4.0"), Some(Equal));
        assert_eq!(compare_versions("0.10.0", "0.9.9"), Some(Greater));
        assert_eq!(compare_versions("1.0.0-beta", "1.0.0"), Some(Less));
        assert_eq!(compare_versions("1.0.0-beta.2", "1.0.0-beta.10"), Some(Less));
        assert_eq!(compare_versions("1.0.0-alpha", "1.0.0-alpha.1"), Some(Less));
        assert_eq!(compare_versions("1.0.0-1", "1.0.0-alpha"), Some(Less));
        assert_eq!(compare_versions("1.0", "1.0.0+build"), Some(Equal));
        assert_eq!(compare_versions("nightly", "1.0.0"), None);
    }

    #[test]
    fn parses_yaml_and_verifies_checksums() {
        let yaml = "version: 0.4.4\nfiles:\n  - url: play-it-up-0.4.4.AppImage\n    sha512: ABC123==\n    size: 100\npath: play-it-up-0.4.4.AppImage\nsha512: ABC123==\n";
        assert_eq!(parse_feed_sha512(yaml, "play-it-up-0.4.4.AppImage").as_deref(), Some("ABC123=="));
        assert_eq!(parse_feed_sha512(yaml, "other.AppImage"), None);

        let path = std::env::temp_dir().join(format!("piu-verify-{}", std::process::id()));
        std::fs::write(&path, b"hello world").unwrap();
        let sha512 = base64::engine::general_purpose::STANDARD.encode(digest::digest(&digest::SHA512, b"hello world").as_ref());
        assert!(verify_file(&path, Some(&ExpectedHash::Sha512Base64(sha512))).is_ok());
        assert!(verify_file(&path, Some(&ExpectedHash::Sha256Hex("b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9".into()))).is_ok());
        assert!(verify_file(&path, None).is_ok());
        // Mismatch fails and removes the file.
        assert!(verify_file(&path, Some(&ExpectedHash::Sha256Hex("0000".into()))).is_err());
        assert!(!path.exists());
    }
}
