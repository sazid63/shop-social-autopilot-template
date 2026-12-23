// music.rs - our own calm background music, made in code (no licence risk: we own it).
//
// Each track is a slow chord progression played by a soft pad, with a gentle
// bell (beauty) or plucked-string (parent) pattern on top, plus a simple reverb.
// `--cli make-music` writes them to data/music/<shop>/ as WAV files.

use std::f32::consts::PI;
use std::path::{Path, PathBuf};

const RATE: u32 = 44_100;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lead {
    Bell,
    Pluck,
    None,
}

#[derive(Clone, Debug)]
pub struct Preset {
    pub name: &'static str,
    pub shop: &'static str,
    /// Root note in Hz.
    pub root: f32,
    /// Chords as semitone offsets from the root.
    pub chords: Vec<Vec<i32>>,
    /// Seconds per chord.
    pub chord_secs: f32,
    pub lead: Lead,
    /// Notes per chord for the lead pattern.
    pub lead_notes: usize,
    /// 0..1 how much reverb.
    pub space: f32,
    pub seed: u64,
}

fn hz(root: f32, semis: i32) -> f32 {
    root * 2f32.powf(semis as f32 / 12.0)
}

/// The built-in set: 3 airy tracks for beauty, 3 warm ones for parent.
pub fn presets() -> Vec<Preset> {
    // Imaj7 - vi7 - IVmaj7 - Vsus  and friends.
    let maj7 = vec![0, 4, 7, 11];
    let min7_vi = vec![9, 12, 16, 19];
    let maj7_iv = vec![5, 9, 12, 16];
    let sus_v = vec![7, 12, 14, 19];
    let ii9 = vec![2, 5, 9, 12, 16];
    vec![
        Preset { name: "beauty-dew", shop: "beauty", root: 220.0 * 2f32.powf(3.0 / 12.0), chords: vec![maj7.clone(), min7_vi.clone(), maj7_iv.clone(), sus_v.clone()], chord_secs: 5.0, lead: Lead::Bell, lead_notes: 4, space: 0.55, seed: 11 },
        Preset { name: "beauty-silk", shop: "beauty", root: 196.0, chords: vec![maj7.clone(), ii9.clone(), maj7_iv.clone(), maj7.clone()], chord_secs: 6.0, lead: Lead::Bell, lead_notes: 3, space: 0.65, seed: 23 },
        Preset { name: "beauty-mist", shop: "beauty", root: 174.6, chords: vec![maj7_iv.clone(), maj7.clone(), min7_vi.clone(), sus_v.clone()], chord_secs: 6.0, lead: Lead::None, lead_notes: 0, space: 0.7, seed: 37 },
        Preset { name: "parent-sunny", shop: "parent", root: 196.0, chords: vec![vec![0, 4, 7, 12], vec![7, 11, 14, 19], vec![9, 12, 16, 21], vec![5, 9, 12, 17]], chord_secs: 3.2, lead: Lead::Pluck, lead_notes: 8, space: 0.3, seed: 41 },
        Preset { name: "parent-cozy", shop: "parent", root: 174.6, chords: vec![vec![0, 4, 7, 12], vec![5, 9, 12, 17], vec![9, 12, 16, 21], vec![7, 11, 14, 19]], chord_secs: 4.0, lead: Lead::Pluck, lead_notes: 6, space: 0.35, seed: 53 },
        Preset { name: "parent-nap", shop: "parent", root: 164.8, chords: vec![maj7.clone(), maj7_iv.clone(), min7_vi.clone(), maj7_iv.clone()], chord_secs: 5.0, lead: Lead::Bell, lead_notes: 4, space: 0.45, seed: 67 },
    ]
}

