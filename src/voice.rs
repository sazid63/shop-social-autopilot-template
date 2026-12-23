// voice.rs - voice-over for the videos.
//
// Main voice: Kokoro-82M (free, Apache 2.0, runs on this PC), called through the small
// helper script tools/kokoro_say.py. Backup: the Windows desktop voice.
// Every line becomes its own WAV file, so we know exactly how long each line is and
// the lines can be placed one after another (no overlaps).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// One spoken line: the WAV file (inside the work folder) and its length.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceClip {
    pub file: String,
    pub ms: u32,
}

/// Which voice to use for a shop (Kokoro voice names). Override with KOKORO_VOICE_BEAUTY / _PARENT.
pub fn kokoro_voice(shop: &str) -> String {
    let (var, default) = if shop == "parent" {
        ("KOKORO_VOICE_PARENT", "am_michael")
    } else {
        ("KOKORO_VOICE_BEAUTY", "af_bella")
    };
    std::env::var(var).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string())
}

/// The Kokoro voices a shop rotates through (all are in voices-v1.0.bin), so the feed
/// does not hear the same voice every time.
pub fn voice_options(shop: &str) -> &'static [&'static str] {
    if shop == "parent" { &["am_michael", "bf_emma", "af_bella"] } else { &["af_bella", "af_heart", "bf_emma"] }
}

/// The voice for one video: KOKORO_VOICE_<SHOP> if set (pins one voice), else picked
/// from `voice_options` by the video id, so the same video always gets the same voice.
pub fn voice_for(shop: &str, seed: &str) -> String {
    let var = if shop == "parent" { "KOKORO_VOICE_PARENT" } else { "KOKORO_VOICE_BEAUTY" };
    if let Some(v) = std::env::var(var).ok().filter(|v| !v.trim().is_empty()) {
        return v;
    }
    let opts = voice_options(shop);
    opts[crate::models::pick_index(seed, "voice", opts.len())].to_string()
}

/// Length of a PCM WAV file in milliseconds (reads the header; None if it is not a WAV).
pub fn wav_ms(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut byte_rate: Option<u32> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 12 <= bytes.len() {
            byte_rate = Some(u32::from_le_bytes([bytes[body + 8], bytes[body + 9], bytes[body + 10], bytes[body + 11]]));
        } else if id == b"data" {
            let rate = byte_rate.filter(|r| *r > 0)?;
            // Some writers put 0 or 0xFFFFFFFF as the size; fall back to what is really there.
            let real = bytes.len().saturating_sub(body);
            let data = if size == 0 || size > real { real } else { size };
            return Some(((data as u64) * 1000 / rate as u64) as u32);
        }
        pos = body + size + (size & 1);
    }
    None
}

fn clip_of(work: &Path, file: &str) -> Option<VoiceClip> {
    let bytes = std::fs::read(work.join(file)).ok()?;
    let ms = wav_ms(&bytes)?;
    if ms < 300 {
        return None; // too short to be real speech
    }
    Some(VoiceClip { file: file.to_string(), ms })
}

/// Run a command with a time limit. Returns Ok(true) on success, Ok(false) on a non-zero exit.
fn run_with_timeout(cmd: &mut Command, limit: Duration) -> Result<bool, String> {
    let mut child = cmd.spawn().map_err(|e| format!("could not start: {}", e))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) => {
                if start.elapsed() > limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("took longer than {} s and was stopped", limit.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn hide_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Folder that holds the Kokoro helper script and model files.
pub fn kokoro_dir() -> PathBuf {
    crate::models::project_root().unwrap_or_default().join("tools").join("kokoro")
}

/// Python to use for Kokoro: KOKORO_PYTHON, else the venv inside tools/kokoro, else "python".
fn kokoro_python() -> PathBuf {
    if let Ok(p) = std::env::var("KOKORO_PYTHON") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let win = kokoro_dir().join(".venv").join("Scripts").join("python.exe");
    let unix = kokoro_dir().join(".venv").join("bin").join("python");
    if win.exists() { win } else if unix.exists() { unix } else { PathBuf::from(if cfg!(windows) { "python" } else { "python3" }) }
}

pub fn kokoro_ready() -> bool {
    let d = kokoro_dir();
    d.join("kokoro_say.py").exists() && d.join("kokoro-v1.0.onnx").exists() && d.join("voices-v1.0.bin").exists()
}

/// Write lines.txt (one line per row) for the helpers.
fn write_lines(work: &Path, lines: &[String]) -> Result<(), String> {
    let text: String = lines.iter().map(|l| l.replace(['\r', '\n'], " ") + "\n").collect();
    std::fs::write(work.join("lines.txt"), text).map_err(|e| e.to_string())
}

fn collect(work: &Path, n: usize) -> Result<Vec<VoiceClip>, String> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let f = format!("voice{}.wav", i);
        out.push(clip_of(work, &f).ok_or_else(|| format!("line {} has no usable sound", i + 1))?);
    }
    Ok(out)
}

