//! Check a candidate recording against the middle of a Spotify preview.
//! Compare changes in the spectrum at every possible offset, so leading
//! silence, a different gain and a different audio codec are tolerated.
use rustfft::{num_complex::Complex, FftPlanner};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

type Frame = [f32; 17];
const WINDOW: usize = 1024;
const HOP: usize = 400;
const BINS: [usize; 18] = [
    8, 13, 19, 26, 34, 44, 55, 68, 85, 104, 128, 157, 192, 235, 287, 350, 428, 500,
];

pub struct Fingerprint(Vec<Frame>);

pub fn ffmpeg() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let exe = std::env::current_exe()
            .ok()
            .map(|p| p.with_file_name("ffmpeg.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| "ffmpeg.exe".into());
        let mut cmd = Command::new(exe);
        cmd.creation_flags(0x0800_0000);
        cmd
    }
    #[cfg(not(windows))]
    Command::new("ffmpeg")
}

fn decode(input: &Path, bytes: Option<Vec<u8>>) -> Option<Vec<f32>> {
    let mut child = ffmpeg()
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(input)
        .args(["-vn", "-t", "900", "-ac", "1", "-ar", "8000", "-f", "f32le", "pipe:1"])
        .stdin(if bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain stdout while ffmpeg reads the clip to avoid filling either pipe.
    if let Some(data) = bytes {
        let mut stdin = child.stdin.take()?;
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        out.stdout
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect(),
    )
}

fn features(samples: &[f32]) -> Vec<Frame> {
    let fft = FftPlanner::new().plan_fft_forward(WINDOW);
    let mut buffer = vec![Complex::default(); WINDOW];
    let mut scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
    let window: Vec<_> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (WINDOW - 1) as f32).cos())
        .collect();
    let mut history = [[0.0; 17]; 2];
    let mut result = Vec::new();
    for (n, frame) in samples.windows(WINDOW).step_by(HOP).enumerate() {
        for i in 0..WINDOW {
            buffer[i] = Complex::new(frame[i] * window[i], 0.0);
        }
        fft.process_with_scratch(&mut buffer, &mut scratch);
        let mut delta = [0.0; 17];
        for (i, band) in BINS.windows(2).enumerate() {
            let power: f32 = buffer[band[0]..band[1]].iter().map(|c| c.norm_sqr()).sum();
            let log = (power + 0.0001).ln();
            delta[i] = log - history[n % 2][i];
            history[n % 2][i] = log;
        }
        if n < 2 {
            continue;
        }
        let mean = delta.iter().sum::<f32>() / delta.len() as f32;
        let norm = delta.iter().map(|v| (v - mean).powi(2)).sum::<f32>().sqrt().max(0.01);
        result.push(delta.map(|v| (v - mean) / norm));
    }
    result
}

fn matches(clip: &[Frame], full: &[Frame]) -> bool {
    if clip.len() < 160 || full.len() < clip.len() {
        return false;
    }
    // Require agreement across the clip, not just a shared drum loop or intro.
    let third = clip.len() / 3;
    full.windows(clip.len()).any(|part| {
        let mut total = 0.0;
        for section in 0..3 {
            let start = section * third;
            let mut score = 0.0;
            for i in start..start + third {
                for j in 0..17 {
                    score += clip[i][j] * part[i][j];
                }
            }
            if score < third as f32 * 0.32 {
                return false;
            }
            total += score;
        }
        total > (third * 3) as f32 * 0.48
    })
}

impl Fingerprint {
    pub fn from_spotify(id: &str) -> Option<Self> {
        let bytes = crate::library::spotify_preview(id).ok()?;
        let clip = features(&decode(Path::new("pipe:0"), Some(bytes))?);
        // Ignore fades at both ends of a sample.
        (clip.len() >= 190).then(|| Self(clip[15..clip.len() - 15].to_vec()))
    }

    pub fn matches_file(&self, path: &Path) -> bool {
        decode(path, None).is_some_and(|samples| {
            // Try a second alignment halfway between frames for recordings
            // with different encoder delays.
            matches(&self.0, &features(&samples))
                || (samples.len() > HOP && matches(&self.0, &features(&samples[HOP / 2..])))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_shifted_quieter_excerpt_but_not_silence_or_a_shared_intro() {
        let mut seed = 7u32;
        let audio: Vec<_> = (0..160000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as i32 as f32) / i32::MAX as f32
            })
            .collect();
        let full = features(&audio);
        let mut excerpt: Vec<_> = audio[16000..112000].iter().map(|x| x * 0.4).collect();
        assert!(matches(&features(&excerpt), &full));
        excerpt[40000..].fill(0.0);
        assert!(!matches(&features(&excerpt), &full));
        assert!(!matches(&[[0.0; 17]; 200], &full));
        assert!(!matches(&full, &full[..120]));
    }
}
