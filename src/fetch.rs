//! Match imported Spotify metadata to public audio and cache full tracks by Spotify ID.

use crate::library::{cache_dir, data_dir, Track};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub fn audio_path(key: &str) -> PathBuf {
    cache_dir().join("audio").join(format!("{key}.m4a"))
}

pub fn is_cached(key: &str) -> bool {
    audio_path(key).is_file()
}

const YT_DLP: &str = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };

/// Folder wockyfy.exe lives in (Windows: yt-dlp.exe / ffmpeg.exe may sit next to it).
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|p| p.to_path_buf())
}

/// `<data dir>/wockyfy/bin/yt-dlp`, then (Windows) next to wockyfy.exe, then PATH.
fn yt_dlp() -> PathBuf {
    let own = data_dir().join("bin").join(YT_DLP);
    if own.is_file() {
        return own;
    }
    if cfg!(windows) {
        if let Some(p) = exe_dir().map(|d| d.join(YT_DLP)).filter(|p| p.is_file()) {
            return p;
        }
    }
    PathBuf::from(YT_DLP)
}

/// yt-dlp command with platform tweaks (Windows: no console window per
/// download; use an ffmpeg.exe placed next to wockyfy.exe if there is one).
fn yt_dlp_command() -> Command {
    let cmd = Command::new(yt_dlp());
    #[cfg(windows)]
    let mut cmd = cmd;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        if let Some(d) = exe_dir().filter(|d| d.join("ffmpeg.exe").is_file()) {
            cmd.arg("--ffmpeg-location").arg(d);
        }
    }
    cmd
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// A sign-in challenge generally affects the whole queue. Stop sending more
// background searches there until the cooldown expires or the user retries.
static YOUTUBE_BLOCKED: Mutex<Option<Instant>> = Mutex::new(None);

fn youtube_blocked() -> bool {
    YOUTUBE_BLOCKED
        .lock()
        .unwrap()
        .is_some_and(|at| at.elapsed() < Duration::from_secs(900))
}

fn needs_login(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("sign in to confirm") || lower.contains("login required") || lower.contains("http error 429")
}

fn run(cmd: &mut Command) -> Result<std::process::Output, String> {
    cmd.args([
        "--ignore-config",
        "--encoding",
        "utf-8",
        "--socket-timeout",
        "12",
        "--retries",
        "1",
        "--fragment-retries",
        "1",
    ])
    .stdin(Stdio::null())
    .output()
    .map_err(|e| format!("Could not start yt-dlp ({e})"))
}

fn duration_matches(expected: u64, actual: u64) -> bool {
    expected > 0 && expected.abs_diff(actual) <= (expected / 25).clamp(1800, 8000)
}

fn normalized(text: &str) -> String {
    icu_normalizer::ComposingNormalizer::new_nfc()
        .normalize(text)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

#[derive(serde::Deserialize)]
struct Candidate {
    webpage_url: String,
    title: String,
    uploader: Option<String>,
    artist: Option<String>,
    duration: f64,
}

impl Candidate {
    fn rank(&self, t: &Track) -> Option<(u8, u64)> {
        let duration = (self.duration * 1000.0).round() as u64;
        if !self.webpage_url.starts_with("https://soundcloud.com/") || !duration_matches(t.duration_ms, duration) {
            return None;
        }
        let song = normalized(&t.title);
        let artist = normalized(t.artists.first()?);
        if artist.is_empty() || song.is_empty() {
            return None;
        }
        let lower = self.title.to_lowercase();
        let mut raw = lower.trim();
        // Keep version tags. Strip only trailing production and known guest credits.
        if let Some((base, suffix)) = raw.strip_suffix(')').and_then(|v| v.rsplit_once('(')) {
            let guest = suffix.strip_prefix("feat. ").or_else(|| suffix.strip_prefix("ft. "));
            if suffix.starts_with("prod.")
                || suffix == "original"
                || guest.is_some_and(|name| t.artists.iter().skip(1).any(|a| normalized(a) == normalized(name)))
            {
                raw = base;
            }
        }
        let title = normalized(raw);
        let by_artist = self
            .uploader
            .iter()
            .chain(&self.artist)
            .any(|s| s.split([',', '，', '&', ';']).any(|a| normalized(a) == artist) || normalized(s) == artist);
        // Require an explicit artist credit and an exact normalized title.
        // Extra labels like "slowed", "remix" and "cover" must match Spotify.
        let credits = normalized(&t.artist_line());
        let credited = [&artist, &credits]
            .iter()
            .any(|name| title == format!("{name}{song}") || title == format!("{song}{name}"));
        if !(credited || (title == song && by_artist)) {
            return None;
        }
        Some((u8::from(!by_artist), duration.abs_diff(t.duration_ms)))
    }
}

fn soundcloud(t: &Track) -> Result<Vec<String>, String> {
    let artist = t.artists.first().ok_or("Missing artist")?;
    let result = run(yt_dlp_command()
        .args([
            "--flat-playlist",
            "--print",
            "%(.{webpage_url,title,artist,uploader,duration})j",
        ])
        .arg(format!("scsearch30:{artist} {}", t.title)))?;
    if !result.status.success() {
        return Err("SoundCloud search failed".into());
    }
    let mut results: Vec<_> = String::from_utf8_lossy(&result.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Candidate>(line).ok())
        .filter_map(|c| Some((c.rank(t)?, c.webpage_url)))
        .collect();
    results.sort_by_key(|(rank, _)| *rank);
    Ok(results.into_iter().map(|(_, url)| url).take(3).collect())
}

pub fn source(key: &str) -> &'static str {
    if audio_path(key).with_extension("soundcloud").exists() {
        "SoundCloud"
    } else {
        "YouTube"
    }
}

