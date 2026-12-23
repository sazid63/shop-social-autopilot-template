// comfy.rs - realistic pictures made on this PC with ComfyUI + Z-Image Turbo (Apache 2.0).
//
// The app starts its OWN ComfyUI (tools/comfyui, port 8189) only while it makes videos,
// so it never clashes with a local ComfyUI desktop. A picture is made by sending a small
// workflow to POST /prompt, waiting on GET /history/{id}, then fetching GET /view.

use reqwest::Client;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const PORT: u16 = 8189;
static CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);

pub fn base_url() -> String {
    format!("http://127.0.0.1:{}", PORT)
}

/// tools/comfyui/ComfyUI_windows_portable
pub fn comfy_root() -> PathBuf {
    crate::models::project_root()
        .unwrap_or_default()
        .join("tools")
        .join("comfyui")
        .join("ComfyUI_windows_portable")
}

fn model_names() -> (String, String, String) {
    let e = |k: &str, d: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| d.to_string());
    (
        e("ZIMAGE_UNET", "z-image-turbo-Q3_K_M.gguf"), // fits a 6 GB card fully: ~70 s a picture (Q5 was 275-400 s)
        e("ZIMAGE_CLIP", "Qwen3-4B-Q5_K_M.gguf"),
        e("ZIMAGE_VAE", "ae.safetensors"),
    )
}

/// Everything needed is on disk (ComfyUI, the GGUF node and the three model files).
pub fn installed() -> bool {
    let r = comfy_root();
    let m = r.join("ComfyUI").join("models");
    let (unet, clip, vae) = model_names();
    r.join("python_embeded").join("python.exe").exists()
        && r.join("ComfyUI").join("custom_nodes").join("ComfyUI-GGUF").exists()
        && m.join("unet").join(unet).exists()
        && m.join("text_encoders").join(clip).exists()
        && m.join("vae").join(vae).exists()
}

/// Pictures are wanted unless VIDEO_AI_IMAGES=0, and only if everything is installed.
pub fn enabled() -> bool {
    std::env::var("VIDEO_AI_IMAGES").map(|v| v != "0").unwrap_or(true) && installed()
}

async fn alive(client: &Client) -> bool {
    client
        .get(format!("{}/system_stats", base_url()))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// Start our ComfyUI if it is not running yet, and wait until it answers (max 3 min).
pub async fn ensure_running(client: &Client) -> Result<(), String> {
    if alive(client).await {
        return Ok(());
    }
    if !installed() {
        return Err("ComfyUI / Z-Image is not installed in tools/comfyui".into());
    }
    let root = comfy_root();
    let log = std::fs::File::create(root.join("sma-comfy.log")).map_err(|e| e.to_string())?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(root.join("python_embeded").join("python.exe"));
    cmd.args(["-s", "ComfyUI/main.py", "--listen", "127.0.0.1", "--port", &PORT.to_string(), "--disable-auto-launch"])
        .args(launch_flags())
        .current_dir(&root)
        .stdout(log)
        .stderr(log2);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }
    let child = cmd.spawn().map_err(|e| format!("could not start ComfyUI: {}", e))?;
    *CHILD.lock().unwrap() = Some(child);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(180) {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if alive(client).await {
            crate::logger::info(&format!("comfy: started in {} s", start.elapsed().as_secs()));
            return Ok(());
        }
        if let Some(c) = CHILD.lock().unwrap().as_mut() {
            if let Ok(Some(status)) = c.try_wait() {
                return Err(format!("ComfyUI stopped at start ({}); see tools/comfyui/ComfyUI_windows_portable/sma-comfy.log", status));
            }
        }
    }
    stop();
    Err("ComfyUI did not answer within 3 minutes".into())
}

/// Extra ComfyUI start options. 6 GB cards crashed when swapping models between pictures,
/// so the default keeps memory use low. Override with COMFY_FLAGS.
pub fn launch_flags() -> Vec<String> {
    std::env::var("COMFY_FLAGS")
        .unwrap_or_else(|_| "--lowvram".to_string())
        .split_whitespace()
        .map(|s| s.to_string())
        .collect()
}

