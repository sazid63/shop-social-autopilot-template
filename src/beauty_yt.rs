//! Skin Care only. Generic queues and local autopilots cannot upload these Shorts.
use crate::models::{Platform, PublishJob};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

pub fn scoped(shop: &str, platform: &Platform) -> bool {
    shop == "beauty" && *platform == Platform::YouTube
}
pub fn owner() -> bool {
    let github = std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true");
    match std::env::var("REVIEWED_YT_OWNER")
        .unwrap_or_else(|_| "laptop".into())
        .as_str()
    {
        "laptop" => cfg!(windows) && !github,
        "github" => {
            github
                && std::env::var("GITHUB_WORKFLOW").as_deref() == Ok("reviewed-youtube")
                && std::env::var("GITHUB_REF").as_deref() == Ok("refs/heads/master")
        }
        _ => false,
    }
}
pub fn permitted(j: &PublishJob) -> bool {
    !scoped(&j.shop, &j.platform)
        || (owner()
            && j.reviewed_campaign
            && j.video_job_id.starts_with("reviewed-yt-v2-")
            && j.id == format!("{}-youtube", j.video_job_id))
}
pub const FORMATS: [&str; 6] = [
    "texture-test",
    "label-check",
    "side-by-side",
    "routine-order",
    "pack-count",
    "common-mistake",
];
#[derive(Deserialize)]
struct Review {
    format: String,
    hook: String,
    answer: String,
    footage_source: String,
    media_sha256: String,
    reviewer: String,
    rights_cleared: bool,
    real_product_visible: bool,
    proof_in_opening: bool,
    answer_before_cta: bool,
    captions_checked: bool,
    cover_checked: bool,
    no_synthetic_media: bool,
    cover_seconds: f64,
    no_stock_or_reused_clips: bool,
    sources: Vec<SourceClip>,
}

#[derive(Deserialize)]
struct SourceClip {
    asset_id: String,
    filename: String,
    sha256: String,
    kind: String,
    shot: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct FootageClaims {
    pub assets: BTreeSet<String>,
    pub hashes: BTreeSet<String>,
}

pub struct Validated {
    pub video: Vec<u8>,
    pub claims: FootageClaims,
}

impl FootageClaims {
    pub fn conflicts(&self, other: &Self) -> bool {
        !self.assets.is_disjoint(&other.assets) || !self.hashes.is_disjoint(&other.hashes)
    }
}

fn clip_digest(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|_| "Could not open original footage")?;
    if !f
        .metadata()
        .map_err(|_| "Could not inspect original footage")?
        .is_file()
    {
        return Err("Original footage must be a regular file".into());
    }
    let mut h = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    let mut seen = false;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|_| "Could not read original footage")?;
        if n == 0 {
            break;
        }
        seen = true;
        h.update(&buf[..n]);
    }
    if !seen {
        return Err("Empty original footage file".into());
    }
    Ok(hex::encode(h.finalize()))
}

fn footage_claims(folder: &Path, r: &Review) -> Result<FootageClaims, String> {
    if !r.no_stock_or_reused_clips || r.sources.is_empty() || r.sources.len() > 24 {
        return Err("Review every shot: list 1-24 original product clips and confirm no stock or reused footage".into());
    }
    let mut assets = BTreeSet::new();
    let mut hashes = BTreeSet::from([r.media_sha256.clone()]);
    let original_dir = folder.join("originals");
    if std::fs::symlink_metadata(&original_dir)
        .map_err(|_| "Missing originals folder")?
        .file_type()
        .is_symlink()
    {
        return Err("Originals folder must not be a symlink".into());
    }
    let root = original_dir
        .canonicalize()
        .map_err(|_| "Missing originals folder")?;
    if root.parent()
        != Some(
            folder
                .canonicalize()
                .map_err(|_| "Invalid campaign folder")?
                .as_path(),
        )
    {
        return Err("Originals must be stored inside the campaign".into());
    }
    for src in &r.sources {
        let id_ok = (3..=100).contains(&src.asset_id.len())
            && src
                .asset_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let filename_ok = !src.filename.is_empty()
            && src
                .filename
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && [".mp4", ".mov", ".m4v", ".webm"]
                .iter()
                .any(|x| src.filename.to_ascii_lowercase().ends_with(x));
        if !id_ok
            || !filename_ok
            || src.shot.trim().is_empty()
            || !matches!(src.kind.as_str(), "owned-product" | "licensed-product")
            || !assets.insert(src.asset_id.clone())
        {
            return Err("Invalid original clip: require unique stable asset ID, video filename, shot description and approved product source".into());
        }
        let file = root
            .join(&src.filename)
            .canonicalize()
            .map_err(|_| "Original shot file missing")?;
        if file.parent() != Some(root.as_path()) {
            return Err("Original clip must be inside the originals folder".into());
        }
        let digest = clip_digest(&file)?;
        if digest != src.sha256 || !hashes.insert(digest) {
            return Err("Original clip digest mismatch or duplicate original/final footage".into());
        }
    }
    Ok(FootageClaims { assets, hashes })
}

