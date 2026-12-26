//! Everything that goes through FFmpeg: importing, preview frames and MP4 export.
use crate::model::*;
use crate::render::{render, Bitmap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

pub fn ffmpeg() -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window
    }
    c
}

pub fn ffmpeg_found() -> bool {
    ffmpeg().arg("-version").output().is_ok()
}

fn run(mut c: Command) -> Result<(), String> {
    let out = c.output().map_err(|e| format!("FFmpeg was not found. Install it with: winget install Gyan.FFmpeg ({e})"))?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let tail: Vec<&str> = text.lines().rev().take(4).collect();
    Err(format!("FFmpeg failed: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" / ")))
}

/// Length in seconds and whether there is sound.
fn probe(path: &Path) -> Result<(f64, bool), String> {
    let out = ffmpeg().args(["-hide_banner", "-i"]).arg(path).output().map_err(|e| format!("FFmpeg was not found ({e})"))?;
    let text = String::from_utf8_lossy(&out.stderr);
    let seconds = text
        .split_once("Duration: ")
        .and_then(|(_, rest)| rest.split(',').next())
        .map(|d| d.split(':').fold(0.0, |total, part| total * 60.0 + part.trim().parse::<f64>().unwrap_or(0.0)))
        .unwrap_or(0.0);
    Ok((seconds, text.contains("Audio:")))
}

fn stem(media: &str) -> &str {
    media.split('.').next().unwrap_or(media)
}

pub fn audio_path(dir: &Path, media: &str) -> PathBuf {
    dir.join(format!("{}.wav", stem(media)))
}

pub fn preview_frame(dir: &Path, l: &Layer, source_time: f64) -> PathBuf {
    let frames = dir.join(format!("{}_frames", stem(&l.media)));
    let wanted = (source_time.max(0.0) * l.preview_fps) as u64 + 1;
    let last = (l.source_len * l.preview_fps).floor().max(1.0) as u64;
    let file = |n: u64| frames.join(format!("{n:06}.jpg"));
    let mut n = wanted.min(last);
    while n > 1 && !file(n).exists() {
        n -= 1;
    }
    file(n)
}

pub fn load_bitmap(path: &Path) -> Option<Bitmap> {
    // decide the format from the content, not the file name
    let img = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?.to_rgba8();
    Some(Bitmap { w: img.width() as usize, h: img.height() as usize, rgba: img.into_raw() })
}

/// Copies a file into the project folder and prepares what the preview needs.
pub fn import(source: &Path, dir: &Path, id: u64, start: f64, fps: u32) -> Result<Layer, String> {
    let name = source.file_name().and_then(|n| n.to_str()).unwrap_or("media").to_string();
    let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let kind = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "bmp" => Kind::Image,
        "mp3" | "wav" | "m4a" | "aac" | "ogg" | "flac" => Kind::Audio,
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => Kind::Video,
        _ => return Err(format!("{name}: this file type is not supported")),
    };
    let media = format!("media{id}.{ext}");
    let file = dir.join(&media);
    std::fs::copy(source, &file).map_err(|e| format!("{name}: {e}"))?;
    let mut l = Layer::new(id, &name, kind, start);
    l.media = media.clone();
    if kind == Kind::Image {
        let (w, h) = image::image_dimensions(&file).map_err(|e| format!("{name}: {e}"))?;
        (l.width, l.height) = (w, h);
        return Ok(l);
    }
    let (seconds, has_audio) = probe(&file)?;
    if seconds <= 0.0 {
        return Err(format!("{name}: could not read the length"));
    }
    (l.len, l.source_len, l.has_audio) = (seconds, seconds, has_audio);
    if kind == Kind::Video {
        let first = dir.join(format!("{}_first.png", stem(&media)));
        let mut c = ffmpeg();
        c.args(["-y", "-v", "error", "-i"]).arg(&file).args(["-frames:v", "1"]).arg(&first);
        run(c)?;
        (l.width, l.height) = image::image_dimensions(&first).map_err(|e| format!("{name}: {e}"))?;
        let frames = dir.join(format!("{}_frames", stem(&media)));
        std::fs::create_dir_all(&frames).map_err(|e| e.to_string())?;
        l.preview_fps = fps.min(30) as f64;
        let mut c = ffmpeg();
        c.args(["-y", "-v", "error", "-i"]).arg(&file);
        c.args(["-vf", &format!("fps={},scale=480:-2", l.preview_fps), "-q:v", "5"]);
        c.arg(frames.join("%06d.jpg"));
        run(c)?;
    }
    if has_audio {
        let mut c = ffmpeg();
        c.args(["-y", "-v", "error", "-i"]).arg(&file).args(["-vn", "-ac", "2", "-ar", "44100"]).arg(audio_path(dir, &media));
        run(c)?;
    }
    Ok(l)
}

/// Reads one video layer's frames in order while exporting.
struct Decoder {
    child: Child,
    frame: Option<Arc<Bitmap>>,
    next: u64,
    size: (usize, usize),
}

impl Decoder {
    fn start(dir: &Path, l: &Layer, fps: u32) -> Result<Decoder, String> {
        let size = (l.width as usize, l.height as usize);
        let child = ffmpeg()
            .args(["-v", "quiet", "-ss", &l.trim.to_string(), "-i"])
            .arg(dir.join(&l.media))
            .args(["-t", &l.len.to_string(), "-vf", &format!("fps={fps},scale={}:{}", size.0, size.1)])
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(Decoder { child, frame: None, next: 0, size })
    }

    fn get(&mut self, n: u64) -> Option<Arc<Bitmap>> {
        while self.next <= n {
            let mut rgba = vec![0; self.size.0 * self.size.1 * 4];
            if self.child.stdout.as_mut()?.read_exact(&mut rgba).is_err() {
                break; // past the end: keep showing the last picture
            }
            self.frame = Some(Arc::new(Bitmap { w: self.size.0, h: self.size.1, rgba }));
            self.next += 1;
        }
        self.frame.clone()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `progress` counts from 0 to 1000.
pub fn export(p: &Project, dir: &Path, out: &Path, progress: &AtomicU32, cancel: &AtomicBool) -> Result<(), String> {
    let duration = p.duration();
    if duration <= 0.0 {
        return Err("The timeline is empty.".into());
    }
    let font = crate::render::load_font();
    let clips: Vec<&Layer> = p.layers.iter().filter(|l| l.has_audio && l.volume > 0.0).collect();
    let mut c = ffmpeg();
    c.args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{}x{}", p.width, p.height)]);
    c.args(["-r", &p.fps.to_string(), "-i", "-"]);
    let mut graph = String::new();
    for (i, l) in clips.iter().enumerate() {
        c.args(["-ss", &l.trim.to_string(), "-t", &l.len.to_string(), "-i"]).arg(dir.join(&l.media));
        let delay = (l.start * 1000.0).round() as u64;
        graph += &format!("[{}:a]asetpts=PTS-STARTPTS,volume={},adelay={delay}:all=1[a{i}];", i + 1, l.volume);
    }
    if !clips.is_empty() {
        for i in 0..clips.len() {
            graph += &format!("[a{i}]");
        }
        graph += &format!("amix=inputs={}:normalize=0,apad[mix]", clips.len());
        c.args(["-filter_complex", &graph, "-map", "0:v", "-map", "[mix]", "-c:a", "aac", "-b:a", "192k"]);
    }
    c.args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "18", "-t", &duration.to_string()]);
    let log = dir.join("export.log");
    let log_file = std::fs::File::create(&log).map_err(|e| e.to_string())?;
    let mut encoder = c.arg(out).stdin(Stdio::piped()).stderr(log_file).spawn().map_err(|e| format!("FFmpeg was not found ({e})"))?;
    let mut pipe = encoder.stdin.take().ok_or("no pipe")?;

    let total = (duration * p.fps as f64 - 1e-6).ceil() as u64;
    let mut decoders: std::collections::HashMap<u64, Decoder> = Default::default();
    let mut images: std::collections::HashMap<String, Arc<Bitmap>> = Default::default();
    let mut failure = None;
    for n in 0..total {
        if cancel.load(Ordering::Relaxed) {
            failure = Some("Export cancelled.".to_string());
            break;
        }
        let t = n as f64 / p.fps as f64;
        decoders.retain(|id, _| p.layers.iter().any(|l| l.id == *id && l.active(t)));
        for l in p.layers.iter().filter(|l| l.kind == Kind::Video && l.active(t)) {
            if !decoders.contains_key(&l.id) {
                decoders.insert(l.id, Decoder::start(dir, l, p.fps)?);
            }
        }
        let frame = render(p, t, 1.0, font.as_ref(), &mut |l, _| {
            if l.kind == Kind::Video {
                let index = ((t - l.start) * p.fps as f64 + 1e-6).max(0.0) as u64;
                decoders.get_mut(&l.id)?.get(index)
            } else if let Some(b) = images.get(&l.media) {
                Some(b.clone())
            } else {
                let b = Arc::new(load_bitmap(&dir.join(&l.media))?);
                images.insert(l.media.clone(), b.clone());
                Some(b)
            }
        });
        if pipe.write_all(&frame.rgba).is_err() {
            break;
        }
        progress.store((n * 1000 / total) as u32, Ordering::Relaxed);
    }
    drop(pipe);
    if let Some(message) = failure {
        let _ = encoder.kill();
        let _ = encoder.wait();
        let _ = std::fs::remove_file(out);
        return Err(message);
    }
    if !encoder.wait().map_err(|e| e.to_string())?.success() {
        return Err(format!("FFmpeg failed: {}", std::fs::read_to_string(log).unwrap_or_default().trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs FFmpeg; the build workflow installs it, so this runs on Windows there.
    #[test]
    fn video_with_sound_imports_and_exports() {
        assert!(ffmpeg_found(), "FFmpeg is needed for this test");
        let dir = std::env::temp_dir().join(format!("tweenline-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.mp4");
        let mut c = ffmpeg();
        c.args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc=s=320x240:r=30:d=1", "-f", "lavfi", "-i", "sine=d=1", "-shortest", "-pix_fmt", "yuv420p"]).arg(&source);
        run(c).unwrap();
        let layer = import(&source, &dir, 7, 0.0, 30).unwrap();
        assert_eq!((layer.width, layer.height, layer.has_audio), (320, 240, true));
        assert!(preview_frame(&dir, &layer, 0.5).exists());
        assert!(audio_path(&dir, &layer.media).exists());
        let p = Project { name: "t".into(), width: 640, height: 360, fps: 30, next_id: 8, layers: vec![layer, Layer::new(8, "title", Kind::Text, 0.0)] };
        let mut p = p;
        p.layers[1].len = 1.0;
        let out = dir.join("out.mp4");
        export(&p, &dir, &out, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap();
        let (seconds, audio) = probe(&out).unwrap();
        assert!(audio && (seconds - 1.0).abs() < 0.15, "length {seconds}, audio {audio}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