/// Stop the ComfyUI we started (frees the GPU and memory). Safe to call any time.
pub fn stop() {
    if let Some(mut c) = CHILD.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// The Z-Image Turbo workflow in ComfyUI's API format (values from the official template:
/// 8 steps, cfg 1, res_multistep / simple, AuraFlow shift 3).
pub fn workflow(prompt: &str, seed: u64, width: u32, height: u32) -> serde_json::Value {
    let (unet, clip, vae) = model_names();
    serde_json::json!({
        "1": { "class_type": "UnetLoaderGGUF", "inputs": { "unet_name": unet } },
        "2": { "class_type": "CLIPLoaderGGUF", "inputs": { "clip_name": clip, "type": "lumina2" } },
        "3": { "class_type": "VAELoader", "inputs": { "vae_name": vae } },
        "4": { "class_type": "ModelSamplingAuraFlow", "inputs": { "model": ["1", 0], "shift": 3.0 } },
        "5": { "class_type": "CLIPTextEncode", "inputs": { "clip": ["2", 0], "text": prompt } },
        "6": { "class_type": "ConditioningZeroOut", "inputs": { "conditioning": ["5", 0] } },
        "7": { "class_type": "EmptySD3LatentImage", "inputs": { "width": width, "height": height, "batch_size": 1 } },
        "8": { "class_type": "KSampler", "inputs": {
            "model": ["4", 0], "positive": ["5", 0], "negative": ["6", 0], "latent_image": ["7", 0],
            "seed": seed, "steps": 8, "cfg": 1.0, "sampler_name": "res_multistep", "scheduler": "simple", "denoise": 1.0
        } },
        "9": { "class_type": "VAEDecode", "inputs": { "samples": ["8", 0], "vae": ["3", 0] } },
        "10": { "class_type": "SaveImage", "inputs": { "images": ["9", 0], "filename_prefix": "sma" } }
    })
}

/// A realistic-photo prompt for one shot.
pub fn photo_prompt(subject: &str, shop: &str) -> String {
    let setting = if shop == "parent" {
        "bright cozy family home, warm natural daylight, everyday parenting moment"
    } else {
        "adult only, clean bright bathroom or bedroom vanity, soft window light, Korean skincare aesthetic, dewy healthy skin, the skincare product clearly visible in hand or on the counter"
    };
    format!(
        "Vertical candid smartphone photo, photorealistic. {subject}. {setting}. Realistic skin texture, natural \
         hands with five fingers, shallow depth of field, modern lifestyle photography, calm and inviting mood. \
         No text, no letters, no logos, no brand names, no watermark."
    )
}

/// Find the first image of a finished prompt in /history.
pub fn first_image(history: &serde_json::Value, prompt_id: &str) -> Option<(String, String, String)> {
    let outputs = history[prompt_id]["outputs"].as_object()?;
    for out in outputs.values() {
        if let Some(img) = out["images"].as_array().and_then(|a| a.first()) {
            return Some((
                img["filename"].as_str()?.to_string(),
                img["subfolder"].as_str().unwrap_or("").to_string(),
                img["type"].as_str().unwrap_or("output").to_string(),
            ));
        }
    }
    None
}

/// Make one picture and save it to `dest` (PNG). ComfyUI must be running.
pub async fn make_picture(client: &Client, prompt: &str, seed: u64, dest: &Path) -> Result<(), String> {
    let body = serde_json::json!({ "prompt": workflow(prompt, seed, 768, 1344), "client_id": "sma" });
    let resp = client
        .post(format!("{}/prompt", base_url()))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("ComfyUI request failed: {}", e.without_url()))?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let detail: String = v.to_string().chars().take(400).collect();
        return Err(format!("ComfyUI refused the workflow (HTTP {}): {}", status.as_u16(), detail));
    }
    let id = v["prompt_id"].as_str().ok_or("ComfyUI gave no prompt_id")?.to_string();

    // First picture also loads the models (slow); later ones take seconds.
    let start = Instant::now();
    let mut misses = 0;
    let (file, sub, kind) = loop {
        if start.elapsed() > Duration::from_secs(600) {
            // Cancel it, or ComfyUI keeps drawing and blocks the next picture.
            let _ = client.post(format!("{}/interrupt", base_url())).send().await;
            return Err("picture took longer than 10 minutes".into());
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let h: serde_json::Value = match client.get(format!("{}/history/{}", base_url(), id)).send().await {
            Ok(r) => { misses = 0; r.json().await.unwrap_or(serde_json::Value::Null) }
            Err(_) => {
                // ComfyUI stopped answering: it crashed. Do not wait the full 10 minutes.
                misses += 1;
                if misses >= 5 {
                    stop();
                    return Err("ComfyUI stopped answering (crashed); see tools/comfyui/ComfyUI_windows_portable/sma-comfy.log".into());
                }
                continue;
            }
        };
        if let Some(found) = first_image(&h, &id) {
            break found;
        }
        if h[&id]["status"]["status_str"].as_str() == Some("error") {
            let msg: String = h[&id]["status"]["messages"].to_string().chars().take(400).collect();
            return Err(format!("ComfyUI failed: {}", msg));
        }
    };
    let url = format!(
        "{}/view?filename={}&subfolder={}&type={}",
        base_url(),
        urlencoding::encode(&file),
        urlencoding::encode(&sub),
        urlencoding::encode(&kind)
    );
    let bytes = client.get(url).send().await.map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() < 20_000 {
        return Err(format!("picture is too small ({} bytes)", bytes.len()));
    }
    std::fs::write(dest, &bytes).map_err(|e| e.to_string())?;
    crate::logger::info(&format!("comfy: picture in {} s", start.elapsed().as_secs()));
    Ok(())
}

