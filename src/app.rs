use crate::covers::{Done, Job, Loader};
use crate::fetch::{audio_path, is_cached, Fetcher};
use crate::library::{import_local, import_spotify, Kind, Library, Playlist, Track};
use crate::queue::Queue;
use crate::ui::{self, *};
use egui::*;
use rodio::{Decoder, OutputStream, Sink, Source};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

fn library_text(lib: &Library) -> String {
    let mut s = String::new();
    for p in &lib.playlists {
        s.push_str(&p.name);
        s.push_str(&p.owner);
        for t in &p.tracks {
            s.push_str(&t.title);
            s.push_str(&t.artist_line());
        }
    }
    s
}

// ------------------------------------------------------------------ audio --

const PREVIEW: &str = "Spotify preview";

struct Audio {
    stream: OutputStream,
    sink: Option<Sink>,
    ring: crate::viz::Shared,
}

impl Audio {
    fn new() -> Option<Audio> {
        let mut stream = rodio::OutputStreamBuilder::open_default_stream().ok()?;
        stream.log_on_drop(false);
        Some(Audio { stream, sink: None, ring: crate::viz::shared() })
    }
    fn play(&mut self, p: &Path, vol: f32) -> Result<(), String> {
        if let Some(s) = self.sink.take() {
            s.stop();
        }
        let f = std::fs::File::open(p).map_err(|e| e.to_string())?;
        // try_from(File) gives the decoder the length + seekability m4a needs
        let dec = Decoder::try_from(f).map_err(|e| format!("can't decode: {e}"))?;
        self.play_source(dec, vol);
        Ok(())
    }
    fn play_source(&mut self, dec: impl Source + Send + 'static, vol: f32) {
        let sink = Sink::connect_new(self.stream.mixer());
        sink.set_volume(vol * vol);
        sink.append(crate::viz::Tap::new(dec, self.ring.clone()));
        self.sink = Some(sink);
    }
    fn stop(&mut self) {
        if let Some(s) = self.sink.take() {
            s.stop();
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum PState {
    Idle,
    Loading,
    Playing,
    Paused,
}

#[derive(PartialEq, Clone, Copy)]
enum Repeat {
    Off,
    All,
    One,
}

#[derive(Default)]
struct PlaylistDialog {
    song: Option<Track>,
    name: String,
    error: Option<&'static str>,
    focus: bool,
}

pub struct App {
    lib: Library,
    alternates: HashMap<String, u64>,
    sel: usize,
    query: String,
    link: String,
    importing: Option<Receiver<Result<Playlist, String>>>,
    audio: Option<Audio>,
    playlist_dialog: Option<PlaylistDialog>,
    queue: Queue,
    now: Option<Track>,
    audio_source: Option<&'static str>,
    preview_rx: Option<Receiver<Result<Vec<u8>, String>>>,
    state: PState,
    repeat: Repeat,
    fetcher: Fetcher,
    covers: Loader,
    thumbs: HashMap<String, Option<TextureHandle>>,
    requested: HashSet<String>,
    bg_src: Option<String>,
    bg: Option<(TextureHandle, Color32)>,
    bg_prev: Option<(TextureHandle, Color32)>,
    bg_t: f32,
    toast: Option<(String, f64)>,
    seek_drag: Option<f32>,
    scroll_to_top: bool,
    viz: crate::viz::Analyzer,
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> App {
        let lib = Library::load();
        let extra = crate::fallback_fonts_for(&library_text(&lib));
        crate::setup_style(&cc.egui_ctx, &extra);
        let ctx = cc.egui_ctx.clone();
        let fetcher = Fetcher::new(3, move || ctx.request_repaint());
        // get every Spotify song ready in the background
        for t in lib.remote_tracks() {
            fetcher.request(t, false);
        }
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7);
        let sel = if lib.playlists[0].tracks.is_empty() && lib.playlists.len() > 1 { 1 } else { 0 };
        App {
            lib,
            alternates: crate::fetch::alternate_durations(),
            sel,
            query: String::new(),
            link: String::new(),
            importing: None,
            audio: Audio::new(),
            playlist_dialog: None,
            queue: Queue::new(seed),
            now: None,
            audio_source: None,
            preview_rx: None,
            state: PState::Idle,
            repeat: Repeat::Off,
            fetcher,
            covers: Loader::new(6, cc.egui_ctx.clone()),
            thumbs: HashMap::new(),
            requested: HashSet::new(),
            bg_src: None,
            bg: None,
            bg_prev: None,
            bg_t: 1.0,
            toast: None,
            seek_drag: None,
            scroll_to_top: false,
            viz: crate::viz::Analyzer::new(),
        }
    }

    fn toast(&mut self, ctx: &Context, s: impl Into<String>) {
        self.toast = Some((s.into(), ctx.input(|i| i.time)));
    }

    fn cur_track(&self) -> Option<&Track> {
        self.now.as_ref()
    }

    fn is_liked(&self, key: &str) -> bool {
        self.lib.playlists[0].tracks.iter().any(|t| t.key == key)
    }

    fn remove_track(&mut self, pl: usize, i: usize) {
        self.lib.playlists[pl].tracks.remove(i);
        self.queue.remove(pl, i);
        self.lib.save();
    }

    fn add_track(&mut self, pl: usize, t: &Track) {
        if self.lib.playlists[pl].add_track(t) {
            self.queue.extend_to(pl, self.lib.playlists[pl].tracks.len());
            self.lib.save();
        }
    }

    fn toggle_like(&mut self, t: &Track) {
        if let Some(i) = self.lib.playlists[0].tracks.iter().position(|x| x.key == t.key) {
            self.remove_track(0, i);
        } else {
            self.add_track(0, t);
        }
    }

    fn select_playlist(&mut self, pl: usize) {
        self.sel = pl;
        self.query.clear();
        self.scroll_to_top = true;
    }

    fn stop_queue(&mut self) {
        self.queue.start(0, 0, None);
        self.now = None;
        self.audio_source = None;
        self.preview_rx = None;
        self.state = PState::Idle;
        if let Some(a) = &mut self.audio {
            a.stop();
        }
    }

    fn remove_playlist(&mut self, i: usize) {
        self.lib.playlists.remove(i);
        if self.queue.playlist == i {
            self.stop_queue();
        } else if self.queue.playlist > i {
            self.queue.playlist -= 1;
        }
        if self.sel == i {
            self.select_playlist(0);
        } else if self.sel > i {
            self.sel -= 1;
        }
        self.lib.save();
    }

    fn accent(&self) -> Color32 {
        let def = Color32::from_rgb(196, 181, 253);
        let a = self.bg.as_ref().map(|b| b.1).unwrap_or(def);
        let b = self.bg_prev.as_ref().map(|b| b.1).unwrap_or(def);
        lerp_color(b, a, self.bg_t)
    }

    fn thumb(&mut self, src: &Option<String>) -> Option<TextureId> {
        let src = src.as_ref()?;
        if let Some(t) = self.thumbs.get(src) {
            return t.as_ref().map(|t| t.id());
        }
        if self.requested.insert(src.clone()) {
            self.covers.request(Job::Thumb(src.clone()));
        }
        None
    }

    // ---------------------------------------------------------- playback --

    fn play_playlist(&mut self, ctx: &Context, pl: usize, start: Option<usize>) {
        let n = self.lib.playlists[pl].tracks.len();
        if n == 0 {
            return;
        }
        self.queue.start(pl, n, start);
        self.load_current(ctx);
    }

    fn load_current(&mut self, ctx: &Context) {
        let Some((pl, ti)) = self.queue.current() else { return };
        let t = self.lib.playlists[pl].tracks[ti].clone();
        let mut playing = t.clone();
        if let Some(&ms) = self.alternates.get(&t.key) {
            playing.duration_ms = ms;
        }
        self.now = Some(playing);
        self.audio_source = None;
        self.preview_rx = None;
        self.prefetch();
        let path: Option<PathBuf> = match &t.path {
            Some(p) => Some(p.clone()),
            None if is_cached(&t.key) => Some(audio_path(&t.key)),
            None => None,
        };
        match path {
            Some(p) => self.start_file(ctx, &p),
            None => {
                if let Some(a) = &mut self.audio {
                    a.stop();
                }
                self.fetcher.request(&t, true);
                self.state = PState::Loading;
            }
        }
    }

    fn preview(&mut self, pl: usize, i: usize) {
        let t = self.lib.playlists[pl].tracks[i].clone();
        self.queue.start(pl, self.lib.playlists[pl].tracks.len(), Some(i));
        if let Some(a) = &mut self.audio {
            a.stop();
        }
        let key = t.key.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::library::spotify_preview(&key));
        });
        self.preview_rx = Some(rx);
        self.now = Some(t);
        self.audio_source = Some(PREVIEW);
        self.state = PState::Loading;
    }

    fn prefetch(&self) {
        for i in self.queue.upcoming().take(2) {
            let t = &self.lib.playlists[self.queue.playlist].tracks[i];
            if self.fetcher.failure(&t.key).is_none() {
                self.fetcher.request(t, true);
            }
        }
    }

    fn toggle_shuffle(&mut self) {
        self.queue.toggle_shuffle();
        self.prefetch();
    }

    fn start_file(&mut self, ctx: &Context, p: &Path) {
        let vol = self.lib.volume;
        let res = match &mut self.audio {
            Some(a) => a.play(p, vol),
            None => Err("No audio output found".into()),
        };
        match res {
            Ok(()) => {
                self.audio_source = self.now.as_ref().filter(|t| t.path.is_none()).map(|t| crate::fetch::source(&t.key));
                self.state = PState::Playing;
            }
            Err(e) => {
                self.state = PState::Idle;
                self.toast(ctx, e);
            }
        }
    }

    fn step(&mut self, ctx: &Context, dir: i32, auto: bool) {
        if auto && self.repeat == Repeat::One && self.queue.current().is_some() {
            self.load_current(ctx);
            return;
        }
        // "previous" restarts the song if we're a few seconds in
        if dir < 0 && self.position_ms() > 3000 {
            self.seek(0.0);
            return;
        }
        // Manual selection can retry a failed track. During autoplay, move
        // past known failures without retrying an entire unavailable playlist.
        let wrap = !auto || self.repeat == Repeat::All;
        for _ in 0..self.lib.playlists[self.queue.playlist].tracks.len() {
            if !self.queue.advance(dir, wrap) {
                break;
            }
            let Some((pl, i)) = self.queue.current() else { break };
            let t = &self.lib.playlists[pl].tracks[i];
            if !auto || self.fetcher.failure(&t.key).is_none() || is_cached(&t.key) {
                self.load_current(ctx);
                return;
            }
        }
        self.state = PState::Idle;
        if let Some(a) = &mut self.audio {
            a.stop();
        }
    }

    fn toggle(&mut self, ctx: &Context) {
        match self.state {
            PState::Playing => {
                if let Some(s) = self.audio.as_ref().and_then(|a| a.sink.as_ref()) {
                    s.pause();
                }
                self.state = PState::Paused;
            }
            PState::Paused => {
                if let Some(s) = self.audio.as_ref().and_then(|a| a.sink.as_ref()) {
                    s.play();
                }
                self.state = PState::Playing;
            }
            PState::Idle => {
                if self.queue.current().is_some() {
                    self.load_current(ctx);
                } else {
                    let sel = self.sel.min(self.lib.playlists.len().saturating_sub(1));
                    if !self.lib.playlists.is_empty() {
                        self.play_playlist(ctx, sel, None);
                    }
                }
            }
            PState::Loading => {}
        }
    }

    fn position_ms(&self) -> u64 {
        self.audio.as_ref().and_then(|a| a.sink.as_ref()).map(|s| s.get_pos().as_millis() as u64).unwrap_or(0)
    }

    fn seek(&mut self, secs: f32) {
        if let Some(s) = self.audio.as_ref().and_then(|a| a.sink.as_ref()) {
            let _ = s.try_seek(Duration::from_secs_f32(secs.max(0.0)));
        }
    }

    fn set_volume(&mut self, v: f32) {
        self.lib.volume = v.clamp(0.0, 1.0);
        if let Some(s) = self.audio.as_ref().and_then(|a| a.sink.as_ref()) {
            s.set_volume(self.lib.volume * self.lib.volume);
        }
    }

    // ------------------------------------------------------------- tick --

    fn tick(&mut self, ctx: &Context) {
        while let Ok(d) = self.covers.rx.try_recv() {
            match d {
                Done::Thumb(src, img) => {
                    let tex = img.map(|i| ctx.load_texture(&src, i, TextureOptions::LINEAR));
                    self.thumbs.insert(src, tex);
                }
                Done::Backdrop(src, r) => {
                    if Some(&src) == self.bg_src.as_ref() {
                        if let Some((img, accent)) = r {
                            let tex = ctx.load_texture(format!("bg:{src}"), img, TextureOptions::LINEAR);
                            self.bg_prev = self.bg.take();
                            self.bg = Some((tex, accent));
                            self.bg_t = 0.0;
                        }
                    }
                }
            }
        }
        // backdrop follows the playing song, else the open playlist
        let want = self
            .cur_track()
            .and_then(|t| t.cover.clone())
            .or_else(|| self.lib.playlists.get(self.sel).and_then(|p| p.cover.clone().or_else(|| p.tracks.first()?.cover.clone())));
        if want.is_some() && want != self.bg_src {
            self.bg_src = want.clone();
            self.covers.request(Job::Backdrop(want.unwrap()));
        }
        if self.bg_t < 1.0 {
            self.bg_t = (self.bg_t + ctx.input(|i| i.stable_dt).min(0.05) / 0.9).min(1.0);
            ctx.request_repaint();
        }

        if let Some(rx) = &self.importing {
            if let Ok(r) = rx.try_recv() {
                self.importing = None;
                match r {
                    Ok(p) => {
                        let single = p.kind == Kind::Singles;
                        let msg = if single {
                            format!("{} · Imported Songs", p.tracks[0].title)
                        } else {
                            format!("Added {} · {} songs", p.name, p.tracks.len())
                        };
                        for t in &p.tracks {
                            self.fetcher.request(t, false);
                        }
                        let i = self.lib.upsert(p);
                        if self.queue.playlist == i {
                            let tracks = &self.lib.playlists[i].tracks;
                            if single {
                                // Only append newly imported songs. Preserve shuffle history.
                                self.queue.extend_to(i, tracks.len());
                            } else if let Some(now) = &self.now {
                                if let Some(at) = tracks.iter().position(|t| t.key == now.key) {
                                    self.queue.start(i, tracks.len(), Some(at));
                                } else {
                                    self.stop_queue();
                                }
                            }
                        }
                        self.lib.save();
                        let extra = crate::fallback_fonts_for(&library_text(&self.lib));
                        crate::setup_style(ctx, &extra);
                        self.select_playlist(i);
                        self.link.clear();
                        self.toast(ctx, msg);
                    }
                    Err(e) => self.toast(ctx, e),
                }
            }
        }

        match self.state {
            PState::Loading => {
                if let Some(rx) = &self.preview_rx {
                    if let Ok(result) = rx.try_recv() {
                        self.preview_rx = None;
                        let decoded = result.and_then(|bytes| Decoder::try_from(std::io::Cursor::new(bytes))
                            .map_err(|_| "Could not decode Spotify preview".to_owned()));
                        match (decoded, &mut self.audio) {
                            (Ok(dec), Some(audio)) => {
                                if let Some(t) = &mut self.now {
                                    t.duration_ms = dec.total_duration().map(|d| d.as_millis() as u64).unwrap_or(30_000);
                                }
                                audio.play_source(dec, self.lib.volume);
                                self.state = PState::Playing;
                            }
                            (result, _) => {
                                self.state = PState::Idle;
                                self.audio_source = None;
                                self.toast(ctx, result.err().unwrap_or_else(|| "No audio output found".into()));
                            }
                        }
                    }
                } else if let Some(t) = self.cur_track().cloned() {
                    if is_cached(&t.key) {
                        self.start_file(ctx, &audio_path(&t.key));
                    } else if let Some(reason) = self.fetcher.failure(&t.key) {
                        self.toast(ctx, format!("{} · {reason}", t.title));
                        if self.repeat == Repeat::One {
                            self.state = PState::Idle;
                        } else {
                            self.step(ctx, 1, true);
                        }
                    }
                }
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            PState::Playing => {
                let empty = self.audio.as_ref().and_then(|a| a.sink.as_ref()).map(|s| s.empty()).unwrap_or(true);
                if empty && self.audio_source == Some(PREVIEW) {
                    self.state = PState::Idle;
                } else if empty {
                    self.step(ctx, 1, true);
                }
                ctx.request_repaint_after(Duration::from_millis(33));
            }
            _ => {}
        }
        if self.fetcher.pending() > 0 {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn start_import(&mut self) {
        let link = self.link.trim().to_string();
        if link.is_empty() || self.importing.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.importing = Some(rx);
        std::thread::spawn(move || {
            let r = match crate::library::local_folder(&link) {
                Some(p) => import_local(&p),
                None => import_spotify(&link),
            };
            let _ = tx.send(r);
        });
    }

    fn keys(&mut self, ctx: &Context) {
        if self.playlist_dialog.is_some() || ctx.wants_keyboard_input() {
            return;
        }
        let (space, left, right, n, p, up, down) = ctx.input(|i| {
            (
                i.key_pressed(Key::Space),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::N) || (i.modifiers.ctrl && i.key_pressed(Key::ArrowRight)),
                i.key_pressed(Key::P) || (i.modifiers.ctrl && i.key_pressed(Key::ArrowLeft)),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
            )
        });
        let ctrl = ctx.input(|i| i.modifiers.ctrl);
        if space {
            self.toggle(ctx);
        }
        if n {
            self.step(ctx, 1, false);
        } else if p {
            self.step(ctx, -1, false);
        } else if left && !ctrl {
            self.seek(self.position_ms() as f32 / 1000.0 - 5.0);
        } else if right && !ctrl {
            self.seek(self.position_ms() as f32 / 1000.0 + 5.0);
        }
        if up {
            self.set_volume(self.lib.volume + 0.05);
        }
        if down {
            self.set_volume(self.lib.volume - 0.05);
        }
    }
}

// ---------------------------------------------------------------- drawing --

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
        self.keys(ctx);
        CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| {
            let full = ui.max_rect();
            self.draw_background(ui, full);
            let pad = 12.0;
            let title = Rect::from_min_max(full.min, pos2(full.max.x, full.min.y + 44.0));
            let player = Rect::from_min_max(pos2(full.min.x + pad, full.max.y - pad - 88.0), pos2(full.max.x - pad, full.max.y - pad));
            let side = Rect::from_min_max(pos2(full.min.x + pad, title.max.y), pos2(full.min.x + pad + 268.0, player.min.y - pad));
            let main = Rect::from_min_max(pos2(side.max.x + pad, title.max.y), pos2(full.max.x - pad, player.min.y - pad));
            self.draw_titlebar(ui, title);
            glass(ui.painter(), side, R);
            glass(ui.painter(), main, R);
            glass(ui.painter(), player, R);
            self.draw_viz(ui, full, player);
            ui.scope_builder(UiBuilder::new().max_rect(side), |ui| self.draw_sidebar(ui, side));
            ui.scope_builder(UiBuilder::new().max_rect(main), |ui| self.draw_main(ui, main));
            ui.scope_builder(UiBuilder::new().max_rect(player), |ui| self.draw_player(ui, player));
            self.draw_toast(ui, main);
            self.window_resize(ui, full);
        });
        self.draw_playlist_dialog(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.lib.save();
    }
}

