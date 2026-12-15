//! Library: Spotify public playlists (read from Spotify's public embed page, no
//! login) and local folders, saved to ~/.local/share/wockyfy/library.json.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Kind {
    Spotify,
    Local,
    Liked,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Track {
    /// Stable key: Spotify track id, or the local file path.
    pub key: String,
    pub title: String,
    pub artists: Vec<String>,
    pub duration_ms: u64,
    /// Cover: an https URL, or "file:<path>" for art embedded in a local file.
    pub cover: Option<String>,
    /// Local file to play (local tracks only).
    pub path: Option<PathBuf>,
}

impl Track {
    pub fn artist_line(&self) -> String {
        self.artists.join(", ")
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub cover: Option<String>,
    pub kind: Kind,
    /// Spotify link or local folder.
    pub source: String,
    pub tracks: Vec<Track>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Library {
    pub playlists: Vec<Playlist>,
    #[serde(default = "default_volume")]
    pub volume: f32,
}

fn default_volume() -> f32 {
    0.7
}

/// Older builds were called haze, then wocky: move their data over once.
fn migrate(base: PathBuf) -> PathBuf {
    let new = base.join("wockyfy");
    for old in ["wocky", "haze"] {
        let old = base.join(old);
        if old.is_dir() && !new.exists() {
            let _ = std::fs::rename(&old, &new);
        }
    }
    new
}

pub fn data_dir() -> PathBuf {
    let d = migrate(dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")));
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn cache_dir() -> PathBuf {
    let d = migrate(dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")));
    let _ = std::fs::create_dir_all(d.join("audio"));
    let _ = std::fs::create_dir_all(d.join("covers"));
    d
}

impl Library {
    pub fn path() -> PathBuf {
        data_dir().join("library.json")
    }
    pub fn load() -> Library {
        let mut lib: Library = std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Library { playlists: vec![], volume: 0.7 });
        // "Liked Songs" always exists and sits first
        let liked = match lib.playlists.iter().position(|p| p.kind == Kind::Liked) {
            Some(i) => lib.playlists.remove(i),
            None => Playlist {
                id: "liked".into(),
                name: "Liked Songs".into(),
                owner: String::new(),
                cover: None,
                kind: Kind::Liked,
                source: String::new(),
                tracks: vec![],
            },
        };
        lib.playlists.insert(0, liked);
        lib
    }
    pub fn save(&self) {
        let tmp = Self::path().with_extension("json.tmp");
        if let Ok(s) = serde_json::to_string_pretty(self) {
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(tmp, Self::path());
            }
        }
    }
    /// Add, or replace a playlist with the same id (re-import refreshes it).
    pub fn upsert(&mut self, p: Playlist) {
        if let Some(old) = self.playlists.iter_mut().find(|x| x.id == p.id) {
            *old = p;
        } else {
            self.playlists.push(p);
        }
    }
}

// ---------------------------------------------------------------- Spotify --

fn http_get(url: &str) -> Result<String, String> {
    ureq::get(url)
        .set("User-Agent", "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130 Safari/537.36")
        .timeout(std::time::Duration::from_secs(20))
        .call()
        .map_err(|e| e.to_string())?
        .into_string()
        .map_err(|e| e.to_string())
}

/// "https://open.spotify.com/playlist/ID?si=.." / "spotify:playlist:ID" -> ("playlist", ID)
pub fn parse_spotify_link(link: &str) -> Option<(String, String)> {
    for kind in ["playlist", "album"] {
        for sep in ["/", ":"] {
            let pat = format!("{kind}{sep}");
            if let Some(i) = link.find(&pat) {
                let id: String = link[i + pat.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                if !id.is_empty() {
                    return Some((kind.to_string(), id));
                }
            }
        }
    }
    None
}

fn best_image(v: &serde_json::Value) -> Option<String> {
    let srcs = v.get("sources")?.as_array()?;
    srcs.iter()
        .filter_map(|s| Some((s.get("width").and_then(|w| w.as_u64()).unwrap_or(0), s.get("url")?.as_str()?)))
        .filter(|(w, _)| *w == 0 || *w <= 640)
        .max_by_key(|(w, _)| *w)
        .map(|(_, u)| u.to_string())
}

/// Read a public Spotify playlist or album. Track covers come from Spotify's
/// oEmbed endpoint (fetched in parallel).
pub fn import_spotify(link: &str) -> Result<Playlist, String> {
    let (kind, id) = parse_spotify_link(link).ok_or("That isn't a Spotify playlist or album link")?;
    let html = http_get(&format!("https://open.spotify.com/embed/{kind}/{id}"))?;
    let start_tag = "<script id=\"__NEXT_DATA__\" type=\"application/json\">";
    let s = html.find(start_tag).ok_or("Couldn't read that playlist. Is it public?")? + start_tag.len();
    let e = html[s..].find("</script>").ok_or("Unexpected page from Spotify")? + s;
    let root: serde_json::Value = serde_json::from_str(&html[s..e]).map_err(|e| e.to_string())?;
    let ent = &root["props"]["pageProps"]["state"]["data"]["entity"];
    if ent.is_null() {
        return Err("Couldn't read that playlist. Is it public?".into());
    }
    let name = ent["name"].as_str().or(ent["title"].as_str()).unwrap_or("Playlist").to_string();
    let owner = ent["subtitle"].as_str().unwrap_or("").replace('\u{a0}', " ");
    let cover = best_image(&ent["coverArt"]);
    let album_cover = if kind == "album" { cover.clone() } else { None };

    let mut tracks: Vec<Track> = ent["trackList"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .filter_map(|t| {
            let uri = t["uri"].as_str()?;
            let tid = uri.rsplit(':').next()?.to_string();
            let artists = t["subtitle"]
                .as_str()
                .unwrap_or("")
                .replace('\u{a0}', " ")
                .split(',')
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .collect();
            Some(Track {
                key: tid,
                title: t["title"].as_str()?.to_string(),
                artists,
                duration_ms: t["duration"].as_u64().unwrap_or(0),
                cover: album_cover.clone(),
                path: None,
            })
        })
        .collect();

    if album_cover.is_none() {
        // per-track album art, 8 at a time
        let keys: Vec<String> = tracks.iter().map(|t| t.key.clone()).collect();
        let covers: Vec<Option<String>> = std::thread::scope(|sc| {
            let chunks: Vec<_> = keys.chunks(keys.len().div_ceil(8).max(1)).collect();
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|chunk| {
                    sc.spawn(move || {
                        chunk
                            .iter()
                            .map(|k| {
                                http_get(&format!("https://open.spotify.com/oembed?url=https://open.spotify.com/track/{k}"))
                                    .ok()
                                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                                    .and_then(|v| v["thumbnail_url"].as_str().map(String::from))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        for (t, c) in tracks.iter_mut().zip(covers) {
            t.cover = c;
        }
    }

    Ok(Playlist {
        id: format!("spotify:{kind}:{id}"),
        name,
        owner,
        cover,
        kind: Kind::Spotify,
        source: link.to_string(),
        tracks,
    })
}

// ------------------------------------------------------------------ Local --

/// If the user typed/pasted a local folder rather than a Spotify link, its path.
/// Accepts `/abs/path`, `~` and `~/...`, and on Windows `C:\...`, `\\server\share`
/// and paths wrapped in quotes (Explorer's "Copy as path").
pub fn local_folder(input: &str) -> Option<PathBuf> {
    let s = input.trim().trim_matches('"').trim();
    if s == "~" {
        return dirs::home_dir();
    }
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        return Some(dirs::home_dir().unwrap_or_default().join(rest));
    }
    let p = PathBuf::from(s);
    if s.starts_with('/') || s.starts_with('\\') || p.is_absolute() {
        Some(p)
    } else {
        None
    }
}

const AUDIO_EXT: [&str; 6] = ["mp3", "m4a", "flac", "ogg", "wav", "aac"];

/// Strip download-site junk such as " - Juice WRLD - SoundLoadMate.com".
fn clean_title(s: &str) -> String {
    let mut t = s.trim().to_string();
    for junk in ["SoundLoadMate.com", "SoundCloudMate.com"] {
        if let Some(i) = t.find(junk) {
            t.truncate(i);
            // drop the " - uploader - " part before the site name
            let trimmed = t.trim_end_matches([' ', '-']).to_string();
            t = match trimmed.rfind(" - ") {
                Some(j) if j > 0 => trimmed[..j].to_string(),
                _ => trimmed,
            };
        }
    }
    t.trim().trim_end_matches([' ', '-']).to_string()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| AUDIO_EXT.contains(&x.to_ascii_lowercase().as_str()))
                .unwrap_or(false)
            {
                out.push(p);
            }
        }
    }
}

pub fn import_local(dir: &Path) -> Result<Playlist, String> {
    use lofty::prelude::*;
    if !dir.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    let mut files = vec![];
    walk(dir, &mut files);
    files.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    // folder art as fallback
    let folder_art = ["Folder.jpg", "folder.jpg", "cover.jpg", "Cover.jpg", "AlbumArtSmall.jpg"]
        .iter()
        .find_map(|n| {
            let mut found = None;
            let mut stack = vec![dir.to_path_buf()];
            while let Some(d) = stack.pop() {
                if d.join(n).is_file() {
                    found = Some(d.join(n));
                    break;
                }
                if let Ok(rd) = std::fs::read_dir(&d) {
                    stack.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
                }
            }
            found
        })
        .map(|p| format!("img:{}", p.display()));

    let tracks = files
        .into_iter()
        .map(|p| {
            let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let mut title = clean_title(&stem);
            let mut artists = vec![];
            let mut duration_ms = 0;
            let mut has_pic = false;
            if let Ok(tf) = lofty::read_from_path(&p) {
                duration_ms = tf.properties().duration().as_millis() as u64;
                if let Some(tag) = tf.primary_tag().or(tf.first_tag()) {
                    if let Some(t) = tag.title() {
                        let c = clean_title(&t);
                        if !c.is_empty() {
                            title = c;
                        }
                    }
                    if let Some(a) = tag.artist() {
                        artists = vec![a.trim().to_string()];
                    }
                    has_pic = !tag.pictures().is_empty();
                }
            }
            Track {
                key: p.display().to_string(),
                title,
                artists,
                duration_ms,
                cover: if has_pic { Some(format!("file:{}", p.display())) } else { folder_art.clone() },
                path: Some(p),
            }
        })
        .collect();

    let name = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or("Local".into());
    Ok(Playlist {
        id: format!("local:{}", dir.display()),
        name,
        owner: "Local files".into(),
        cover: folder_art,
        kind: Kind::Local,
        source: dir.display().to_string(),
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn links() {
        assert_eq!(
            parse_spotify_link("https://open.spotify.com/playlist/2CNFnsku451I6EkEvoy3t9?si=7ed2"),
            Some(("playlist".into(), "2CNFnsku451I6EkEvoy3t9".into()))
        );
        assert_eq!(parse_spotify_link("spotify:album:abc123"), Some(("album".into(), "abc123".into())));
        assert_eq!(parse_spotify_link("https://example.com"), None);
    }
    #[test]
    fn titles() {
        assert_eq!(
            clean_title("autograph (on my line) [prod. nick mira, Klimax] - Juice WRLD - SoundLoadMate.com"),
            "autograph (on my line) [prod. nick mira, Klimax]"
        );
        assert_eq!(clean_title("GoPro"), "GoPro");
    }
    #[test]
    fn folders() {
        assert!(local_folder("https://open.spotify.com/playlist/abc").is_none());
        assert!(local_folder("spotify:playlist:abc").is_none());
        assert_eq!(local_folder("/home/x/Music"), Some(PathBuf::from("/home/x/Music")));
        assert!(local_folder("~/Music").is_some());
        #[cfg(windows)]
        {
            assert_eq!(local_folder("C:\\Users\\x\\Music"), Some(PathBuf::from("C:\\Users\\x\\Music")));
            assert_eq!(local_folder("\"D:\\My Songs\""), Some(PathBuf::from("D:\\My Songs")));
            assert!(local_folder("\\\\nas\\music").is_some());
        }
    }
}
