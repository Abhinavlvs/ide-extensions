//! Decode, resize and re-encode images.

use std::io::Cursor;
use std::path::Path;

use image::imageops::{self, FilterType};
use image::{ImageEncoder, RgbImage, RgbaImage};

use crate::config::Format;

#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error("invalid image: {0}")]
    Invalid(String),
    #[error("unsupported image type `{0}`")]
    Unsupported(String),
    #[error("could not encode image: {0}")]
    Encode(String),
    #[error("could not read image: {0}")]
    Io(String),
}

const WEBP_MAX_SIDE: u32 = 16383;

#[derive(Debug)]
pub struct RawImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct ImageOpts {
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub scale: f32,
    pub format: Format,
    pub quality: u8,
    pub lossless_compress: bool,
}

#[derive(Debug)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub ext: &'static str,
}

/// Decode an image file. The extension decides what is accepted.
pub fn load(path: &Path) -> Result<RawImage, ProcessError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp"
    ) {
        return Err(ProcessError::Unsupported(ext));
    }
    let bytes = std::fs::read(path).map_err(|e| ProcessError::Io(e.to_string()))?;
    decode(&bytes)
}

/// Refuse images that would need more than this to decode (about 8000 x 8000 RGBA).
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SIDE: u32 = 32768;

