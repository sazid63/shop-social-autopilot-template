// ============================================================================
// video.rs — makes REAL vertical videos (1080x1920 mp4) on this PC with ffmpeg.
//
// Why this replaced the old module: the old code called ~10 cloud AI-video
// APIs, but none of them ever downloaded a result, so no mp4 was ever made and
// every video fell through to a "manual" note. Cloud AI video also has tiny
// free quotas. This version always finishes:
//
//   1. PIXABAY_API_KEY set -> free portrait stock footage + captions
//   2. no key / any failure -> animated gradient background + captions
//
// Both are free, unlimited, and need no AI model on this PC.
// ============================================================================

use crate::models::{
    load_all_video_jobs, load_concepts_for_today, load_video_jobs_today, save_video_jobs,
    shop_assets_dir, SourceUsage, VideoConcept, VideoJob, VideoSource,
};
use crate::PipelineState;
use reqwest::Client;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Length of every video, in seconds.
// A little over the 15 s that slots::check_video asks for, or a short script fails after rendering.
const VIDEO_SECONDS: f32 = 15.5;
/// A concept is retried at most this many times per day.
const MAX_ATTEMPTS: usize = 3;
/// ffmpeg is killed if it runs longer than this.
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(300);

// -----------------------------------------------------------------------------
// State (only a client; usage numbers are computed from saved jobs, so they
// survive restarts — the old in-memory counters reset on every run)
// -----------------------------------------------------------------------------

pub struct VideoGenerationState {
    pub last_generation: Option<String>,
}

impl VideoGenerationState {
    pub fn new() -> Self {
        Self { last_generation: None }
    }

    pub fn source_usages(&self) -> Vec<SourceUsage> {
        let jobs = load_video_jobs_today().unwrap_or_default();
        let used = |src: VideoSource| {
            jobs.iter().filter(|j| j.source == src && j.status == "complete").count() as u32
        };
        vec![
            SourceUsage { source: VideoSource::Stock, used_today: used(VideoSource::Stock), limit: 100 },
            SourceUsage { source: VideoSource::Cards, used_today: used(VideoSource::Cards), limit: 1000 },
        ]
    }
}

// -----------------------------------------------------------------------------
// ffmpeg helpers
// -----------------------------------------------------------------------------

#[cfg(windows)]
fn quiet(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW: no black console flash
}
#[cfg(not(windows))]
fn quiet(cmd: &mut Command) -> &mut Command {
    cmd
}

/// Find ffmpeg: FFMPEG_PATH, then PATH, then the Windows winget install folder.
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("FFMPEG_PATH") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    let mut probe = Command::new("ffmpeg");
    quiet(&mut probe).arg("-version").stdout(Stdio::null()).stderr(Stdio::null());
    if probe.status().map(|s| s.success()).unwrap_or(false) {
        return Some(PathBuf::from("ffmpeg"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let pk = PathBuf::from(local).join("Microsoft").join("WinGet").join("Packages");
        if let Ok(pkgs) = std::fs::read_dir(pk) {
            for pkg in pkgs.flatten() {
                if !pkg.file_name().to_string_lossy().to_lowercase().contains("ffmpeg") {
                    continue;
                }
                if let Ok(builds) = std::fs::read_dir(pkg.path()) {
                    for b in builds.flatten() {
                        let exe = b.path().join("bin").join("ffmpeg.exe");
                        if exe.exists() {
                            return Some(exe);
                        }
                    }
                }
            }
        }
    }
    None
}

fn find_font() -> Option<String> {
    // Linux (GitHub runner): FONT_PATH, else common bold sans fonts.
    let linux = [
        std::env::var("FONT_PATH").unwrap_or_default(),
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf".to_string(),
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf".to_string(),
    ];
    if let Some(p) = linux.iter().find(|p| !p.is_empty() && !p.contains(':') && Path::new(p.as_str()).exists()) {
        return Some(p.clone());
    }
    for f in ["arialbd.ttf", "segoeuib.ttf", "arial.ttf", "calibrib.ttf"] {
        let p = format!("C:/Windows/Fonts/{}", f);
        if Path::new(&p).exists() {
            // ffmpeg filter syntax: the drive colon must be escaped.
            return Some(p.replacen(':', "\\:", 1));
        }
    }
    None
}

/// Keep text that ffmpeg's drawtext can show: plain letters, digits, punctuation.
/// Emoji and fancy symbols render as empty boxes, so they are removed.
/// True when a Pixabay key is available.
pub fn has_stock_key() -> bool {
    !crate::research::collect_provider_keys("PIXABAY").is_empty()
}

fn clean_text(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00A0}' | '\u{202F}' => ' ',
            other => other,
        })
        .filter(|c| (*c as u32) < 0x250 && (!c.is_control() || *c == '\n'))
        .collect::<String>()
        .trim()
        .to_string()
}

/// Greedy word-wrap so long lines fit the 1080px-wide frame.
fn wrap(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut line_len = 0;
    for word in text.split_whitespace() {
        if line_len > 0 && line_len + 1 + word.len() > width {
            out.push('\n');
            line_len = 0;
        } else if line_len > 0 {
            out.push(' ');
            line_len += 1;
        }
        out.push_str(word);
        line_len += word.len();
    }
    out
}

/// The caption lines for a concept: hook first, then the script, with safe fallbacks.
pub fn caption_lines(c: &VideoConcept) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if !c.hook.trim().is_empty() {
        lines.push(c.hook.clone());
    }
    if c.shop == "beauty" && !c.shots.is_empty() {
        lines.extend(c.shots.iter().map(|shot| shot.on_screen.clone()));
        lines.push(beauty_cta(&c.cta).into());
    } else {
        lines.extend(c.script_lines.iter().cloned());
    }
    if lines.is_empty() {
        lines.push(c.title.clone());
        if !c.description.trim().is_empty() {
            lines.push(c.description.clone());
        }
    }
    lines
        .into_iter()
        .map(|l| clean_text(&l))
        .filter(|l| !l.is_empty())
        .take(8)
        .collect()
}

fn beauty_cta(cta: &str) -> &str {
    let lower = cta.to_ascii_lowercase();
    if lower.split(|c: char| !c.is_alphanumeric()).any(|word| matches!(word, "bio" | "profile" | "comment" | "comments" | "description")) || lower.contains("link in ") {
        "Find the full guide on Beauty Shop."
    } else {
        cta
    }
}

/// Optional original footage, matched to one of the featured product pages.
fn product_opening(concept: &VideoConcept) -> Option<PathBuf> {
    if concept.shop != "beauty"
        || !crate::catalog::BUYER_TEST_PATHS.contains(&concept.target_path.as_str())
    {
        return None;
    }
    let slug = concept.target_path.rsplit('/').next()?;
    let directory = std::env::var_os("BEAUTY_PRODUCT_FOOTAGE_DIR")?;
    let path = PathBuf::from(directory).join(format!("{slug}.mp4"));
    path.is_file().then_some(path)
}

/// True for "X vs Y" videos. The page has one photo, so it would show X while the text says Y.
fn compares_products(concept: &VideoConcept) -> bool {
    let title = concept.title.to_lowercase();
    concept.target_path.contains("-vs-") || title.contains(" vs ") || title.contains(" vs. ")
}

/// The product photo of a shop page: its og:image, unless that is the generic site image.
pub fn og_image(html: &str) -> Option<String> {
    let i = html.find("property=\"og:image\"")?;
    let tag_start = html[..i].rfind('<')?;
    let tag = &html[tag_start..i + html[i..].find('>')?];
    let c = tag.find("content=\"")? + 9;
    let url = &tag[c..c + tag[c..].find('"')?];
    let url = url.replace("&amp;", "&");
    (url.starts_with("https://") && !url.contains("/brand/")).then_some(url)
}

/// Download the page's product photo and turn it into a clip: the photo whole and sharp in
/// the middle, over a blurred, darkened copy of itself, with a slow zoom.
async fn product_photo_clip(client: &Client, concept: &VideoConcept, work: &Path, ffmpeg: &Path) -> Result<String, String> {
    if concept.target_path.trim().is_empty() {
        return Err("no target page".into());
    }
    let page = format!("https://{}{}", site_text(&concept.shop), concept.target_path);
    let html = client.get(&page).send().await.map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())?;
    let url = og_image(&html).ok_or("page has no product photo")?;
    let bytes = client.get(&url).send().await.map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() < 5_000 {
        return Err("product photo too small".into());
    }
    let src = work.join("product-src.img");
    std::fs::write(&src, &bytes).map_err(|e| e.to_string())?;
    let (ff, out) = (ffmpeg.to_path_buf(), work.join("product.mp4"));
    let src2 = src.clone();
    tokio::task::spawn_blocking(move || product_card_clip(&ff, &src2, &out, 10.0))
        .await
        .map_err(|e| e.to_string())??;
    Ok("product.mp4".into())
}

pub fn product_card_filter(frames: u32) -> String {
    let f = frames.max(2);
    format!(
        "[0:v]scale=1080:1920:force_original_aspect_ratio=increase,crop=1080:1920,boxblur=40:2,eq=brightness=-0.12[bg];\
         [0:v]scale=940:1300:force_original_aspect_ratio=decrease[fg];\
         [bg][fg]overlay=(W-w)/2:(H-h)/2-60,setsar=1,\
         zoompan=z='1+0.06*on/{f}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d=1:s=1080x1920:fps=30,format=yuv420p"
    )
}

fn product_card_clip(ffmpeg: &Path, picture: &Path, out: &Path, seconds: f32) -> Result<(), String> {
    let frames = (seconds * 30.0).ceil() as u32;
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-loop", "1", "-framerate", "30", "-i"])
        .arg(picture)
        .args(["-filter_complex", &product_card_filter(frames), "-frames:v", &frames.to_string(),
               "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-an"])
        .arg(out);
    quiet(&mut cmd);
    let o = cmd.output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(format!("ffmpeg product card failed: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()));
    }
    Ok(())
}

/// What the voice says: the hook, every shot's voice line, then the call to action.
/// Older ideas without a shot list fall back to the on-screen lines.
pub fn spoken_lines(c: &VideoConcept) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if !c.shots.is_empty() {
        lines.push(c.hook.clone());
        lines.extend(c.shots.iter().map(|s| s.voice.clone()));
        let cta = if c.shop == "beauty" { beauty_cta(&c.cta) } else { &c.cta };
        lines.push(cta.into());
    } else {
        lines = caption_lines(c);
    }
    lines.into_iter().map(|l| clean_text(&l)).filter(|l| !l.is_empty()).collect()
}

