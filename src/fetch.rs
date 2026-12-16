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

/// Prefer WOCKYFY's private install, then a bundled executable, then PATH.
fn tool(name: &str) -> Command {
    let binary = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_owned()));
    let private = data_dir().join("bin").join(&binary);
    let exe = std::iter::once(private)
        .chain(sibling.iter().map(|dir| dir.join(&binary)))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(binary));
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Some(dir) = sibling.filter(|d| d.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX)).is_file()) {
        if name == "spotdl" {
            cmd.arg("--ffmpeg")
                .arg(dir.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX)));
        } else {
            cmd.arg("--ffmpeg-location").arg(dir);
        }
    }
    cmd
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
    if path.with_extension("spotdl").is_file() {
        "spotDL"
    } else if path.with_extension("local").is_file() {
        "Local file"
    } else if path.with_extension("bandcamp").is_file() {
        "Bandcamp"
    } else if path.with_extension("soundcloud").is_file() {
        "SoundCloud"
    } else {
        "YouTube"
    }
}

fn download(t: &Track, src: &str, provider: &str, sample: &Fingerprint) -> Result<bool, String> {
    let path = audio_path(&t.key);
    let temp = path.with_extension(format!("{}.dl.m4a", std::process::id()));
    let template = temp.with_extension("%(ext)s");
    let _ = std::fs::remove_file(&temp);
    let out = run(tool("yt-dlp")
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
    sample: &Fingerprint,
) -> Result<bool, String> {
    let path = audio_path(&t.key);
    // A provider can advertise a full track but only serve a short preview.
    let duration = recording_duration(temp).unwrap_or(0);
    // Different releases can have extra silence or a gap between tracks.
    // Permit that only if the actual audio agrees with the reference.
    let length_ok = duration_matches(t.duration_ms, duration)
        || (provider != "spotdl" && duration.abs_diff(t.duration_ms) <= (t.duration_ms * 6 / 100).min(15_000));
    if duration == 0 || !length_ok || !sample.matches_file(temp) {
        let _ = std::fs::remove_file(temp);
        return Ok(false);
    }
    if path.exists() {
        let _ = std::fs::remove_file(temp);
        return Ok(true);
    }
    std::fs::rename(temp, &path).map_err(|e| format!("Cannot save audio ({e})"))?;
    for tag in ["spotdl", "soundcloud", "bandcamp", "local", "alternative"] {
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
        download(t, input, "soundcloud", &sample)?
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
        download(t, input, "bandcamp", &sample)?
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
            save_recording(t, &temp, "local", "", &sample)?
        }
    };
    if matched {
        Ok(())
    } else {
        Err("Could not verify a matching recording of the requested length".into())
    }
}

