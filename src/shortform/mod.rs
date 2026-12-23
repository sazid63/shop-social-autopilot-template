//! Instagram Reels and TikTok short-form versions.
//!
//! Every Skin Care concept still makes ONE shared video for YouTube, Facebook, Pinterest
//! and the rest (unchanged). On top of that, this module writes an Instagram Reel and a
//! TikTok version with their own hook, format, length and caption, following the study
//! rules in `rules`. They are rendered by `video::make_short_video` and uploaded as
//! `videos/<id>-<platform>.mp4`. If anything fails, that platform falls back to the
//! shared video, so posting never stops.
//!
//! - `rules`: formats, hook patterns, lengths and word lists (the study, as data)
//! - `prompt`: the LLM prompt for one version and parsing its JSON reply
//! - `check`: honesty, length and pre-post checks (rejects a bad script)
//! - `pick`: which format + hook pattern next (rotation, monthly limits, series part)
//! - `run`: writes the versions for one concept (pick -> prompt -> LLM -> check)

pub mod check;
pub mod pick;
pub mod prompt;
pub mod rules;
pub mod run;

/// The platforms that get their own short-form version.
pub const SHORT_PLATFORMS: [&str; 2] = ["instagram", "tiktok"];

/// Turn off with SHORTFORM=0 (then Instagram/TikTok use the shared video again).
pub fn enabled(shop: &str) -> bool {
    shop == "beauty" && std::env::var("SHORTFORM").map(|v| v.trim() != "0").unwrap_or(true)
}