/// ffmpeg filter that turns one still picture into a gently moving 1080x1920 clip.
/// `style` picks the move: 0 zoom in, 1 zoom out, 2 pan down, 3 pan up.
pub fn motion_filter(style: usize, frames: u32) -> String {
    let f = frames.max(2);
    // Work on a 2x picture so the slow move does not shake.
    let pre = "scale=2160:3840:force_original_aspect_ratio=increase,crop=2160:3840,setsar=1";
    let z = match style % 4 {
        0 => format!("zoompan=z='1+0.10*on/{f}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)'"),
        1 => format!("zoompan=z='1.10-0.10*on/{f}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)'"),
        2 => format!("zoompan=z='1.08':x='iw/2-(iw/zoom/2)':y='(ih-ih/zoom)*on/{f}'"),
        _ => format!("zoompan=z='1.08':x='iw/2-(iw/zoom/2)':y='(ih-ih/zoom)*(1-on/{f})'"),
    };
    format!("{pre},{z}:d={f}:s=1080x1920:fps=30,format=yuv420p")
}

/// Turn a picture into an mp4 clip of `seconds` with a gentle move.
pub fn picture_to_clip(ffmpeg: &Path, picture: &Path, out: &Path, seconds: f32, style: usize) -> Result<(), String> {
    let frames = (seconds * 30.0).ceil() as u32;
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-loop", "1", "-i"])
        .arg(picture)
        .args(["-vf", &motion_filter(style, frames), "-frames:v", &frames.to_string(),
               "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-an"])
        .arg(out);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let o = cmd.output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(format!("ffmpeg motion failed: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()));
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Wan 2.2 (Apache 2.0): picture -> short real moving clip, on the same ComfyUI.
// Small GGUF files so it fits a 6 GB card. The normal model needs about 13 minutes a clip and
// runs only with WAN_MOTION=1. The Turbo model (huggingface.co/hum-ma/Wan2.2-TI2V-5B-Turbo-GGUF,
// Apache 2.0, 4 steps) goes in ComfyUI/models/unet and runs whenever its file is
// installed; WAN_MOTION=0 turns it off.
// -----------------------------------------------------------------------------

const WAN_TURBO: &str = "Wan2_2-TI2V-5B-Turbo-Q3_K_M.gguf";

/// True when the fast (Turbo) model is the one in use.
pub fn wan_turbo() -> bool {
    wan_names().0.to_lowercase().contains("turbo")
}

fn wan_names() -> (String, String, String) {
    let e = |k: &str, d: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| d.to_string());
    let turbo = comfy_root().join("ComfyUI").join("models").join("unet").join(WAN_TURBO).exists();
    (
        e("WAN_UNET", if turbo { WAN_TURBO } else { "Wan2.2-TI2V-5B-Q3_K_M.gguf" }),
        e("WAN_CLIP", "umt5-xxl-encoder-Q3_K_M.gguf"),
        e("WAN_VAE", "wan2.2_vae.safetensors"),
    )
}

pub fn wan_installed() -> bool {
    let m = comfy_root().join("ComfyUI").join("models");
    let (unet, clip, vae) = wan_names();
    installed() && m.join("unet").join(unet).exists() && m.join("text_encoders").join(clip).exists() && m.join("vae").join(vae).exists()
}

pub fn wan_enabled() -> bool {
    std::env::var("WAN_MOTION").map(|v| v.trim() == "1").unwrap_or_else(|_| wan_turbo()) && wan_installed()
}

/// Wired like ComfyUI's official "Wan 2.2 5B image to video" template, with GGUF loaders.
pub fn wan_workflow(image: &str, prompt: &str, seed: u64, width: u32, height: u32, frames: u32, steps: u32, cfg: f32) -> serde_json::Value {
    let (unet, clip, vae) = wan_names();
    // With only 4 steps uni_pc made the colours flicker; euler does not.
    let sampler = std::env::var("WAN_SAMPLER").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| if wan_turbo() { "euler" } else { "uni_pc" }.into());
    let negative = "static, still image, frozen, blurry, low quality, distorted face, extra fingers, deformed hands, text, watermark, subtitles";
    serde_json::json!({
        "1": { "class_type": "UnetLoaderGGUF", "inputs": { "unet_name": unet } },
        "2": { "class_type": "CLIPLoaderGGUF", "inputs": { "clip_name": clip, "type": "wan" } },
        "3": { "class_type": "VAELoader", "inputs": { "vae_name": vae } },
        "4": { "class_type": "ModelSamplingSD3", "inputs": { "model": ["1", 0], "shift": 8.0 } },
        "5": { "class_type": "CLIPTextEncode", "inputs": { "clip": ["2", 0], "text": prompt } },
        "6": { "class_type": "CLIPTextEncode", "inputs": { "clip": ["2", 0], "text": negative } },
        "7": { "class_type": "LoadImage", "inputs": { "image": image } },
        "8": { "class_type": "Wan22ImageToVideoLatent", "inputs": {
            "vae": ["3", 0], "width": width, "height": height, "length": frames, "batch_size": 1, "start_image": ["7", 0] } },
        "9": { "class_type": "KSampler", "inputs": {
            "model": ["4", 0], "positive": ["5", 0], "negative": ["6", 0], "latent_image": ["8", 0],
            "seed": seed, "steps": steps, "cfg": cfg, "sampler_name": sampler, "scheduler": "simple", "denoise": 1.0 } },
        // In tiles: decoding all the frames at once fills a 6 GB card.
        "10": { "class_type": "VAEDecodeTiled", "inputs": {
            "samples": ["9", 0], "vae": ["3", 0], "tile_size": 512, "overlap": 64, "temporal_size": 64, "temporal_overlap": 8 } },
        "11": { "class_type": "CreateVideo", "inputs": { "images": ["10", 0], "fps": 24.0 } },
        "12": { "class_type": "SaveVideo", "inputs": { "video": ["11", 0], "filename_prefix": "video/sma", "format": "mp4", "codec": "h264" } }
    })
}

/// First output file of any kind (images, videos, gifs) of a finished prompt.
pub fn first_output(history: &serde_json::Value, prompt_id: &str) -> Option<(String, String, String)> {
    let outputs = history[prompt_id]["outputs"].as_object()?;
    for out in outputs.values() {
        for key in ["images", "videos", "gifs", "video"] {
            if let Some(f) = out[key].as_array().and_then(|a| a.first()) {
                if let Some(name) = f["filename"].as_str() {
                    return Some((
                        name.to_string(),
                        f["subfolder"].as_str().unwrap_or("").to_string(),
                        f["type"].as_str().unwrap_or("output").to_string(),
                    ));
                }
            }
        }
    }
    None
}

/// Ask ComfyUI to drop its loaded models and cached results. Without this it keeps every model it
/// has used (over 18 GB after one picture set and one moving clip) and a 16 GB laptop stalls.
pub async fn free_memory(client: &Client) {
    let body = serde_json::json!({ "unload_models": true, "free_memory": true });
    if let Err(e) = client.post(format!("{}/free", base_url())).json(&body).send().await {
        crate::logger::warn(&format!("comfy: could not free memory: {}", e.without_url()));
    }
}

/// Make a short moving clip (mp4, 2 to 3 s) that starts from `picture`. ComfyUI must be running.
pub async fn make_motion(client: &Client, picture: &Path, subject: &str, seed: u64, dest: &Path) -> Result<(), String> {
    let bytes = std::fs::read(picture).map_err(|e| e.to_string())?;
    let fname = format!("sma-wan-{}.png", seed);
    let part = reqwest::multipart::Part::bytes(bytes).file_name(fname.clone()).mime_str("image/png").map_err(|e| e.to_string())?;
    let form = reqwest::multipart::Form::new().part("image", part).text("overwrite", "true");
    let up: serde_json::Value = client
        .post(format!("{}/upload/image", base_url()))
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("upload failed: {}", e.without_url()))?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let name = up["name"].as_str().unwrap_or(&fname).to_string();
    let num = |k: &str, d: u32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let turbo = wan_turbo();
    let (w, h, frames, steps) = (num("WAN_WIDTH", 480), num("WAN_HEIGHT", 864), num("WAN_FRAMES", if turbo { 73 } else { 49 }), num("WAN_STEPS", if turbo { 4 } else { 20 }));
    // The Turbo model is trained to work without guidance (cfg 1).
    let cfg = if turbo { 1.0 } else { 5.0 };
    let prompt = format!(
        "{}. Quiet, almost still moment filmed on a phone: the camera drifts very slightly, the person breathes and blinks. Same people, same hands and same objects from start to end; nothing new comes into the picture.",
        subject.trim().trim_end_matches('.')
    );
    let body = serde_json::json!({ "prompt": wan_workflow(&name, &prompt, seed, w, h, frames, steps, cfg), "client_id": "sma" });
    let resp = client.post(format!("{}/prompt", base_url())).json(&body).send().await
        .map_err(|e| format!("ComfyUI request failed: {}", e.without_url()))?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let detail: String = v.to_string().chars().take(400).collect();
        return Err(format!("ComfyUI refused the Wan workflow (HTTP {}): {}", status.as_u16(), detail));
    }
    let id = v["prompt_id"].as_str().ok_or("ComfyUI gave no prompt_id")?.to_string();
    let limit = Duration::from_secs(60 * num("WAN_MAX_MINUTES", 25) as u64);
    let start = Instant::now();
    let (file, sub, kind) = loop {
        if start.elapsed() > limit {
            let _ = client.post(format!("{}/interrupt", base_url())).send().await;
            return Err(format!("moving clip took longer than {} minutes", limit.as_secs() / 60));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let h: serde_json::Value = match client.get(format!("{}/history/{}", base_url(), id)).send().await {
            Ok(r) => r.json().await.unwrap_or(serde_json::Value::Null),
            Err(_) => continue,
        };
        if let Some(found) = first_output(&h, &id) {
            break found;
        }
        if h[&id]["status"]["status_str"].as_str() == Some("error") {
            let msg: String = h[&id]["status"]["messages"].to_string().chars().take(400).collect();
            return Err(format!("ComfyUI failed: {}", msg));
        }
    };
    let url = format!("{}/view?filename={}&subfolder={}&type={}", base_url(),
        urlencoding::encode(&file), urlencoding::encode(&sub), urlencoding::encode(&kind));
    let data = client.get(url).send().await.map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
    if data.len() < 20_000 {
        return Err(format!("moving clip is too small ({} bytes)", data.len()));
    }
    std::fs::write(dest, &data).map_err(|e| e.to_string())?;
    crate::logger::info(&format!("comfy: Wan moving clip in {} s", start.elapsed().as_secs()));
    Ok(())
}