/// Stock searches for a video: one per shot, or the single old-style query.
pub fn footage_queries(c: &VideoConcept) -> Vec<String> {
    let mut q: Vec<String> = c.shots.iter().map(|s| clean_text(&s.footage_query)).filter(|q| !q.is_empty()).collect();
    if q.is_empty() {
        let one = clean_text(&c.footage_query);
        let one = if one.is_empty() {
            if c.shop == "parent" { "baby toddler family".to_string() } else { "skincare routine".to_string() }
        } else { one };
        q = vec![one.clone(), one.clone(), one];
    }
    q
}

/// Longest video we make (platform limits are higher; this keeps them short and punchy).
const MAX_SECONDS: f32 = 58.0;

/// Mean loudness of a file's audio in dB (ffmpeg volumedetect). None if it has no audio.
pub fn mean_volume_db(ffmpeg: &Path, file: &Path) -> Option<f32> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostats", "-i"]).arg(file)
        .args(["-map", "0:a:0", "-af", "volumedetect", "-f", "null", "-"]);
    let out = quiet(&mut cmd).output().ok()?;
    parse_mean_volume(&String::from_utf8_lossy(&out.stderr))
}

pub fn parse_mean_volume(log: &str) -> Option<f32> {
    let at = log.find("mean_volume:")?;
    log[at + 12..].trim_start().split_whitespace().next()?.parse::<f32>().ok()
}

/// Length of a media file in seconds (from ffmpeg's "Duration:" line). None if unknown.
pub fn duration_secs(file: &Path) -> Option<f32> {
    let ffmpeg = find_ffmpeg()?;
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-i"]).arg(file);
    let out = quiet(&mut cmd).output().ok()?;
    parse_duration(&String::from_utf8_lossy(&out.stderr))
}

pub fn parse_duration(log: &str) -> Option<f32> {
    let at = log.find("Duration:")?;
    let t = log[at + 9..].trim_start().split(',').next()?;
    let mut p = t.split(':');
    let (h, m, s) = (p.next()?.parse::<f32>().ok()?, p.next()?.parse::<f32>().ok()?, p.next()?.parse::<f32>().ok()?);
    Some(h * 3600.0 + m * 60.0 + s)
}

#[cfg(test)]
mod duration_tests {
    #[test]
    fn reads_ffmpeg_duration() {
        let log = "Input #0, mov,mp4\n  Duration: 00:00:25.53, start: 0.000000, bitrate: 900 kb/s";
        assert_eq!(super::parse_duration(log), Some(25.53));
        assert_eq!(super::parse_duration("no info"), None);
    }
}

/// When each caption line is on screen. If there is one voice clip per line, each line
/// shows while its sentence is spoken (the hook from frame 0); otherwise equal slots.
pub fn caption_times(n_lines: usize, seconds: f32, voice_starts_ms: &[u32]) -> Vec<(f32, f32)> {
    if n_lines > 0 && voice_starts_ms.len() == n_lines {
        (0..n_lines)
            .map(|i| {
                let a = if i == 0 { 0.0 } else { voice_starts_ms[i] as f32 / 1000.0 };
                let b = if i + 1 < n_lines { voice_starts_ms[i + 1] as f32 / 1000.0 } else { seconds };
                (a, b.max(a + 0.5))
            })
            .collect()
    } else {
        let slot = seconds / n_lines.max(1) as f32;
        (0..n_lines).map(|i| (slot * i as f32, slot * (i + 1) as f32)).collect()
    }
}

/// The hook: big black text on a bright box in the upper third, visible from the very
/// first frame (no fade in, so the thumbnail and first second show it), fades out at `end`.
fn hook_text(last: &str, out: &str, font: &str, end: f32) -> String {
    hook_text_look(last, out, font, end, 0)
}

/// How many caption looks there are (picked per video so the feed does not look templated).
pub const LOOKS: usize = 3;

/// (hook text colour, hook box colour, hook y) per look.
fn hook_style(look: usize) -> (&'static str, &'static str, &'static str) {
    match look % LOOKS {
        1 => ("black", "white@0.97", "h*0.30"),
        2 => ("white", "0xE8384F@0.95", "h*0.18"),
        _ => ("black", "0xFFE14D@0.97", "h*0.22"),
    }
}

fn hook_text_look(last: &str, out: &str, font: &str, end: f32, look: usize) -> String {
    let (ink, boxc, y) = hook_style(look);
    format!(
        "[{last}]drawtext=fontfile='{font}':expansion=none:textfile=line0.txt:fontsize=92:fontcolor={ink}:box=1:boxcolor={boxc}:boxborderw=30:line_spacing=16:text_align=center:x=(w-text_w)/2:y={y}:enable='between(t,0,{end:.2})':alpha='if(gt(t,{end:.2}-0.25),({end:.2}-t)/0.25,1)'[{out}];"
    )
}

/// The drawtext options for one caption line in a look (everything except timing).
fn caption_style(look: usize) -> &'static str {
    match look % LOOKS {
        // black text on a yellow box, lower middle
        1 => "fontsize=74:fontcolor=black:box=1:boxcolor=0xFFE14D@0.95:boxborderw=22:line_spacing=14:text_align=center:x=(w-text_w)/2:y=h*0.62",
        // white text on a dark box, upper middle
        2 => "fontsize=78:fontcolor=white:box=1:boxcolor=black@0.62:boxborderw=24:line_spacing=16:text_align=center:x=(w-text_w)/2:y=h*0.40",
        // white text with a black outline at the bottom (the original look)
        _ => "fontsize=80:fontcolor=white:borderw=5:bordercolor=black@0.85:line_spacing=18:text_align=center:x=(w-text_w)/2:y=h-400-text_h",
    }
}

/// Seconds one scene takes to melt into the next.
const SCENE_FADE: f32 = 0.5;

/// When each of the `footage` scenes starts. With one caption per shot (plus the hook and the
/// call to action) a scene changes when its sentence starts; otherwise the scenes share the
/// time equally. The hook stays on the first scene and the call to action on the last.
pub fn scene_starts(footage: usize, times: &[(f32, f32)], hook: bool, seconds: f32) -> Vec<f32> {
    let equal = || (0..footage).map(|i| seconds * i as f32 / footage as f32).collect::<Vec<f32>>();
    let skip = usize::from(hook);
    if footage < 2 || times.len() < footage + skip || times.len() > footage + skip + 1 {
        return equal();
    }
    let starts: Vec<f32> = (0..footage).map(|i| if i == 0 { 0.0 } else { times[i + skip].0 }).collect();
    let ends = starts.iter().skip(1).copied().chain(std::iter::once(seconds));
    // Every scene must be long enough to fade in and out.
    if starts.iter().zip(ends).all(|(a, b)| b - a >= SCENE_FADE * 2.0) { starts } else { equal() }
}

/// A caption line that gives a verdict gets its own colour: "Stronger ..." green, "Weak ..." yellow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineMark {
    Plain,
    Stronger,
    Weak,
}

/// The mark for one caption line (only the first word counts: "Weakness" is not "Weak").
pub fn line_mark(line: &str) -> LineMark {
    let first: String = line.trim().split_whitespace().next().unwrap_or("").chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    match first.as_str() {
        "stronger" => LineMark::Stronger,
        "weak" => LineMark::Weak,
        _ => LineMark::Plain,
    }
}

/// (text colour, box colour) for a verdict line.
fn mark_colors(mark: LineMark) -> Option<(&'static str, &'static str)> {
    match mark {
        LineMark::Stronger => Some(("white", "0x1E9E55@0.95")),
        LineMark::Weak => Some(("black", "0xFFD43B@0.97")),
        LineMark::Plain => None,
    }
}

/// The caption style of a look, with a coloured box for verdict lines (same place on screen).
fn marked_style(look: usize, mark: LineMark) -> String {
    let base = caption_style(look);
    match mark_colors(mark) {
        None => base.to_string(),
        Some((ink, boxc)) => {
            let y = base.rsplit(":y=").next().unwrap_or("h*0.62");
            format!("fontsize=76:fontcolor={ink}:box=1:boxcolor={boxc}:boxborderw=22:line_spacing=14:text_align=center:x=(w-text_w)/2:y={y}")
        }
    }
}

/// The 2 to 4 word topic shown in the top banner for the whole video, in capitals: a 2 to 4
/// word search keyword if there is one, else the first words of a keyword or the title (never
/// ending on a small word like "for"). None when nothing of 2+ words is found.
pub fn banner_topic(c: &VideoConcept) -> Option<String> {
    const SMALL: [&str; 12] = ["a", "an", "the", "for", "of", "to", "and", "or", "with", "in", "on", "your"];
    let words_of = |s: &str| -> Vec<String> {
        clean_text(s)
            .split(|ch: char| ch.is_whitespace() || ch == ':' || ch == '|')
            .map(|w| w.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '-' && ch != '\'').to_string())
            .filter(|w| !w.is_empty())
            .collect()
    };
    let candidates: Vec<Vec<String>> = c.keywords.iter().map(|k| words_of(k)).chain(std::iter::once(words_of(&c.title))).collect();
    let exact = candidates.iter().find(|w| (2..=4).contains(&w.len()));
    let picked: Vec<String> = match exact {
        Some(w) => w.clone(),
        None => candidates
            .iter()
            .filter(|w| w.len() > 4)
            .map(|w| {
                // "samplebrand 101 vs 202": a comparison keeps the word after "vs".
                if w[3].eq_ignore_ascii_case("vs") {
                    return w.iter().take(5).cloned().collect();
                }
                let small = |x: &String| SMALL.contains(&x.to_lowercase().as_str());
                let mut t: Vec<String> = w.iter().take(4).cloned().collect();
                // "korean sunscreen for oily skin" -> "korean sunscreen": stop at the first small word.
                if let Some(pos) = t.iter().skip(2).position(small) {
                    t.truncate(pos + 2);
                }
                while t.len() > 2 && SMALL.contains(&t.last().unwrap().to_lowercase().as_str()) {
                    t.pop();
                }
                t
            })
            .find(|t| t.len() >= 2 && !SMALL.contains(&t.last().unwrap().to_lowercase().as_str()))?,
    };
    Some(picked.join(" ").to_uppercase())
}