fn liked_tile(ui: &Ui, rect: Rect, r: u8) {
    let p = ui.painter();
    p.rect_filled(rect, r, Color32::from_rgb(76, 48, 170));
    let inner = rect.shrink(r as f32 * 0.4);
    vgradient(p, inner, Color32::from_rgba_premultiplied(0, 0, 0, 0), Color32::from_rgba_premultiplied(50, 90, 110, 120));
    p.rect_stroke(rect, r, Stroke::new(1.0_f32, white(30)), StrokeKind::Inside);
    icon(p, rect.center(), rect.width() * 0.42, Icon::Heart(true), white(240));
}

fn paint_cover(ui: &Ui, rect: Rect, tex: Option<TextureId>, r: u8, seed: &str) {
    match tex {
        Some(id) => {
            Image::new((id, rect.size())).corner_radius(r).paint_at(ui, rect);
        }
        None => {
            // soft placeholder tinted from the name
            let h = seed.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
            let c = Color32::from_rgb(60 + (h % 70) as u8, 50 + ((h >> 8) % 60) as u8, 90 + ((h >> 16) % 80) as u8);
            ui.painter().rect_filled(rect, r, c.gamma_multiply(0.55));
            ui.painter().rect_stroke(rect, r, Stroke::new(1.0_f32, white(16)), StrokeKind::Inside);
        }
    }
}