fn kokoro(work: &Path, lines: &[String], shop: &str, seed: &str) -> Result<Vec<VoiceClip>, String> {
    if !kokoro_ready() {
        return Err("Kokoro is not installed (tools/kokoro)".into());
    }
    let dir = kokoro_dir();
    let mut cmd = Command::new(kokoro_python());
    cmd.arg(dir.join("kokoro_say.py"))
        .arg("--model").arg(dir.join("kokoro-v1.0.onnx"))
        .arg("--voices").arg(dir.join("voices-v1.0.bin"))
        .arg("--voice").arg(voice_for(shop, seed))
        .arg("--speed").arg(std::env::var("KOKORO_SPEED").unwrap_or_else(|_| "1.1".into()))
        .arg("--lines").arg(work.join("lines.txt"))
        .arg("--out").arg(work)
        .current_dir(work)
        .stdout(std::process::Stdio::null());
    // Keep the helper's error text so a failure says why (it used to be thrown away).
    let err_file = work.join("kokoro-err.txt");
    match std::fs::File::create(&err_file) {
        Ok(f) => { cmd.stderr(f); }
        Err(_) => { cmd.stderr(std::process::Stdio::null()); }
    }
    // About 1-3 s per line on this PC; allow plenty.
    let limit = Duration::from_secs(60 + 20 * lines.len() as u64);
    match run_with_timeout(hide_window(&mut cmd), limit)? {
        true => collect(work, lines.len()),
        false => {
            let text = std::fs::read_to_string(&err_file).unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().filter(|l| !l.trim().is_empty()).take(4).collect();
            let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
            Err(if tail.is_empty() { "Kokoro helper failed (no error text)".into() } else { format!("Kokoro helper failed: {}", tail) })
        }
    }
}

/// Chatterbox is optional: only when VOICE_ENGINE=chatterbox and tools/chatterbox is installed.
fn chatterbox_wanted() -> bool {
    std::env::var("VOICE_ENGINE").map(|v| v.trim().eq_ignore_ascii_case("chatterbox")).unwrap_or(false)
}

fn chatterbox_dir() -> PathBuf {
    crate::models::project_root().unwrap_or_default().join("tools").join("chatterbox")
}

/// Re-speak the lines with Chatterbox, copying the Kokoro voice already in voice0.wav.
/// Writes into a sub-folder first, so a failure leaves the Kokoro clips untouched.
fn chatterbox(work: &Path, lines: &[String]) -> Result<Vec<VoiceClip>, String> {
    let dir = chatterbox_dir();
    let py = if cfg!(windows) { dir.join(".venv").join("Scripts").join("python.exe") } else { dir.join(".venv").join("bin").join("python") };
    if !py.exists() || !dir.join("chatterbox_say.py").exists() {
        return Err("Chatterbox is not installed (tools/chatterbox)".into());
    }
    let out = work.join("cb");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let reference = out.join("ref.wav");
    std::fs::copy(work.join("voice0.wav"), &reference).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(py);
    cmd.arg(dir.join("chatterbox_say.py"))
        .arg("--lines").arg(work.join("lines.txt"))
        .arg("--out").arg(&out)
        .arg("--ref").arg(&reference)
        .current_dir(&out)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Slow on CPU (first run also downloads the model): allow a lot.
    let limit = Duration::from_secs(600 + 90 * lines.len() as u64);
    if !run_with_timeout(hide_window(&mut cmd), limit)? {
        return Err("Chatterbox helper failed".into());
    }
    collect(&out, lines.len())?;
    for i in 0..lines.len() {
        let f = format!("voice{}.wav", i);
        std::fs::copy(out.join(&f), work.join(&f)).map_err(|e| e.to_string())?;
    }
    collect(work, lines.len())
}

