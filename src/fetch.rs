//! Match imported Spotify metadata to public audio and cache full tracks by Spotify ID.

use crate::fingerprint::{ffmpeg, Fingerprint};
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
    #[serde(alias = "channel")]
    uploader: Option<String>,
    artist: Option<String>,
    duration: f64,
}

impl Candidate {
    fn rank(&self, t: &Track) -> Option<(u8, u64)> {
        let duration = (self.duration * 1000.0).round() as u64;
        if !duration_matches(t.duration_ms, duration) {
            return None;
        }
        let song = normalized(&t.title);
        let artist = normalized(t.artists.first()?);
        if artist.is_empty() || song.is_empty() {
            return None;
        }
        let lower = self.title.to_lowercase();
        let lower = lower.trim();
        let lower = [
            " (official audio)",
            " (official lyric video)",
            " (lyrics)",
            " (official video)",
            " (official music video)",
        ]
        .iter()
        .find_map(|s| lower.strip_suffix(s))
        .unwrap_or(lower);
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
        let by_artist = self.uploader.iter().chain(&self.artist).any(|s| {
            s.split([',', '，', '&', ';']).any(|a| normalized(a) == artist)
                || normalized(s.strip_suffix(" - Topic").unwrap_or(s)) == artist
        });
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

    // A title without an artist is only a lead. Never promote it to a full
    // match unless the recording also matches the Spotify sample.
    fn alternate(&self, t: &Track) -> Option<(u8, u64)> {
        let duration = (self.duration * 1000.0).round() as u64;
        if !duration_matches(t.duration_ms, duration) {
            return None;
        }
        let title = normalized(&self.title);
        let song = normalized(&t.title);
        if song.len() < 4 || !title.contains(&song) {
            return None;
        }
        for tag in [
            "remix",
            "cover",
            "instrumental",
            "acoustic",
            "pitch",
            "spedup",
            "speedup",
            "slowed",
            "reverb",
            "demo",
            "mashup",
            "bootleg",
        ] {
            if title.contains(tag) && !song.contains(tag) {
                return None;
            }
        }
        Some((if song == title { 2 } else { 3 }, duration.abs_diff(t.duration_ms)))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Search {
    Music,
    YouTube,
    SoundCloud,
}

impl Search {
    fn accepts(self, url: &str) -> bool {
        match self {
            Self::YouTube | Self::Music => {
                url.starts_with("https://www.youtube.com/watch?v=")
                    || url.starts_with("https://music.youtube.com/watch?v=")
            }
            Self::SoundCloud => url.starts_with("https://soundcloud.com/"),
        }
    }

    fn candidates(self, t: &Track, lines: &str) -> Vec<(bool, String)> {
        let mut results: Vec<_> = lines
            .lines()
            .filter_map(|line| serde_json::from_str::<Candidate>(line).ok())
            .filter(|c| self.accepts(&c.webpage_url))
            .filter_map(|c| Some((c.rank(t).or_else(|| c.alternate(t))?, c.webpage_url)))
            .collect();
        results.sort_by_key(|(rank, _)| *rank);
        let limit = match self {
            Self::Music => 2,
            Self::YouTube => 3,
            Self::SoundCloud => 5,
        };
        results
            .into_iter()
            .map(|((rank, _), url)| (rank >= 2, url))
            .take(limit)
            .collect()
    }

    fn search(self, t: &Track) -> Result<Vec<(bool, String)>, String> {
        let artist = t.artists.first().ok_or("Missing artist")?;
        let (query, credit) = match self {
            Self::Music => {
                let artists: Vec<_> = t.artists.iter().take(2).map(String::as_str).collect();
                let q = format!("{} {}", artists.join(" "), t.title);
                (
                    format!("https://music.youtube.com/search?q={}#songs", enc(&q)),
                    "channel",
                )
            }
            Self::YouTube => (format!("ytsearch10:{artist} {}", t.title), "channel"),
            Self::SoundCloud => (format!("scsearch60:{artist} {}", t.title), "uploader"),
        };
        let result = run(yt_dlp_command()
            .args([
                "--flat-playlist",
                "--playlist-end",
                if self == Self::SoundCloud { "60" } else { "10" },
                "--print",
                &format!("%(.{{webpage_url,title,artist,{credit},duration}})j"),
            ])
            .arg(query))?;
        if self != Self::SoundCloud && needs_login(&String::from_utf8_lossy(&result.stderr)) {
            *YOUTUBE_BLOCKED.lock().unwrap() = Some(Instant::now());
        }
        if !result.status.success() && result.stdout.is_empty() {
            return Err("Audio search failed. Check your connection and retry.".into());
        }
        Ok(self.candidates(t, &String::from_utf8_lossy(&result.stdout)))
    }
}

fn recording_duration(file: &std::path::Path) -> Option<u64> {
    use lofty::prelude::*;
    let duration = lofty::read_from_path(file).ok()?.properties().duration().as_millis() as u64;
    (duration > 0).then_some(duration)
}

/// Keep user-selected edits separate from the Spotify metadata. Read only
/// marked recordings on startup, never probe the disk while drawing rows.
pub fn alternate_durations() -> HashMap<String, u64> {
    let mut durations = HashMap::new();
    if let Ok(files) = std::fs::read_dir(cache_dir().join("audio")) {
        for entry in files.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "alternative") {
                if let (Some(key), Some(ms)) = (path.file_stem(), recording_duration(&path.with_extension("m4a"))) {
                    durations.insert(key.to_string_lossy().into_owned(), ms);
                }
            }
        }
    }
    durations
}

pub fn source(key: &str) -> &'static str {
    let path = audio_path(key);
    if path.with_extension("local").is_file() {
        "Local file"
    } else if path.with_extension("bandcamp").is_file() {
        "Bandcamp"
    } else if path.with_extension("soundcloud").is_file() {
        "SoundCloud"
    } else {
        "YouTube"
    }
}

