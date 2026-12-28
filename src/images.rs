//! Images: checking attached images (vision input) and generating images
//! through an OpenAI-compatible Images API (`/images/generations`).
//! Generated images are saved in ~/.noesys/webui/images.

use crate::config::{self, ProviderKind};
use crate::providers::openai;
use crate::router::Router;
use crate::types::Image;
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

/// Image types every vision-capable provider accepts.
pub const MEDIA_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
/// Largest attached image, decoded (Anthropic's per-image API limit is 5 MB).
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Check an attached image: known type, valid base64, size limit.
pub fn check_image(media_type: &str, data: &str) -> Result<()> {
    if !MEDIA_TYPES.contains(&media_type) {
        bail!("unsupported image type {media_type} (use PNG, JPEG, GIF or WebP)");
    }
    let bytes = B64.decode(data.as_bytes()).context("image data is not valid base64")?;
    if bytes.len() > MAX_IMAGE_BYTES {
        bail!("image is {:.1} MB; the limit is 5 MB", bytes.len() as f64 / 1_048_576.0);
    }
    if sniff(&bytes).is_none() {
        bail!("the data is not a PNG, JPEG, GIF or WebP image");
    }
    Ok(())
}

/// Longest side a provider accepts (Anthropic's limit).
const MAX_SIDE: u32 = 8000;
/// Images shown from one tool result.
pub const MAX_PER_RESULT: usize = 8;

/// An image for the model, from a file or a tool, and a line that describes it.
/// Checked here: a provider would refuse every later request of the chat too.
pub fn for_model(bytes: &[u8]) -> Result<(Image, String)> {
    let media_type = sniff(bytes).ok_or_else(|| anyhow!("not a PNG, JPEG, GIF or WebP image"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        bail!("the image is {:.1} MB; the limit is 5 MB", bytes.len() as f64 / 1_048_576.0);
    }
    let (w, h) = dimensions(bytes).filter(|(w, h)| *w > 0 && *h > 0).ok_or_else(|| anyhow!("the image is damaged"))?;
    if w.max(h) > MAX_SIDE {
        bail!("the image is {w}x{h} pixels; the limit is {MAX_SIDE} on each side");
    }
    let about = format!("{media_type}, {w}x{h}, {} KB", bytes.len().div_ceil(1024));
    Ok((Image { media_type: media_type.into(), data: B64.encode(bytes) }, about))
}

/// Width and height, from the header.
fn dimensions(b: &[u8]) -> Option<(u32, u32)> {
    let be16 = |i: usize| Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32);
    let le16 = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32);
    let be32 = |i: usize| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
    match sniff(b)? {
        "image/png" => Some((be32(16)?, be32(20)?)),
        "image/gif" => Some((le16(6)?, le16(8)?)),
        "image/webp" => match b.get(12..16)? {
            b"VP8 " => Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff)),
            b"VP8L" => {
                let bits = le16(21)? | le16(23)? << 16;
                Some(((bits & 0x3fff) + 1, (bits >> 14 & 0x3fff) + 1))
            }
            b"VP8X" => {
                let side = |i: usize| Some((le16(i)? | (*b.get(i + 2)? as u32) << 16) + 1);
                Some((side(24)?, side(27)?))
            }
            _ => None,
        },
        _ => {
            // JPEG: walk the segments up to the one that starts the frame.
            let mut i = 2;
            loop {
                if *b.get(i)? != 0xFF {
                    return None;
                }
                match *b.get(i + 1)? {
                    0xFF => i += 1, // padding
                    0x01 | 0xD0..=0xD8 => i += 2,
                    0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return Some((be16(i + 7)?, be16(i + 5)?)),
                    0xD9 | 0xDA => return None,
                    _ => i += 2 + be16(i + 2)? as usize,
                }
            }
        }
    }
}

/// Split `data:image/png;base64,....` into (media_type, data), if valid.
pub fn parse_data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta.strip_suffix(";base64")?.to_ascii_lowercase();
    let media_type = if media_type == "image/jpg" { "image/jpeg".to_string() } else { media_type };
    check_image(&media_type, data).ok()?;
    Some((media_type, data.to_string()))
}