fn windows_voice(work: &Path, lines: &[String]) -> Result<Vec<VoiceClip>, String> {
    let script = r#"
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$name = $env:SMA_VOICE_NAME
if ($name) { try { $s.SelectVoice($name) } catch {} }
$i = 0
foreach ($text in (Get-Content "lines.txt" -Encoding UTF8)) {
  $s.SetOutputToWaveFile((Join-Path (Get-Location) ("voice{0}.wav" -f $i)))
  $s.Speak($text)
  $s.SetOutputToNull()
  $i++
}
$s.Dispose()
"#;
    std::fs::write(work.join("speak.ps1"), script).map_err(|e| e.to_string())?;
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "speak.ps1"])
        .current_dir(work)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let limit = Duration::from_secs(30 + 10 * lines.len() as u64);
    match run_with_timeout(hide_window(&mut cmd), limit)? {
        true => collect(work, lines.len()),
        false => Err("Windows voice failed".into()),
    }
}

/// Speak every line into voice0.wav, voice1.wav ... in `work`.
/// Kokoro first; the Windows voice only if Kokoro fails and VOICE_FALLBACK=1.
/// Returns (clips, engine name). Errors when no line could be spoken: a video must never be silent.
pub fn speak_lines(work: &Path, lines: &[String], shop: &str, seed: &str) -> Result<(Vec<VoiceClip>, &'static str), String> {
    if lines.is_empty() {
        return Err("nothing to say".into());
    }
    write_lines(work, lines)?;
    let first = match kokoro(work, lines, shop, seed) {
        Ok(c) => {
            if chatterbox_wanted() {
                match chatterbox(work, lines) {
                    Ok(cb) => return Ok((cb, "chatterbox")),
                    Err(e) => crate::logger::warn(&format!("voice: Chatterbox failed ({}); keeping Kokoro", e)),
                }
            }
            return Ok((c, "kokoro"));
        }
        Err(e) => e,
    };
    // The Windows voice sounds robotic: only used when VOICE_FALLBACK=1 is set.
    if !std::env::var("VOICE_FALLBACK").map(|v| v == "1").unwrap_or(false) {
        return Err(format!("Kokoro failed: {}", first));
    }
    crate::logger::warn(&format!("voice: Kokoro failed ({}); using the Windows voice", first));
    for i in 0..lines.len() {
        let _ = std::fs::remove_file(work.join(format!("voice{}.wav", i)));
    }
    windows_voice(work, lines)
        .map(|c| (c, "windows"))
        .map_err(|e| format!("no voice could be made (Kokoro: {}; Windows: {})", first, e))
}

/// Start time (ms) of each clip when they play one after another with `gap_ms` between them.
pub fn sequence(clips: &[VoiceClip], lead_ms: u32, gap_ms: u32) -> (Vec<u32>, u32) {
    let mut t = lead_ms;
    let mut starts = Vec::with_capacity(clips.len());
    for c in clips {
        starts.push(t);
        t += c.ms + gap_ms;
    }
    (starts, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(seconds_x10: u32) -> Vec<u8> {
        // 24 kHz mono 16-bit: 48,000 bytes per second.
        let data = 48_000 * seconds_x10 / 10;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + data).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(24_000u32.to_le_bytes());
        b.extend(48_000u32.to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        b.extend(vec![0u8; data as usize]);
        b
    }

    #[test]
    fn reads_wav_length() {
        assert_eq!(wav_ms(&wav(25)), Some(2500));
        assert_eq!(wav_ms(b"not a wav file at all"), None);
        // Size field 0 (streamed writers): use the bytes that are there.
        let mut w = wav(10);
        let n = w.len();
        w[40..44].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(n, 44 + 48_000);
        assert_eq!(wav_ms(&w), Some(1000));
    }

    #[test]
    fn lines_play_one_after_another() {
        let clips = vec![
            VoiceClip { file: "a".into(), ms: 2000 },
            VoiceClip { file: "b".into(), ms: 3000 },
        ];
        let (starts, end) = sequence(&clips, 300, 250);
        assert_eq!(starts, vec![300, 2550]);
        assert_eq!(end, 5800);
    }

    #[test]
    fn each_shop_has_its_own_voice() {
        assert_ne!(kokoro_voice("beauty"), kokoro_voice("parent"));
    }

    #[test]
    fn speaking_nothing_is_an_error() {
        let dir = std::env::temp_dir();
        assert!(speak_lines(&dir, &[], "beauty", "x").is_err());
    }

    #[test]
    fn voices_rotate_but_stay_per_shop() {
        let picked: std::collections::HashSet<String> =
            (0..40).map(|i| voice_for("beauty", &format!("id-{i}"))).collect();
        assert!(picked.len() >= 2, "beauty should use more than one voice");
        assert!(picked.iter().all(|v| voice_options("beauty").contains(&v.as_str())));
        assert_eq!(voice_for("parent", "same"), voice_for("parent", "same"));
    }
}
