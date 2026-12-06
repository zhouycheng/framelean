use super::libav::{self, Result};
use crate::Operation;
use fll_contracts::{ExecutionPlan, ImageFacts, MediaFacts, ProcessingParameters, ResourceGrant};
use img_parts::{DynImage, ImageEXIF, ImageICC};
use sha2::{Digest, Sha256};
use std::{fs, io::Read};
fn parts(path: &str) -> Result<DynImage> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > 64 * 1024 * 1024 {
        return Err("图片文件超过 64 MiB 上限".into());
    }
    let mut bytes = vec![];
    file.take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("图片读取期间超过大小上限".into());
    }
    let image = DynImage::from_bytes(bytes.into())
        .map_err(|e| e.to_string())?
        .ok_or("需要 JPEG/PNG/WebP 图片")?;
    let (w, h) = image.dimensions().ok_or("图片尺寸缺失")?;
    if w == 0 || h == 0 || w > 32768 || h > 32768 || w as u64 * h as u64 > 64_000_000 {
        return Err("图片尺寸超过 6400 万像素或单边 32768 上限".into());
    }
    Ok(image)
}
pub(crate) fn preflight(path: &str) -> Result<()> {
    let mut f = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut b = [0; 12];
    let n = f.read(&mut b).map_err(|e| e.to_string())?;
    if b[..n].starts_with(b"\xff\xd8")
        || b[..n].starts_with(b"\x89PNG")
        || (n == 12 && &b[..4] == b"RIFF" && &b[8..] == b"WEBP")
    {
        parts(path)?;
    }
    Ok(())
}
pub(crate) fn inspect(path: &str, media: &MediaFacts, op: &Operation) -> Result<ImageFacts> {
    let image = parts(path)?;
    let mut unsupported = vec![];
    let mut animated = false;
    match &image {
        DynImage::Jpeg(j) => {
            for s in j.segments() {
                let m = s.marker();
                let data = s.contents();
                if m == 0xe0
                    && data.starts_with(b"JFIF\0")
                    && data.len() >= 12
                    && (data[7] != 0 || data[8..12] != [0, 1, 0, 1])
                {
                    unsupported.push("jpeg_density".into());
                }

                if m == 0xfe
                    || (0xe1..=0xef).contains(&m)
                        && !(m == 0xe1 && data.starts_with(b"Exif\0\0"))
                        && !(m == 0xe2 && data.starts_with(b"ICC_PROFILE\0"))
                {
                    unsupported.push(format!("jpeg_marker_{m:02x}"));
                }
            }
        }
        DynImage::Png(p) => {
            for c in p.chunks() {
                let k = c.kind();
                if k == *b"acTL" {
                    animated = true;
                }
                if ![
                    *b"IHDR", *b"IDAT", *b"IEND", *b"PLTE", *b"tRNS", *b"iCCP", *b"eXIf", *b"sRGB",
                    *b"acTL", *b"fcTL", *b"fdAT",
                ]
                .contains(&k)
                {
                    unsupported.push(String::from_utf8_lossy(&k).into_owned());
                }
            }
        }
        DynImage::WebP(w) => {
            for c in w.chunks() {
                let k = c.id();
                if k == *b"ANIM" || k == *b"ANMF" {
                    animated = true;
                }
                if ![
                    *b"VP8 ", *b"VP8L", *b"VP8X", *b"ALPH", *b"ICCP", *b"EXIF", *b"ANIM", *b"ANMF",
                ]
                .contains(&k)
                {
                    unsupported.push(String::from_utf8_lossy(&k).into_owned());
                }
            }
        }
    }
    let has_icc = match &image {
        DynImage::Png(p) => p.chunks().iter().any(|c| c.kind() == *b"iCCP"),
        DynImage::Jpeg(j) => j
            .segments()
            .iter()
            .any(|s| s.marker() == 0xe2 && s.contents().starts_with(b"ICC_PROFILE\0")),
        DynImage::WebP(w) => w.has_chunk(*b"ICCP"),
    };
    if has_icc && image.icc_profile().is_none() {
        unsupported.push("invalid_icc_profile".into());
    }
    if image
        .icc_profile()
        .is_some_and(|p| p.len() < 20 || &p[16..20] != b"RGB ")
    {
        unsupported.push("non_rgb_icc_profile".into());
    }
    let alpha = if !animated
        && media
            .tracks
            .first()
            .and_then(|t| t.video.as_ref())
            .is_some_and(|v| v.bit_depth.get() == Some(&8))
    {
        libav::image_pixels(path, op)?
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] != 255)
    } else {
        false
    };
    Ok(ImageFacts {
        alpha,
        animated,
        exif_sha256: image.exif().map(|b| {
            Sha256::digest(b)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        }),
        icc_sha256: image.icc_profile().map(|b| {
            Sha256::digest(b)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        }),
        unsupported_metadata: unsupported,
    })
}
pub(crate) fn encode(
    input: &libav::Input,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    path: &str,
    source: &str,
    op: &Operation,
) -> Result<serde_json::Value> {
    let raw = parts(source)?;
    libav::encode_image(input, media, plan, grant, path, op)?;
    op.check().map_err(|e| e.message)?;
    let mut output = parts(path)?;
    match &mut output {
        DynImage::Png(p) => p
            .chunks_mut()
            .retain(|c| [*b"IHDR", *b"IDAT", *b"IEND", *b"PLTE", *b"tRNS"].contains(&c.kind())),
        DynImage::Jpeg(j) => j
            .segments_mut()
            .retain(|s| s.marker() != 0xfe && !(0xe1..=0xef).contains(&s.marker())),
        DynImage::WebP(_) => {}
    }
    output.set_icc_profile(raw.icc_profile());
    output.set_exif(raw.exif());
    output
        .encoder()
        .write_to(fs::File::create(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let lossless = matches!(
        &plan.parameters,
        ProcessingParameters::Image { lossless: true, .. }
    );
    if lossless || media.image.as_ref().is_some_and(|i| i.alpha) {
        let a = libav::image_pixels(source, op)?;
        let b = libav::image_pixels(path, op)?;
        if (lossless && a != b)
            || a.len() != b.len()
            || a.as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0.iter())
                .any(|(a, b)| a[3] != b[3])
        {
            return Err("图片的无损像素或透明通道不一致".into());
        }
    }
    Ok(serde_json::json!({"mode":"image_encode","metadata":"preserved"}))
}
