//! Extra pictures for short-form videos: real-product flat-lay and split screen.
#![allow(dead_code)]
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The shop site that product paths are joined to (same site `video.rs` uses for beauty).
const FFMPEG_LIMIT: Duration = Duration::from_secs(120);

#[cfg(windows)]
fn quiet(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
}
#[cfg(not(windows))]
fn quiet(cmd: &mut Command) -> &mut Command {
    cmd
}

/// Run ffmpeg inside `work` (so relative file names work) and wait, with a time limit.
fn run_ffmpeg(ffmpeg: &Path, work: &Path, args: &[String]) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    quiet(&mut cmd)
        .current_dir(work)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("could not start ffmpeg: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut err);
                }
                let tail: Vec<&str> = err.lines().rev().take(6).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                return Err(format!("ffmpeg failed ({status}): {}", tail.join(" | ")));
            }
            Ok(None) => {
                if started.elapsed() > FFMPEG_LIMIT {
                    let _ = child.kill();
                    return Err("ffmpeg took too long and was stopped".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("ffmpeg wait error: {e}")),
        }
    }
}

/// Where the 4 photos sit (centre x, centre y), 1080x1920 frame. The top 22% (y < 422) and
/// the bottom 25% (y > 1440) stay clear for the hook text and the disclosure.
fn flatlay_centres(n: usize) -> Vec<(i32, i32)> {
    match n {
        0 => vec![],
        3 => vec![(290, 677), (790, 677), (540, 1187)],
        _ => vec![(290, 677), (790, 677), (290, 1187), (790, 1187)],
    }
}

/// The ffmpeg filter graph for a flat-lay of `n` photos (3 or 4; inputs 0..n are the photos).
/// Output label `[out]`, 1080x1920. Each photo is fitted inside 470x480 (so two rows fit between
/// the clear top and bottom bands), tilted a little, and given a soft dark shadow.
fn flatlay_filter(n: usize) -> String {
    let n = n.clamp(1, 4);
    let mut g = String::from(
        "color=c=0x1c1b1f:s=1080x1920:d=1,noise=alls=12:allf=t,gblur=sigma=0.8,vignette=PI/2.2,format=rgba[bg0];",
    );
    let mut last = "bg0".to_string();
    for (i, (cx, cy)) in flatlay_centres(n).into_iter().enumerate() {
        let a = if i % 2 == 0 { 0.04 } else { -0.04 };
        g.push_str(&format!(
            "[{i}:v]scale=470:480:force_original_aspect_ratio=decrease,format=rgba,\
             rotate=a={a}:c=none:ow=rotw({a}):oh=roth({a}),split=2[pa{i}][pb{i}];\
             [pb{i}]colorchannelmixer=rr=0:rg=0:rb=0:gr=0:gg=0:gb=0:br=0:bg=0:bb=0:aa=0.55,\
             pad=iw+80:ih+80:40:40:color=black@0,gblur=sigma=12,format=rgba[sh{i}];\
             [{last}][sh{i}]overlay=x={sx}-w/2:y={sy}-h/2:format=auto[s{i}];\
             [s{i}][pa{i}]overlay=x={cx}-w/2:y={cy}-h/2:format=auto[o{i}];",
            sx = cx + 10,
            sy = cy + 14,
        ));
        last = format!("o{i}");
    }
    g.push_str(&format!("[{last}]format=rgb24,setsar=1[out]"));
    g
}

/// Full shop page address for a product path (an `https://` address is used as it is).
fn page_url(path: &str) -> String {
    let p = path.trim();
    if p.starts_with("https://") {
        p.to_string()
    } else if p.starts_with('/') {
        format!("{}{}", crate::models::SHOP_BEAUTY.website(), p)
    } else {
        format!("{}/{}", crate::models::SHOP_BEAUTY.website(), p)
    }
}

/// Download one page's og:image into `dest`. Err when the page or photo is not usable.
async fn fetch_photo(client: &reqwest::Client, path: &str, dest: &Path) -> Result<(), String> {
    let html = client
        .get(page_url(path))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    let url = crate::video::og_image(&html).ok_or("page has no product photo")?;
    let bytes = client.get(&url).send().await.map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() < 5_000 {
        return Err("product photo too small".into());
    }
    std::fs::write(dest, &bytes).map_err(|e| e.to_string())
}