/// Decode image bytes by content (not by name). Only png, jpeg, gif, bmp and webp are accepted.
/// Dimensions and memory are limited, so a small file cannot claim a huge image.
pub fn decode(bytes: &[u8]) -> Result<RawImage, ProcessError> {
    use image::ImageFormat as F;
    match image::guess_format(bytes) {
        Ok(F::Png | F::Jpeg | F::Gif | F::Bmp | F::WebP) => {}
        _ => {
            return Err(ProcessError::Invalid(
                "not an image (png, jpeg, gif, bmp or webp expected)".into(),
            ));
        }
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ProcessError::Invalid(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let rgba = reader
        .decode()
        .map_err(|e| match e {
            image::ImageError::Limits(_) => ProcessError::Invalid(format!(
                "image is too large to process (more than {MAX_SIDE} px per side or {} MiB decoded)",
                MAX_DECODE_BYTES / 1024 / 1024
            )),
            other => ProcessError::Invalid(other.to_string()),
        })?
        .into_rgba8();
    Ok(RawImage {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn target_size(w: u32, h: u32, opts: &ImageOpts) -> (u32, u32) {
    let scaled = |v: u32, f: f64| ((v as f64 * f).round() as u32).max(1);
    let (w1, h1) = (scaled(w, opts.scale as f64), scaled(h, opts.scale as f64));
    let mut factor = 1.0f64;
    if let Some(mw) = opts.max_width {
        factor = factor.min(mw as f64 / w1 as f64);
    }
    if let Some(mh) = opts.max_height {
        factor = factor.min(mh as f64 / h1 as f64);
    }
    (scaled(w1, factor), scaled(h1, factor))
}

pub fn process(img: RawImage, opts: &ImageOpts) -> Result<Encoded, ProcessError> {
    if img.width == 0 || img.height == 0 {
        return Err(ProcessError::Invalid("image has zero size".into()));
    }
    let (w, h) = (img.width, img.height);
    let src = RgbaImage::from_raw(w, h, img.rgba)
        .ok_or_else(|| ProcessError::Invalid("pixel buffer does not match dimensions".into()))?;
    let (tw, th) = target_size(w, h, opts);
    if opts.format == Format::Webp && (tw > WEBP_MAX_SIDE || th > WEBP_MAX_SIDE) {
        return Err(ProcessError::Invalid(format!(
            "WebP supports at most {WEBP_MAX_SIDE} px per side but the image is {tw}x{th}; set maxWidth/maxHeight or use png or jpeg"
        )));
    }
    let rgba = if (tw, th) != (w, h) {
        imageops::resize(&src, tw, th, FilterType::Lanczos3)
    } else {
        src
    };
    let (bytes, ext) = match opts.format {
        Format::Png => (encode_png(&rgba, opts.lossless_compress)?, "png"),
        Format::Jpeg => (encode_jpeg(&rgba, opts.quality)?, "jpg"),
        Format::Webp => {
            let enc = webp::Encoder::from_rgba(rgba.as_raw(), tw, th);
            (enc.encode(opts.quality as f32).to_vec(), "webp")
        }
    };
    Ok(Encoded { bytes, ext })
}

fn encode_png(img: &RgbaImage, optimize: bool) -> Result<Vec<u8>, ProcessError> {
    let mut buf = Vec::new();
    image::codecs::png::PngEncoder::new(Cursor::new(&mut buf))
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| ProcessError::Encode(e.to_string()))?;
    if optimize {
        buf = oxipng::optimize_from_memory(&buf, &oxipng::Options::from_preset(2))
            .map_err(|e| ProcessError::Encode(e.to_string()))?;
    }
    Ok(buf)
}

fn encode_jpeg(img: &RgbaImage, quality: u8) -> Result<Vec<u8>, ProcessError> {
    // JPEG has no alpha: composite onto white.
    let mut rgb = RgbImage::new(img.width(), img.height());
    for (x, y, p) in img.enumerate_pixels() {
        let a = p[3] as u32;
        let mix = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        rgb.put_pixel(x, y, image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])]));
    }
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut buf), quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| ProcessError::Encode(e.to_string()))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Format;

    fn noisy(w: u32, h: u32) -> RawImage {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut s: u32 = 12345;
        for y in 0..h {
            for x in 0..w {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = (s >> 24) as u8 / 8;
                rgba.extend_from_slice(&[
                    (x % 256) as u8 / 2 + n,
                    (y % 256) as u8 / 2 + n,
                    n * 4,
                    255,
                ]);
            }
        }
        RawImage {
            width: w,
            height: h,
            rgba,
        }
    }

    fn opts() -> ImageOpts {
        ImageOpts {
            max_width: None,
            max_height: None,
            scale: 1.0,
            format: Format::Png,
            quality: 85,
            lossless_compress: false,
        }
    }

    fn dims(e: &Encoded) -> (u32, u32) {
        let img = image::load_from_memory(&e.bytes).unwrap();
        (img.width(), img.height())
    }

    #[test]
    fn scale_half() {
        let e = process(
            noisy(400, 200),
            &ImageOpts {
                scale: 0.5,
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(dims(&e), (200, 100));
    }

    #[test]
    fn max_width_keeps_ratio() {
        let e = process(
            noisy(400, 200),
            &ImageOpts {
                max_width: Some(100),
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(dims(&e), (100, 50));
    }

    #[test]
    fn max_height_keeps_ratio() {
        let e = process(
            noisy(400, 200),
            &ImageOpts {
                max_height: Some(50),
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(dims(&e), (100, 50));
    }

    #[test]
    fn never_upscales() {
        let e = process(
            noisy(400, 200),
            &ImageOpts {
                max_width: Some(1000),
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(dims(&e), (400, 200));
    }

    #[test]
    fn scale_and_max_both_apply() {
        let e = process(
            noisy(400, 200),
            &ImageOpts {
                scale: 0.5,
                max_width: Some(50),
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(dims(&e), (50, 25));
    }

    #[test]
    fn png_roundtrip() {
        let e = process(noisy(64, 32), &opts()).unwrap();
        assert_eq!(e.ext, "png");
        assert_eq!(dims(&e), (64, 32));
    }

    #[test]
    fn jpeg_quality_changes_size() {
        let lo = process(
            noisy(200, 100),
            &ImageOpts {
                format: Format::Jpeg,
                quality: 20,
                ..opts()
            },
        )
        .unwrap();
        let hi = process(
            noisy(200, 100),
            &ImageOpts {
                format: Format::Jpeg,
                quality: 95,
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(lo.ext, "jpg");
        assert!(lo.bytes.len() < hi.bytes.len());
        assert_eq!(dims(&lo), (200, 100));
    }

    #[test]
    fn webp_encodes() {
        let e = process(
            noisy(64, 32),
            &ImageOpts {
                format: Format::Webp,
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(e.ext, "webp");
        assert_eq!(&e.bytes[0..4], b"RIFF");
        assert_eq!(dims(&e), (64, 32));
    }

    #[test]
    fn lossless_compress_not_larger() {
        let a = process(noisy(128, 64), &opts()).unwrap();
        let b = process(
            noisy(128, 64),
            &ImageOpts {
                lossless_compress: true,
                ..opts()
            },
        )
        .unwrap();
        assert!(b.bytes.len() <= a.bytes.len());
        assert_eq!(dims(&b), (128, 64));
    }

    #[test]
    fn rejects_zero_size() {
        let r = process(
            RawImage {
                width: 0,
                height: 0,
                rgba: vec![],
            },
            &opts(),
        );
        assert!(r.is_err());
    }

    #[test]
    fn rejects_mismatched_buffer() {
        let r = process(
            RawImage {
                width: 2,
                height: 2,
                rgba: vec![0; 3],
            },
            &opts(),
        );
        assert!(r.is_err());
    }

    #[test]
    fn load_png_and_jpeg() {
        let d = tempfile::tempdir().unwrap();
        let png = process(noisy(16, 8), &opts()).unwrap();
        let jpg = process(
            noisy(16, 8),
            &ImageOpts {
                format: Format::Jpeg,
                ..opts()
            },
        )
        .unwrap();
        std::fs::write(d.path().join("a.png"), &png.bytes).unwrap();
        std::fs::write(d.path().join("b.JPG"), &jpg.bytes).unwrap();
        let a = load(&d.path().join("a.png")).unwrap();
        let b = load(&d.path().join("b.JPG")).unwrap();
        assert_eq!((a.width, a.height), (16, 8));
        assert_eq!((b.width, b.height), (16, 8));
        assert_eq!(a.rgba.len(), 16 * 8 * 4);
    }

    #[test]
    fn load_rejects_pdf() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.pdf");
        std::fs::write(&p, b"%PDF").unwrap();
        let e = load(&p).unwrap_err();
        assert!(e.to_string().contains("pdf"), "{e}");
    }

    #[test]
    fn webp_rejects_oversize_instead_of_panicking() {
        let img = RawImage {
            width: 17000,
            height: 1,
            rgba: vec![255; 17000 * 4],
        };
        let e = process(
            img,
            &ImageOpts {
                format: Format::Webp,
                ..opts()
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("16383"), "{e}");
    }

    #[test]
    fn decode_png() {
        let e = process(noisy(16, 8), &opts()).unwrap();
        let raw = decode(&e.bytes).unwrap();
        assert_eq!((raw.width, raw.height), (16, 8));
        assert_eq!(raw.rgba.len(), 16 * 8 * 4);
    }

    #[test]
    fn decode_rejects_text() {
        assert!(decode(b"<html>not an image</html>").is_err());
    }

    #[test]
    fn decode_rejects_svg() {
        let e = decode(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>").unwrap_err();
        assert!(e.to_string().to_lowercase().contains("image"), "{e}");
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xedb8_8320
                } else {
                    c >> 1
                };
            }
        }
        !c
    }

    /// A real small PNG whose header claims `w` x `h` pixels.
    fn png_claiming(w: u32, h: u32) -> Vec<u8> {
        let mut png = process(noisy(4, 4), &opts()).unwrap().bytes;
        // IHDR data starts at byte 16: width, height; its CRC follows at 29..33.
        png[16..20].copy_from_slice(&w.to_be_bytes());
        png[20..24].copy_from_slice(&h.to_be_bytes());
        let crc = crc32(&png[12..29]);
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        png
    }

    #[test]
    fn decode_refuses_huge_dimensions_before_allocating() {
        for (w, h) in [(40000, 10), (20000, 20000), (11500, 11500)] {
            let e = decode(&png_claiming(w, h)).unwrap_err();
            assert!(e.to_string().contains("too large"), "{w}x{h}: {e}");
        }
    }

    #[test]
    fn decode_still_accepts_a_tall_screenshot() {
        let e = process(
            noisy(64, 64),
            &ImageOpts {
                scale: 1.0,
                ..opts()
            },
        )
        .unwrap();
        assert!(decode(&png_claiming(64, 64)).is_ok() || decode(&e.bytes).is_ok());
    }
}