/// Adds the sticky top banner (banner.txt) over the finished picture `[out]` of a graph.
pub fn with_banner(graph: &str, font: &str) -> String {
    let body = graph.strip_suffix("[out]").unwrap_or(graph);
    format!(
        "{body}[nobanner];[nobanner]drawtext=fontfile='{font}':expansion=none:textfile=banner.txt:fontsize=50:fontcolor=black:box=1:boxcolor=white@0.92:boxborderw=18:x=(w-text_w)/2:y=96[out]"
    )
}

/// The branded "card" look: soft shop colours, dark text that slides up and fades,
/// a small label on top and the site + affiliate line at the bottom. Pure function (tested).
/// Input 0 is the gradient background.
pub fn build_card_graph(times: &[(f32, f32)], hook: bool, font: &str, ink: &str, accent: &str, marks: &[LineMark]) -> String {
    let mut g = String::from("[0:v]format=yuv420p[bg];");
    let mut last = "bg".to_string();
    for (i, &(a, b)) in times.iter().enumerate() {
        let out = format!("t{i}");
        if i == 0 && hook {
            g.push_str(&hook_text(&last, &out, font, b));
            last = out;
            continue;
        }
        let color = match mark_colors(marks.get(i).copied().unwrap_or(LineMark::Plain)) {
            Some((mink, boxc)) => format!("{mink}:box=1:boxcolor={boxc}:boxborderw=22"),
            None => ink.to_string(),
        };
        g.push_str(&format!(
            "[{last}]drawtext=fontfile='{font}':expansion=none:textfile=line{i}.txt:fontsize=92:fontcolor={color}:line_spacing=20:text_align=center:x=(w-text_w)/2:y=h-400-text_h+44*max(0\\,1-(t-{a:.2})/0.45):enable='between(t,{a:.2},{b:.2})':alpha='if(lt(t,{a:.2}+0.35),(t-{a:.2})/0.35,if(gt(t,{b:.2}-0.3),({b:.2}-t)/0.3,1))'[{out}];"
        ));
        last = out;
    }
    g.push_str(&format!(
        "[{last}]drawtext=fontfile='{font}':expansion=none:textfile=label.txt:fontsize=40:fontcolor={accent}:x=(w-text_w)/2:y=330,drawtext=fontfile='{font}':expansion=none:textfile=site.txt:fontsize=48:fontcolor={accent}:x=(w-text_w)/2:y=h-360,drawtext=fontfile='{font}':expansion=none:textfile=assoc.txt:fontsize=28:fontcolor={ink}@0.8:x=(w-text_w)/2:y=h-295[out]"
    ));
    g
}

/// Build the ffmpeg filter graph. Pure function (no I/O) so it can be unit-tested.
/// `footage` = how many downloaded clips are inputs 0..n; with 0 the background
/// is the generated gradient (input 0).
pub fn build_filter_graph(
    footage: usize,
    times: &[(f32, f32)],
    hook: bool,
    seconds: f32,
    font: &str,
    has_site: bool,
) -> String {
    build_filter_graph_look(footage, times, hook, seconds, font, has_site, 0, &[])
}

/// Like build_filter_graph with a caption look (0..LOOKS). Each shot is one calm scene that
/// melts into the next one (hard cuts and zoom jumps looked like flicking through photos).
/// `marks` colours verdict lines (index = caption line; missing = plain).
#[allow(clippy::too_many_arguments)]
pub fn build_filter_graph_look(
    footage: usize,
    times: &[(f32, f32)],
    hook: bool,
    seconds: f32,
    font: &str,
    has_site: bool,
    look: usize,
    marks: &[LineMark],
) -> String {
    let mut g = String::new();
    if footage > 0 {
        let starts = scene_starts(footage, times, hook, seconds);
        // A fade is centred on the moment the scene changes.
        let fade_at = |i: usize| starts[i] - SCENE_FADE / 2.0;
        for i in 0..footage {
            let from = if i == 0 { 0.0 } else { fade_at(i) };
            let to = if i + 1 < footage { fade_at(i + 1) + SCENE_FADE } else { seconds };
            g.push_str(&format!(
                "[{i}:v]scale=1080:1920:force_original_aspect_ratio=increase,crop=1080:1920,setsar=1,fps=30,trim=duration={:.2},setpts=PTS-STARTPTS,format=yuv420p,settb=AVTB[v{i}];",
                to - from
            ));
        }
        let mut scene = "v0".to_string();
        for i in 1..footage {
            g.push_str(&format!("[{scene}][v{i}]xfade=transition=fade:duration={SCENE_FADE}:offset={:.2}[x{i}];", fade_at(i)));
            scene = format!("x{i}");
        }
        g.push_str(&format!("[{scene}]eq=brightness=-0.06:saturation=1.12,format=yuv420p[bg];"));
    } else {
        g.push_str("[0:v]format=yuv420p[bg];");
    }

    let mut last = "bg".to_string();
    for (i, &(a, b)) in times.iter().enumerate() {
        let out = format!("t{i}");
        if i == 0 && hook {
            g.push_str(&hook_text_look(&last, &out, font, b, look));
            last = out;
            continue;
        }
        let style = marked_style(look, marks.get(i).copied().unwrap_or(LineMark::Plain));
        g.push_str(&format!(
            "[{last}]drawtext=fontfile='{font}':expansion=none:textfile=line{i}.txt:{style}:enable='between(t,{a:.2},{b:.2})':alpha='if(lt(t,{a:.2}+0.3),(t-{a:.2})/0.3,if(gt(t,{b:.2}-0.3),({b:.2}-t)/0.3,1))'[{out}];"
        ));
        last = out;
    }
    if has_site {
        g.push_str(&format!(
            "[{last}]drawtext=fontfile='{font}':expansion=none:textfile=site.txt:fontsize=44:fontcolor=white@0.9:borderw=3:bordercolor=black@0.7:x=(w-text_w)/2:y=h-360[site];[site]drawtext=fontfile='{font}':expansion=none:textfile=assoc.txt:fontsize=30:fontcolor=white@0.9:borderw=2:bordercolor=black@0.7:x=(w-text_w)/2:y=h-295[out]"
        ));
    } else {
        g.push_str(&format!("[{last}]null[out]"));
    }
    g
}

fn run_ffmpeg(ffmpeg: &Path, work: &Path, args: &[String]) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    quiet(&mut cmd)
        .current_dir(work)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("could not start ffmpeg: {}", e))?;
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
                let tail: String = err.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
                return Err(format!("ffmpeg failed ({}): {}", status, tail));
            }
            Ok(None) => {
                if started.elapsed() > FFMPEG_TIMEOUT {
                    let _ = child.kill();
                    return Err("ffmpeg took too long and was stopped".to_string());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) => return Err(format!("ffmpeg wait error: {}", e)),
        }
    }
}

// -----------------------------------------------------------------------------
// Pixabay stock footage (free API, free to use commercially)
// -----------------------------------------------------------------------------


// -----------------------------------------------------------------------------
// Sound: optional computer voice (VOICEOVER=1) and optional music (data/music)
// -----------------------------------------------------------------------------

/// Filter graph that mixes the voice lines and the music into `[aout]`.
/// `voices` = (ffmpeg input index, start time in ms). `pops` = times (s) of a short pop sound,
/// one per new caption (made with aevalsrc, no file needed). Returns None when there is no
/// voice or music to mix.
pub fn build_audio_graph(voices: &[(usize, u32)], music: Option<usize>, seconds: f32, pops: &[f32]) -> Option<String> {
    if voices.is_empty() && music.is_none() {
        return None;
    }
    let mut g = String::new();
    let mut labels: Vec<String> = Vec::new();
    for (k, (idx, ms)) in voices.iter().enumerate() {
        g.push_str(&format!("[{idx}:a]adelay={ms}|{ms},volume=1.5[v{k}];"));
    }
    if !voices.is_empty() {
        let ins: String = (0..voices.len()).map(|k| format!("[v{k}]")).collect();
        g.push_str(&format!("{ins}amix=inputs={}:normalize=0,aresample=44100,aformat=channel_layouts=stereo[voice];", voices.len()));
        if music.is_some() {
            // a copy of the voice steers the music ducking below
            // apad: the key never runs out, so the music keeps playing after the last line.
            g.push_str("[voice]asplit=2[vmain][vk0];[vk0]apad[vkey];");
            labels.push("[vmain]".to_string());
        } else {
            labels.push("[voice]".to_string());
        }
    }
    if let Some(m) = music {
        let fade_at = (seconds - 2.0).max(0.0);
        if voices.is_empty() {
            g.push_str(&format!("[{m}:a]volume=0.35,afade=t=out:st={fade_at:.1}:d=2[mus];"));
        } else {
            // Ducking (18 Dec 2026): music sits at 0.22 between lines and drops under the
            // voice while it speaks (was a flat 0.12 that sounded empty in the gaps).
            g.push_str(&format!(
                "[{m}:a]aresample=44100,aformat=channel_layouts=stereo,volume=0.22,afade=t=out:st={fade_at:.1}:d=2[mraw];[mraw][vkey]sidechaincompress=threshold=0.02:ratio=8:attack=20:release=400[mus];"
            ));
        }
        labels.push("[mus]".to_string());
    }
    let shown: Vec<f32> = pops.iter().copied().filter(|t| *t > 0.05 && *t < seconds).collect();
    for (k, t) in shown.iter().enumerate() {
        let ms = (t * 1000.0).round() as u32;
        if k + 1 == shown.len() && shown.len() >= 2 {
            // The last caption is the verdict / call to action: a soft bell "ding" instead of a pop.
            g.push_str(&format!(
                "aevalsrc=exprs='{DING}|{DING}':s=44100:d=0.7,adelay=delays={ms}:all=1[pop{k}];"
            ));
        } else {
            // 0.12 s pitch-drop "pop": a sine falling from ~2 kHz to 500 Hz with a fast fade.
            g.push_str(&format!(
                "aevalsrc=exprs='{POP}|{POP}':s=44100:d=0.12,adelay=delays={ms}:all=1[pop{k}];"
            ));
        }
        labels.push(format!("[pop{k}]"));
    }
    let ins: String = labels.concat();
    g.push_str(&format!(
        "{ins}amix=inputs={}:normalize=0:duration=longest,aformat=channel_layouts=stereo,aresample=44100[aout]",
        labels.len()
    ));
    Some(g)
}