/// Media type from the file's magic bytes.
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// Image generation settings (Settings → Images in the web UI).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct GenSettings {
    pub enabled: bool,
    /// Name of an OpenAI-compatible connection.
    pub connection: String,
    pub model: String,
    /// e.g. "1024x1024"; empty or "auto" lets the server choose.
    pub size: String,
    /// e.g. "low" | "medium" | "high" (gpt-image) or "standard" | "hd" (dall-e-3).
    pub quality: String,
}

impl GenSettings {
    pub fn load() -> GenSettings {
        serde_json::from_value(config::read_ui_settings()["images"].clone()).unwrap_or_default()
    }

    /// Enabled and pointing at something; otherwise the reason why not.
    pub fn ready(&self) -> Result<()> {
        if !self.enabled {
            bail!("image generation is off (Settings → Images)");
        }
        if self.connection.is_empty() || self.model.is_empty() {
            bail!("choose a connection and an image model in Settings → Images");
        }
        Ok(())
    }
}

pub struct Generated {
    pub bytes: Vec<u8>,
    pub media_type: &'static str,
    /// Some servers rewrite the prompt (dall-e-3) and report what they used.
    pub revised_prompt: Option<String>,
}

/// Generate one image. `size` overrides the configured size when given.
pub async fn generate(router: &Router, s: &GenSettings, prompt: &str, size: Option<&str>) -> Result<Generated> {
    s.ready()?;
    let p = router
        .providers
        .get(&s.connection)
        .ok_or_else(|| anyhow!("image connection `{}` does not exist", s.connection))?;
    if !p.cfg.enabled {
        bail!("connection `{}` is turned off", s.connection);
    }
    if p.cfg.kind != ProviderKind::Openai {
        bail!("image generation needs an OpenAI-compatible connection; `{}` is Anthropic", s.connection);
    }
    let prompt = prompt.trim();
    if prompt.is_empty() {
        bail!("empty image prompt");
    }
    let mut body = json!({"model": s.model, "prompt": prompt, "n": 1});
    let size = size.map(str::trim).filter(|x| !x.is_empty()).unwrap_or(s.size.trim());
    if !size.is_empty() && size != "auto" {
        body["size"] = json!(size);
    }
    if !s.quality.trim().is_empty() && s.quality != "auto" {
        body["quality"] = json!(s.quality.trim());
    }
    // gpt-image models always return base64 and reject response_format;
    // DALL·E and most compatible servers return a URL unless asked.
    if !s.model.starts_with("gpt-image") {
        body["response_format"] = json!("b64_json");
    }
    let v = openai::generate_image(p, &body).await.map_err(|e| anyhow!("image generation failed: {}", readable(&e.to_string())))?;
    let item = v["data"].get(0).ok_or_else(|| anyhow!("the server returned no image"))?;
    let bytes = if let Some(b64) = item["b64_json"].as_str() {
        B64.decode(b64.as_bytes()).context("bad base64 in image response")?
    } else if let Some(url) = item["url"].as_str() {
        download(&p.http, url).await?
    } else {
        bail!("the server returned neither b64_json nor url");
    };
    let media_type = sniff(&bytes).ok_or_else(|| anyhow!("the server did not return a PNG, JPEG, GIF or WebP image"))?;
    Ok(Generated { bytes, media_type, revised_prompt: item["revised_prompt"].as_str().map(String::from) })
}

/// "HTTP 400: {"error":{"message":"..."}}" → "HTTP 400: ..." when the body is the usual error JSON.
fn readable(err: &str) -> String {
    if let Some(i) = err.find('{') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&err[i..]) {
            if let Some(m) = v["error"]["message"].as_str().or_else(|| v["message"].as_str()) {
                return format!("{}{m}", &err[..i]);
            }
        }
    }
    err.to_string()
}

async fn download(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    const MAX: usize = 50 * 1024 * 1024;
    // Not parse_data_url: its limit is for images sent to a model.
    if let Some((_, data)) = url.strip_prefix("data:").and_then(|u| u.split_once(";base64,")) {
        if data.len() / 4 * 3 > MAX {
            bail!("image is too large");
        }
        return Ok(B64.decode(data.trim().as_bytes())?);
    }
    if !url.starts_with("https://") && !url.starts_with("http://") {
        bail!("unexpected image URL");
    }
    let mut resp = http.get(url).send().await?.error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(part) = resp.chunk().await? {
        bytes.extend_from_slice(&part);
        if bytes.len() > MAX {
            bail!("image is too large");
        }
    }
    Ok(bytes)
}

