//! Audio for Spotify tracks: Spotify streams full songs only to Premium
//! accounts, so each song is matched on YouTube Music by artist + title
//! (yt-dlp) and cached as m4a in ~/.cache/wockyfy/audio/<spotify id>.m4a.

use crate::library::{cache_dir, data_dir, Track};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};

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
    let mut cmd = Command::new(yt_dlp());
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

/// Blocking: find the song and download it. Returns an error message on failure.
pub fn fetch_track(t: &Track) -> Result<(), String> {
    if is_cached(&t.key) {
        return Ok(());
    }
    let main_artists: Vec<&str> = t.artists.iter().take(2).map(|s| s.as_str()).collect();
    let q = format!("{} {}", main_artists.join(" "), t.title);
    let dir = cache_dir().join("audio");
    let tag = format!("{}.{}.dl", t.key, std::process::id());
    let tmpl = dir.join(format!("{tag}.%(ext)s"));
    let try_src = |src: String| -> bool {
        let st = yt_dlp_command()
            .args(["--no-warnings", "-q", "--no-progress", "--playlist-items", "1"])
            .args(["-f", "bestaudio[ext=m4a]/bestaudio", "-x", "--audio-format", "m4a"])
            .arg("-o")
            .arg(&tmpl)
            .arg(src)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let done = dir.join(format!("{tag}.m4a"));
        if matches!(st, Ok(s) if s.success()) && done.is_file() {
            std::fs::rename(&done, audio_path(&t.key)).is_ok()
        } else {
            false
        }
    };
    if try_src(format!("https://music.youtube.com/search?q={}#songs", enc(&q)))
        || try_src(format!("ytsearch1:{} - {} audio", main_artists.first().unwrap_or(&""), t.title))
    {
        Ok(())
    } else {
        Err(format!("Couldn't find audio for \"{}\"", t.title))
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Track>,
    active: HashSet<String>,
    failed: HashSet<String>,
    queued: HashSet<String>,
}

#[derive(Clone)]
pub struct Fetcher {
    st: Arc<(Mutex<State>, Condvar)>,
}

impl Fetcher {
    pub fn new(workers: usize, on_change: impl Fn() + Send + Sync + 'static) -> Fetcher {
        let f = Fetcher { st: Arc::new((Mutex::new(State::default()), Condvar::new())) };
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
                    if res.is_err() {
                        s.failed.insert(t.key.clone());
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
        } else if !s.queued.contains(&t.key) && !s.failed.contains(&t.key) {
            s.queue.push_back(t.clone());
            s.queued.insert(t.key.clone());
        }
        cv.notify_one();
    }

    pub fn is_active(&self, key: &str) -> bool {
        self.st.0.lock().unwrap().active.contains(key)
    }
    pub fn has_failed(&self, key: &str) -> bool {
        self.st.0.lock().unwrap().failed.contains(key)
    }
    /// (downloading now + waiting)
    pub fn pending(&self) -> usize {
        let s = self.st.0.lock().unwrap();
        s.active.len() + s.queue.len()
    }
}
