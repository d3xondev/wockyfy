// Windows: GUI app, so no console window opens next to it. The CLI helpers
// re-attach to the terminal they were started from (see attach_console).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod covers;
mod fetch;
mod fingerprint;
mod library;
mod queue;
mod ui;
mod viz;

use egui::{FontData, FontDefinitions, FontFamily};
use std::sync::Arc;

/// Characters Inter covers itself; no fallback lookup needed.
fn is_common(c: char) -> bool {
    let u = c as u32;
    u < 0x250 || (0x370..0x530).contains(&u) || (0x1E00..0x2070).contains(&u) || c.is_whitespace()
}

/// Fonts for characters Inter doesn't have (fancy unicode names, CJK, ...).
/// Windows has no fontconfig: check a priority list of the fonts that ship
/// with Windows for one that has the glyph. Entries are "path" or
/// "path|index" (index = face inside a .ttc collection).
#[cfg(windows)]
pub fn fallback_fonts_for(text: &str) -> Vec<String> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    let mut dirs: Vec<PathBuf> = vec![];
    dirs.push(PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())).join("Fonts"));
    if let Some(l) = dirs::data_local_dir() {
        dirs.push(l.join(r"Microsoft\Windows\Fonts"));
    }
    // (file, face index) in priority order
    // segoeui/seguisym are always loaded by setup_style: a hit there needs no extra font
    const ALWAYS_LOADED: [&str; 2] = ["segoeui.ttf", "seguisym.ttf"];
    const CANDIDATES: &[(&str, u32)] = &[
        ("segoeui.ttf", 0),
        ("seguisym.ttf", 0),
        ("cambria.ttc", 1), // Cambria Math: 𝓯𝓪𝓷𝓬𝔂 / 𝔣𝔯𝔞𝔨𝔱𝔲𝔯 letters
        ("seguihis.ttf", 0),
        ("msyh.ttc", 0),     // Chinese
        ("YuGothM.ttc", 0),  // Japanese
        ("meiryo.ttc", 0),
        ("malgun.ttf", 0),   // Korean
        ("Nirmala.ttc", 0),  // Indic
        ("Nirmala.ttf", 0),
        ("LeelawUI.ttf", 0), // Thai, Lao, ...
        ("ebrima.ttf", 0),   // African scripts
        ("gadugi.ttf", 0),
        ("mmrtext.ttf", 0),  // Myanmar
        ("seguiemj.ttf", 0), // emoji (drawn in one colour)
        ("simsun.ttc", 0),
        ("arialuni.ttf", 0),
    ];
    let mut loaded: HashMap<(&str, u32), Option<(String, Vec<u8>)>> = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut files: Vec<String> = vec![];
    for c in text.chars() {
        if is_common(c) || !seen.insert(c) {
            continue;
        }
        for &(name, idx) in CANDIDATES {
            let entry = loaded.entry((name, idx)).or_insert_with(|| {
                let path = dirs.iter().map(|d| d.join(name)).find(|p| p.is_file())?;
                Some((path.to_string_lossy().into_owned(), std::fs::read(&path).ok()?))
            });
            let Some((path, bytes)) = entry else { continue };
            let has = ttf_parser::Face::parse(bytes, idx).map(|f| f.glyph_index(c).is_some()).unwrap_or(false);
            if has {
                if ALWAYS_LOADED.contains(&name) {
                    break;
                }
                let key = if idx == 0 { path.clone() } else { format!("{path}|{idx}") };
                if !files.contains(&key) {
                    files.push(key);
                }
                break;
            }
        }
    }
    files
}

/// Fonts for characters Inter/Noto Sans don't have (fancy unicode names,
/// CJK, ...), found through fontconfig.
#[cfg(not(windows))]
pub fn fallback_fonts_for(text: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut files = vec![];
    for c in text.chars() {
        let u = c as u32;
        // one lookup per 128-codepoint block is plenty
        if is_common(c) || !seen.insert(u >> 7) {
            continue;
        }
        let out = std::process::Command::new("fc-list").arg(format!(":charset={u:x}")).arg("file").output();
        if let Ok(o) = out {
            let list = String::from_utf8_lossy(&o.stdout);
            let mut cands: Vec<&str> = list.lines().map(|l| l.trim().trim_end_matches(':')).filter(|l| l.ends_with(".ttf") || l.ends_with(".otf")).collect();
            cands.sort_by_key(|f| (!f.contains("Regular"), f.contains("Serif"), f.len()));
            if let Some(f) = cands.first() {
                if !files.iter().any(|x: &String| x == f) {
                    files.push(f.to_string());
                }
            }
        }
    }
    files
}