/// The pop sound (aevalsrc expression, quiet so it never covers the voice).
const POP: &str = "0.3*sin(2*PI*t*(500+1500*exp(-50*t)))*exp(-30*t)";
/// The verdict ding: two bell partials (E6 + B6) with a slow fade.
const DING: &str = "0.18*(sin(2*PI*1318.5*t)+0.5*sin(2*PI*1975.5*t))*exp(-6*t)";

/// A random track for this shop from data/music/<shop>/ (made by `--cli make-music` or added by hand).
/// Older setup: a file named after the shop in data/music. Never uses the other shop's music.
fn pick_music(shop: &str) -> Option<PathBuf> {
    let own = crate::music::music_dir(shop).ok().map(|d| crate::music::tracks_in(&d)).unwrap_or_default();
    if !own.is_empty() {
        return Some(own[fastrand::usize(0..own.len())].clone());
    }
    let flat = crate::models::project_root().ok()?.join("data").join("music");
    crate::music::tracks_in(&flat)
        .into_iter()
        .find(|p| p.file_stem().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case(shop)).unwrap_or(false))
}

// -----------------------------------------------------------------------------
// Make one video
// -----------------------------------------------------------------------------

/// (gradient start, gradient end, text colour, accent colour)
fn palette(shop: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    if shop == "parent" {
        ("0xE6F0F8", "0xC9DFF1", "0x1F2D3D", "0xE27A1F")
    } else {
        ("0xF8E6DC", "0xEFC9B8", "0x3B2A2A", "0xB5655B")
    }
}

fn shop_label(shop: &str) -> &'static str {
    if shop == "parent" { "PARENT SHOP" } else { "BEAUTY SHOP" }
}

/// Real stock footage behind the text is off by default (the branded card look is
/// the default). Set VIDEO_FOOTAGE=1 to use Pixabay clips.
/// Stock footage is on unless VIDEO_FOOTAGE=0 (it still needs a Pixabay key).
/// Stock clips only for Parent Shop: for Skin Care they brought babies, pianos and other
/// unrelated subjects, so the beauty sample uses relevant imagery and the product photo.
fn want_footage_for(shop: &str) -> bool {
    shop != "beauty" && want_footage()
}

fn want_footage() -> bool {
    std::env::var("VIDEO_FOOTAGE").map(|v| v != "0").unwrap_or(true)
}

fn site_text(shop: &str) -> &'static str {
    if shop == "parent" { crate::models::SHOP_PARENT.domain() } else { crate::models::SHOP_BEAUTY.domain() }
}

/// `pre` = a ready plan and the folder holding its pictures (GitHub side); None = decide here.
pub async fn make_video(
    client: &Client,
    concept: &VideoConcept,
    pre: Option<(&[ShotVisual], &Path)>,
) -> Result<(VideoSource, PathBuf), String> {
    let mut opts = RenderOpts::default();
    opts.no_voice = !voiceover_enabled(std::env::var("VOICEOVER").ok().as_deref());
    make_video_opts(client, concept, pre, &opts).await
}

fn voiceover_enabled(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1") | Some("true"))
}

/// How one render differs from the shared video. `RenderOpts::default()` = the shared video
/// (YouTube, Facebook, Pinterest and the rest), exactly as before.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderOpts {
    pub min_seconds: f32,
    pub max_seconds: f32,
    /// Music only, no voice-over (the video is (min + max) / 2 seconds long).
    pub no_voice: bool,
    /// The sticky top topic banner.
    pub banner: bool,
    /// Skin Care: the page's product photo after the hook and at the end.
    pub product_photo: bool,
    /// (shot index, PNG path): pictures that replace that shot's background clip.
    pub stills: Vec<(usize, PathBuf)>,
}

impl Default for RenderOpts {
    fn default() -> Self {
        RenderOpts { min_seconds: VIDEO_SECONDS, max_seconds: MAX_SECONDS, no_voice: false, banner: true, product_photo: true, stills: vec![] }
    }
}

/// Video length: from the voice end (ms) with a short loop tail, kept inside the limits;
/// no voice = the middle of the limits.
fn video_seconds(opts: &RenderOpts, voice_end_ms: Option<u32>) -> f32 {
    match voice_end_ms {
        Some(ms) => (ms as f32 / 1000.0 + 0.6).max(opts.min_seconds).min(opts.max_seconds),
        None => (opts.min_seconds + opts.max_seconds) / 2.0,
    }
}

