//! Library: Spotify tracks, albums and playlists (read from Spotify's public embed page, no
//! login) and local folders, saved to ~/.local/share/wockyfy/library.json.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Kind {
    Spotify,
    Local,
    Liked,
    Singles,
    Custom,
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

impl Playlist {
    /// Copies the track metadata, leaving the original audio and cache key intact.
    pub fn add_track(&mut self, track: &Track) -> bool {
        if self.tracks.iter().any(|t| t.key == track.key) {
            return false;
        }
        self.tracks.push(track.clone());
        true
    }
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
    pub fn create_playlist(&mut self, name: &str) -> Result<usize, &'static str> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Enter a playlist name");
        }
        if self.playlists.iter().any(|p| p.kind == Kind::Custom && p.name.to_lowercase() == name.to_lowercase()) {
            return Err("You already have a playlist with that name");
        }
        let index = self.playlists.len();
        self.playlists.push(Playlist {
            id: format!("custom:{name}"),
            name: name.into(),
            owner: String::new(),
            kind: Kind::Custom,
            source: String::new(),
            cover: None,
            tracks: vec![],
        });
        Ok(index)
    }

    pub fn remote_tracks(&self) -> impl Iterator<Item = &Track> {
        let mut seen = std::collections::HashSet::new();
        self.playlists.iter().flat_map(|p| &p.tracks)
            .filter(move |t| t.path.is_none() && seen.insert(&t.key))
    }

    /// Refresh imported collections, but accumulate individual track links.
    pub fn upsert(&mut self, p: Playlist) -> usize {
        if let Some(i) = self.playlists.iter().position(|old| old.id == p.id) {
            if p.kind == Kind::Singles {
                for t in p.tracks {
                    if let Some(old) = self.playlists[i].tracks.iter_mut().find(|old| old.key == t.key) {
                        *old = t;
                    } else {
                        self.playlists[i].tracks.push(t);
                    }
                }
            } else {
                self.playlists[i] = p;
            }
            i
        } else {
            self.playlists.push(p);
            self.playlists.len() - 1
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

/// Accept Spotify share links (including localized and embed URLs) and URIs.
pub fn parse_spotify_link(link: &str) -> Option<(String, String)> {
    let link = link.trim().split(['?', '#']).next()?;
    let (kind, id) = if let Some(uri) = link.strip_prefix("spotify:") {
        let (prefix, id) = uri.rsplit_once(':')?;
        (prefix.rsplit(':').next()?, id)
    } else {
        let url = link.strip_prefix("https://").or_else(|| link.strip_prefix("http://")).unwrap_or(link);
        let path = url.strip_prefix("open.spotify.com/")?.trim_end_matches('/');
        let (prefix, id) = path.rsplit_once('/')?;
        (prefix.rsplit('/').next()?, id)
    };
    if matches!(kind, "track" | "playlist" | "album") && !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()) {
        Some((kind.into(), id.into()))
    } else {
        None
    }
}

fn best_image(v: &serde_json::Value) -> Option<String> {
    // Albums expose coverArt.sources, individual tracks use visualIdentity.image.
    let srcs = v.get("sources").unwrap_or(v).as_array()?;
    srcs.iter()
        .filter_map(|s| {
            let width = s.get("width").or_else(|| s.get("maxWidth")).and_then(|w| w.as_u64()).unwrap_or(0);
            Some((width, s.get("url")?.as_str()?))
        })
        .filter(|(w, _)| *w == 0 || *w <= 640)
        .max_by_key(|(w, _)| *w)
        .map(|(_, u)| u.to_string())
}

/// Read a public Spotify track, playlist or album.
pub fn import_spotify(link: &str) -> Result<Playlist, String> {
    let (kind, id) = parse_spotify_link(link).ok_or("Paste a Spotify track, playlist or album link, or a folder path")?;
    let html = http_get(&format!("https://open.spotify.com/embed/{kind}/{id}"))?;
    parse_embed(&kind, &id, link, &html)
}

fn embed_entity(html: &str) -> Result<serde_json::Value, String> {
    let marker = html.find("id=\"__NEXT_DATA__\"").ok_or("Couldn't read that Spotify link. Is it public?")?;
    let s = marker + html[marker..].find('>').ok_or("Unexpected page from Spotify")? + 1;
    let e = html[s..].find("</script>").ok_or("Unexpected page from Spotify")? + s;
    let mut root: serde_json::Value = serde_json::from_str(&html[s..e]).map_err(|e| e.to_string())?;
    let ent = root.pointer_mut("/props/pageProps/state/data/entity").map(serde_json::Value::take).unwrap_or_default();
    if ent.is_null() {
        return Err("Couldn't read that Spotify link. Is it public?".into());
    }
    Ok(ent)
}

/// An explicitly requested preview stays in memory, separate from full tracks.
pub fn spotify_preview(id: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let html = http_get(&format!("https://open.spotify.com/embed/track/{id}"))?;
    let entity = embed_entity(&html)?;
    let url = entity["audioPreview"]["url"].as_str()
        .filter(|url| url.starts_with("https://p.scdn.co/mp3-preview/"))
        .ok_or("Spotify has no preview for this track")?;
    let response = ureq::get(url).timeout(std::time::Duration::from_secs(15))
        .call().map_err(|_| "Spotify preview unavailable")?;
    let mut bytes = vec![];
    response.into_reader().take(2 * 1024 * 1024).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn parse_embed(kind: &str, id: &str, link: &str, html: &str) -> Result<Playlist, String> {
    let ent = embed_entity(html)?;
    let name = ent["name"].as_str().or(ent["title"].as_str());
    let owner = ent["subtitle"].as_str().unwrap_or("").replace('\u{a0}', " ");
    let cover = best_image(&ent["coverArt"]);
    if kind == "track" {
        let title = name.filter(|s| !s.trim().is_empty()).ok_or("Missing Spotify track title")?;
        let mut artists: Vec<_> = ent["artists"].as_array().into_iter().flatten()
            .filter_map(|a| a["name"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .collect();
        if artists.is_empty() && !owner.is_empty() {
            artists.push(owner);
        }
        let track = Track {
            key: id.into(),
            title: title.into(),
            artists,
            duration_ms: ent["duration"].as_u64().unwrap_or(0),
            cover: cover.or_else(|| best_image(&ent["visualIdentity"]["image"])),
            path: None,
        };
        return Ok(Playlist {
            id: "spotify:singles".into(),
            name: "Imported Songs".into(),
            owner: String::new(),
            kind: Kind::Singles,
            source: String::new(),
            cover: None,
            tracks: vec![track],
        });
    }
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
        name: name.unwrap_or("Playlist").to_owned(),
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
    fn embed(kind: &str, id: &str, entity: serde_json::Value) -> Result<Playlist, String> {
        let data = serde_json::json!({"props":{"pageProps":{"state":{"data":{"entity":entity}}}}});
        let html = format!(r#"<script id="__NEXT_DATA__" type="application/json">{data}</script>"#);
        parse_embed(kind, id, &format!("spotify:{kind}:{id}"), &html)
    }

    #[test]
    fn track_links_and_uris() {
        for input in [
            "https://open.spotify.com/track/abc123?si=xyz",
            "https://open.spotify.com/intl-de/track/abc123/#details",
            "https://open.spotify.com/embed/track/abc123",
            "spotify:track:abc123",
        ] {
            assert_eq!(parse_spotify_link(input), Some(("track".into(), "abc123".into())));
        }
        for bad in ["spotify:track:", "https://example.com/track/abc", "spotify:track:bad/path", "spotify:artist:abc"] {
            assert_eq!(parse_spotify_link(bad), None);
        }
    }

    #[test]
    fn single_track_uses_largest_visual_identity_image() {
        let single = embed("track", "one", serde_json::json!({
            "name": "First",
            "visualIdentity": {"image": [
                {"maxWidth": 300, "url": "medium"},
                {"maxWidth": 640, "url": "large"},
                {"maxWidth": 64, "url": "small"}
            ]}
        })).unwrap();
        assert_eq!(single.tracks[0].cover.as_deref(), Some("large"));
    }

    #[test]
    fn track_imports_share_one_collection_and_refresh_in_place() {
        let mut lib = Library::default();
        let first = embed("track", "one", serde_json::json!({
            "name": "First", "duration": 123456,
            "artists": [{"name": "A, B"}, {"name": "C"}],
            "coverArt": {"sources": [{"width": 640, "url": "cover"}]}
        })).unwrap();
        let t = &first.tracks[0];
        assert_eq!(t.key, "one");
        assert_eq!(t.duration_ms, 123456);
        assert_eq!(t.artists, ["A, B", "C"]);
        assert_eq!(t.cover.as_deref(), Some("cover"));
        lib.upsert(first);
        lib.upsert(embed("track", "two", serde_json::json!({"title":"Second", "subtitle":"Artist"})).unwrap());
        lib.upsert(embed("track", "one", serde_json::json!({"name":"Updated"})).unwrap());
        assert_eq!(lib.playlists.len(), 1);
        let tracks = &lib.playlists[0].tracks;
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "Updated");
        assert_eq!(tracks[1].artists, ["Artist"]);
        assert!(embed("track", "bad", serde_json::json!({})).is_err());
    }

    #[test]
    fn custom_playlists_keep_local_and_spotify_tracks_after_reload() {
        let mut lib = Library::default();
        let album = embed("album", "album1", serde_json::json!({
            "name":"Record", "coverArt":{"sources":[{"url":"art"}]},
            "trackList":[{"uri":"spotify:track:one", "title":"First", "subtitle":"Artist"}]
        })).unwrap();
        let song = album.tracks[0].clone();
        lib.upsert(album);
        assert!(lib.create_playlist("   ").is_err());
        let index = lib.create_playlist("  Road trip  ").unwrap();
        assert!(lib.create_playlist("road TRIP").is_err());
        let pl = &mut lib.playlists[index];
        assert!(pl.add_track(&song));
        assert!(!pl.add_track(&song));
        let local = Track {
            key: "my.flac".into(), path: Some("my.flac".into()), title: "Local".into(), ..song
        };
        assert!(pl.add_track(&local));
        assert_eq!(lib.remote_tracks().count(), 1);
        lib.playlists.remove(0);
        let saved = serde_json::to_string(&lib).unwrap();
        let loaded: Library = serde_json::from_str(&saved).unwrap();
        let pl = &loaded.playlists[0];
        assert_eq!(pl.name, "Road trip");
        assert_eq!(pl.kind, Kind::Custom);
        assert_eq!(pl.tracks[0].key, "one");
        assert_eq!(pl.tracks[0].cover.as_deref(), Some("art"));
        assert_eq!(pl.tracks[1].path.as_deref(), Some(Path::new("my.flac")));
        assert_eq!(loaded.remote_tracks().count(), 1);
    }

    #[test]
    fn links() {
        assert_eq!(
            parse_spotify_link("https://open.spotify.com/playlist/2CNFnsku451I6EkEvoy3t9?si=7ed2"),
            Some(("playlist".into(), "2CNFnsku451I6EkEvoy3t9".into()))
        );
        assert_eq!(parse_spotify_link("spotify:album:abc123"), Some(("album".into(), "abc123".into())));
        assert_eq!(parse_spotify_link("spotify:user:someone:playlist:abc"), Some(("playlist".into(), "abc".into())));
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