// ---------------------------------------------------------------- storage for generated images

pub fn images_dir() -> PathBuf {
    config::home_dir().join("webui").join("images")
}

/// File names are `img_<id>.<ext>`; anything else is rejected (no path tricks).
pub fn valid_file_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    stem.starts_with("img_")
        && stem.len() <= 64
        && stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && ["png", "jpg", "gif", "webp"].contains(&ext)
}

/// Save a generated image; returns its file name.
pub fn save(g: &Generated) -> Result<String> {
    let dir = images_dir();
    std::fs::create_dir_all(&dir)?;
    let name = format!("{}.{}", crate::providers::new_id("img"), extension(g.media_type));
    std::fs::write(dir.join(&name), &g.bytes)?;
    Ok(name)
}

/// File names of saved images referenced as /api/images/<name> in `text`.
pub fn referenced(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("/api/images/") {
        rest = &rest[i + "/api/images/".len()..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')).unwrap_or(rest.len());
        let name = rest[..end].trim_end_matches('.');
        if valid_file_name(name) {
            out.push(name.to_string());
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The start of a PNG file: enough for everything that is checked here.
    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b
    }

    #[test]
    fn images_for_the_model_are_checked() {
        let (image, about) = for_model(&png(800, 600)).unwrap();
        assert_eq!((image.media_type.as_str(), about.as_str()), ("image/png", "image/png, 800x600, 1 KB"));
        assert_eq!(B64.decode(image.data).unwrap(), png(800, 600));
        let why = |b: &[u8]| for_model(b).unwrap_err().to_string();
        assert!(why(&png(8001, 5)).contains("8001x5"));
        assert!(why(&png(5, 5)[..18]).contains("damaged"));
        assert!(why(b"<svg/>").contains("not a PNG"));
        let mut big = png(5, 5);
        big.resize(MAX_IMAGE_BYTES + 1, 0);
        assert!(why(&big).contains("limit is 5 MB"));
    }

    #[test]
    fn sizes_of_every_type() {
        assert_eq!(dimensions(b"GIF89a\x20\x03\x58\x02"), Some((800, 600)));
        let jpeg = b"\xff\xd8\xff\xe0\0\x04ab\xff\xff\xc2\0\x0b\x08\x02\x58\x03\x20";
        assert_eq!(dimensions(jpeg), Some((800, 600)));
        assert_eq!(dimensions(&jpeg[..12]), None);
        let webp = |kind: &[u8], rest: &[u8]| dimensions(&[b"RIFF\0\0\0\0WEBP", kind, b"\0\0\0\0", rest].concat());
        assert_eq!(webp(b"VP8 ", b"\0\0\0\x9d\x01\x2a\x20\x03\x58\x02"), Some((800, 600)));
        assert_eq!(webp(b"VP8L", b"\x2f\x1f\xc3\x95\0"), Some((800, 600)));
        assert_eq!(webp(b"VP8X", b"\0\0\0\0\x1f\x03\0\x57\x02\0"), Some((800, 600)));
    }

    #[test]
    fn data_urls_and_names() {
        let png = B64.encode(b"\x89PNG\r\n\x1a\n0000");
        assert_eq!(parse_data_url(&format!("data:image/png;base64,{png}")).map(|x| x.0), Some("image/png".into()));
        assert!(parse_data_url(&format!("data:image/svg+xml;base64,{png}")).is_none());
        assert!(parse_data_url("data:image/png;base64,!!!").is_none());
        assert!(valid_file_name("img_18ef_3.png"));
        assert!(!valid_file_name("../x.png"));
        assert!(!valid_file_name("img_a.exe"));
        assert_eq!(readable(r#"HTTP 400: {"error":{"message":"bad prompt"}}"#), "HTTP 400: bad prompt");
        assert_eq!(referenced("![cat](/api/images/img_1a_2.png) and /api/images/../etc"), vec!["img_1a_2.png".to_string()]);
    }
}