/// Same as `make_video`, with the differences in `opts` (short-form versions).
pub async fn make_video_opts(
    client: &Client,
    concept: &VideoConcept,
    pre: Option<(&[ShotVisual], &Path)>,
    opts: &RenderOpts,
) -> Result<(VideoSource, PathBuf), String> {
    let ffmpeg = find_ffmpeg().ok_or("ffmpeg not found. Install it with: winget install Gyan.FFmpeg")?;
    let font = find_font().ok_or("no usable Windows font found for captions")?;

    let out_dir = shop_assets_dir(&concept.shop).map_err(|e| e.to_string())?.join("clips");
    std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let out_name = format!("{}.mp4", concept.id);
    let out_path = out_dir.join(&out_name);

    // Short-form ids ("instagram-<id>", "tiktok-<id>") keep their whole id so two versions
    // never share a work folder; the shared video keeps its old 8-character folder.
    let short_id = concept.id.starts_with("instagram-") || concept.id.starts_with("tiktok-");
    let work_name = if short_id { concept.id.clone() } else { concept.id[..8.min(concept.id.len())].to_string() };
    let work = std::env::temp_dir().join(format!("sma-{}", work_name));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let result = async {
        // Captions -> text files (avoids every quoting problem inside ffmpeg filters).
        let lines = caption_lines(concept);
        if lines.is_empty() {
            return Err("concept has no text to show".to_string());
        }
        for (i, l) in lines.iter().enumerate() {
            std::fs::write(work.join(format!("line{}.txt", i)), wrap(l, 20)).map_err(|e| e.to_string())?;
        }
        std::fs::write(work.join("site.txt"), site_text(&concept.shop)).map_err(|e| e.to_string())?;
        std::fs::write(work.join("label.txt"), shop_label(&concept.shop)).map_err(|e| e.to_string())?;
        std::fs::write(work.join("assoc.txt"), "Affiliate links may earn us a commission.").map_err(|e| e.to_string())?;
        // Sticky top banner: the video's topic in 2 to 4 words, on screen the whole time.
        let banner = if opts.banner { banner_topic(concept) } else { None };
        if let Some(b) = &banner {
            std::fs::write(work.join("banner.txt"), b).map_err(|e| e.to_string())?;
        }
        let marks: Vec<LineMark> = lines.iter().map(|l| line_mark(l)).collect();
        // No AI text on the picture itself: every post's text carries
        // the AI disclosure instead (publish::with_ai_label / with_ai_label_last).

        // Background: one stock clip per shot if possible, else the gradient card look.
        let queries = footage_queries(concept);
        let mut clips: Vec<String> = Vec::new();
        let mut credits: Vec<crate::stock::StockClip> = Vec::new();
        let mut source = VideoSource::Cards;
        if let Some((plan, pics)) = pre {
            let (c, cr) = clips_from_plan(client, plan, pics, &work, &ffmpeg).await?;
            clips = c;
            credits = cr;
            source = VideoSource::AiPictures;
        } else if crate::comfy::enabled() && !concept.shots.is_empty() {
            let made = async {
                let plan = plan_visuals(client, concept, &work).await?;
                clips_from_plan(client, &plan, &work, &work, &ffmpeg).await
            };
            match made.await {
                Ok((c, cr)) => { clips = c; credits = cr; source = VideoSource::AiPictures; }
                Err(e) => crate::logger::warn(&format!("video: AI pictures failed ({}); trying stock clips", e)),
            }
        }
        // No GPU here (GitHub, or Kaggle late): free Z-Image Space pictures before stock clips.
        if clips.is_empty() && !concept.shots.is_empty() && crate::hf_space::enabled() {
            let made = async {
                let (plan, jobs) = plan_pictures(client, concept).await;
                crate::hf_space::draw_all(client, &jobs, &work).await?;
                clips_from_plan(client, &plan, &work, &work, &ffmpeg).await
            };
            match made.await {
                Ok((c, cr)) => {
                    crate::logger::info("video: pictures from the free Z-Image Space");
                    clips = c; credits = cr; source = VideoSource::AiPictures;
                }
                Err(e) => crate::logger::warn(&format!("video: Z-Image Space failed ({}); trying stock clips", e)),
            }
        }
        if clips.is_empty() && want_footage_for(&concept.shop) && has_stock_key() {
            match crate::stock::clips_for_shots(client, &queries, &concept.shop, &work).await {
                Ok((c, cr)) => { clips = c; credits = cr; source = VideoSource::Stock; }
                Err(e) => crate::logger::warn(&format!("video: stock footage unavailable ({}); using text cards", e)),
            }
        }

        if let Some(path) = product_opening(concept) {
            let ffmpeg = ffmpeg.clone();
            let name = "product-opening.mp4";
            let output = work.join(name);
            let prepared = tokio::task::spawn_blocking(move || {
                crate::comfy::motion_to_clip(&ffmpeg, &path, &output, 8.0)
            })
            .await;
            match prepared {
                Ok(Ok(())) => {
                    if let Some(first) = clips.first_mut() {
                        *first = name.into();
                    } else {
                        clips.push(name.into());
                    }
                    source = VideoSource::ProductOpening;
                }
                Ok(Err(error)) => crate::logger::warn(&format!("video: original product opening unavailable: {error}")),
                Err(error) => crate::logger::warn(&format!("video: original product opening failed: {error}")),
            }
        }

        // Skin Care: show the real product (the page's official photo) right after the hook
        // and again at the end, so viewers see exactly what the video talks about.
        if opts.product_photo && concept.shop == "beauty" && !compares_products(concept) && !matches!(source, VideoSource::ProductOpening) && clips.len() >= 2 {
            match product_photo_clip(client, concept, &work, &ffmpeg).await {
                Ok(name) => {
                    clips[1] = name.clone();
                    let n = clips.len();
                    if n >= 4 {
                        clips[n - 1] = name;
                    }
                }
                Err(e) => crate::logger::warn(&format!("video: no product photo ({e}); AI pictures only")),
            }
        }

        // Short-form pictures (flat-lay, split screen) replace their shot's background.
        if !opts.stills.is_empty() {
            let from_empty = clips.is_empty();
            for (idx, png) in &opts.stills {
                if !from_empty && *idx >= clips.len() {
                    continue;
                }
                let name = format!("still{}.mp4", idx);
                let (ff, p, out, style) = (ffmpeg.clone(), png.clone(), work.join(&name), *idx);
                let made = tokio::task::spawn_blocking(move || crate::comfy::picture_to_clip(&ff, &p, &out, 10.0, style))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
                match made {
                    Ok(()) if from_empty => clips.push(name),
                    Ok(()) => clips[*idx] = name,
                    Err(e) => crate::logger::warn(&format!("video: still for shot {} failed ({e})", idx + 1)),
                }
            }
        }

        // Voice length decides the video duration when enabled; otherwise use local music.
        let (voice_clips, voice_starts, seconds) = if opts.no_voice {
            if pick_music(&concept.shop).is_none() {
                // Generate local audio so a clean clone can render with no external voice service.
                crate::music::make_all(60.0)?;
            }
            if pick_music(&concept.shop).is_none() {
                return Err("no music track for a no-voice video".to_string());
            }
            let seconds = video_seconds(opts, None);
            crate::logger::info(&format!("video: no voice (music only), {} lines, {:.1} s", lines.len(), seconds));
            (Vec::new(), Vec::new(), seconds)
        } else {
            let spoken = spoken_lines(concept);
            let (voice_clips, engine) = {
                let w = work.clone();
                let shop = concept.shop.clone();
                let said = spoken.clone();
                let seed = concept.id.clone();
                tokio::task::spawn_blocking(move || crate::voice::speak_lines(&w, &said, &shop, &seed))
                    .await
                    .map_err(|e| e.to_string())??
            };
            // Voice starts at once (100 ms): the first second must already say the hook.
            let (voice_starts, voice_end_ms) = crate::voice::sequence(&voice_clips, 100, 250);
            // Short tail so the end flows back into the hook when the Short loops.
            let seconds = video_seconds(opts, Some(voice_end_ms));
            if voice_end_ms as f32 / 1000.0 > opts.max_seconds {
                return Err(format!("voice-over is {:.0} s, longer than {} s", voice_end_ms as f32 / 1000.0, opts.max_seconds));
            }
            crate::logger::info(&format!("video: {} voice, {} lines, {:.1} s", engine, voice_clips.len(), seconds));
            (voice_clips, voice_starts, seconds)
        };

        let (c0, c1, ink, accent) = palette(&concept.shop);
        let times = caption_times(lines.len(), seconds, &voice_starts);
        let hook = !concept.hook.trim().is_empty();
        if hook {
            // The hook box is narrower: wrap it a little tighter.
            std::fs::write(work.join("line0.txt"), wrap(&lines[0], 18)).map_err(|e| e.to_string())?;
        }
        let mut graph = if clips.is_empty() {
            build_card_graph(&times, hook, &font, ink, accent, &marks)
        } else {
            let look = crate::models::pick_index(&concept.id, "look", LOOKS);
            crate::logger::info(&format!("video: caption look {}", look));
            build_filter_graph_look(clips.len(), &times, hook, seconds, &font, true, look, &marks)
        };
        if banner.is_some() {
            graph = with_banner(&graph, &font);
        }

        let music_file = pick_music(&concept.shop);

        let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
        if clips.is_empty() {
            args.extend(["-f".into(), "lavfi".into(), "-i".into(),
                format!("gradients=s=1080x1920:r=30:c0={}:c1={}:speed=0.015:d={}", c0, c1, seconds)]);
        } else {
            for c in &clips {
                args.extend(["-stream_loop".into(), "-1".into(), "-i".into(), c.clone()]);
            }
        }
        let mut next_input = if clips.is_empty() { 1 } else { clips.len() };
        let mut voice_slots: Vec<(usize, u32)> = Vec::new();
        for (clip, start) in voice_clips.iter().zip(voice_starts.iter()) {
            args.extend(["-i".into(), clip.file.clone()]);
            voice_slots.push((next_input, *start));
            next_input += 1;
        }
        let mut music_idx: Option<usize> = None;
        if let Some(m) = &music_file {
            args.extend(["-stream_loop".into(), "-1".into(), "-i".into(), m.to_string_lossy().to_string()]);
            music_idx = Some(next_input);
            next_input += 1;
        }
        let silent_idx = next_input;
        args.extend(["-f".into(), "lavfi".into(), "-i".into(), "anullsrc=r=44100:cl=stereo".into()]);
        let pops: Vec<f32> = times.iter().map(|(a, _)| *a).collect();
        let audio_map = match build_audio_graph(&voice_slots, music_idx, seconds, &pops) {
            Some(a) => {
                graph = format!("{};{}", graph, a);
                "[aout]".to_string()
            }
            None => format!("{}:a", silent_idx),
        };
        args.extend([
            "-filter_complex".into(), graph.clone(),
            "-map".into(), "[out]".into(),
            "-map".into(), audio_map,
            "-t".into(), format!("{:.2}", seconds),
            "-c:v".into(), "libx264".into(), "-preset".into(), "veryfast".into(), "-crf".into(), "23".into(),
            "-pix_fmt".into(), "yuv420p".into(), "-r".into(), "30".into(),
            "-c:a".into(), "aac".into(), "-b:a".into(), "160k".into(),
            "-movflags".into(), "+faststart".into(),
            "-y".into(), out_path.to_string_lossy().to_string(),
        ]);

        if std::env::var("SMA_DEBUG_FFMPEG").is_ok() {
            eprintln!("ffmpeg {:?}", args);
        }
        let ff = ffmpeg.clone();
        let w = work.clone();
        let a = args.clone();
        tokio::task::spawn_blocking(move || run_ffmpeg(&ff, &w, &a))
            .await
            .map_err(|e| e.to_string())??;

        let size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
        if size < 100_000 {
            return Err(format!("video file is too small ({} bytes); something went wrong", size));
        }
        if !credits.is_empty() {
            crate::stock::save_credits(&out_path, &credits);
        }
        // Quality gate: the finished file must really have sound.
        match mean_volume_db(&ffmpeg, &out_path) {
            Some(db) if db > -45.0 => {}
            Some(db) => return Err(format!("video is silent (mean volume {:.1} dB)", db)),
            None => return Err("video has no sound track".to_string()),
        }
        Ok((source, out_path.clone()))
    }
    .await;

    let _ = std::fs::remove_dir_all(&work);
    if result.is_err() {
        let _ = std::fs::remove_file(&out_path);
    }
    result
}

/// Make one video for a concept and return its path (no job is saved; for testing).
pub fn sample_video(concept: &VideoConcept) -> Result<PathBuf, String> {
    let client = crate::runtime::http_client();
    let r = crate::runtime::block_on(make_video(&client, concept, None)).map(|(_, p)| p);
    crate::comfy::stop();
    r
}

/// One visual per shot: a stock clip when it clearly matches (3+ search words in its tags),
/// otherwise a realistic AI picture with a gentle move. Returns clip files in `work` + stock credits.
/// What one shot shows: a stock clip (found on the laptop, downloaded again where the
/// video is made) or an AI picture file saved next to the plan.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct ShotVisual {
    #[serde(default)]
    pub stock: Option<crate::stock::StockClip>,
    #[serde(default)]
    pub picture: Option<String>,
    /// Optional Wan 2.2 moving clip made from the picture (pic{i}.mp4, laptop GPU only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion: Option<String>,
}

/// Files a shot needs next to its plan (picture and, if any, its moving clip).
pub fn shot_files(v: &ShotVisual) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    if let Some(p) = &v.picture { out.push((p.clone(), "image/png")); }
    if let Some(m) = &v.motion { out.push((m.clone(), "video/mp4")); }
    out
}

/// Laptop side (needs the GPU): pick a strong stock clip for each shot, else make a
/// Z-Image picture into `dir` as pic{i}.png.
pub async fn plan_visuals(client: &Client, concept: &VideoConcept, dir: &Path) -> Result<Vec<ShotVisual>, String> {
    let (plan, pictures) = plan_pictures(client, concept).await;
    if !pictures.is_empty() {
        crate::comfy::ensure_running(client).await?;
    }
    // One slow or failed picture must not throw the others away: a shot whose picture
    // failed reuses an earlier good picture (it gets a different camera move). After the
    // first failure the GPU is clearly struggling, so no more pictures are tried.
    let mut done: Vec<String> = Vec::new();
    let mut failed = false;
    for p in &pictures {
        if !failed {
            match crate::comfy::make_picture(client, &p.prompt, p.seed, &dir.join(&p.name)).await {
                Ok(()) => { done.push(p.name.clone()); continue; }
                Err(e) => {
                    crate::logger::warn(&format!("video: picture {} failed ({}); reusing earlier pictures", p.name, e));
                    failed = true;
                }
            }
        }
        if done.is_empty() {
            return Err("the first AI picture failed".into());
        }
        let idx = pictures.iter().position(|x| x.name == p.name).unwrap_or(0);
        let src = dir.join(&done[idx % done.len()]);
        std::fs::copy(&src, dir.join(&p.name)).map_err(|e| e.to_string())?;
    }
    let mut plan = plan;
    add_motion(client, concept, &mut plan, dir, &pictures).await;
    Ok(plan)
}