fn download(t: &Track, src: &str, from_soundcloud: bool) -> Result<bool, String> {
    use lofty::prelude::*;
    let path = audio_path(&t.key);
    let temp = path.with_extension(format!("{}.dl.m4a", std::process::id()));
    let template = temp.with_extension("%(ext)s");
    let _ = std::fs::remove_file(&temp);
    let out = run(yt_dlp_command()
        .args([
            "--no-warnings",
            "-q",
            "--no-progress",
            "--playlist-items",
            "1",
            "--no-continue",
        ])
        .args(["-f", "bestaudio[ext=m4a]/bestaudio", "-x", "--audio-format", "m4a"])
        .arg("-o")
        .arg(template)
        .arg(src))?;
    let error = String::from_utf8_lossy(&out.stderr);
    if !from_soundcloud && needs_login(&error) {
        *YOUTUBE_BLOCKED.lock().unwrap() = Some(Instant::now());
    }
    if !out.status.success() || !temp.is_file() {
        let _ = std::fs::remove_file(&temp);
        if error.contains("ffmpeg") && error.contains("not found") {
            return Err("Install ffmpeg to prepare audio".into());
        }
        return Ok(false);
    }
    // A provider can advertise a full track but only serve a short preview.
    let actual = lofty::read_from_path(&temp)
        .ok()
        .map(|f| f.properties().duration().as_millis() as u64);
    if !actual.is_some_and(|ms| ms > 0 && (t.duration_ms == 0 || duration_matches(t.duration_ms, ms))) {
        let _ = std::fs::remove_file(&temp);
        return Ok(false);
    }
    std::fs::rename(&temp, &path).map_err(|e| format!("Cannot save audio ({e})"))?;
    let marker = path.with_extension("soundcloud");
    if from_soundcloud {
        let _ = std::fs::write(marker, src);
    } else {
        let _ = std::fs::remove_file(marker);
    }
    Ok(true)
}

pub fn fetch_track(t: &Track) -> Result<(), String> {
    if t.path.is_some() {
        return Ok(());
    }
    if t.key.is_empty() || !t.key.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Invalid Spotify track ID".into());
    }
    if is_cached(&t.key) {
        return Ok(());
    }
    let artists: Vec<_> = t.artists.iter().take(2).map(String::as_str).collect();
    let q = format!("{} {}", artists.join(" "), t.title);
    for url in [
        format!("https://music.youtube.com/search?q={}#songs", enc(&q)),
        format!("ytsearch1:{} - {} audio", artists.first().unwrap_or(&""), t.title),
    ] {
        if youtube_blocked() {
            break;
        }
        if download(t, &url, false)? {
            return Ok(());
        }
    }
    let matches = soundcloud(t)?;
    for url in &matches {
        if download(t, url, true)? {
            return Ok(());
        }
    }
    Err(if !matches.is_empty() {
        "Matching audio was unavailable or incomplete. Try again later."
    } else if youtube_blocked() {
        "YouTube blocked playback. No matching full track on SoundCloud."
    } else {
        "No matching full track on YouTube or SoundCloud."
    }
    .into())
}

#[derive(Default)]
struct State {
    queue: VecDeque<Track>,
    active: HashSet<String>,
    failed: HashMap<String, String>,
    queued: HashSet<String>,
}

#[derive(Clone)]
pub struct Fetcher {
    st: Arc<(Mutex<State>, Condvar)>,
}

