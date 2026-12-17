//! Self-update from GitHub releases (prereleases included, drafts skipped).

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::net;

const RELEASES_URL: &str = "https://api.github.com/repos/BilodeauIsADev/Play-it-up/releases";

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateCheck {
    UpToDate { latest: Option<String> },
    Available { version: String, notes: String, asset_url: String, asset_name: String },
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

fn pick_asset(release: &Value) -> Option<(String, String)> {
    let assets: Vec<(String, String)> = release["assets"]
        .as_array()?
        .iter()
        .filter_map(|a| Some((a["name"].as_str()?.to_string(), a["browser_download_url"].as_str()?.to_string())))
        .collect();
    let lower = |n: &str| n.to_lowercase();
    let found = if cfg!(windows) {
        assets
            .iter()
            .find(|(n, _)| lower(n).ends_with(".exe") && lower(n).contains("setup"))
            .or_else(|| assets.iter().find(|(n, _)| lower(n).ends_with(".exe")))
    } else if cfg!(target_os = "linux") {
        assets.iter().find(|(n, _)| lower(n).ends_with(".appimage"))
    } else {
        None
    };
    found.map(|(n, u)| (u.clone(), n.clone()))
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
    let (asset_url, asset_name) =
        pick_asset(release).ok_or_else(|| format!("Version {version} has no download for this platform."))?;
    Ok(UpdateCheck::Available {
        version,
        notes: release["body"].as_str().unwrap_or("").to_string(),
        asset_url,
        asset_name,
    })
}

pub fn can_self_update() -> bool {
    (cfg!(windows) && !cfg!(debug_assertions))
        || (cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty()))
}

pub fn download(asset_url: &str, asset_name: &str, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("play-it-up-update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    // Only the file name: the asset name comes from the network.
    let name = Path::new(asset_name).file_name().ok_or("Bad asset name")?;
    let dest = dir.join(name);
    net::download_to(asset_url, &dest, u64::MAX, progress)?;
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
}