fn download(t: &Track, src: &str, provider: &str, sample: Option<&Fingerprint>) -> Result<bool, String> {
    let path = audio_path(&t.key);
    let temp = path.with_extension(format!("{}.dl.m4a", std::process::id()));
    let template = temp.with_extension("%(ext)s");
    let _ = std::fs::remove_file(&temp);
    let out = run(yt_dlp_command()
        .args([
            "--no-warnings",
            "-q",
            "--no-progress",
            "--no-playlist",
            "--playlist-items",
            "1",
            "--no-continue",
        ])
        .args(["-f", "bestaudio[ext=m4a]/bestaudio", "-x", "--audio-format", "m4a"])
        .arg("-o")
        .arg(template)
        .arg(src))?;
    let error = String::from_utf8_lossy(&out.stderr);
    if provider == "youtube" && needs_login(&error) {
        *YOUTUBE_BLOCKED.lock().unwrap() = Some(Instant::now());
    }
    if !out.status.success() || !temp.is_file() {
        let _ = std::fs::remove_file(&temp);
        if error.contains("ffmpeg") && error.contains("not found") {
            return Err("Install ffmpeg to prepare audio".into());
        }
        return Ok(false);
    }
    save_recording(t, &temp, provider, src, sample)
}

fn save_recording(
    t: &Track,
    temp: &std::path::Path,
    provider: &str,
    src: &str,
    sample: Option<&Fingerprint>,
) -> Result<bool, String> {
    let path = audio_path(&t.key);
    // A provider can advertise a full track but only serve a short preview.
    let duration = recording_duration(temp).unwrap_or(0);
    // Different releases can have extra silence or a gap between tracks.
    // Permit that only if the actual audio agrees with the reference.
    let length_ok = duration_matches(t.duration_ms, duration)
        || (sample.is_some() && duration.abs_diff(t.duration_ms) <= (t.duration_ms * 6 / 100).min(15_000));
    if duration == 0 || (t.duration_ms > 0 && !length_ok) || sample.is_some_and(|s| !s.matches_file(temp)) {
        let _ = std::fs::remove_file(temp);
        return Ok(false);
    }
    if path.exists() {
        let _ = std::fs::remove_file(temp);
        return Ok(true);
    }
    std::fs::rename(temp, &path).map_err(|e| format!("Cannot save audio ({e})"))?;
    for tag in ["soundcloud", "bandcamp", "local", "alternative"] {
        let marker = path.with_extension(tag);
        if tag == provider {
            let _ = std::fs::write(marker, src);
        } else {
            let _ = std::fs::remove_file(marker);
        }
    }
    Ok(true)
}

/// Keep a matching short edit separate until the listener chooses it.
/// The normal queue can continue looking for a full recording.
fn offer_edit(t: &Track, temp: &std::path::Path, sample: &Fingerprint) -> Result<bool, String> {
    let path = audio_path(&t.key).with_extension("edit.m4a");
    if !recording_duration(temp).is_some_and(|ms| ms > 31_000 && ms < t.duration_ms) || !sample.matches_file(temp) {
        let _ = std::fs::remove_file(temp);
        return Ok(false);
    }
    std::fs::rename(temp, path).map_err(|e| format!("Cannot save alternate recording ({e})"))?;
    Ok(true)
}

pub fn offered_duration(key: &str) -> Option<u64> {
    if is_cached(key) {
        return None;
    }
    recording_duration(&audio_path(key).with_extension("edit.m4a"))
}

pub fn use_edit(key: &str) -> Result<u64, String> {
    let path = audio_path(key);
    let edit = path.with_extension("edit.m4a");
    let ms = offered_duration(key).ok_or("Alternate recording unavailable")?;
    // Both files live in the cache. A concurrent download must never be replaced.
    std::fs::hard_link(&edit, &path).map_err(|e| format!("Cannot use alternate recording ({e})"))?;
    if let Err(e) = std::fs::write(path.with_extension("alternative"), "") {
        let _ = std::fs::remove_file(&path);
        return Err(format!("Cannot label recording ({e})"));
    }
    let _ = std::fs::write(path.with_extension("local"), "");
    let _ = std::fs::remove_file(edit);
    Ok(ms)
}