/// Turn the first WAN_SHOTS AI pictures into real moving clips with Wan 2.2 (all of them with
/// the fast model, else 1). A failure only logs a warning: the shot keeps its still picture
/// with a camera move.
async fn add_motion(client: &Client, concept: &VideoConcept, plan: &mut [ShotVisual], dir: &Path, pictures: &[PictureJob]) {
    if !crate::comfy::wan_enabled() {
        return;
    }
    let want: usize = std::env::var("WAN_SHOTS").ok().and_then(|v| v.parse().ok())
        .unwrap_or(if crate::comfy::wan_turbo() { usize::MAX } else { 1 });
    let shots = plan.len();
    let mut made = 0;
    for (i, v) in plan.iter_mut().enumerate() {
        if made >= want {
            break;
        }
        // These scenes show the page's product photo instead (see make_video_opts).
        if concept.shop == "beauty" && !compares_products(concept) && (i == 1 || (i + 1 == shots && shots >= 4)) {
            continue;
        }
        let Some(pic) = v.picture.clone() else { continue };
        let Some(job) = pictures.iter().find(|p| p.name == pic) else { continue };
        let subject = concept.shots.get(i).map(|s| s.image_prompt.clone()).unwrap_or_default();
        let name = pic.replace(".png", ".mp4");
        crate::comfy::free_memory(client).await;
        match crate::comfy::make_motion(client, &dir.join(&pic), &subject, job.seed, &dir.join(&name)).await {
            Ok(()) => { v.motion = Some(name); made += 1; }
            Err(e) => {
                crate::logger::warn(&format!("video: Wan motion for {} failed ({}); keeping the still picture", pic, e));
                break;
            }
        }
    }
}

/// One AI picture still to be drawn: file name in the plan, full prompt, seed.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct PictureJob {
    pub name: String,
    pub prompt: String,
    pub seed: u64,
    pub width: u32,
    pub height: u32,
}

/// Decide each shot's visual without drawing anything: a strong stock clip, or a picture
/// (name pic{i}.png) whose prompt is returned so any GPU (laptop or Kaggle) can draw it.
pub async fn plan_pictures(client: &Client, concept: &VideoConcept) -> (Vec<ShotVisual>, Vec<PictureJob>) {
    let queries = footage_queries(concept);
    let strong = if want_footage_for(&concept.shop) && has_stock_key() {
        crate::stock::strong_clips(client, &queries, &concept.shop, 3).await
    } else {
        vec![None; queries.len()]
    };
    let seed_base = fastrand::u64(1..1_000_000_000);
    let mut plan = Vec::new();
    let mut pictures = Vec::new();
    for (i, shot) in concept.shots.iter().enumerate() {
        if let Some(Some((clip, _))) = strong.get(i) {
            plan.push(ShotVisual { stock: Some(clip.clone()), picture: None, motion: None });
        } else {
            let subject = if shot.image_prompt.trim().is_empty() { &shot.footage_query } else { &shot.image_prompt };
            let name = format!("pic{}.png", i);
            pictures.push(PictureJob {
                name: name.clone(),
                prompt: crate::comfy::photo_prompt(&clean_text(subject), &concept.shop),
                seed: seed_base + i as u64,
                width: 768,
                height: 1344,
            });
            plan.push(ShotVisual { stock: None, picture: Some(name), motion: None });
        }
    }
    (plan, pictures)
}

/// Any machine: turn a plan into clip{i}.mp4 files in `work`. Pictures are read from `pics`.
pub async fn clips_from_plan(
    client: &Client,
    plan: &[ShotVisual],
    pics: &Path,
    work: &Path,
    ffmpeg: &Path,
) -> Result<(Vec<String>, Vec<crate::stock::StockClip>), String> {
    if plan.is_empty() {
        return Err("plan has no shots".into());
    }
    let mut names = Vec::new();
    let mut credits = Vec::new();
    for (i, v) in plan.iter().enumerate() {
        let name = format!("clip{}.mp4", i);
        if let Some(clip) = &v.stock {
            let file = crate::stock::fetch_clip_file(client, clip).await?;
            std::fs::copy(&file, work.join(&name)).map_err(|e| e.to_string())?;
            credits.push(clip.clone());
        } else if let Some(m) = v.motion.as_ref().filter(|m| pics.join(m).exists()) {
            let (ff, src, out) = (ffmpeg.to_path_buf(), pics.join(m), work.join(&name));
            tokio::task::spawn_blocking(move || crate::comfy::ai_motion_to_clip(&ff, &src, &out))
                .await
                .map_err(|e| e.to_string())??;
        } else if let Some(pic) = &v.picture {
            let (ff, p, out) = (ffmpeg.to_path_buf(), pics.join(pic), work.join(&name));
            tokio::task::spawn_blocking(move || crate::comfy::picture_to_clip(&ff, &p, &out, 10.0, i))
                .await
                .map_err(|e| e.to_string())??;
        } else {
            return Err(format!("shot {} has neither a clip nor a picture", i + 1));
        }
        names.push(name);
    }
    Ok((names, credits))
}

// -----------------------------------------------------------------------------
// Pipeline step
// -----------------------------------------------------------------------------

/// Make a video for every concept of today that does not have one yet.
/// Failures are saved (status "failed" + reason) and retried up to MAX_ATTEMPTS.
pub fn generate_videos_daily_inner(state: &PipelineState) -> Result<Vec<VideoJob>, String> {
    crate::stock::prune_clip_cache();
    let concepts = load_concepts_for_today().map_err(|e| e.to_string())?;
    if concepts.is_empty() {
        return Err("No concepts yet - run research first".to_string());
    }
    let existing = load_video_jobs_today().map_err(|e| e.to_string())?;
    let client = crate::runtime::http_client();
    let mut produced: Vec<VideoJob> = Vec::new();

    for concept in concepts.iter() {
        if existing.iter().any(|j| j.concept_id == concept.id && j.status == "complete") {
            continue;
        }
        let failed = existing.iter().filter(|j| j.concept_id == concept.id && j.status == "failed").count();
        if failed >= MAX_ATTEMPTS {
            continue;
        }

        let mut job = VideoJob::new(&concept.id, &concept.shop, VideoSource::Cards, &concept.title);
        job.status = "generating".to_string();
        save_video_jobs(&[job.clone()]).map_err(|e| e.to_string())?;
        crate::logger::info(&format!("video: making '{}' ({})", concept.title, concept.shop));

        match crate::runtime::block_on(make_video(&client, concept, None)) {
            Ok((source, path)) => {
                job.source = source;
                job.output_path = path.to_string_lossy().to_string();
                job.status = "complete".to_string();
                crate::logger::info(&format!("video: done -> {}", job.output_path));
            }
            Err(e) => {
                crate::logger::error(&format!("video: failed for '{}': {}", concept.title, e));
                job.status = "failed".to_string();
                job.error = Some(e);
            }
        }
        save_video_jobs(&[job.clone()]).map_err(|e| e.to_string())?;
        produced.push(job);
    }

    if let Ok(mut inner) = state.inner.lock() {
        inner.system.videos_today = crate::models::ready_video_count_today().unwrap_or(0);
    }
    if let Ok(mut vs) = state.video.lock() {
        vs.last_generation = Some(chrono::Utc::now().to_rfc3339());
    }

    crate::comfy::stop(); // free the GPU and memory until the next batch
    if !produced.is_empty() && produced.iter().all(|j| j.status == "failed") {
        let why = produced[0].error.clone().unwrap_or_default();
        return Err(format!("all {} video(s) failed: {}", produced.len(), why));
    }
    Ok(produced)
}

/// True when some concept of today still needs a video it could get.
pub fn video_work_pending() -> bool {
    let concepts = load_concepts_for_today().unwrap_or_default();
    if concepts.is_empty() {
        return false;
    }
    let jobs = load_video_jobs_today().unwrap_or_default();
    concepts.iter().any(|c| {
        let done = jobs.iter().any(|j| j.concept_id == c.id && (j.status == "complete" || j.status == "generating"));
        let fails = jobs.iter().filter(|j| j.concept_id == c.id && j.status == "failed").count();
        !done && fails < MAX_ATTEMPTS
    })
}