/// Soft pad note: two slightly detuned sines plus a quiet octave, for `len` samples.
fn add_pad(buf: &mut [f32], start: usize, len: usize, f: f32, amp: f32) {
    let attack = (1.4 * RATE as f32) as usize;
    let release = (1.8 * RATE as f32) as usize;
    let total = len + release;
    for i in 0..total {
        let idx = start + i;
        if idx >= buf.len() { break; }
        let t = i as f32 / RATE as f32;
        let env = if i < attack {
            (i as f32 / attack as f32).powf(1.5)
        } else if i < len {
            1.0
        } else {
            1.0 - (i - len) as f32 / release as f32
        };
        let s = (2.0 * PI * f * 0.9985 * t).sin()
            + (2.0 * PI * f * 1.0015 * t).sin()
            + 0.25 * (2.0 * PI * f * 2.0 * t).sin();
        buf[idx] += amp * env * s;
    }
}

/// Bell: sine with a soft inharmonic partial and a long decay.
fn add_bell(buf: &mut [f32], start: usize, f: f32, amp: f32) {
    let len = (2.5 * RATE as f32) as usize;
    for i in 0..len {
        let idx = start + i;
        if idx >= buf.len() { break; }
        let t = i as f32 / RATE as f32;
        let env = (-t * 2.2).exp() * (1.0 - (-t * 300.0).exp());
        let s = (2.0 * PI * f * t).sin() + 0.2 * (2.0 * PI * f * 2.76 * t).sin() * (-t * 5.0).exp();
        buf[idx] += amp * env * s;
    }
}

/// Plucked string (Karplus-Strong): sounds like a soft nylon guitar.
fn add_pluck(buf: &mut [f32], start: usize, f: f32, amp: f32, rng: &mut fastrand::Rng) {
    let period = (RATE as f32 / f).round().max(2.0) as usize;
    let mut ring: Vec<f32> = (0..period).map(|_| rng.f32() * 2.0 - 1.0).collect();
    // Soften the attack: low-pass the noise burst once.
    for k in 1..period { ring[k] = 0.5 * (ring[k] + ring[k - 1]); }
    let len = (2.0 * RATE as f32) as usize;
    let mut p = 0;
    for i in 0..len {
        let idx = start + i;
        if idx >= buf.len() { break; }
        let next = (p + 1) % period;
        let v = 0.498 * (ring[p] + ring[next]);
        buf[idx] += amp * ring[p];
        ring[p] = v;
        p = next;
    }
}

/// Simple Schroeder reverb (4 combs + 2 all-passes), mixed with the dry sound.
fn reverb(dry: &[f32], mix: f32) -> Vec<f32> {
    let combs = [(1557usize, 0.84f32), (1617, 0.83), (1491, 0.82), (1422, 0.81)];
    let mut wet = vec![0f32; dry.len()];
    for (d, g) in combs {
        let mut line = vec![0f32; d];
        let mut p = 0;
        let mut lp = 0f32;
        for i in 0..dry.len() {
            let out = line[p];
            lp = 0.7 * out + 0.3 * lp; // damping: darker tail
            line[p] = dry[i] + lp * g;
            wet[i] += out * 0.25;
            p = (p + 1) % d;
        }
    }
    for (d, g) in [(225usize, 0.5f32), (556, 0.5)] {
        let mut line = vec![0f32; d];
        let mut p = 0;
        for x in wet.iter_mut() {
            let b = line[p];
            let y = -*x * g + b;
            line[p] = *x + b * g;
            *x = y;
            p = (p + 1) % d;
        }
    }
    dry.iter().zip(wet.iter()).map(|(d, w)| d * (1.0 - mix * 0.5) + w * mix).collect()
}