impl App {
    fn draw_background(&mut self, ui: &Ui, full: Rect) {
        let p = ui.painter();
        p.rect_filled(full, 0, Color32::from_rgb(14, 12, 22));
        let cover_rect = |tex: &TextureHandle| {
            let s = full.width().max(full.height()) * 1.25;
            let _ = tex;
            Rect::from_center_size(full.center(), vec2(s, s))
        };
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        if let Some((tex, _)) = &self.bg_prev {
            p.image(tex.id(), cover_rect(tex), uv, Color32::WHITE);
        }
        if let Some((tex, _)) = &self.bg {
            let a = (self.bg_t * 255.0) as u8;
            p.image(tex.id(), cover_rect(tex), uv, white(a));
        }
        if self.bg.is_none() {
            vgradient(p, full, Color32::from_rgb(52, 36, 92), Color32::from_rgb(12, 10, 24));
        }
        // keep it moody and readable
        p.rect_filled(full, 0, Color32::from_black_alpha(55));
        vgradient(p, full, Color32::from_black_alpha(0), Color32::from_black_alpha(120));
    }

    /// Spectrum along the bottom edge + a bass glow, behind the glass.
    fn draw_viz(&mut self, ui: &Ui, full: Rect, player: Rect) {
        let live = self.state == PState::Playing;
        let dt = ui.input(|i| i.stable_dt).min(0.05);
        if let Some(a) = &self.audio {
            let ring = a.ring.clone();
            self.viz.update(&ring, live, dt);
        }
        if !self.viz.active() {
            return;
        }
        ui.ctx().request_repaint();
        let p = ui.painter();
        let accent = self.accent();
        let tint = |a: f32| {
            let a = a.clamp(0.0, 1.0);
            Color32::from_rgba_premultiplied((accent.r() as f32 * a) as u8, (accent.g() as f32 * a) as u8, (accent.b() as f32 * a) as u8, (255.0 * a) as u8)
        };
        // bass glow rising from the bottom
        let b = self.viz.bass;
        let _ = full;
        // bass makes the player glass breathe
        p.rect_filled(player, R, tint(0.03 + 0.10 * b * b));
        // bars live inside the player bar, behind its controls, clear of the round corners
        let area = player.shrink2(vec2(R as f32, 1.0));
        let p = &p.with_clip_rect(area);
        let full = area;
        // bars, mirrored from the centre outwards: bass in the middle
        let n = crate::viz::BANDS;
        let total = n * 2;
        let w = full.width() / total as f32;
        let maxh = player.height() * 0.85;
        for i in 0..total {
            let band = if i < n { n - 1 - i } else { i - n };
            let v = self.viz.bands[band];
            if v < 0.01 {
                continue;
            }
            let h = 3.0 + v.powf(1.6) * maxh * (0.85 + 0.15 * b);
            let x0 = full.min.x + i as f32 * w + w * 0.18;
            let bar = Rect::from_min_max(pos2(x0, full.max.y - h), pos2(x0 + w * 0.64, full.max.y + 4.0));
            let top = tint(0.02 + 0.05 * v);
            let mut m = egui::epaint::Mesh::default();
            m.colored_vertex(bar.left_top(), top);
            m.colored_vertex(bar.right_top(), top);
            m.colored_vertex(bar.left_bottom(), tint(0.16 + 0.10 * v));
            m.colored_vertex(bar.right_bottom(), tint(0.16 + 0.10 * v));
            m.add_triangle(0, 1, 2);
            m.add_triangle(1, 2, 3);
            p.add(Shape::mesh(m));
        }
    }