fn valid_id(key: &str) -> bool {
    key.len() == 22 && key.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn spotdl_command(key: &str) -> Command {
    let mut cmd = tool("spotdl");
    cmd.arg("download")
        .arg(format!("https://open.spotify.com/track/{key}"))
        .args([
            "--format",
            "m4a",
            "--output",
            "track.{output-ext}",
            "--threads",
            "1",
            "--headless",
            "--simple-tui",
            "--max-retries",
            "1",
            "--save-errors",
            "errors.txt",
            "--lyrics",
            "--audio",
            "youtube-music",
            "youtube",
            "soundcloud",
            "bandcamp",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

// spotDL can return exit status 0 even when it didn't find a track.
// Always use an empty folder and check the actual audio before publishing it.
struct DownloadDir(PathBuf);

impl Drop for DownloadDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn spotdl_error(detail: &str) -> &'static str {
    if detail.contains("No results found") {
        "spotDL found no matching recording."
    } else if detail.contains("AudioProviderError") || detail.contains("Sign in to confirm") {
        "spotDL could not download the audio. Check your connection or VPN, then retry."
    } else {
        "spotDL returned no audio. Check spotDL and FFmpeg, then retry."
    }
}

pub fn fetch_track(t: &Track) -> Result<(), String> {
    if t.path.is_some() {
        return Ok(());
    }
    if !valid_id(&t.key) {
        return Err("Invalid Spotify track ID".into());
    }
    if is_cached(&t.key) {
        return Ok(());
    }
    let sample = Fingerprint::from_spotify(&t.key)
        .ok_or("Cannot verify this track. Check Spotify preview availability and FFmpeg.")?;
    let path = audio_path(&t.key).with_extension(format!("{}.spotdl-tmp", std::process::id()));
    std::fs::create_dir(&path).map_err(|e| format!("Cannot prepare spotDL folder ({e})"))?;
    let work = DownloadDir(path);
    let mut child = spotdl_command(&t.key)
        .current_dir(&work.0)
        .spawn()
        .map_err(|e| format!("Cannot start spotDL. Install spotDL and FFmpeg ({e})"))?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(180) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("spotDL timed out. Try again later.".into());
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let file = work.0.join("track.m4a");
    if !status.success() || !file.is_file() {
        let detail = std::fs::read_to_string(work.0.join("errors.txt")).unwrap_or_default();
        return Err(spotdl_error(&detail).into());
    }
    if !save_recording(t, &file, "spotdl", "", &sample)? {
        return Err("spotDL returned a different recording or length. Nothing was saved.".into());
    }
    Ok(())
}

/// Keep rejected cache entries recoverable. Never touch imported local files.
pub fn reject_recording(t: &Track) -> Result<(), String> {
    if t.path.is_some() || !valid_id(&t.key) {
        return Err("Select an imported Spotify song".into());
    }
    let path = audio_path(&t.key);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let backup = path.with_file_name("rejected").join(format!("{}-{stamp}", t.key));
    std::fs::create_dir_all(&backup).map_err(|e| e.to_string())?;
    std::fs::rename(&path, backup.join("track.m4a")).map_err(|e| format!("Cannot set aside recording ({e})"))?;
    for tag in ["spotdl", "soundcloud", "bandcamp", "local", "alternative"] {
        let _ = std::fs::rename(path.with_extension(tag), backup.join(tag));
    }
    Ok(())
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

    #[test]
    fn spotify_track_only() {
        let id = "4hFPL74N6P01PNc2yYE2aN";
        assert!(valid_id(id));
        for other in [
            "",
            "../track",
            "--help",
            "file:///tmp/test.m4a",
            "0123456789abcdefghijk/",
        ] {
            assert!(!valid_id(other));
        }
        let cmd = spotdl_command(id);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
        assert!(args
            .windows(2)
            .any(|p| p == ["download", "https://open.spotify.com/track/4hFPL74N6P01PNc2yYE2aN"]));
        assert!(args.windows(2).any(|p| p == ["--output", "track.{output-ext}"]));
        assert!(!args
            .iter()
            .any(|a| a == "--user-auth" || a == "--cookie-file" || a == "--dont-filter-results"));
    }

    #[test]
    fn short_or_long_results_do_not_count_as_full_tracks() {
        assert!(duration_matches(113371, 113300));
        assert!(!duration_matches(113371, 60000));
        assert!(!duration_matches(113371, 30000));
        assert!(!duration_matches(113371, 143000));
        assert!(!duration_matches(0, 0));
    }

    #[test]
    fn distinguish_no_match_and_download_failure() {
        assert!(spotdl_error("LookupError: No results found for song").contains("no matching"));
        assert!(spotdl_error("AudioProviderError: YT-DLP download error").contains("connection"));
        assert!(spotdl_error("").contains("FFmpeg"));
    }

    #[test]
    fn local_files_are_never_rejected_or_replaced() {
        let local = Track {
            key: "4hFPL74N6P01PNc2yYE2aN".into(),
            title: "song".into(),
            artists: vec![],
            duration_ms: 123000,
            cover: None,
            path: Some("local.mp3".into()),
        };
        assert!(reject_recording(&local).is_err());
        assert_eq!(fetch_track(&local), Ok(()));
    }
}