pub fn setup_style(ctx: &egui::Context, extra: &[String]) {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: Vec<u8>| {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
    };
    add(&mut fonts, "inter", include_bytes!("../assets/Inter-Regular.ttf").to_vec());
    add(&mut fonts, "inter-sb", include_bytes!("../assets/Inter-SemiBold.ttf").to_vec());
    add(&mut fonts, "inter-display", include_bytes!("../assets/InterDisplay-SemiBold.ttf").to_vec());
    // fallbacks for odd characters in names (fancy unicode, symbols)
    let mut fallbacks = vec![];
    #[cfg(not(windows))]
    let base: Vec<(&str, String)> = [
        ("noto", "/usr/share/fonts/noto/NotoSans-Regular.ttf"),
        ("noto-sym2", "/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf"),
        ("noto-sym", "/usr/share/fonts/noto/NotoSansSymbols-Regular.ttf"),
        ("noto-math", "/usr/share/fonts/noto/NotoSansMath-Regular.ttf"),
        ("dejavu", "/usr/share/fonts/TTF/DejaVuSans.ttf"),
    ]
    .into_iter()
    .map(|(n, p)| (n, p.to_string()))
    .collect();
    // Windows: Segoe UI (accents, Greek, Cyrillic, Arabic, Hebrew...) and Segoe UI Symbol
    #[cfg(windows)]
    let base: Vec<(&str, String)> = {
        let fonts_dir = std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())).join("Fonts");
        [("segoe", "segoeui.ttf"), ("segoe-sym", "seguisym.ttf")]
            .into_iter()
            .map(|(n, f)| (n, fonts_dir.join(f).to_string_lossy().into_owned()))
            .collect()
    };
    for (name, path) in base {
        if let Ok(b) = std::fs::read(&path) {
            add(&mut fonts, name, b);
            fallbacks.push(name.to_string());
        }
    }
    for entry in extra {
        // "path" or "path|face index" (a face inside a .ttc collection)
        let (path, index) = match entry.rsplit_once('|').and_then(|(p, i)| Some((p, i.parse::<u32>().ok()?))) {
            Some(pi) => pi,
            None => (entry.as_str(), 0),
        };
        if let Ok(b) = std::fs::read(path) {
            let mut fd = FontData::from_owned(b);
            fd.index = index;
            fonts.font_data.insert(entry.clone(), Arc::new(fd));
            fallbacks.push(entry.clone());
        }
    }
    let builtin = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let chain = |first: &str| {
        let mut v = vec![first.to_string()];
        v.extend(fallbacks.iter().cloned());
        v.extend(builtin.iter().cloned());
        v
    };
    fonts.families.insert(FontFamily::Proportional, chain("inter"));
    fonts.families.insert(FontFamily::Name("semibold".into()), chain("inter-sb"));
    fonts.families.insert(FontFamily::Name("display".into()), chain("inter-display"));
    ctx.set_fonts(fonts);

    ctx.style_mut(|s| {
        s.visuals = egui::Visuals::dark();
        s.visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(196, 181, 253, 90);
        s.visuals.text_cursor.stroke.color = egui::Color32::WHITE;
        s.visuals.window_corner_radius = 12.into();
        s.visuals.menu_corner_radius = 12.into();
        s.visuals.window_fill = egui::Color32::from_rgb(24, 22, 34);
        s.visuals.panel_fill = egui::Color32::TRANSPARENT;
        s.visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_white_alpha(20);
        s.spacing.scroll.floating = true;
        s.spacing.scroll.bar_width = 6.0;
    });
}

