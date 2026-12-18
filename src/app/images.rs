//! Remote artwork: downloaded once to a disk cache, downscaled off the UI
//! thread, and served through `Lazy` so only on-screen items load.

use super::lazy::Lazy;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::borrow::Cow;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

pub type Images = Rc<Lazy<Image, String, SharedPixelBuffer<Rgba8Pixel>>>;

const DISK_CAP: u64 = 200 << 20;
const MAX_DOWNLOAD_BYTES: u64 = 8 << 20;
const MAX_DECODE_DIM: u32 = 4096;
const MAX_DECODE_ALLOC: u64 = 48 << 20;
const CARD_MAX_W: u32 = 240;
const CARD_MAX_H: u32 = 360;

fn dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("play-it-up").join("img")
}

pub fn new(on_ready: impl Fn() + 'static) -> Images {
    let dir = dir();
    let _ = std::fs::create_dir_all(&dir);
    let prune_dir = dir.clone();
    std::thread::spawn(move || prune(&prune_dir));
    // ~96 decoded pictures (at most 240×360 each, <=33 MB worst case, typically ~15 MB)
    // covers the active page comfortably while keeping RAM and GPU texture use lean.
    Lazy::new(
        4,
        96,
        move |key: String| {
            // "#blur" asks for a soft backdrop version of the same picture.
            let (url, blur) = match key.strip_suffix("#blur") {
                Some(u) => (u, true),
                None => (key.as_str(), false),
            };
            decode(&fetch(&sized(url), &dir)?, blur)
        },
        Image::from_rgba8,
        on_ready,
    )
}

/// The image for `key` (a URL, optionally suffixed "#blur") or an empty one while it loads.
pub fn get(images: &Images, key: &str) -> Image {
    if !(key.starts_with("http://") || key.starts_with("https://")) {
        return Image::default();
    }
    images.get(key, || Some(key.to_string())).unwrap_or_default()
}

/// Remove all cached artwork from disk so Settings › Clear cached data clears it too.
pub fn clear_disk_cache() {
    let dir = dir();
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let _ = std::fs::remove_file(e.path());
    }
}

/// TMDB serves full-size originals (megabytes) unless asked for a size; cards need ~240–340 px.
fn sized(url: &str) -> Cow<'_, str> {
    let Some(at) = url.find("image.tmdb.org/t/p/").map(|i| i + "image.tmdb.org/t/p/".len()) else { return url.into() };
    match url[at..].find('/') {
        Some(end) if &url[at..at + end] != "w342" => format!("{}w342{}", &url[..at], &url[at + end..]).into(),
        _ => url.into(),
    }
}

fn fetch(url: &str, dir: &Path) -> Option<Vec<u8>> {
    let path = dir.join(format!("{:016x}", fnv1a(url)));
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() <= MAX_DOWNLOAD_BYTES
        && let Ok(bytes) = std::fs::read(&path)
    {
        return Some(bytes);
    }
    // A card and its blurred backdrop can fetch the same URL at once; each needs its own file.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let part = path.with_extension(format!("{}.part", NEXT.fetch_add(1, Ordering::Relaxed)));
    match crate::core::net::download_to(url, &part, MAX_DOWNLOAD_BYTES, &mut |_, _| {}) {
        Ok(()) => {
            let _ = std::fs::rename(&part, &path);
            std::fs::read(&path).ok()
        }
        Err(_) => {
            let _ = std::fs::remove_file(&part);
            None
        }
    }
}

fn decode_raster(bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    reader.decode().ok()
}