/// A still 1080x1920 PNG: 3-4 real product photos (from their page's og:image) laid out on
/// a plain dark cloth-like background. Returns the PNG file name inside `work`.
pub async fn flatlay_png(client: &reqwest::Client, ffmpeg: &Path, work: &Path, product_paths: &[String]) -> Result<String, String> {
    if product_paths.len() < 3 {
        return Err(format!("flat-lay needs 3 or 4 products, got {}", product_paths.len()));
    }
    let mut got = 0usize;
    for path in product_paths.iter().take(4) {
        let dest = work.join(format!("flat{got}.img"));
        match fetch_photo(client, path, &dest).await {
            Ok(()) => got += 1,
            Err(_) => {
                let _ = std::fs::remove_file(&dest);
            }
        }
    }
    if got < 3 {
        return Err(format!("only {got} product photos could be downloaded, need 3"));
    }
    let (ff, wk) = (ffmpeg.to_path_buf(), work.to_path_buf());
    tokio::task::spawn_blocking(move || render_flatlay(&ff, &wk, got)).await.map_err(|e| e.to_string())?
}

/// Compose `work/flat0.img..flat{n-1}.img` into `work/flatlay.png`.
fn render_flatlay(ffmpeg: &Path, work: &Path, n: usize) -> Result<String, String> {
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y"].iter().map(|s| s.to_string()).collect();
    for i in 0..n {
        args.push("-i".into());
        args.push(format!("flat{i}.img"));
    }
    args.extend(["-filter_complex".to_string(), flatlay_filter(n)]);
    args.extend(["-map", "[out]", "-frames:v", "1", "flatlay.png"].iter().map(|s| s.to_string()));
    run_ffmpeg(ffmpeg, work, &args)?;
    if !work.join("flatlay.png").is_file() {
        return Err("flat-lay picture was not created".into());
    }
    Ok("flatlay.png".into())
}

/// Filter graph for the split screen: input 0 = left picture, input 1 = right picture.
/// `left_txt` / `right_txt` are text file names (read with `textfile=`).
fn split_filter(font_escaped: &str, left_txt: &str, right_txt: &str) -> String {
    let side = |n: usize, label: &str| {
        format!("[{n}:v]scale=540:1920:force_original_aspect_ratio=increase,crop=540:1920,setsar=1[{label}];")
    };
    let text = |input: &str, file: &str, x: &str, output: &str| {
        format!(
            "[{input}]drawtext=fontfile='{font_escaped}':expansion=none:textfile={file}:fontsize=84:fontcolor=white:\
             box=1:boxcolor=black@0.55:boxborderw=24:x={x}:y=h*0.12[{output}]"
        )
    };
    format!(
        "{}{}[l][r]hstack=inputs=2,drawbox=x=537:y=0:w=6:h=1920:color=white:t=fill[d];{};{}",
        side(0, "l"),
        side(1, "r"),
        text("d", left_txt, "w/4-text_w/2", "t1"),
        text("t1", right_txt, "3*w/4-text_w/2", "out"),
    )
}

/// Upper-case a label and drop characters drawtext cannot show.
fn clean_label(s: &str) -> String {
    let t: String = s.chars().filter(|c| !c.is_control() && c.is_ascii()).collect();
    t.trim().to_uppercase()
}

/// Make a font path safe inside an ffmpeg filter: forward slashes, drive colon escaped once.
fn escape_font(font: &Path) -> String {
    let s = font.to_string_lossy().replace("\\:", ":").replace('\\', "/");
    s.replacen(':', "\\:", 1)
}