fn cli(args: &[String]) -> bool {
    match args.first().map(|s| s.as_str()) {
        Some("import") => {
            let mut lib = library::Library::load();
            for a in &args[1..] {
                // absolute folder, or a relative one that exists (e.g. .\Music)
                let folder = library::local_folder(a).or_else(|| std::path::Path::new(a).is_dir().then(|| a.into()));
                let r = match folder {
                    Some(p) => library::import_local(&p),
                    None => library::import_spotify(a),
                };
                match r {
                    Ok(p) => {
                        if p.kind == library::Kind::Singles {
                            println!("{} · {}", p.name, p.tracks[0].title);
                        } else {
                            println!("{}: {} songs", p.name, p.tracks.len());
                        }
                        lib.upsert(p);
                    }
                    Err(e) => eprintln!("{a}: {e}"),
                }
            }
            lib.save();
            true
        }
        Some("match") => {
            let offer = args.get(1).is_some_and(|a| a == "--offer-edit");
            let [link, input] = &args[1 + usize::from(offer)..] else {
                eprintln!("Usage: wockyfy match [--offer-edit] <Spotify track link> <audio file or track URL>");
                std::process::exit(2);
            };
            let lib = library::Library::load();
            let id = library::parse_spotify_link(link).filter(|(kind, _)| kind == "track").map(|(_, id)| id);
            let mut tracks = lib.remote_tracks();
            let Some(song) = tracks.find(|t| Some(&t.key) == id.as_ref()) else {
                eprintln!("Import the Spotify track or playlist first");
                std::process::exit(2);
            };
            match fetch::match_recording(song, input, offer) {
                Ok(()) if offer => println!("Short edit available from the song’s right-click menu"),
                Ok(()) => println!("Matched {} - {}", song.artist_line(), song.title),
                Err(e) => { eprintln!("{e}"); std::process::exit(1); }
            }
            true
        }
        // download every Spotify song now (so playback is instant later)
        Some("cache") => {
            let lib = library::Library::load();
            let tracks: Vec<_> = lib
                .remote_tracks()
                .filter(|t| !fetch::is_cached(&t.key))
                .cloned()
                .collect();
            let total = tracks.len();
            let q = std::sync::Mutex::new(tracks);
            let done = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| loop {
                        let Some(t) = q.lock().unwrap().pop() else { return };
                        let r = fetch::fetch_track(&t);
                        let n = done.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        match r {
                            Ok(()) => println!("[{n}/{total}] {} - {}", t.artist_line(), t.title),
                            Err(e) => println!("[{n}/{total}] FAILED {} - {} · {e}", t.artist_line(), t.title),
                        }
                    });
                }
            });
            true
        }
        // try decoding every song in the library (debug aid)
        Some("probe") => {
            let lib = library::Library::load();
            let (mut ok, mut bad) = (0, 0);
            for t in lib.playlists.iter().flat_map(|p| p.tracks.iter()) {
                let path = t.path.clone().unwrap_or_else(|| fetch::audio_path(&t.key));
                if !path.is_file() {
                    continue;
                }
                let r = std::panic::catch_unwind(|| {
                    let f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
                    rodio::Decoder::try_from(f).map(|_| ()).map_err(|e| e.to_string())
                });
                match r {
                    Ok(Ok(())) => ok += 1,
                    Ok(Err(e)) => { bad += 1; println!("ERR   {}: {e}", path.display()) }
                    Err(_) => { bad += 1; println!("PANIC {}", path.display()) }
                }
            }
            println!("{ok} ok, {bad} bad");
            true
        }
        _ => false,
    }
}

fn window_icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png")).map(|i| i.to_rgba8()).unwrap_or_default();
    egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() }
}

/// The Windows build is a GUI app (no console of its own). For the CLI
/// helpers, write to the terminal they were started from, if any.
#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // SAFETY: plain Win32 call with no pointers; failure (no parent console) is fine.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0 {
        // the shell has already printed its prompt: start on a fresh line
        println!();
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if matches!(args.first().map(|s| s.as_str()), Some("import" | "match" | "cache" | "probe")) {
        attach_console();
    }
    if cli(&args) {
        return Ok(());
    }
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("WOCKYFY")
            .with_app_id("wockyfy")
            .with_icon(std::sync::Arc::new(window_icon()))
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([900.0, 600.0])
            .with_decorations(false),
        ..Default::default()
    };
    eframe::run_native("wockyfy", opts, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn windows_font_fallbacks() {
        // plain text needs nothing extra
        assert!(super::fallback_fonts_for("Hello, Beyoncé").is_empty());
        let found = super::fallback_fonts_for("日本語 中文 한국어 𝓯𝓪𝓷𝓬𝔂");
        println!("{found:?}");
        assert!(!found.is_empty());
        for f in &found {
            let path = f.rsplit_once('|').map(|(p, _)| p).unwrap_or(f);
            assert!(std::path::Path::new(path).is_file(), "{path}");
        }
    }
}