    fn draw_titlebar(&mut self, ui: &mut Ui, r: Rect) {
        let resp = ui.interact(r, ui.id().with("titlebar"), Sense::click_and_drag());
        let maxed = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        if resp.drag_started_by(PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if resp.double_clicked() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maxed));
        }
        let accent = self.accent();
        let c = pos2(r.min.x + 30.0, r.center().y + 2.0);
        let _ = accent;
        ui::text(ui, pos2(c.x - 8.0, c.y), Align2::LEFT_CENTER, "WOCKYFY", semibold(14.0), white(230), 120.0);

        let y = r.center().y + 2.0;
        let x = r.max.x - 28.0;
        if icon_button(ui, pos2(x, y), 28.0, Icon::Close, white(200), "close").clicked() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
        if icon_button(ui, pos2(x - 34.0, y), 28.0, Icon::Maximize, white(200), "max").clicked() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maxed));
        }
        if icon_button(ui, pos2(x - 68.0, y), 28.0, Icon::Minimize, white(200), "min").clicked() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
        }
    }

    fn window_resize(&mut self, ui: &Ui, full: Rect) {
        let ctx = ui.ctx();
        if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
            return;
        }
        let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else { return };
        let m = 6.0;
        let (l, r, t, b) = (p.x < full.min.x + m, p.x > full.max.x - m, p.y < full.min.y + m, p.y > full.max.y - m);
        use egui::ResizeDirection as D;
        let dir = match (l, r, t, b) {
            (true, _, true, _) => Some(D::NorthWest),
            (_, true, true, _) => Some(D::NorthEast),
            (true, _, _, true) => Some(D::SouthWest),
            (_, true, _, true) => Some(D::SouthEast),
            (true, ..) => Some(D::West),
            (_, true, ..) => Some(D::East),
            (_, _, true, _) => Some(D::North),
            (_, _, _, true) => Some(D::South),
            _ => None,
        };
        if let Some(d) = dir {
            ctx.set_cursor_icon(match d {
                D::North | D::South => CursorIcon::ResizeVertical,
                D::East | D::West => CursorIcon::ResizeHorizontal,
                D::NorthWest | D::SouthEast => CursorIcon::ResizeNwSe,
                _ => CursorIcon::ResizeNeSw,
            });
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(d));
            }
        }
    }

    fn draw_playlist_dialog(&mut self, ctx: &Context) {
        let Some(mut dialog) = self.playlist_dialog.take() else { return };
        let mut target = None;
        let mut create = false;
        let mut cancel = false;
        let accent = self.accent();
        let frame = Frame::popup(&ctx.style()).inner_margin(20).corner_radius(16)
            .fill(Color32::from_rgb(28, 26, 38)).stroke(Stroke::new(1.0_f32, white(36)));
        let modal = Modal::new(Id::new("playlist_dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            let heading = if dialog.song.is_some() { "Add to playlist" } else { "New playlist" };
            ui.label(RichText::new(heading).font(display(23.0)).color(white(245)));
            if let Some(song) = &dialog.song {
                ui.add(Label::new(RichText::new(&song.title).font(regular(14.0)).color(white(165))).truncate());
                ScrollArea::vertical().max_height(190.0).show(ui, |ui| {
                    for (i, pl) in self.lib.playlists.iter().enumerate().filter(|(_, p)| p.kind == Kind::Custom) {
                        let added = pl.tracks.iter().any(|t| t.key == song.key);
                        let label = if added { format!("Added · {}", pl.name) } else { pl.name.clone() };
                        let button = Button::new(RichText::new(label).font(semibold(14.0)))
                            .min_size(vec2(340.0, 34.0)).corner_radius(8).truncate();
                        if ui.add_enabled(!added, button).clicked() {
                            target = Some(i);
                        }
                    }
                });
                ui.separator();
                ui.label(RichText::new("New playlist").font(semibold(14.0)));
            }
            let input = ui.add(TextEdit::singleline(&mut dialog.name).hint_text("Playlist name")
                .font(regular(15.0)).char_limit(80).desired_width(f32::INFINITY).margin(vec2(10.0, 9.0)));
            if dialog.focus {
                input.request_focus();
                dialog.focus = false;
            }
            if input.changed() {
                dialog.error = None;
            }
            if let Some(error) = dialog.error {
                ui.colored_label(Color32::from_rgb(255, 166, 166), error);
            }
            let enter = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if dialog.song.is_some() { "Create and add" } else { "Create" };
                let button = Button::new(RichText::new(label).font(semibold(14.0)).color(Color32::from_rgb(16, 14, 24)))
                    .fill(accent).min_size(vec2(130.0, 34.0)).corner_radius(17);
                create = ui.add_enabled(!dialog.name.trim().is_empty(), button).clicked() || enter;
                cancel = ui.button("Cancel").clicked();
            });
        });
        if cancel || modal.should_close() {
            return;
        }
        if create {
            match self.lib.create_playlist(&dialog.name) {
                Ok(i) => {
                    target = Some(i);
                    let extra = crate::fallback_fonts_for(&library_text(&self.lib));
                    crate::setup_style(ctx, &extra);
                }
                Err(error) => {
                    dialog.error = Some(error);
                    dialog.focus = true;
                }
            }
        }
        if let Some(i) = target {
            if let Some(song) = &dialog.song {
                self.add_track(i, song);
                self.toast(ctx, format!("Added to {}", self.lib.playlists[i].name));
            } else {
                self.lib.save();
                self.select_playlist(i);
            }
        } else {
            self.playlist_dialog = Some(dialog);
        }
    }

    fn draw_sidebar(&mut self, ui: &mut Ui, r: Rect) {
        let ctx = ui.ctx().clone();
        let inner = r.shrink(14.0);
        ui::text(ui, pos2(inner.min.x + 6.0, inner.min.y + 8.0), Align2::LEFT_TOP, "LIBRARY", semibold(11.0), white(120), 200.0);

        let create = Rect::from_min_size(pos2(inner.max.x - 112.0, inner.min.y), vec2(112.0, 27.0));
        let button = Button::new(RichText::new("+ New playlist").font(semibold(13.0)).color(self.accent()))
            .fill(white(15)).corner_radius(14);
        if ui.put(create, button).clicked() {
            self.playlist_dialog = Some(PlaylistDialog { focus: true, ..Default::default() });
        }

        // import box at the bottom
        let imp = Rect::from_min_max(pos2(inner.min.x, inner.max.y - 40.0), inner.max);
        let pending = self.fetcher.pending();
        let failed = self.fetcher.failed_count();
        let list_bottom = imp.min.y - 10.0 - if pending > 0 { 26.0 } else { 0.0 }
            - if failed > 0 { 34.0 } else { 0.0 };
        let list = Rect::from_min_max(pos2(inner.min.x, inner.min.y + 34.0), pos2(inner.max.x, list_bottom));

        let accent = self.accent();
        let playing_pl = if self.state != PState::Idle { self.queue.current().map(|c| c.0) } else { None };
        ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
            ui.set_clip_rect(list);
            ScrollArea::vertical().id_salt("side").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for i in 0..self.lib.playlists.len() {
                    let (row, resp) = ui.allocate_exact_size(vec2(list.width(), 58.0), Sense::click());
                    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                    let selected = i == self.sel;
                    let fill = if selected { 26.0 } else { 12.0 * h };
                    if fill > 0.0 {
                        ui.painter().rect_filled(row, 12, white(fill as u8));
                    }
                    let (name, count, kind, cover) = {
                        let p = &self.lib.playlists[i];
                        (p.name.clone(), p.tracks.len(), p.kind.clone(), p.cover.clone().or_else(|| p.tracks.first().and_then(|t| t.cover.clone())))
                    };
                    let cr = Rect::from_min_size(row.min + vec2(8.0, 8.0), vec2(42.0, 42.0));
                    if kind == Kind::Liked {
                        liked_tile(ui, cr, 8);
                    } else {
                        let tex = self.thumb(&cover);
                        paint_cover(ui, cr, tex, 8, &name);
                    }
                    let tx = cr.max.x + 12.0;
                    let tw = row.max.x - tx - 22.0;
                    ui::text(ui, pos2(tx, row.center().y - 9.0), Align2::LEFT_CENTER, &name, semibold(14.0), white(240), tw);
                    let prefix = match kind {
                        Kind::Spotify | Kind::Singles => "Spotify · ",
                        Kind::Local => "Local · ",
                        Kind::Custom => "Playlist · ",
                        Kind::Liked => "",
                    };
                    let sub = format!("{prefix}{count} song{}", if count == 1 { "" } else { "s" });
                    ui::text(ui, pos2(tx, row.center().y + 10.0), Align2::LEFT_CENTER, &sub, regular(12.0), white(130), tw);
                    if playing_pl == Some(i) {
                        eq_bars(ui.painter(), pos2(row.max.x - 16.0, row.center().y), ui.input(|i| i.time), accent, self.state == PState::Playing);
                    }
                    if resp.clicked() {
                        self.select_playlist(i);
                    }
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    resp.context_menu(|ui| {
                        if self.lib.playlists[i].kind == Kind::Spotify && ui.button("Refresh from Spotify").clicked() {
                            self.link = self.lib.playlists[i].source.clone();
                            self.start_import();
                            ui.close_menu();
                        }
                        if self.lib.playlists[i].kind != Kind::Liked && ui.button("Remove").clicked() {
                            self.remove_playlist(i);
                            ui.close_menu();
                        }
                    });
                    if i >= self.lib.playlists.len() - 1 {
                        break;
                    }
                }
            });
        });

        if failed > 0 {
            let row = Rect::from_min_size(pos2(imp.min.x, imp.min.y - 36.0), vec2(imp.width(), 26.0));
            let color = Color32::from_rgb(255, 202, 153);
            ui::text(ui, pos2(row.min.x + 5.0, row.center().y), Align2::LEFT_CENTER,
                &format!("{failed} unavailable"), semibold(12.5), color, 150.0);
            let retry = Rect::from_min_size(pos2(row.max.x - 78.0, row.min.y), vec2(78.0, row.height()));
            let button = Button::new(RichText::new("Retry").font(semibold(13.0)).color(color))
                .fill(white(18)).corner_radius(13);
            if ui.put(retry, button).on_hover_text("Retry unavailable songs across your library").clicked() {
                self.fetcher.retry(&self.lib);
            }
        }
        if pending > 0 {
            let y = imp.min.y - 20.0 - if failed > 0 { 34.0 } else { 0.0 };
            spinner(ui.painter(), pos2(inner.min.x + 12.0, y), 5.0, ctx.input(|i| i.time), white(150));
            ui::text(ui, pos2(inner.min.x + 26.0, y), Align2::LEFT_CENTER, &format!("Finding audio · {pending} left"), regular(12.0), white(140), inner.width() - 30.0);
        }

        // import field
        ui.painter().rect_filled(imp, 12, Color32::from_black_alpha(50));
        ui.painter().rect_stroke(imp, 12, Stroke::new(1.0_f32, white(18)), StrokeKind::Inside);
        let field = Rect::from_min_max(imp.min + vec2(12.0, 0.0), pos2(imp.max.x - 40.0, imp.max.y));
        let busy = self.importing.is_some();
        let te = ui.put(
            field,
            TextEdit::singleline(&mut self.link)
                .hint_text(RichText::new(if busy { "Importing…" } else { "Spotify link or folder path" }).color(white(110)))
                .frame(false)
                .font(regular(13.0))
                .text_color(white(230))
                .vertical_align(Align::Center)
                .interactive(!busy),
        );
        let enter = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let bc = pos2(imp.max.x - 20.0, imp.center().y);
        if busy {
            spinner(ui.painter(), bc, 7.0, ctx.input(|i| i.time), white(200));
            ctx.request_repaint();
        } else if icon_button(ui, bc, 28.0, Icon::Plus, white(210), "import").clicked() || enter {
            self.start_import();
        }
    }

    fn draw_main(&mut self, ui: &mut Ui, r: Rect) {
        let Some(pl) = self.lib.playlists.get(self.sel).cloned() else {
            let c = r.center();
            ui::text(ui, c - vec2(0.0, 12.0), Align2::CENTER_CENTER, "Nothing here yet", display(28.0), white(230), r.width());
            ui::text(ui, c + vec2(0.0, 20.0), Align2::CENTER_CENTER, "Paste a Spotify link on the left.", regular(14.0), white(140), r.width());
            return;
        };
        let accent = self.accent();
        let inner = r.shrink(24.0);

        // ---- header
        let cover_r = Rect::from_min_size(inner.min, vec2(176.0, 176.0));
        let pcover = pl.cover.clone().or_else(|| pl.tracks.first().and_then(|t| t.cover.clone()));
        let tex = self.thumb(&pcover);
        shadow(ui.painter(), cover_r, 14, 12, 40, 110);
        if pl.kind == Kind::Liked {
            liked_tile(ui, cover_r, 14);
        } else {
            paint_cover(ui, cover_r, tex, 14, &pl.name);
        }
        let hx = cover_r.max.x + 26.0;
        let hw = inner.max.x - hx;
        let kind_label = match pl.kind {
            Kind::Spotify => "SPOTIFY PLAYLIST",
            Kind::Singles => "SPOTIFY TRACKS",
            Kind::Custom => "YOUR PLAYLIST",
            Kind::Local => "LOCAL FILES",
            Kind::Liked => "YOUR LIKES",
        };
        ui::text(ui, pos2(hx, cover_r.min.y + 26.0), Align2::LEFT_CENTER, kind_label, semibold(11.0), white(150), hw);
        ui::text(ui, pos2(hx - 2.0, cover_r.min.y + 66.0), Align2::LEFT_CENTER, &pl.name, display(46.0), white(250), hw);
        let total: u64 = pl.tracks.iter().map(|t| self.alternates.get(&t.key).copied().unwrap_or(t.duration_ms)).sum();
        let mins = total / 60000;
        let dur = if mins >= 60 { format!("{} h {} min", mins / 60, mins % 60) } else { format!("{mins} min") };
        let meta = if pl.owner.is_empty() || pl.kind == Kind::Local {
            format!("{} song{} · {dur}", pl.tracks.len(), if pl.tracks.len() == 1 { "" } else { "s" })
        } else {
            format!("{} · {} songs · {dur}", pl.owner, pl.tracks.len())
        };
        ui::text(ui, pos2(hx, cover_r.min.y + 106.0), Align2::LEFT_CENTER, &meta, regular(14.0), white(170), hw);

        // play + shuffle buttons
        let by = cover_r.max.y - 22.0;
        let play_c = pos2(hx + 22.0, by);
        let presp = ui.interact(Rect::from_center_size(play_c, vec2(44.0, 44.0)), ui.id().with("bigplay"), Sense::click());
        let ph = ui.ctx().animate_bool_with_time(presp.id, presp.hovered(), 0.12);
        ui.painter().circle_filled(play_c, 22.0 + ph * 1.5, accent);
        let this_playing = self.queue.current().map(|c| c.0) == Some(self.sel) && self.state == PState::Playing;
        icon(ui.painter(), play_c, 18.0, if this_playing { Icon::Pause } else { Icon::Play }, Color32::from_rgb(16, 14, 24));
        if presp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if presp.clicked() {
            if self.queue.current().map(|c| c.0) == Some(self.sel) && self.state != PState::Idle {
                self.toggle(&ui.ctx().clone());
            } else {
                self.play_playlist(&ui.ctx().clone(), self.sel, None);
            }
        }
        let sh_col = if self.queue.shuffle { accent } else { white(170) };
        if icon_button(ui, pos2(play_c.x + 50.0, by), 36.0, Icon::Shuffle, sh_col, "hshuffle").clicked() {
            self.toggle_shuffle();
        }
        if self.queue.shuffle {
            ui.painter().circle_filled(pos2(play_c.x + 50.0, by + 15.0), 2.0, accent);
        }

        // search
        let sr = Rect::from_min_size(pos2(inner.max.x - 230.0, by - 17.0), vec2(230.0, 34.0));
        ui.painter().rect_filled(sr, 17, Color32::from_black_alpha(45));
        ui.painter().rect_stroke(sr, 17, Stroke::new(1.0_f32, white(16)), StrokeKind::Inside);
        icon(ui.painter(), pos2(sr.min.x + 18.0, sr.center().y), 14.0, Icon::Search, white(150));
        ui.put(
            Rect::from_min_max(sr.min + vec2(34.0, 0.0), sr.max - vec2(14.0, 0.0)),
            TextEdit::singleline(&mut self.query)
                .hint_text(RichText::new("Search in playlist").color(white(100)))
                .frame(false)
                .font(regular(13.0))
                .text_color(white(230))
                .vertical_align(Align::Center),
        );

        // ---- track list
        let head_y = cover_r.max.y + 26.0;
        let cols = |x0: f32, x1: f32| (x0 + 10.0, x0 + 46.0, x1 - 14.0);
        let (c_idx, c_title, c_dur) = cols(inner.min.x, inner.max.x);
        ui::text(ui, pos2(c_idx + 8.0, head_y), Align2::CENTER_CENTER, "#", semibold(12.0), white(110), 30.0);
        ui::text(ui, pos2(c_title, head_y), Align2::LEFT_CENTER, "Title", semibold(12.0), white(110), 200.0);
        ui::text(ui, pos2(c_dur, head_y), Align2::RIGHT_CENTER, "Time", semibold(12.0), white(110), 80.0);
        ui.painter().hline(inner.x_range(), head_y + 14.0, Stroke::new(1.0_f32, white(16)));

        let q = self.query.to_lowercase();
        let idx: Vec<usize> = (0..pl.tracks.len())
            .filter(|&i| q.is_empty() || pl.tracks[i].title.to_lowercase().contains(&q) || pl.tracks[i].artist_line().to_lowercase().contains(&q))
            .collect();
        let list = Rect::from_min_max(pos2(r.min.x + 12.0, head_y + 20.0), pos2(r.max.x - 12.0, r.max.y - 8.0));
        if pl.kind == Kind::Liked && pl.tracks.is_empty() {
            ui::text(ui, pos2(list.center().x, list.min.y + 60.0), Align2::CENTER_CENTER, "Songs you like show up here. Hover a song and tap the heart.", regular(14.0), white(150), list.width());
        }
        if pl.kind == Kind::Custom && pl.tracks.is_empty() {
            ui::text(ui, pos2(list.center().x, list.min.y + 60.0), Align2::CENTER_CENTER, "Click + beside any song in your library to add it here.", regular(14.0), white(160), list.width());
        }
        let row_h = 58.0;
        let time = ui.input(|i| i.time);
        let cur = self.queue.current();
        let live = self.state == PState::Playing;
        let loading = self.state == PState::Loading;
        let sel = self.sel;
        let mut clicked: Option<usize> = None;
        let mut like: Option<Track> = None;
        let mut remove = None;
        ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
            ui.set_clip_rect(list);
            let mut sa = ScrollArea::vertical().id_salt(("tracks", sel)).auto_shrink([false, false]);
            if self.scroll_to_top {
                sa = sa.vertical_scroll_offset(0.0);
                self.scroll_to_top = false;
            }
            sa.show_rows(ui, row_h, idx.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for &ti in &idx[range] {
                    let t = &pl.tracks[ti];
                    let (row, resp) = ui.allocate_exact_size(vec2(list.width(), row_h), Sense::click());
                    // pointer-in-row, not resp.hovered(): the heart button sits on top of
                    // the row and steals its hover, which made the heart flicker away
                    let over = ui.rect_contains_pointer(row);
                    let h = ui.ctx().animate_bool_with_time(resp.id, over, 0.1);
                    let is_cur = cur == Some((sel, ti));
                    if is_cur {
                        ui.painter().rect_filled(row.shrink2(vec2(0.0, 2.0)), 12, white(20));
                    } else if h > 0.0 {
                        ui.painter().rect_filled(row.shrink2(vec2(0.0, 2.0)), 12, white((12.0 * h) as u8));
                    }
                    let (xi, xt, xd) = cols(row.min.x, row.max.x);
                    let cy = row.center().y;
                    let busy = t.path.is_none() && self.fetcher.is_active(&t.key);
                    let failure = self.fetcher.failure(&t.key);
                    if let Some(reason) = failure.as_ref().filter(|_| !(is_cur && self.audio_source == Some(PREVIEW))) {
                        let color = Color32::from_rgb(255, 202, 153);
                        ui::text(ui, pos2(xi + 8.0, cy), Align2::CENTER_CENTER, "!", semibold(18.0), color, 30.0);
                        resp.clone().on_hover_text(format!("{reason} Click to retry."));
                    } else if is_cur && !(loading && busy) {
                        eq_bars(ui.painter(), pos2(xi + 8.0, cy), time, accent, live);
                    } else if busy && (is_cur || h > 0.5) {
                        spinner(ui.painter(), pos2(xi + 8.0, cy), 6.0, time, white(170));
                    } else if h > 0.5 {
                        icon(ui.painter(), pos2(xi + 8.0, cy), 13.0, Icon::Play, white(230));
                    } else {
                        ui::text(ui, pos2(xi + 8.0, cy), Align2::CENTER_CENTER, &(ti + 1).to_string(), regular(13.0), white(120), 34.0);
                    }
                    let cr = Rect::from_center_size(pos2(xt + 20.0, cy), vec2(40.0, 40.0));
                    let tex = self.thumb(&t.cover);
                    paint_cover(ui, cr, tex, 6, &t.title);
                    let tx = cr.max.x + 14.0;
                    let tw = (xd - 111.0 - tx).max(40.0);
                    let tc = if is_cur { accent } else { white(240) };
                    ui::text(ui, pos2(tx, cy - 9.0), Align2::LEFT_CENTER, &t.title, semibold(14.0), tc, tw);
                    let alternate = self.alternates.get(&t.key).copied();
                    let art = if alternate.is_some() {
                        format!("Alternate · {}", t.artist_line())
                    } else if t.artists.is_empty() { "Unknown artist".to_string() } else { t.artist_line() };
                    ui::text(ui, pos2(tx, cy + 10.0), Align2::LEFT_CENTER, &art, regular(12.5), white(140), tw);
                    let ms = alternate.unwrap_or(t.duration_ms);
                    if ms > 0 {
                        ui::text(ui, pos2(xd, cy), Align2::RIGHT_CENTER, &fmt_time(ms), regular(13.0), white(130), 60.0);
                    }
                    let add = icon_button(ui, pos2(xd - 94.0, cy), 30.0, Icon::Plus, white(if over { 230 } else { 120 }), &format!("add{ti}"));
                    if add.on_hover_text("Add to playlist").clicked() {
                        self.playlist_dialog = Some(PlaylistDialog { song: Some(t.clone()), ..Default::default() });
                        continue;
                    }
                    let liked = self.is_liked(&t.key);
                    if liked || h > 0.05 {
                        let col = if liked { accent } else { white((90.0 * h) as u8) };
                        if icon_button(ui, pos2(xd - 62.0, cy), 30.0, Icon::Heart(liked), col, &format!("like{ti}")).clicked() {
                            like = Some(t.clone());
                        } else if resp.clicked() {
                            clicked = Some(ti);
                        }
                    } else if resp.clicked() {
                        clicked = Some(ti);
                    }
                    resp.context_menu(|ui| {
                        if t.path.is_none() && !busy && is_cached(&t.key)
                            && ui.button("Wrong song? Retry with spotDL")
                                .on_hover_text("Set this recording aside and look for the Spotify version again.").clicked()
                        {
                            match crate::fetch::reject_recording(t) {
                                Ok(()) => {
                                    self.alternates.remove(&t.key);
                                    if self.now.as_ref().is_some_and(|now| now.key == t.key) {
                                        self.stop_queue();
                                    }
                                    self.fetcher.request(t, true);
                                    self.toast(ui.ctx(), "Old recording backed up. Checking spotDL…");
                                }
                                Err(e) => self.toast(ui.ctx(), e),
                            }
                            ui.close_menu();
                        }
                        if t.path.is_none() && !busy {
                            if let Some(ms) = crate::fetch::offered_duration(&t.key) {
                                if ui.button(format!("Use short edit ({})", fmt_time(ms))).clicked() {
                                    match crate::fetch::use_edit(&t.key) {
                                        Ok(ms) => {
                                            self.alternates.insert(t.key.clone(), ms);
                                            self.play_playlist(ui.ctx(), sel, Some(ti));
                                        }
                                        Err(e) => self.toast(ui.ctx(), e),
                                    }
                                    ui.close_menu();
                                }
                            }
                        }
                        if t.path.is_none() && ui.button("Play Spotify preview").clicked() {
                            self.preview(sel, ti);
                            ui.close_menu();
                        }
                        if t.path.is_none() && ui.button("Open in Spotify").clicked() {
                            ui.ctx().open_url(OpenUrl::new_tab(format!("https://open.spotify.com/track/{}", t.key)));
                            ui.close_menu();
                        }
                        if ui.button("Add to playlist").clicked() {
                            self.playlist_dialog = Some(PlaylistDialog { song: Some(t.clone()), ..Default::default() });
                            ui.close_menu();
                        }
                        if matches!(pl.kind, Kind::Custom | Kind::Singles | Kind::Liked) &&
                            ui.button("Remove from this playlist").clicked() {
                            remove = Some(ti);
                            ui.close_menu();
                        }
                    });
                    if over {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                }
            });
        });
        if let Some(i) = remove {
            self.remove_track(sel, i);
            return;
        }
        if let Some(t) = like {
            self.toggle_like(&t);
        }
        if let Some(ti) = clicked {
            let ctx = ui.ctx().clone();
            if self.queue.current() == Some((sel, ti)) && self.state != PState::Idle {
                self.toggle(&ctx);
            } else {
                self.play_playlist(&ctx, sel, Some(ti));
            }
        }
        if live {
            ui.ctx().request_repaint();
        }
    }

    fn draw_player(&mut self, ui: &mut Ui, r: Rect) {
        let ctx = ui.ctx().clone();
        let accent = self.accent();
        let inner = r.shrink2(vec2(16.0, 12.0));
        let cy = inner.center().y;

        // left: now playing
        let t = self.cur_track().cloned();
        let cr = Rect::from_min_size(pos2(inner.min.x, cy - 30.0), vec2(60.0, 60.0));
        let left_w = (r.width() * 0.28).min(340.0);
        if let Some(t) = &t {
            let tex = self.thumb(&t.cover);
            paint_cover(ui, cr, tex, 10, &t.title);
            let tx = cr.max.x + 14.0;
            let tw = inner.min.x + left_w - tx;
            let tw = tw - 34.0;
            let tr = ui::text(ui, pos2(tx, cy - 10.0), Align2::LEFT_CENTER, &t.title, semibold(14.5), white(245), tw);
            let liked = self.is_liked(&t.key);
            let hc = pos2(tr.max.x + 20.0, cy - 10.0);
            if icon_button(ui, hc, 28.0, Icon::Heart(liked), if liked { accent } else { white(80) }, "plike").clicked() {
                self.toggle_like(t);
            }
            let sub = if self.audio_source == Some(PREVIEW) {
                "Spotify preview".to_string()
            } else if self.state == PState::Loading {
                "Finding full audio…".to_string()
            } else if self.fetcher.failure(&t.key).is_some() {
                "Unavailable · press play to retry".to_string()
            } else if let Some(source) = self.audio_source {
                if self.alternates.contains_key(&t.key) {
                    format!("Alternate · {source} · {}", t.artist_line())
                } else {
                    format!("{} · {source}", t.artist_line())
                }
            } else {
                t.artist_line()
            };
            ui::text(ui, pos2(tx, cy + 10.0), Align2::LEFT_CENTER, &sub, regular(12.5), white(150), tw);
        } else {
            ui.painter().rect_filled(cr, 10, white(10));
            ui::text(ui, pos2(cr.max.x + 14.0, cy), Align2::LEFT_CENTER, "Not playing", regular(13.0), white(120), 200.0);
        }

        // center: transport + progress
        let cx = r.center().x;
        let ty = cy - 13.0;
        let col = white(215);
        let sh = if self.queue.shuffle { accent } else { white(150) };
        if icon_button(ui, pos2(cx - 92.0, ty), 32.0, Icon::Shuffle, sh, "shuffle").clicked() {
            self.toggle_shuffle();
        }
        if icon_button(ui, pos2(cx - 46.0, ty), 34.0, Icon::Prev, col, "prev").clicked() {
            self.step(&ctx, -1, false);
        }
        let pc = pos2(cx, ty);
        let presp = ui.interact(Rect::from_center_size(pc, vec2(38.0, 38.0)), ui.id().with("play"), Sense::click());
        let ph = ctx.animate_bool_with_time(presp.id, presp.hovered(), 0.12);
        ui.painter().circle_filled(pc, 18.0 + ph * 1.5, white(245));
        if self.state == PState::Loading {
            spinner(ui.painter(), pc, 7.0, ctx.input(|i| i.time), Color32::from_rgb(20, 18, 28));
        } else {
            let ic = if self.state == PState::Playing { Icon::Pause } else { Icon::Play };
            icon(ui.painter(), pc + vec2(if self.state == PState::Playing { 0.0 } else { 1.0 }, 0.0), 15.0, ic, Color32::from_rgb(16, 14, 24));
        }
        if presp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        if presp.clicked() {
            self.toggle(&ctx);
        }
        if icon_button(ui, pos2(cx + 46.0, ty), 34.0, Icon::Next, col, "next").clicked() {
            self.step(&ctx, 1, false);
        }
        let (rep_ic, rep_col) = match self.repeat {
            Repeat::Off => (Icon::Repeat, white(150)),
            Repeat::All => (Icon::Repeat, accent),
            Repeat::One => (Icon::RepeatOne, accent),
        };
        if icon_button(ui, pos2(cx + 92.0, ty), 32.0, rep_ic, rep_col, "repeat").clicked() {
            self.repeat = match self.repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            };
        }

        // progress
        let dur = t.as_ref().map(|t| t.duration_ms).unwrap_or(0).max(1);
        let pos_ms = if self.state == PState::Loading { 0 } else { self.position_ms().min(dur) };
        let bw = (r.width() * 0.4).clamp(240.0, 560.0);
        let by = cy + 20.0;
        let bar = Rect::from_center_size(pos2(cx, by), vec2(bw, 4.0));
        let hit = bar.expand2(vec2(0.0, 8.0));
        let bresp = ui.interact(hit, ui.id().with("seek"), Sense::click_and_drag());
        let hov = ctx.animate_bool_with_time(bresp.id, bresp.hovered() || bresp.dragged(), 0.12);
        let frac_at = |p: Pos2| ((p.x - bar.min.x) / bar.width()).clamp(0.0, 1.0);
        if let Some(p) = bresp.interact_pointer_pos() {
            if bresp.dragged() || bresp.is_pointer_button_down_on() {
                self.seek_drag = Some(frac_at(p));
            }
        }
        if bresp.drag_stopped() || bresp.clicked() {
            if let Some(f) = self.seek_drag.take() {
                self.seek(f * dur as f32 / 1000.0);
            }
        }
        let frac = self.seek_drag.unwrap_or(pos_ms as f32 / dur as f32);
        ui.painter().rect_filled(bar, 2, white(40));
        let fill = Rect::from_min_max(bar.min, pos2(bar.min.x + bar.width() * frac, bar.max.y));
        ui.painter().rect_filled(fill, 2, lerp_color(white(230), accent, hov));
        if hov > 0.0 {
            ui.painter().circle_filled(pos2(fill.max.x, bar.center().y), 6.0 * hov, white(250));
        }
        if bresp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        let shown_ms = (frac * dur as f32) as u64;
        ui::text(ui, pos2(bar.min.x - 12.0, by), Align2::RIGHT_CENTER, &fmt_time(if t.is_some() { shown_ms } else { 0 }), regular(11.5), white(140), 60.0);
        ui::text(ui, pos2(bar.max.x + 12.0, by), Align2::LEFT_CENTER, &fmt_time(if t.is_some() { dur } else { 0 }), regular(11.5), white(140), 60.0);

        // right: volume
        let vw = 110.0;
        let vbar = Rect::from_min_size(pos2(inner.max.x - vw, cy - 2.0), vec2(vw, 4.0));
        let vic = pos2(vbar.min.x - 22.0, cy);
        if icon_button(ui, vic, 30.0, Icon::Volume(self.lib.volume), white(190), "mute").clicked() {
            let v = if self.lib.volume > 0.0 { 0.0 } else { 0.7 };
            self.set_volume(v);
        }
        let vresp = ui.interact(vbar.expand2(vec2(4.0, 9.0)), ui.id().with("vol"), Sense::click_and_drag());
        if let Some(p) = vresp.interact_pointer_pos() {
            if vresp.dragged() || vresp.clicked() || vresp.is_pointer_button_down_on() {
                self.set_volume((p.x - vbar.min.x) / vbar.width());
            }
        }
        let scroll = if vresp.hovered() { ctx.input(|i| i.raw_scroll_delta.y) } else { 0.0 };
        if scroll != 0.0 {
            self.set_volume(self.lib.volume + scroll.signum() * 0.05);
        }
        let vh = ctx.animate_bool_with_time(vresp.id, vresp.hovered() || vresp.dragged(), 0.12);
        ui.painter().rect_filled(vbar, 2, white(40));
        let vf = Rect::from_min_max(vbar.min, pos2(vbar.min.x + vbar.width() * self.lib.volume, vbar.max.y));
        ui.painter().rect_filled(vf, 2, lerp_color(white(220), accent, vh));
        if vh > 0.0 {
            ui.painter().circle_filled(pos2(vf.max.x, vbar.center().y), 5.5 * vh, white(250));
        }
    }

    fn draw_toast(&mut self, ui: &Ui, main: Rect) {
        let Some((msg, at)) = self.toast.clone() else { return };
        let now = ui.input(|i| i.time);
        let age = (now - at) as f32;
        if age > 4.0 {
            self.toast = None;
            return;
        }
        let a = (age / 0.2).min(1.0).min((4.0 - age) / 0.4).clamp(0.0, 1.0);
        let g = ui::galley(ui, &msg, regular(13.5), white((240.0 * a) as u8), main.width() - 80.0);
        let size = g.size() + vec2(32.0, 20.0);
        let rect = Rect::from_center_size(pos2(main.center().x, main.max.y - 30.0 - 6.0 * (1.0 - a)), size);
        ui.painter().rect_filled(rect, 14, Color32::from_rgba_premultiplied((17.0 * a) as u8, (15.0 * a) as u8, (26.0 * a) as u8, (220.0 * a) as u8));
        ui.painter().rect_stroke(rect, 14, Stroke::new(1.0_f32, white((30.0 * a) as u8)), StrokeKind::Inside);
        ui.painter().galley(rect.min + vec2(16.0, 10.0), g, Color32::WHITE);
        ui.ctx().request_repaint();
    }
}