/// ffmpeg graph for an AI moving clip: a little slower with in-between frames, then played
/// backwards to its first frame, so it can repeat for as long as the voice needs without a jump.
pub fn ai_motion_filter() -> String {
    "[0:v]setpts=1.25*PTS,minterpolate=fps=30:mi_mode=mci:mc_mode=aobmc:vsbmc=1,split[a][b];[b]reverse[r];[a][r]concat=n=2:v=1:a=0,\
     scale=1080:1920:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:1920,setsar=1,format=yuv420p[out]"
        .to_string()
}

/// Turn a Wan clip into a 1080x1920, 30 fps clip that can loop.
pub fn ai_motion_to_clip(ffmpeg: &Path, src: &Path, out: &Path) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(src)
        .args(["-filter_complex", &ai_motion_filter(), "-map", "[out]", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-an"])
        .arg(out);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let o = cmd.output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(format!("ffmpeg AI motion failed: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()));
    }
    Ok(())
}

/// Fit real product footage to 1080x1920 at 30 fps; after it ends, hold the last frame so the shot
/// can be as long as the voice needs.
pub fn motion_to_clip(ffmpeg: &Path, src: &Path, out: &Path, seconds: f32) -> Result<(), String> {
    let vf = format!(
        "scale=1080:1920:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:1920,setsar=1,fps=30,tpad=stop_mode=clone:stop_duration={},format=yuv420p",
        seconds
    );
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(src)
        .args(["-vf", &vf, "-t", &format!("{}", seconds), "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-an"])
        .arg(out);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let o = cmd.output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(format!("ffmpeg clip failed: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wan_workflow_is_wired_like_the_template() {
        let w = wan_workflow("a.png", "kid on a ladder", 7, 480, 864, 49, 20, 5.0);
        assert_eq!(w["8"]["class_type"], "Wan22ImageToVideoLatent");
        assert_eq!(w["8"]["inputs"]["start_image"][0], "7");
        assert_eq!(w["9"]["inputs"]["latent_image"][0], "8");
        assert_eq!(w["12"]["class_type"], "SaveVideo");
        let h = serde_json::json!({"p": {"outputs": {"12": {"images": [{"filename": "sma_00001.mp4", "subfolder": "video", "type": "output"}], "animated": [true]}}}});
        assert_eq!(first_output(&h, "p").unwrap().0, "sma_00001.mp4");
    }

    #[test]
    fn workflow_is_wired_like_the_official_template() {
        let w = workflow("a woman", 42, 768, 1344);
        assert_eq!(w["8"]["inputs"]["steps"], 8);
        assert_eq!(w["8"]["inputs"]["cfg"], 1.0);
        assert_eq!(w["8"]["inputs"]["sampler_name"], "res_multistep");
        assert_eq!(w["2"]["inputs"]["type"], "lumina2");
        assert_eq!(w["4"]["inputs"]["shift"], 3.0);
        assert_eq!(w["7"]["inputs"]["height"], 1344);
        assert_eq!(w["10"]["class_type"], "SaveImage");
    }

    #[test]
    fn finds_the_image_in_history() {
        let h = serde_json::json!({"abc": {"outputs": {"10": {"images": [{"filename": "sma_00001_.png", "subfolder": "", "type": "output"}]}}}});
        assert_eq!(first_image(&h, "abc"), Some(("sma_00001_.png".into(), "".into(), "output".into())));
        assert_eq!(first_image(&serde_json::json!({}), "abc"), None);
    }

    #[test]
    fn prompts_ask_for_no_text_and_fit_the_shop() {
        let p = photo_prompt("woman applying moisturizer", "beauty");
        assert!(p.contains("woman applying moisturizer") && p.contains("No text") && p.contains("skincare"));
        assert!(photo_prompt("dad fitting a baby gate", "parent").contains("family home"));
    }

    #[test]
    fn four_different_moves() {
        let all: Vec<String> = (0..4).map(|s| motion_filter(s, 240)).collect();
        for (i, a) in all.iter().enumerate() {
            assert!(a.contains("s=1080x1920") && a.contains("d=240"));
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