impl Fetcher {
    pub fn new(workers: usize, on_change: impl Fn() + Send + Sync + 'static) -> Fetcher {
        let f = Fetcher {
            st: Arc::new((Mutex::new(State::default()), Condvar::new())),
        };
        let notify = Arc::new(on_change);
        for _ in 0..workers {
            let st = f.st.clone();
            let notify = notify.clone();
            std::thread::spawn(move || loop {
                let t = {
                    let (m, cv) = &*st;
                    let mut s = m.lock().unwrap();
                    loop {
                        if let Some(t) = s.queue.pop_front() {
                            s.queued.remove(&t.key);
                            if is_cached(&t.key) || s.active.contains(&t.key) {
                                continue;
                            }
                            s.active.insert(t.key.clone());
                            break t;
                        }
                        s = cv.wait(s).unwrap();
                    }
                };
                notify();
                let res = fetch_track(&t);
                {
                    let mut s = st.0.lock().unwrap();
                    s.active.remove(&t.key);
                    if let Err(reason) = res {
                        s.failed.insert(t.key.clone(), reason);
                    }
                }
                notify();
            });
        }
        f
    }

    /// Queue a track; `urgent` puts it first (the user wants to hear it now).
    pub fn request(&self, t: &Track, urgent: bool) {
        if t.path.is_some() || is_cached(&t.key) {
            return;
        }
        let (m, cv) = &*self.st;
        let mut s = m.lock().unwrap();
        if s.active.contains(&t.key) {
            return;
        }
        if urgent {
            s.failed.remove(&t.key);
            s.queue.retain(|x| x.key != t.key);
            s.queue.push_front(t.clone());
            s.queued.insert(t.key.clone());
        } else if !s.queued.contains(&t.key) && !s.failed.contains_key(&t.key) {
            s.queue.push_back(t.clone());
            s.queued.insert(t.key.clone());
        }
        cv.notify_one();
    }

    pub fn is_active(&self, key: &str) -> bool {
        self.st.0.lock().unwrap().active.contains(key)
    }
    pub fn failure(&self, key: &str) -> Option<String> {
        self.st.0.lock().unwrap().failed.get(key).cloned()
    }
    pub fn failed_count(&self) -> usize {
        self.st.0.lock().unwrap().failed.len()
    }
    pub fn retry(&self, lib: &crate::library::Library) {
        *YOUTUBE_BLOCKED.lock().unwrap() = None;
        let failed = std::mem::take(&mut self.st.0.lock().unwrap().failed);
        for t in lib.remote_tracks().filter(|t| failed.contains_key(&t.key)) {
            self.request(t, false);
        }
    }
    /// (downloading now + waiting)
    pub fn pending(&self) -> usize {
        let s = self.st.0.lock().unwrap();
        s.active.len() + s.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(title: &str, artist: &str) -> Track {
        Track {
            key: "abc".into(),
            title: title.into(),
            artists: vec![artist.into()],
            duration_ms: 150_000,
            cover: None,
            path: None,
        }
    }

    fn result(title: &str, artist: &str) -> Candidate {
        Candidate {
            webpage_url: "https://soundcloud.com/artist/song".into(),
            title: title.into(),
            uploader: Some(artist.into()),
            artist: None,
            duration: 150.3,
        }
    }

    #[test]
    fn recognize_block_and_rate_limit() {
        assert!(needs_login("ERROR: Sign in to confirm you’re not a bot"));
        assert!(needs_login("HTTP Error 429: Too Many Requests"));
        assert!(!needs_login("No matching videos"));
    }

    #[test]
    fn require_full_matching_recording() {
        let t = track("On Time", "swear");
        let mut candidate = result("On Time", "Swear");
        assert!(candidate.rank(&t).is_some());
        candidate.duration = 30.0;
        assert!(candidate.rank(&t).is_none());
        assert!(result("On Time", "Other Artist").rank(&t).is_none());
        assert!(result("On Time (slowed)", "swear").rank(&t).is_none());
        assert!(result("On Time (Cover)", "swear").rank(&t).is_none());
        assert!(result("swear - On Time", "label").rank(&t).is_some());
        assert!(result("swear - On Time (demo)", "label").rank(&t).is_none());
        let mut wrong_host = result("On Time", "swear");
        wrong_host.webpage_url = "https://soundcloud.com.example.com/song".into();
        assert!(wrong_host.rank(&t).is_none());
    }

    #[test]
    fn match_unicode_and_explicit_credits() {
        let t = track("encuéntrame", "ooes");
        assert!(result("encue\u{301}ntrame", "ooes").rank(&t).is_some());
        let mut t = track("Тупой", "Юпи");
        t.artists.push("boogshi".into());
        assert!(result("Юпи, boogshi - Тупой", "label").rank(&t).is_some());
        assert!(result("Тупой (feat. boogshi)", "Юпи").rank(&t).is_some());
        assert!(result("Тупой (feat. another)", "Юпи").rank(&t).is_none());
        assert!(result("Тупой (prod. studio)", "Юпи").rank(&t).is_some());
    }
}