/// A 1080x1920 PNG with `left` and `right` pictures side by side and a label over each half
/// (e.g. "WRONG" / "RIGHT"). Returns the PNG file name inside `work`.
pub fn split_png(ffmpeg: &Path, work: &Path, left: &Path, right: &Path, left_label: &str, right_label: &str, font: &Path) -> Result<String, String> {
    std::fs::write(work.join("split_left.txt"), clean_label(left_label)).map_err(|e| e.to_string())?;
    std::fs::write(work.join("split_right.txt"), clean_label(right_label)).map_err(|e| e.to_string())?;
    let graph = split_filter(&escape_font(font), "split_left.txt", "split_right.txt");
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y", "-i"].iter().map(|s| s.to_string()).collect();
    args.push(left.to_string_lossy().into_owned());
    args.push("-i".into());
    args.push(right.to_string_lossy().into_owned());
    args.extend(["-filter_complex".to_string(), graph]);
    args.extend(["-map", "[out]", "-frames:v", "1", "split.png"].iter().map(|s| s.to_string()));
    run_ffmpeg(ffmpeg, work, &args)?;
    if !work.join("split.png").is_file() {
        return Err("split-screen picture was not created".into());
    }
    Ok("split.png".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatlay_filter_overlays_and_size() {
        for n in [3usize, 4] {
            let g = flatlay_filter(n);
            // one shadow overlay + one photo overlay per product
            assert_eq!(g.matches("overlay=").count(), 2 * n, "{g}");
            assert_eq!(g.matches(":v]scale=470:480").count(), n, "{g}");
            assert!(g.contains("s=1080x1920"), "{g}");
            assert!(g.ends_with("[out]"), "{g}");
            assert!(g.contains("0x1c1b1f"));
        }
    }

    #[test]
    fn flatlay_keeps_top_and_bottom_clear() {
        for n in [3usize, 4] {
            for (_, cy) in flatlay_centres(n) {
                assert!(cy - 240 >= 422, "top 22% must stay clear");
                assert!(cy + 240 <= 1440, "bottom 25% must stay clear");
            }
        }
    }

    #[test]
    fn split_filter_has_hstack_and_two_drawtext() {
        let g = split_filter("C\\:/Windows/Fonts/arialbd.ttf", "a.txt", "b.txt");
        assert!(g.contains("hstack=inputs=2"));
        assert_eq!(g.matches("drawtext=").count(), 2);
        assert!(g.contains("textfile=a.txt") && g.contains("textfile=b.txt"));
        assert!(g.contains("fontsize=84") && g.contains("boxcolor=black@0.55:boxborderw=24"));
        assert!(g.contains("w=6") && g.contains("crop=540:1920"));
        assert!(g.ends_with("[out]"));
    }

    #[test]
    fn font_path_is_escaped_once() {
        assert_eq!(escape_font(Path::new("C:/Windows/Fonts/arialbd.ttf")), "C\\:/Windows/Fonts/arialbd.ttf");
        assert_eq!(escape_font(Path::new("C\\:/Windows/Fonts/arialbd.ttf")), "C\\:/Windows/Fonts/arialbd.ttf");
        assert_eq!(escape_font(Path::new("/usr/share/fonts/x.ttf")), "/usr/share/fonts/x.ttf");
    }

    #[tokio::test]
    async fn flatlay_with_two_paths_fails_without_network() {
        let client = reqwest::Client::new();
        let work = std::env::temp_dir();
        let r = flatlay_png(&client, Path::new("ffmpeg"), &work, &["/a".to_string(), "/b".to_string()]).await;
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("3 or 4"));
    }

    #[test]
    #[ignore = "needs ffmpeg on PATH"]
    fn flatlay_renders_from_generated_pictures() {
        let work = std::env::temp_dir().join("sma-flatlay-test");
        std::fs::create_dir_all(&work).unwrap();
        let ff = Path::new("ffmpeg");
        for n in [3usize, 4] {
            for i in 0..n {
                let args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"]
                    .iter()
                    .map(|s| s.to_string())
                    .chain([format!("color=c=0xc08080:s={}x600", 300 + i * 100), "-frames:v".into(), "1".into(), "-c:v".into(), "png".into(), "-f".into(), "image2".into(), format!("flat{i}.img")])
                    .collect();
                run_ffmpeg(ff, &work, &args).expect("make picture");
            }
            let _ = std::fs::remove_file(work.join("flatlay.png"));
            assert_eq!(render_flatlay(ff, &work, n).unwrap(), "flatlay.png");
            assert!(std::fs::metadata(work.join("flatlay.png")).unwrap().len() > 1000);
        }
    }

    #[test]
    #[ignore = "needs ffmpeg on PATH and a Windows/Linux font"]
    fn split_png_renders_from_two_colour_pictures() {
        let work = std::env::temp_dir().join("sma-split-test");
        std::fs::create_dir_all(&work).unwrap();
        let ff = Path::new("ffmpeg");
        for (name, colour) in [("l.png", "red"), ("r.png", "blue")] {
            let args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"]
                .iter()
                .map(|s| s.to_string())
                .chain([format!("color=c={colour}:s=640x480"), "-frames:v".into(), "1".into(), name.into()])
                .collect();
            run_ffmpeg(ff, &work, &args).expect("make colour picture");
        }
        let font = ["C:/Windows/Fonts/arialbd.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"]
            .iter()
            .find(|p| Path::new(p).exists())
            .expect("no font");
        let out = split_png(ff, &work, &work.join("l.png"), &work.join("r.png"), "wrong", "right", Path::new(font)).unwrap();
        assert_eq!(out, "split.png");
        assert!(std::fs::metadata(work.join("split.png")).unwrap().len() > 1000);
    }
}