/// Render a preset to mono samples (-1..1), `seconds` long, with fades at both ends.
pub fn render(p: &Preset, seconds: f32) -> Vec<f32> {
    let n = (seconds * RATE as f32) as usize;
    let mut buf = vec![0f32; n];
    let mut rng = fastrand::Rng::with_seed(p.seed);
    let chord_len = (p.chord_secs * RATE as f32) as usize;
    let mut start = 0;
    let mut c = 0;
    while start < n {
        let chord = &p.chords[c % p.chords.len()];
        for &semi in chord {
            add_pad(&mut buf, start, chord_len, hz(p.root, semi - 12), 0.06);
        }
        if p.lead != Lead::None && p.lead_notes > 0 {
            let step = chord_len / p.lead_notes;
            for k in 0..p.lead_notes {
                // Mostly walk up the chord, sometimes skip a note: gentle, never busy.
                if k > 0 && rng.u8(0..10) < 2 { continue; }
                let semi = chord[(k + rng.usize(0..2)) % chord.len()] + 12;
                let at = start + k * step;
                match p.lead {
                    Lead::Bell => add_bell(&mut buf, at, hz(p.root, semi), 0.10),
                    Lead::Pluck => add_pluck(&mut buf, at, hz(p.root, semi - 12), 0.22, &mut rng),
                    Lead::None => {}
                }
            }
        }
        start += chord_len;
        c += 1;
    }
    let mut out = reverb(&buf, p.space);
    // Fades and gentle peak level.
    let fade_in = (2.0 * RATE as f32) as usize;
    let fade_out = (3.0 * RATE as f32) as usize;
    for i in 0..n.min(fade_in) { out[i] *= i as f32 / fade_in as f32; }
    for i in 0..n.min(fade_out) { out[n - 1 - i] *= i as f32 / fade_out as f32; }
    let peak = out.iter().fold(0f32, |m, v| m.max(v.abs())).max(1e-6);
    out.iter().map(|v| v / peak * 0.7).collect()
}

/// 16-bit mono PCM WAV bytes.
pub fn wav_bytes(samples: &[f32]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend(b"RIFF");
    b.extend((36 + data).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(RATE.to_le_bytes());
    b.extend((RATE * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    for s in samples {
        b.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    b
}

pub fn music_dir(shop: &str) -> std::io::Result<PathBuf> {
    Ok(crate::models::project_root()?.join("data").join("music").join(shop))
}

/// Write every preset as data/music/<shop>/<name>.wav plus a licence note. Returns the files.
pub fn make_all(seconds: f32) -> Result<Vec<PathBuf>, String> {
    let mut written = Vec::new();
    for p in presets() {
        let dir = music_dir(p.shop).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{}.wav", p.name));
        std::fs::write(&path, wav_bytes(&render(&p, seconds))).map_err(|e| e.to_string())?;
        written.push(path);
    }
    for shop in ["beauty", "parent"] {
        let dir = music_dir(shop).map_err(|e| e.to_string())?;
        let note = "Tracks named beauty-*/parent-* were generated by this app (src/music.rs) and are owned by the shop. \
                    No third-party licence applies.\nAny other track added here must have its licence written below \
                    (title, artist, source URL, licence).\n";
        let lic = dir.join("LICENCES.txt");
        if !lic.exists() {
            std::fs::write(lic, note).map_err(|e| e.to_string())?;
        }
    }
    Ok(written)
}

/// Audio files in a folder (mp3, m4a, wav, ogg).
pub fn tracks_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.retain(|p| {
        p.extension()
            .and_then(|x| x.to_str())
            .map(|x| ["mp3", "m4a", "wav", "ogg"].contains(&x.to_lowercase().as_str()))
            .unwrap_or(false)
    });
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shop_has_several_tracks() {
        let ps = presets();
        assert!(ps.iter().filter(|p| p.shop == "beauty").count() >= 3);
        assert!(ps.iter().filter(|p| p.shop == "parent").count() >= 3);
        let mut names: Vec<_> = ps.iter().map(|p| p.name).collect();
        names.dedup();
        assert_eq!(names.len(), ps.len());
    }

    #[test]
    fn renders_soft_non_silent_audio_with_fades() {
        for p in presets() {
            let s = render(&p, 8.0);
            assert_eq!(s.len(), 8 * RATE as usize);
            let peak = s.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(peak > 0.6 && peak <= 0.71, "{} peak {}", p.name, peak);
            assert!(s[0].abs() < 0.01 && s[s.len() - 1].abs() < 0.01, "{} has no fades", p.name);
            assert!(s.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn wav_header_matches_length() {
        let b = wav_bytes(&vec![0.0; RATE as usize]);
        assert_eq!(crate::voice::wav_ms(&b), Some(1000));
    }
}
