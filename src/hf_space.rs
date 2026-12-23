// Free cloud picture fallback (added 3 Dec 2026): the public Hugging Face Space
// "Tongyi-MAI/Z-Image-Turbo" (Apache 2.0, the same Z-Image model the laptop and Kaggle run).
// Used only when a video has no pictures yet (Kaggle late, laptop off), before stock clips.
// Free account: about 5 min of ZeroGPU a day per HF account (resets 24 h after first use);
// one 720x1280 picture takes ~10 s wall time, a few seconds of GPU. Any failure (quota,
// queue, Space asleep) returns an error and the caller falls back to stock clips.
// Off switch: HF_SPACE_PICTURES=0. Token: HF_SPACE_TOKEN, else HF_STORE_TOKEN, else HF_TOKEN.

use reqwest::Client;
use std::path::Path;
use std::time::Duration;

const SPACE: &str = "https://tongyi-mai-z-image-turbo.hf.space/gradio_api";
const RESOLUTION: &str = "720x1280 ( 9:16 )";

fn token() -> Option<String> {
    ["HF_SPACE_TOKEN", "HF_STORE_TOKEN", "HF_TOKEN"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|v| v.trim().to_string())
        .find(|v| !v.is_empty())
}

pub fn enabled() -> bool {
    std::env::var("HF_SPACE_PICTURES").map(|v| v != "0").unwrap_or(true) && token().is_some()
}

/// Find the picture URL in the Gradio event stream ("event: complete" then "data: [...]").
fn url_from_stream(body: &str) -> Result<String, String> {
    let mut event = "";
    for line in body.lines() {
        if let Some(e) = line.strip_prefix("event:") {
            event = e.trim();
        } else if let Some(d) = line.strip_prefix("data:") {
            match event {
                "complete" => {
                    let v: serde_json::Value = serde_json::from_str(d.trim()).map_err(|e| format!("bad reply: {}", e))?;
                    return v.get(0)
                        .and_then(|g| g.get(0))
                        .and_then(|i| i.get("image"))
                        .and_then(|i| i.get("url"))
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string())
                        .ok_or_else(|| "reply has no picture".to_string());
                }
                "error" => return Err(format!("Space error: {}", d.trim().chars().take(200).collect::<String>())),
                _ => {}
            }
        }
    }
    Err("Space stream ended without a picture".into())
}

/// Draw one picture and save it to `out`.
pub async fn draw(client: &Client, prompt: &str, seed: u64, out: &Path) -> Result<(), String> {
    let tok = token().ok_or("no Hugging Face token")?;
    let body = serde_json::json!({ "data": [prompt, RESOLUTION, seed % 2_147_483_647, 9, 3.0, false, null, false] });
    let start: serde_json::Value = client
        .post(format!("{}/call/generate", SPACE))
        .bearer_auth(&tok)
        .json(&body)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let id = start.get("event_id").and_then(|v| v.as_str()).ok_or("Space gave no event id")?;
    let stream = client
        .get(format!("{}/call/generate/{}", SPACE, id))
        .bearer_auth(&tok)
        .timeout(Duration::from_secs(180))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    let url = url_from_stream(&stream)?;
    let bytes = client
        .get(&url)
        .bearer_auth(&tok)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    if bytes.len() < 10_000 {
        return Err("picture too small".into());
    }
    std::fs::write(out, &bytes).map_err(|e| e.to_string())
}

/// Draw every picture job into `dir`. All or nothing: the first failure stops it.
pub async fn draw_all(client: &Client, jobs: &[crate::video::PictureJob], dir: &Path) -> Result<(), String> {
    for (n, j) in jobs.iter().enumerate() {
        draw(client, &j.prompt, j.seed, &dir.join(&j.name))
            .await
            .map_err(|e| format!("HF Space picture {}/{}: {}", n + 1, jobs.len(), e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_picture_url_and_errors_from_the_stream() {
        let ok = "event: generating\ndata: null\n\nevent: complete\ndata: [[{\"image\": {\"path\": \"/tmp/x.png\", \"url\": \"https://s/file=/tmp/x.png\"}, \"caption\": null}], \"1\", 1]\n";
        assert_eq!(url_from_stream(ok).unwrap(), "https://s/file=/tmp/x.png");
        assert!(url_from_stream("event: error\ndata: \"quota\"\n").unwrap_err().contains("quota"));
        assert!(url_from_stream("event: heartbeat\ndata: null\n").is_err());
    }
}
