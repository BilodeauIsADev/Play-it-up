//! Remote artwork: downloaded once to a disk cache, downscaled off the UI
//! thread, and served through `Lazy` so only on-screen items load.

use super::lazy::Lazy;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub type Images = Rc<Lazy<Image, String, SharedPixelBuffer<Rgba8Pixel>>>;

const DISK_CAP: u64 = 300 << 20;

fn dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("play-it-up").join("img")
}

pub fn new(on_ready: impl Fn() + 'static) -> Images {
    let dir = dir();
    let _ = std::fs::create_dir_all(&dir);
    let prune_dir = dir.clone();
    std::thread::spawn(move || prune(&prune_dir));
    Lazy::new(
        6,
        500,
        move |key: String| {
            // "#blur" asks for a soft backdrop version of the same picture.
            let (url, blur) = match key.strip_suffix("#blur") {
                Some(u) => (u, true),
                None => (key.as_str(), false),
            };
            decode(&fetch(url, &dir)?, blur)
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

fn fetch(url: &str, dir: &Path) -> Option<Vec<u8>> {
    let path = dir.join(format!("{:016x}", fnv1a(url)));
    if let Ok(bytes) = std::fs::read(&path) {
        return Some(bytes);
    }
    let part = path.with_extension("part");
    match crate::core::net::download_to(url, &part, &mut |_, _| {}) {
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

fn decode(bytes: &[u8], blur: bool) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let img = image::load_from_memory(bytes).ok().or_else(|| svg(bytes))?;
    // Cards are at most ~300 px wide on a 2x screen; backdrops are blurred anyway.
    let img = if blur { img.thumbnail(96, 96).blur(3.0) } else { img.thumbnail(360, 540) };
    let rgba = img.to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

/// Rasterize an SVG logo at card size; `decode` scales it like any other picture.
fn svg(bytes: &[u8]) -> Option<image::DynamicImage> {
    let tree = resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = (540.0 / size.width().max(size.height())).min(16.0);
    let (w, h) = ((size.width() * scale).ceil() as u32, (size.height() * scale).ceil() as u32);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    image::RgbaImage::from_raw(w, h, rgba).map(image::DynamicImage::ImageRgba8)
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// Keep the disk cache under DISK_CAP by deleting the least recently written files.
fn prune(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= DISK_CAP {
        return;
    }
    files.sort();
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
        assert_eq!((card.width(), card.height()), (360, 540));
        let blur = super::decode(&png, true).unwrap();
        assert!(blur.width() <= 96 && blur.height() <= 96);
        assert!(super::decode(b"not an image", false).is_none());
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#f00"/></svg>"##;
        let logo = super::decode(svg, false).unwrap();
        assert_eq!((logo.width(), logo.height()), (360, 180));
        assert_eq!(logo.as_slice()[0], slint::Rgba8Pixel { r: 255, g: 0, b: 0, a: 255 });
    }
}