/// Verify a user-supplied recording without changing the source file.
pub fn match_recording(t: &Track, input: &str, offer: bool) -> Result<(), String> {
    if t.path.is_some() || t.key.is_empty() || !t.key.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Select an imported Spotify song".into());
    }
    if is_cached(&t.key) {
        return Err("This song is already cached".into());
    }
    let input = input.trim().trim_matches('"');
    if offer && !std::path::Path::new(input).is_file() {
        return Err("Choose a local audio file for a short edit".into());
    }
    let sample = Fingerprint::from_spotify(&t.key).ok_or("Spotify has no usable reference sample")?;
    let matched = if input.starts_with("https://soundcloud.com/") {
        download(t, input, "soundcloud", Some(&sample))?
    } else if input
        .strip_prefix("https://")
        .and_then(|s| s.split_once("/track/"))
        .is_some_and(|(host, _)| {
            host.ends_with(".bandcamp.com")
                && host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        })
    {
        download(t, input, "bandcamp", Some(&sample))?
    } else {
        let local = std::path::Path::new(input);
        if !local.is_file() {
            return Err("Choose an audio file or a public SoundCloud or Bandcamp track".into());
        }
        let temp = audio_path(&t.key).with_extension(format!("{}.match.m4a", std::process::id()));
        let status = ffmpeg()
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
            ])
            .arg(local)
            .args(["-vn", "-c:a", "aac", "-b:a", "192k"])
            .arg(&temp)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("Cannot start ffmpeg ({e})"))?;
        if !status.success() {
            let _ = std::fs::remove_file(&temp);
            return Err("Cannot decode this audio file".into());
        }
        if offer {
            offer_edit(t, &temp, &sample)?
        } else {
            save_recording(t, &temp, "local", "", Some(&sample))?
        }
    };
    if matched {
        Ok(())
    } else {
        Err("Could not verify a matching recording of the requested length".into())
    }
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
    let sample = std::cell::OnceCell::new();
    let mut found = false;
    let mut tried = HashSet::new();
    for provider in [Search::YouTube, Search::Music, Search::SoundCloud] {
        let youtube = provider != Search::SoundCloud;
        if youtube && youtube_blocked() {
            continue;
        }
        let matches = match provider.search(t) {
            Ok(matches) => matches,
            Err(_) if youtube || youtube_blocked() => continue,
            Err(e) => return Err(e),
        };
        found |= !matches.is_empty();
        for (verify, url) in matches {
            if youtube && youtube_blocked() {
                break;
            }
            let reference = if verify {
                let Some(fp) = sample.get_or_init(|| Fingerprint::from_spotify(&t.key)).as_ref() else {
                    break;
                };
                Some(fp)
            } else {
                None
            };
            if !tried.insert(url.clone()) {
                continue;
            }
            let name = if youtube { "youtube" } else { "soundcloud" };
            if download(t, &url, name, reference)? {
                return Ok(());
            }
        }
    }
    Err(if youtube_blocked() {
        "YouTube requested verification or limited requests. Check your connection or VPN, then click Retry."
    } else if found {
        "Matching audio was unavailable or incomplete. Try again later."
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
    last_check: Option<Instant>,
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
        let mut state = self.st.0.lock().unwrap();
        // Another process (e.g. the match command) may have filled the cache.
        if !state.failed.is_empty() && state.last_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(3)) {
            state.failed.retain(|key, _| !is_cached(key));
            state.last_check = Some(Instant::now());
        }
        state.failed.len()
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
        assert!(!Search::SoundCloud.accepts(&wrong_host.webpage_url));
    }

    #[test]
    fn search_skips_unrelated_first_result_and_requires_audio_for_uncertain_credits() {
        let song = track("On Time", "swear");
        let lines = r#"{"webpage_url":"https://www.youtube.com/watch?v=wrong","title":"I Swear","duration":150}
{"webpage_url":"https://www.youtube.com/watch?v=maybe","title":"On Time","channel":"another","duration":150}
{"webpage_url":"https://www.youtube.com/watch?v=short","title":"On Time","channel":"swear","duration":30}
{"webpage_url":"https://www.youtube.com/watch?v=cover","title":"On Time (cover)","channel":"swear","duration":150}
{"webpage_url":"https://www.youtube.com/watch?v=right","title":"On Time (Official Audio)","channel":"swear - Topic","duration":151}"#;
        let hits = Search::YouTube.candidates(&song, lines);
        assert_eq!(hits.len(), 2);
        assert!(!hits[0].0 && hits[0].1.ends_with("=right"));
        assert!(hits[1].0 && hits[1].1.ends_with("=maybe"));
        assert!(Search::SoundCloud.candidates(&song, lines).is_empty());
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
