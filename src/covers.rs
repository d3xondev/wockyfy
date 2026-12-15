//! Cover art loading off the UI thread: https URLs (cached on disk), art
//! embedded in local files ("file:<path>") and image files ("img:<path>").
//! Also makes the blurred background + accent colour for the playing song.

use crate::library::cache_dir;
use egui::{Color32, ColorImage};
use image::{imageops::FilterType, DynamicImage, RgbaImage};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

pub enum Job {
    Thumb(String),
    Backdrop(String),
}

pub enum Done {
    Thumb(String, Option<ColorImage>),
    Backdrop(String, Option<(ColorImage, Color32)>),
}

fn load_bytes(src: &str) -> Option<Vec<u8>> {
    if let Some(p) = src.strip_prefix("file:") {
        use lofty::prelude::*;
        let tf = lofty::read_from_path(p).ok()?;
        let tag = tf.primary_tag().or(tf.first_tag())?;
        return tag.pictures().first().map(|pic| pic.data().to_vec());
    }
    if let Some(p) = src.strip_prefix("img:") {
        return std::fs::read(p).ok();
    }
    let mut h = DefaultHasher::new();
    src.hash(&mut h);
    let file = cache_dir().join("covers").join(format!("{:016x}", h.finish()));
    if let Ok(b) = std::fs::read(&file) {
        return Some(b);
    }
    let resp = ureq::get(src).timeout(std::time::Duration::from_secs(20)).call().ok()?;
    let mut buf = vec![];
    std::io::Read::read_to_end(&mut resp.into_reader(), &mut buf).ok()?;
    let _ = std::fs::write(&file, &buf);
    Some(buf)
}

fn to_color_image(img: &RgbaImage) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw())
}

fn square(img: DynamicImage, size: u32) -> RgbaImage {
    let (w, h) = (img.width(), img.height());
    let s = w.min(h);
    img.crop_imm((w - s) / 2, (h - s) / 2, s, s)
        .resize_exact(size, size, FilterType::Lanczos3)
        .to_rgba8()
}

fn backdrop(img: DynamicImage) -> (ColorImage, Color32) {
    let small = square(img, 48);
    // blur pads with black; clamp-extend the edges first so the borders don't darken
    let pad = 20u32;
    let big = RgbaImage::from_fn(48 + 2 * pad, 48 + 2 * pad, |x, y| {
        *small.get_pixel((x as i32 - pad as i32).clamp(0, 47) as u32, (y as i32 - pad as i32).clamp(0, 47) as u32)
    });
    let blurred = image::imageops::crop_imm(&image::imageops::blur(&big, 7.0), pad, pad, 48, 48).to_image();
    // accent: the most saturated reasonably bright pixel area, nudged lighter
    let mut best = (0.0f32, [200u8, 200, 220]);
    for p in small.pixels() {
        let [r, g, b, _] = p.0;
        let (mx, mn) = (r.max(g).max(b) as f32, r.min(g).min(b) as f32);
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        let score = sat * (mx / 255.0).powf(0.6) * if mx > 60.0 { 1.0 } else { 0.2 };
        if score > best.0 {
            best = (score, [r, g, b]);
        }
    }
    let [r, g, b] = best.1;
    let lift = |c: u8| (c as f32 + (255.0 - c as f32) * 0.35) as u8;
    let accent = if best.0 < 0.12 {
        Color32::from_rgb(220, 220, 235)
    } else {
        Color32::from_rgb(lift(r), lift(g), lift(b))
    };
    (to_color_image(&blurred), accent)
}

pub struct Loader {
    queue: Arc<(Mutex<Vec<Job>>, Condvar)>,
    pub rx: Receiver<Done>,
}

impl Loader {
    pub fn new(workers: usize, ctx: egui::Context) -> Loader {
        let queue: Arc<(Mutex<Vec<Job>>, Condvar)> = Arc::new((Mutex::new(vec![]), Condvar::new()));
        let (tx, rx): (Sender<Done>, Receiver<Done>) = channel();
        for _ in 0..workers {
            let q = queue.clone();
            let tx = tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || loop {
                let job = {
                    let (m, cv) = &*q;
                    let mut v = m.lock().unwrap();
                    loop {
                        // newest first: what's on screen right now
                        if let Some(j) = v.pop() {
                            break j;
                        }
                        v = cv.wait(v).unwrap();
                    }
                };
                let done = match job {
                    Job::Thumb(src) => {
                        let img = load_bytes(&src)
                            .and_then(|b| image::load_from_memory(&b).ok())
                            .map(|i| to_color_image(&square(i, 192)));
                        Done::Thumb(src, img)
                    }
                    Job::Backdrop(src) => {
                        let r = load_bytes(&src).and_then(|b| image::load_from_memory(&b).ok()).map(backdrop);
                        Done::Backdrop(src, r)
                    }
                };
                if tx.send(done).is_err() {
                    return;
                }
                ctx.request_repaint();
            });
        }
        Loader { queue, rx }
    }

    pub fn request(&self, job: Job) {
        let (m, cv) = &*self.queue;
        m.lock().unwrap().push(job);
        cv.notify_one();
    }
}