fn decode(bytes: &[u8], blur: bool) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let img = decode_raster(bytes).or_else(|| svg(bytes))?;
    // Cards are ~160 px wide (~240 px at 1.5x); backdrops are heavily blurred washes.
    let img = if blur { img.thumbnail(64, 64).blur(2.5) } else { img.thumbnail(CARD_MAX_W, CARD_MAX_H) };
    let mut rgba = img.to_rgba8();
    if !blur {
        plate_if_dark(&mut rgba);
    }
    Some(SharedPixelBuffer::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

/// A dark logo on a transparent background vanishes on the black UI: put it on a light plate.
/// shortcut: the plate is the logo's own rectangle, not the card's shape; fine for logos.
fn plate_if_dark(img: &mut image::RgbaImage) {
    let (mut clear, mut solid, mut lum) = (0u64, 0u64, 0f64);
    for p in img.pixels() {
        let [r, g, b, a] = p.0;
        if a < 32 {
            clear += 1;
        } else if a >= 128 {
            solid += 1;
            lum += 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64;
        }
    }
    let total = (img.width() as u64 * img.height() as u64).max(1);
    if solid == 0 || clear * 4 < total || lum / solid as f64 > 80.0 {
        return;
    }
    const BG: f32 = 236.0;
    for p in img.pixels_mut() {
        let a = p.0[3] as f32 / 255.0;
        for c in &mut p.0[..3] {
            *c = (*c as f32 * a + BG * (1.0 - a)).round() as u8;
        }
        p.0[3] = 255;
    }
}

/// Rasterize an SVG logo directly at card size.
fn svg(bytes: &[u8]) -> Option<image::DynamicImage> {
    let tree = resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = (CARD_MAX_W as f32 / size.width().max(size.height())).min(16.0);
    let (w, h) = ((size.width() * scale).ceil().max(1.0) as u32, (size.height() * scale).ceil().max(1.0) as u32);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for p in pixmap.pixels() {
        let c = p.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    image::RgbaImage::from_raw(w, h, rgba).map(image::DynamicImage::ImageRgba8)
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// Keep the disk cache under DISK_CAP by deleting stale `.part` files and least recently written files.
fn prune(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().is_some_and(|x| x == "part") {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if let Ok(m) = e.metadata()
            && let Ok(mod_t) = m.modified()
        {
            files.push((mod_t, m.len(), path));
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= DISK_CAP {
        return;
    }
    files.sort_unstable();
    for (_, len, path) in files {
        if total <= DISK_CAP * 2 / 3 {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn decode_png_and_blur() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(800, 1200, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let card = super::decode(&png, false).unwrap();
        assert_eq!((card.width(), card.height()), (240, 360));
        assert_eq!(card.as_slice()[0], slint::Rgba8Pixel { r: 10, g: 20, b: 30, a: 255 }, "opaque art is untouched");
        let blur = super::decode(&png, true).unwrap();
        assert!(blur.width() <= 64 && blur.height() <= 64);
        assert!(super::decode(b"not an image", false).is_none());
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#f00"/></svg>"##;
        let logo = super::decode(svg, false).unwrap();
        assert_eq!((logo.width(), logo.height()), (240, 120));
        assert_eq!(logo.as_slice()[0], slint::Rgba8Pixel { r: 255, g: 0, b: 0, a: 255 });
        // Black text on transparent gets a light plate.
        let dark = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#000"/></svg>"##;
        let plated = super::decode(dark, false).unwrap();
        let px = plated.as_slice();
        assert_eq!((px[0].a, px[px.len() - 1].r), (255, 236));
    }

    #[test]
    fn sizes_tmdb() {
        assert_eq!(super::sized("https://image.tmdb.org/t/p/original/abc.jpg"), "https://image.tmdb.org/t/p/w342/abc.jpg");
        assert_eq!(super::sized("http://image.tmdb.org/t/p/w1280/x.jpg"), "http://image.tmdb.org/t/p/w342/x.jpg");
        assert_eq!(super::sized("https://image.tmdb.org/t/p/w342/x.jpg"), "https://image.tmdb.org/t/p/w342/x.jpg");
        assert_eq!(super::sized("http://cdn.example/a.png"), "http://cdn.example/a.png");
    }
}