// -----------------------------------------------------------------------------
// Tauri commands (long work runs off the UI thread, so the window never freezes)
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_product_photo_from_page() {
        let html = r#"<meta property="og:image" content="https://x.com/a.jpg?w=1&amp;h=2" />"#;
        assert_eq!(og_image(html).as_deref(), Some("https://x.com/a.jpg?w=1&h=2"));
        assert_eq!(og_image(r#"<meta property="og:image" content="https://s/brand/og.png">"#), None);
        assert!(!want_footage_for("beauty"));
    }

    #[test]
    fn wrap_breaks_long_lines() {
        let w = wrap("one two three four five six seven", 10);
        assert!(w.lines().all(|l| l.len() <= 10), "{}", w);
        assert!(w.contains('\n'));
    }

    #[test]
    fn clean_text_removes_emoji_and_fixes_quotes() {
        assert_eq!(clean_text("Glow \u{2728} up \u{2019}now\u{2019}"), "Glow  up 'now'");
    }

    #[test]
    fn graph_has_one_drawtext_per_line_and_output() {
        let t4 = caption_times(4, 20.0, &[]);
        let g = build_filter_graph(0, &t4, true, 20.0, "C\\:/Windows/Fonts/arialbd.ttf", true);
        assert_eq!(g.matches("textfile=line").count(), 4);
        assert!(g.contains("textfile=line0.txt:fontsize=92:fontcolor=black:box=1"), "hook gets the big box");
        assert!(g.contains("between(t,0,5.00)"), "hook shows from frame 0");
        assert!(g.ends_with("[out]"));
        assert!(g.contains("textfile=assoc.txt"), "footage videos must keep the Amazon disclosure");
        assert!(!g.contains("textfile=ai.txt"), "the AI label goes in the post text, not on the video");
        let g2 = build_filter_graph(3, &caption_times(3, 20.0, &[]), false, 20.0, "f", false);
        assert_eq!(g2.matches("xfade=transition=fade").count(), 2, "scenes melt into each other: {g2}");
        assert!(!g2.contains("concat=") && !g2.contains("scale=1242:2208"), "no hard cuts or zoom jumps");
        assert!(g2.ends_with("[out]"));
    }

    #[test]
    fn every_look_builds_a_full_graph() {
        let t = caption_times(4, 18.0, &[]);
        for look in 0..LOOKS {
            let g = build_filter_graph_look(4, &t, true, 18.0, "f", true, look, &[]);
            assert_eq!(g.matches("textfile=line").count(), 4, "look {look}");
            assert!(g.contains("textfile=assoc.txt") && g.ends_with("[out]"), "look {look}");
        }
    }

    #[test]
    fn scenes_change_with_the_voice() {
        // hook, three shots, call to action
        let t = caption_times(5, 20.0, &[100, 3000, 7000, 11000, 16000]);
        assert_eq!(scene_starts(3, &t, true, 20.0), vec![0.0, 7.0, 11.0]);
        // no call to action, no hook
        assert_eq!(scene_starts(3, &caption_times(3, 20.0, &[100, 5000, 9000]), false, 20.0), vec![0.0, 5.0, 9.0]);
        // captions that do not match the scenes, or a scene too short to fade: equal parts
        assert_eq!(scene_starts(2, &t, true, 20.0), vec![0.0, 10.0]);
        assert_eq!(scene_starts(2, &caption_times(3, 20.0, &[100, 5000, 19500]), true, 20.0), vec![0.0, 10.0]);
        // the parts and fades add up to the whole video
        let g = build_filter_graph(3, &t, true, 20.0, "f", false);
        assert!(g.contains("trim=duration=7.25") && g.contains("trim=duration=4.50") && g.contains("trim=duration=9.25"), "{g}");
        assert!(g.contains("offset=6.75") && g.contains("offset=10.75"), "{g}");
    }

    #[test]
    fn verdict_lines_get_green_and_yellow_boxes() {
        assert_eq!(line_mark("Stronger: centella calms"), LineMark::Stronger);
        assert_eq!(line_mark("  weak. Pads alone"), LineMark::Weak);
        assert_eq!(line_mark("Weakness is normal"), LineMark::Plain);
        assert_eq!(line_mark("Your toner is fine"), LineMark::Plain);
        let t = caption_times(3, 15.0, &[]);
        let marks = [LineMark::Plain, LineMark::Stronger, LineMark::Weak];
        for look in 0..LOOKS {
            let g = build_filter_graph_look(2, &t, true, 15.0, "f", true, look, &marks);
            assert!(g.contains("textfile=line1.txt:fontsize=76:fontcolor=white:box=1:boxcolor=0x1E9E55"), "look {look}: {g}");
            assert!(g.contains("textfile=line2.txt:fontsize=76:fontcolor=black:box=1:boxcolor=0xFFD43B"), "look {look}");
        }
        let c = build_card_graph(&t, false, "f", "0x111111", "0x222222", &marks);
        assert!(c.contains("textfile=line0.txt:fontsize=92:fontcolor=0x111111:line"));
        assert!(c.contains("line1.txt:fontsize=92:fontcolor=white:box=1:boxcolor=0x1E9E55"));
        assert!(c.contains("line2.txt:fontsize=92:fontcolor=black:box=1:boxcolor=0xFFD43B"));
    }

    #[test]
    fn comparisons_do_not_use_the_one_page_photo() {
        let mut c = VideoConcept::new("beauty");
        c.title = "Which Cream Fits Your Skin?".into();
        c.target_path = "/guides/samplebrand-101-vs-202-cream".into();
        assert!(compares_products(&c));
        c.target_path = "/products/samplebrand-101-cream".into();
        assert!(!compares_products(&c));
        c.title = "SampleBrand 101 vs 202".into();
        assert!(compares_products(&c));
    }

    #[test]
    fn banner_shows_a_short_topic_all_video() {
        let mut c = VideoConcept::new("beauty");
        c.title = "The Sunscreen Mistake Ruining Your Skin Care".into();
        c.keywords = vec!["sunscreen".into(), "korean sunscreen for oily skin under makeup".into(), "korean sunscreen pilling".into()];
        assert_eq!(banner_topic(&c).as_deref(), Some("KOREAN SUNSCREEN PILLING"), "a 2-4 word keyword wins");
        c.keywords = vec!["korean sunscreen for oily skin under makeup".into()];
        assert_eq!(banner_topic(&c).as_deref(), Some("KOREAN SUNSCREEN"), "never ends on 'for'");
        c.keywords = vec!["samplebrand 101 vs 202".into()];
        assert_eq!(banner_topic(&c).as_deref(), Some("SAMPLEBRAND 101 VS 202"), "never ends on 'vs'");
        c.keywords.clear();
        assert_eq!(banner_topic(&c).as_deref(), Some("THE SUNSCREEN MISTAKE RUINING"));
        c.title = "Serum".into();
        assert_eq!(banner_topic(&c), None);
        let g = with_banner(&build_filter_graph(2, &caption_times(2, 15.0, &[]), true, 15.0, "f", true), "f");
        assert!(g.contains("[nobanner];[nobanner]drawtext=") && g.contains("textfile=banner.txt"));
        let banner_part = g.split("textfile=banner.txt").nth(1).unwrap();
        assert!(!banner_part.contains("enable="), "the banner stays on the whole video");
        assert!(g.ends_with("[out]") && g.matches("[out]").count() == 1, "{g}");
    }

    #[test]
    fn captions_follow_the_voice() {
        let t = caption_times(3, 12.0, &[100, 2100, 6100]);
        assert_eq!(t, vec![(0.0, 2.1), (2.1, 6.1), (6.1, 12.0)]);
        // different count of voice clips -> equal slots
        assert_eq!(caption_times(2, 10.0, &[0]), vec![(0.0, 5.0), (5.0, 10.0)]);
    }

    #[test]
    fn card_graph_has_text_and_bottom_lines() {
        let g = build_card_graph(&caption_times(4, 20.0, &[]), true, "f", "0x111111", "0x222222", &[]);
        assert_eq!(g.matches("textfile=line").count(), 4);
        assert!(g.contains("textfile=label.txt") && g.contains("textfile=assoc.txt"));
        assert!(g.ends_with("[out]"));
    }

    #[test]
    fn voice_says_hook_shots_and_cta() {
        let mut c = VideoConcept::new("beauty");
        c.hook = "Dry skin?".into();
        c.shots = vec![
            crate::models::Shot { voice: "Use a gentle cleanser.".into(), on_screen: "Gentle".into(), footage_query: "face".into(), ..Default::default() },
            crate::models::Shot { voice: "Then a rich cream.".into(), on_screen: "Cream".into(), footage_query: "cream".into(), ..Default::default() },
        ];
        c.cta = "Full routine on our site.".into();
        assert_eq!(spoken_lines(&c), vec!["Dry skin?", "Use a gentle cleanser.", "Then a rich cream.", "Full routine on our site."]);
        // Old ideas without shots: speak the on-screen lines.
        let mut old = VideoConcept::new("beauty");
        old.hook = "Hi".into();
        old.script_lines = vec!["One".into()];
        assert_eq!(spoken_lines(&old), vec!["Hi", "One"]);
    }

    #[test]
    fn shared_beauty_video_has_no_platform_specific_link_instruction() {
        let mut concept = VideoConcept::new("beauty");
        concept.hook = "Example Mask: how long does it stay on?".into();
        concept.shots.push(crate::models::Shot {
            voice: "Start by checking the wear time on the box.".into(),
            on_screen: "Check the wear time".into(),
            ..Default::default()
        });
        assert_eq!(beauty_cta("Find the Example Mask four-pack."), "Find the Example Mask four-pack.");
        concept.cta = "Link in the comments.".into();
        let expected = "Find the full guide on Beauty Shop.";
        assert_eq!(spoken_lines(&concept).last().unwrap(), expected);
        assert_eq!(caption_lines(&concept).last().unwrap(), expected);
        concept.shop = "parent".into();
        assert_eq!(spoken_lines(&concept).last().unwrap(), &concept.cta);
    }

    #[test]
    fn reads_loudness_from_ffmpeg_log() {
        let log = "[Parsed_volumedetect_0 @ 0x1] n_samples: 100
[Parsed_volumedetect_0 @ 0x1] mean_volume: -23.4 dB
";
        assert_eq!(parse_mean_volume(log), Some(-23.4));
        assert_eq!(parse_mean_volume("no audio here"), None);
    }

    #[test]
    fn one_stock_search_per_shot() {
        let mut c = VideoConcept::new("parent");
        assert_eq!(footage_queries(&c), vec!["baby toddler family"; 3]);
        c.shots = vec![
            crate::models::Shot { voice: "v".into(), on_screen: "o".into(), footage_query: "baby gate".into(), ..Default::default() },
            crate::models::Shot { voice: "v".into(), on_screen: "o".into(), footage_query: "toddler stairs".into(), ..Default::default() },
        ];
        assert_eq!(footage_queries(&c), vec!["baby gate", "toddler stairs"]);
    }

    #[test]
    fn caption_lines_fall_back_to_title() {
        let mut c = VideoConcept::new("beauty");
        c.title = "Skin care in 3 steps".into();
        assert_eq!(caption_lines(&c), vec!["Skin care in 3 steps".to_string()]);
    }

    #[test]
    fn audio_graph_mixes_voice_and_music() {
        assert!(build_audio_graph(&[], None, 20.0, &[]).is_none());
        let g = build_audio_graph(&[(1, 400), (2, 5400)], Some(3), 20.0, &[0.0, 5.4, 30.0]).unwrap();
        // one pop per new caption: none at frame 0 or after the end
        assert_eq!(g.matches("aevalsrc=").count(), 1, "{g}");
        assert!(g.contains("adelay=delays=5400:all=1[pop0];") && g.contains("[vmain][mus][pop0]amix=inputs=3"), "{g}");
        assert!(g.contains("[1:a]adelay=400|400"));
        assert!(g.contains("[2:a]adelay=5400|5400"));
        // music ducks under the voice
        assert!(g.contains("[voice]asplit=2[vmain][vk0];[vk0]apad[vkey]") && g.contains("[mraw][vkey]sidechaincompress"), "{g}");
        // the last caption gets the ding, earlier ones the pop
        let d = build_audio_graph(&[(1, 0)], None, 20.0, &[0.0, 3.0, 9.0]).unwrap();
        assert!(d.contains(&format!("exprs='{POP}|{POP}':s=44100:d=0.12,adelay=delays=3000")), "{d}");
        assert!(d.contains(&format!("exprs='{DING}|{DING}':s=44100:d=0.7,adelay=delays=9000")), "{d}");
        assert!(g.ends_with("[aout]"));
        let m = build_audio_graph(&[], Some(1), 20.0, &[]).unwrap();
        assert!(m.contains("volume=0.35") && m.contains("amix=inputs=1"));
    }

    #[test]
    fn dashes_are_kept_as_hyphens() {
        assert_eq!(clean_text("Mess\u{2011}free \u{2014} fast"), "Mess-free - fast");
    }

    /// Manual check: `cargo test render_sample -- --ignored --nocapture` makes one real video.
    #[test]
    #[ignore]
    fn render_sample() {
        let mut c = crate::models::VideoConcept::new("beauty");
        c.title = "Winter Dry Skin Rescue".to_string();
        c.hook = "Dry skin this winter?".to_string();
        c.script_lines = vec!["Swap foam cleanser for a gentle one".into(), "Layer a hydrating toner".into(), "Seal in with a rich cream".into(), "Glow all winter".into()];
        let client = crate::runtime::http_client();
        let r = crate::runtime::block_on(make_video(&client, &c, None));
        println!("RESULT: {:?}", r);
        assert!(r.is_ok());
    }
}

/// Render the Instagram Reel / TikTok version `sf` of concept `c` to its own mp4 and
/// return the path. The shared video (make_video) is not touched.
#[allow(dead_code)]
pub async fn make_short_video(client: &Client, c: &VideoConcept, sf: &crate::models::ShortForm) -> Result<PathBuf, String> {
    let f = crate::shortform::rules::format(&sf.platform, &sf.format)
        .ok_or_else(|| format!("unknown {} format '{}'", sf.platform, sf.format))?;
    let derived = short_concept(c, sf);
    let mut opts = short_opts(sf, f);
    opts.no_voice |= !voiceover_enabled(std::env::var("VOICEOVER").ok().as_deref());
    let ffmpeg = find_ffmpeg().ok_or("ffmpeg not found. Install it with: winget install Gyan.FFmpeg")?;

    let dir = std::env::temp_dir().join(format!("sma-short-{}", derived.id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let result = async {
        // Flat-lay: real catalog product photos on a dark cloth as the first frame.
        if sf.format == "flatlay" && sf.products.len() >= 3 {
            match crate::shortvisuals::flatlay_png(client, &ffmpeg, &dir, &sf.products).await {
                Ok(name) => opts.stills.push((0, dir.join(name))),
                Err(e) => crate::logger::warn(&format!("video: flat-lay picture failed ({e}); using shot pictures")),
            }
        }
        // Split screen first shot (wrong vs right, fast vs slow).
        if let Some(split) = &sf.split {
            match split_picture(client, &derived, split, &ffmpeg, &dir).await {
                Ok(path) => opts.stills.push((0, path)),
                Err(e) => crate::logger::warn(&format!("video: split screen skipped ({e})")),
            }
        }
        if crate::comfy::enabled() {
            let plan = plan_visuals(client, &derived, &dir).await?;
            make_video_opts(client, &derived, Some((&plan, &dir)), &opts).await
        } else {
            make_video_opts(client, &derived, None, &opts).await
        }
    }
    .await;
    if crate::comfy::enabled() {
        crate::comfy::stop();
    }
    let _ = std::fs::remove_dir_all(&dir);
    result.map(|(_, path)| path)
}

/// The concept as one short-form version: its own id, hook, shots, call to action and
/// format; no nested versions.
fn short_concept(c: &VideoConcept, sf: &crate::models::ShortForm) -> VideoConcept {
    let mut d = c.clone();
    d.id = format!("{}-{}", sf.platform, c.id);
    d.hook = sf.hook.clone();
    d.shots = sf.shots.clone();
    d.cta = sf.cta.clone();
    d.hook_pattern = sf.hook_pattern.clone();
    d.format = sf.format.clone();
    d.short_forms = vec![];
    d
}

/// Render options for a short-form version: the format's length, no banner (the first
/// frame is the striking visual + hook only), no product card on a flat-lay.
fn short_opts(sf: &crate::models::ShortForm, f: &crate::shortform::rules::Format) -> RenderOpts {
    RenderOpts {
        min_seconds: f.min_s,
        max_seconds: f.max_s,
        no_voice: sf.no_voice || f.no_voice,
        banner: false,
        product_photo: sf.format != "flatlay",
        stills: vec![],
    }
}

/// One AI picture from the same sources the shot pictures use (laptop GPU, else the free
/// Z-Image Space).
async fn draw_picture(client: &Client, prompt: &str, seed: u64, dest: &Path) -> Result<(), String> {
    if crate::comfy::enabled() {
        crate::comfy::ensure_running(client).await?;
        crate::comfy::make_picture(client, prompt, seed, dest).await
    } else if crate::hf_space::enabled() {
        crate::hf_space::draw(client, prompt, seed, dest).await
    } else {
        Err("no picture source available".into())
    }
}

/// Draw the two halves of a split shot and put them side by side with their labels.
async fn split_picture(client: &Client, c: &VideoConcept, split: &crate::models::SplitShot, ffmpeg: &Path, dir: &Path) -> Result<PathBuf, String> {
    let font = find_font().ok_or("no usable font for the split labels")?;
    let seed = fastrand::u64(1..1_000_000_000);
    let (left, right) = (dir.join("split-left.png"), dir.join("split-right.png"));
    draw_picture(client, &crate::comfy::photo_prompt(&clean_text(&split.left_prompt), &c.shop), seed, &left).await?;
    draw_picture(client, &crate::comfy::photo_prompt(&clean_text(&split.right_prompt), &c.shop), seed + 1, &right).await?;
    let name = crate::shortvisuals::split_png(ffmpeg, dir, &left, &right, &split.left_label, &split.right_label, Path::new(&font))?;
    Ok(dir.join(name))
}

#[cfg(test)]
mod short_tests {
    use super::*;
    use crate::models::{Shot, ShortForm, VideoConcept};
    use crate::shortform::rules::Format;

    fn fmt(id: &'static str, min_s: f32, max_s: f32, no_voice: bool) -> Format {
        Format { id, platform: "tiktok", how: "", min_s, max_s, no_voice, min_shots: 1, max_shots: 6, needs_split: false, min_products: 0, max_products: 0, monthly_max: 0 }
    }

    #[test]
    fn voiceover_is_opt_in() {
        assert!(!voiceover_enabled(None));
        assert!(!voiceover_enabled(Some("0")));
        assert!(!voiceover_enabled(Some("off")));
        assert!(voiceover_enabled(Some("1")));
    }

    #[test]
    fn default_opts_are_the_shared_video() {
        let o = RenderOpts::default();
        assert_eq!(o, RenderOpts { min_seconds: VIDEO_SECONDS, max_seconds: MAX_SECONDS, no_voice: false, banner: true, product_photo: true, stills: vec![] });
        assert_eq!(video_seconds(&o, Some(20_000)), (20.0f32 + 0.6).max(VIDEO_SECONDS).min(MAX_SECONDS));
        assert_eq!(video_seconds(&o, Some(2_000)), VIDEO_SECONDS);
        assert_eq!(video_seconds(&o, Some(90_000)), MAX_SECONDS);
    }

    #[test]
    fn short_concept_takes_the_version_text() {
        let mut c = VideoConcept::new("beauty");
        c.hook = "shared hook".into();
        c.cta = "shared cta".into();
        let sf = ShortForm {
            platform: "tiktok".into(),
            format: "flatlay".into(),
            hook_pattern: "beginner-flatlay".into(),
            hook: "The only 4 things you need".into(),
            no_voice: true,
            shots: vec![Shot { voice: String::new(), on_screen: "Skin care in 4 steps".into(), ..Default::default() }],
            products: vec!["/products/a".into()],
            cta: "Save this for tonight".into(),
            ..Default::default()
        };
        c.short_forms = vec![sf.clone()];
        let d = short_concept(&c, &sf);
        assert!(d.id.starts_with("tiktok-") && d.id.ends_with(&c.id));
        assert_eq!(d.hook, sf.hook);
        assert_eq!(d.shots, sf.shots);
        assert_eq!(d.cta, sf.cta);
        assert_eq!(d.format, "flatlay");
        assert_eq!(d.hook_pattern, "beginner-flatlay");
        assert!(d.short_forms.is_empty());
        let lines = caption_lines(&d);
        assert_eq!(lines[0], "The only 4 things you need");
        assert_eq!(lines[1], "Skin care in 4 steps");

        let o = short_opts(&sf, &fmt("flatlay", 5.0, 8.0, true));
        assert!(!o.banner && !o.product_photo && o.no_voice);
        assert_eq!((o.min_seconds, o.max_seconds), (5.0, 8.0));
        assert!(o.stills.is_empty());
    }

    #[test]
    fn voiced_format_keeps_voice_and_product_photo() {
        let sf = ShortForm { platform: "instagram".into(), format: "tips".into(), ..Default::default() };
        let o = short_opts(&sf, &fmt("tips", 15.0, 25.0, false));
        assert!(!o.no_voice && o.product_photo && !o.banner);
        assert_eq!(video_seconds(&o, Some(30_000)), 25.0);
        assert_eq!(video_seconds(&o, Some(5_000)), 15.0);
        let sf_silent = ShortForm { no_voice: true, ..sf };
        assert!(short_opts(&sf_silent, &fmt("tips", 15.0, 25.0, false)).no_voice);
    }

    #[test]
    fn no_voice_captions_split_the_video_evenly() {
        let o = RenderOpts { min_seconds: 5.0, max_seconds: 8.0, no_voice: true, ..RenderOpts::default() };
        let seconds = video_seconds(&o, None);
        assert_eq!(seconds, 6.5);
        let t = caption_times(4, seconds, &[]);
        assert_eq!(t.len(), 4);
        assert_eq!(t[0].0, 0.0, "the hook shows from frame 0");
        for (a, b) in &t {
            assert!((b - a - seconds / 4.0).abs() < 1e-4);
        }
        assert!((t[3].1 - seconds).abs() < 1e-4);
    }
}