pub fn validate(folder: &Path, title: &str, description: &str) -> Result<Validated, String> {
    let (r, video) = validate_review(folder, title, description)?;
    let result = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(folder.join("video.mp4"))
        .output()
        .map_err(|_| "Install ffprobe to validate reviewed Shorts".to_string())?;
    if !result.status.success() {
        return Err("ffprobe could not read reviewed MP4".into());
    }
    let probe = serde_json::from_slice(&result.stdout).map_err(|e| e.to_string())?;
    validate_probe(&probe, r.cover_seconds)?;
    Ok(Validated {
        video,
        claims: footage_claims(folder, &r)?,
    })
}
pub fn publish_at(
    value: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<chrono::DateTime<chrono::Utc>, String> {
    let Some(value) = value else {
        return Ok(now);
    };
    let when = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|_| "publish_at_utc needs an RFC3339 time with timezone")?
        .with_timezone(&chrono::Utc);
    if when < now || when > now + chrono::Duration::days(21) {
        return Err("publish_at_utc must be within the next 21 days; omit for now".into());
    }
    Ok(when)
}
fn validate_probe(probe: &serde_json::Value, cover: f64) -> Result<(), String> {
    let duration = probe["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let streams = probe["streams"].as_array().ok_or("No media streams")?;
    let portrait = streams.iter().any(|s| {
        let w = s["width"].as_u64().unwrap_or(0);
        let h = s["height"].as_u64().unwrap_or(0);
        s["codec_type"] == "video"
            && w > 0
            && w.checked_mul(16) == h.checked_mul(9)
            && s["sample_aspect_ratio"].as_str().unwrap_or("1:1") == "1:1"
            && !s["side_data_list"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|x| x["rotation"].as_i64().unwrap_or(0).rem_euclid(360) != 0)
            })
    });
    if !probe["format"]["format_name"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .any(|v| v == "mp4")
        || !portrait
        || !streams.iter().any(|s| s["codec_type"] == "audio")
        || !(3.0..=60.0).contains(&duration)
        || !(0.0..=1.0).contains(&cover)
        || cover >= duration
    {
        return Err("Expected a 3–60 second 9:16 MP4 with audio and an approved cover frame in the first second".into());
    }
    Ok(())
}
fn validate_review(
    folder: &Path,
    title: &str,
    description: &str,
) -> Result<(Review, Vec<u8>), String> {
    let r: Review = serde_json::from_slice(
        &std::fs::read(folder.join("youtube-review.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if !FORMATS.contains(&r.format.as_str())
        || [&r.hook, &r.answer, &r.footage_source, &r.reviewer]
            .iter()
            .any(|v| v.trim().is_empty())
        || !(r.rights_cleared
            && r.real_product_visible
            && r.proof_in_opening
            && r.answer_before_cta
            && r.captions_checked
            && r.cover_checked
            && r.no_synthetic_media)
        || title.trim().is_empty()
        || title.chars().count() > 90
        || !description.to_lowercase().contains("affiliate")
    {
        return Err("YouTube review incomplete: check format, opening proof, answer, rights, captions, title and affiliate disclosure".into());
    }
    let video = std::fs::read(folder.join("video.mp4")).map_err(|e| e.to_string())?;
    if video.is_empty() || hex::encode(Sha256::digest(&video)) != r.media_sha256 {
        return Err("Reviewed media digest does not match video.mp4".into());
    }
    Ok((r, video))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_beauty_youtube() {
        assert!(scoped("beauty", &Platform::YouTube));
        assert!(!scoped("parent", &Platform::YouTube));
        assert!(!scoped("beauty", &Platform::Instagram));
    }
    #[test]
    fn approved_file_is_hash_bound() {
        let path = std::env::temp_dir().join(format!("reviewed-yt-review-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let video = b"test-fixture-not-production";
        std::fs::write(path.join("video.mp4"), video).unwrap();
        let r = serde_json::json!({"format":"label-check","hook":"Which label?","answer":"Shown on box","footage_source":"fixture","reviewer":"fixture","media_sha256":hex::encode(Sha256::digest(video)),"rights_cleared":true,"real_product_visible":true,"proof_in_opening":true,"answer_before_cta":true,"captions_checked":true,"cover_checked":true,"no_synthetic_media":true,"cover_seconds":0.5,"no_stock_or_reused_clips":true,"sources":[]});
        std::fs::write(path.join("youtube-review.json"), r.to_string()).unwrap();
        assert!(validate_review(&path, "Which label?", "Affiliate disclosure").is_ok());
        assert!(validate_review(&path, "Which label?", "No disclosure").is_err());
        std::fs::write(path.join("video.mp4"), b"changed").unwrap();
        assert!(validate_review(&path, "Which label?", "Affiliate disclosure").is_err());
        std::fs::remove_file(path.join("video.mp4")).unwrap();
        std::fs::remove_file(path.join("youtube-review.json")).unwrap();
        std::fs::remove_dir(path).unwrap();
    }
    #[test]
    fn footage_review_rejects_stock_missing_and_duplicate_originals() {
        let path = std::env::temp_dir().join(format!("reviewed-yt-claims-{}", uuid::Uuid::new_v4()));
        let originals = path.join("originals");
        std::fs::create_dir_all(&originals).unwrap();
        std::fs::write(originals.join("shot.mp4"), b"source fixture").unwrap();
        let digest = clip_digest(&originals.join("shot.mp4")).unwrap();
        let mut j = serde_json::json!({"format":"label-check","hook":"Which label?","answer":"Shown on box","footage_source":"fixture","reviewer":"fixture","media_sha256":hex::encode(Sha256::digest(b"final fixture")),"rights_cleared":true,"real_product_visible":true,"proof_in_opening":true,"answer_before_cta":true,"captions_checked":true,"cover_checked":true,"no_synthetic_media":true,"cover_seconds":0.5,"no_stock_or_reused_clips":true,
            "sources":[{"asset_id":"batch-a-label","filename":"shot.mp4","sha256":digest,"kind":"owned-product","shot":"shows the actual label"}]});
        let parse = |j: &serde_json::Value| serde_json::from_value::<Review>(j.clone()).unwrap();
        let first = footage_claims(&path, &parse(&j)).unwrap();
        j["media_sha256"] = hex::encode(Sha256::digest(b"re-encoded fixture")).into();
        j["sources"][0]["asset_id"] = "new-asset-id".into();
        let recut = footage_claims(&path, &parse(&j)).unwrap();
        assert!(first.conflicts(&recut));
        j["sources"][0]["kind"] = "stock".into();
        assert!(footage_claims(&path, &parse(&j)).is_err());
        j["sources"][0]["kind"] = "licensed-product".into();
        j["no_stock_or_reused_clips"] = false.into();
        assert!(footage_claims(&path, &parse(&j)).is_err());
        j["no_stock_or_reused_clips"] = true.into();
        j["sources"][0]["filename"] = "../shot.mp4".into();
        assert!(footage_claims(&path, &parse(&j)).is_err());
        j["sources"] = serde_json::json!([]);
        assert!(footage_claims(&path, &parse(&j)).is_err());
        std::fs::remove_file(originals.join("shot.mp4")).unwrap();
        std::fs::remove_dir(originals).unwrap();
        std::fs::remove_dir(path).unwrap();
    }
    #[test]
    fn probe_rejects_bad_media() {
        let mut v = serde_json::json!({"format":{"duration":"12","format_name":"mov,mp4,m4a"},"streams":[{"codec_type":"video","width":1080,"height":1920},{"codec_type":"audio"}]});
        assert!(validate_probe(&v, 0.5).is_ok());
        assert!(validate_probe(&v, 1.5).is_err());
        v["streams"][0]["width"] = 1920.into();
        assert!(validate_probe(&v, 0.5).is_err());
    }
    #[test]
    fn future_schedule_is_bounded_and_normalized() {
        let now = "2026-12-20T10:00:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap();
        assert_eq!(publish_at(None, now).unwrap(), now);
        let target = publish_at(Some("2026-12-20T20:30:00+02:00"), now).unwrap();
        assert_eq!(target.to_rfc3339(), "2026-12-20T18:30:00+00:00");
        for bad in [
            "2026-12-21T00:30:00",
            "2026-12-19T00:00:00Z",
            "2027-01-11T10:00:00Z",
        ] {
            assert!(publish_at(Some(bad), now).is_err());
        }
    }
    #[test]
    fn rejects_unreviewed_assets() {
        assert!(
            validate(
                Path::new("campaigns/unreviewed-example"),
                "Test",
                "Affiliate"
            )
            .is_err()
        );
    }
}

pub struct FootageLock(std::path::PathBuf);
impl FootageLock {
    pub fn acquire() -> Result<Self, String> {
        let root = std::env::var_os("SMA_PROJECT_ROOT")
            .map(std::path::PathBuf::from)
            .map(Ok)
            .unwrap_or_else(std::env::current_dir)
            .map_err(|_| "No project directory for Beauty YouTube lock")?;
        let lock = root
            .join(".git")
            .canonicalize()
            .ok()
            .filter(|p| p.is_dir())
            .unwrap_or(root)
            .join(".reviewed-yt-footage-enqueue.lock");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .map_err(|_| "Beauty YouTube queue is locked or the lock cannot be created")?;
        Ok(Self(lock))
    }
}
impl Drop for FootageLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
