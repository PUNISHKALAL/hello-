#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Tweenline: a small keyframe video editor. Std only; FFmpeg does the encoding.
mod store;

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const UI: &str = include_str!("../ui/index.html");
const MAX_BODY: u64 = 2 * 1024 * 1024 * 1024;

struct Export {
    child: Child,
    out: PathBuf,
}

struct App {
    token: String,
    host: String,
    dir: PathBuf,
    export: Mutex<Option<Export>>,
    last_seen: Mutex<Instant>,
}

/// FFmpeg without a console window flashing up on Windows.
fn ffmpeg() -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

#[derive(Debug, PartialEq)]
struct Clip {
    id: u64,
    start: f64,
    trim: f64,
    len: f64,
    vol: f64,
    speed: f64,
    fade_in: f64,
    fade_out: f64,
}

/// Format: "id:start:trim:len:volume:speed:fade_in:fade_out,..."
fn parse_clips(s: &str) -> Result<Vec<Clip>, String> {
    s.split(',')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let f: Vec<&str> = p.split(':').collect();
            if f.len() != 8 {
                return Err(format!("bad audio clip: {p}"));
            }
            let num = |v: &str| {
                v.parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .ok_or_else(|| format!("bad number: {v}"))
            };
            Ok(Clip {
                id: f[0].parse().map_err(|_| format!("bad id: {}", f[0]))?,
                start: num(f[1])?,
                trim: num(f[2])?,
                len: num(f[3])?,
                vol: num(f[4])?,
                speed: Some(num(f[5])?)
                    .filter(|s| (0.01..=100.0).contains(s))
                    .ok_or("speed out of range")?,
                fade_in: num(f[6])?,
                fade_out: num(f[7])?,
            })
        })
        .collect()
}

fn has_audio(path: &Path) -> bool {
    ffmpeg()
        .arg("-hide_banner")
        .arg("-i")
        .arg(path)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stderr).contains("Audio:"))
        .unwrap_or(false)
}

/// atempo changes speed without changing pitch; chain it below its 0.5 minimum.
fn tempo(mut speed: f64) -> String {
    let mut out = String::new();
    if (speed - 1.0).abs() < 1e-9 {
        return out;
    }
    while speed < 0.5 {
        out += "atempo=0.5,";
        speed /= 0.5;
    }
    out + &format!("atempo={speed},")
}

/// Runs a slow one-off FFmpeg pass over an uploaded video.
fn process(app: &App, q: &HashMap<&str, &str>) -> Result<Vec<u8>, String> {
    let id: u64 = q.get("id").and_then(|v| v.parse().ok()).ok_or("bad id")?;
    let filter = match q.get("op").copied() {
        Some("smooth") => "minterpolate=fps=120:mi_mode=mci,scale=trunc(iw/2)*2:trunc(ih/2)*2",
        Some("stabilize") => "deshake,scale=trunc(iw/2)*2:trunc(ih/2)*2",
        _ => return Err("unknown operation".into()),
    };
    let out = app.dir.join(format!("processed{id}.mp4"));
    let log = app.dir.join("ffmpeg.log");
    let status = ffmpeg()
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(app.dir.join(format!("asset{id}")))
        .args(["-vf", filter, "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "18", "-c:a", "aac"])
        .arg(&out)
        .stderr(log_file(&log)?)
        .status()
        .map_err(|e| format!("Could not start FFmpeg ({e})"))?;
    if !status.success() {
        return Err(failure(&log));
    }
    std::fs::read(out).map_err(|e| e.to_string())
}

fn log_file(path: &Path) -> Result<std::fs::File, String> {
    std::fs::File::create(path).map_err(|e| e.to_string())
}

fn failure(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let tail: Vec<&str> = text.lines().rev().take(5).collect();
    format!("FFmpeg failed: {}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
}

/// Reads FFmpeg's blackdetect and freezedetect messages. An end of -1 means "to the end of the file".
fn parse_dead(log: &str) -> String {
    let after = |line: &str, key: &str| -> Option<f64> {
        line.split_once(key)?.1.split_whitespace().next()?.parse().ok()
    };
    let mut out = String::new();
    let mut frozen = None;
    for line in log.lines() {
        if let (Some(a), Some(b)) = (after(line, "black_start:"), after(line, "black_end:")) {
            out += &format!("black {a} {b}\n");
        }
        if let Some(a) = after(line, "freeze_start: ") {
            frozen = Some(a);
        }
        if let (Some(b), Some(a)) = (after(line, "freeze_end: "), frozen) {
            out += &format!("frozen {a} {b}\n");
            frozen = None;
        }
    }
    if let Some(a) = frozen {
        out += &format!("frozen {a} -1\n");
    }
    out
}

fn dead_frames(app: &App, q: &HashMap<&str, &str>) -> Result<Vec<u8>, String> {
    let id: u64 = q.get("id").and_then(|v| v.parse().ok()).ok_or("bad id")?;
    let min: f64 = q.get("min").and_then(|v| v.parse().ok()).ok_or("bad length")?;
    let noise: i32 = q.get("noise").and_then(|v| v.parse().ok()).ok_or("bad level")?;
    if !(min > 0.0 && min <= 60.0) || !(-90..=-20).contains(&noise) {
        return Err("setting out of range".into());
    }
    let log = app.dir.join(format!("scan{id}.log"));
    let status = ffmpeg()
        .args(["-hide_banner", "-nostats", "-i"])
        .arg(app.dir.join(format!("asset{id}")))
        .args(["-an", "-vf", &format!("blackdetect=d={min}:pix_th=0.10,freezedetect=n={noise}dB:d={min}"), "-f", "null", "-"])
        .stderr(log_file(&log)?)
        .status()
        .map_err(|e| format!("Could not start FFmpeg ({e})"))?;
    if !status.success() {
        return Err(failure(&log));
    }
    let text = std::fs::read(&log).map_err(|e| e.to_string())?;
    Ok(parse_dead(&String::from_utf8_lossy(&text)).into_bytes())
}

fn ffmpeg_args(fps: u32, dur: f64, clips: &[(PathBuf, Clip)], out: &Path, crf: u32, abr: u32) -> Vec<String> {
    let mut a: Vec<String> = ["-y", "-loglevel", "error", "-f", "image2pipe", "-framerate"]
        .map(String::from)
        .to_vec();
    a.push(fps.to_string());
    a.extend(["-i".into(), "-".into()]);
    for (p, _) in clips {
        a.extend(["-i".into(), p.to_string_lossy().into_owned()]);
    }
    if !clips.is_empty() {
        let mut graph = String::new();
        for (i, (_, c)) in clips.iter().enumerate() {
            let ms = (c.start * 1000.0).round() as u64;
            graph += &format!(
                "[{}:a]atrim=start={}:duration={},asetpts=PTS-STARTPTS,{}volume={}",
                i + 1,
                c.trim,
                c.len * c.speed,
                tempo(c.speed),
                c.vol
            );
            if c.fade_in > 0.0 {
                graph += &format!(",afade=t=in:d={}", c.fade_in);
            }
            if c.fade_out > 0.0 {
                let st = (c.len - c.fade_out).max(0.0);
                graph += &format!(",afade=t=out:st={st}:d={}", c.fade_out);
            }
            graph += &format!(",adelay={ms}:all=1[a{i}];");
        }
        for i in 0..clips.len() {
            graph += &format!("[a{i}]");
        }
        graph += &format!("amix=inputs={}:normalize=0,apad[mix]", clips.len());
        a.extend(["-filter_complex".into(), graph]);
        a.extend(["-map", "0:v", "-map", "[mix]", "-c:a", "aac", "-b:a"].map(String::from));
        a.push(format!("{abr}k"));
    }
    a.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf"].map(String::from));
    a.push(crf.to_string());
    a.extend(["-t".into(), dur.to_string(), out.to_string_lossy().into_owned()]);
    a
}

fn parse_query(q: &str) -> HashMap<&str, &str> {
    q.split('&').filter_map(|p| p.split_once('=')).collect()
}

fn respond(s: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    s.write_all(body)
}

fn project_file(q: &HashMap<&str, &str>) -> Result<PathBuf, String> {
    let get = |k| q.get(k).copied().unwrap_or("");
    store::file(&store::root(), get("id"), get("file"))
}

fn start_export(app: &App, q: &HashMap<&str, &str>) -> Result<(), String> {
    let fps: u32 = q.get("fps").and_then(|v| v.parse().ok()).ok_or("bad fps")?;
    let dur: f64 = q.get("dur").and_then(|v| v.parse().ok()).ok_or("bad duration")?;
    if !(1..=120).contains(&fps) || !(dur > 0.0 && dur <= 3600.0) {
        return Err("fps or duration out of range".into());
    }
    // quality settings from the app, limited to sensible values
    let crf: u32 = q.get("crf").and_then(|v| v.parse().ok()).unwrap_or(18).clamp(14, 32);
    let abr: u32 = q.get("abr").and_then(|v| v.parse().ok()).unwrap_or(192).clamp(96, 320);
    let mut clips = Vec::new();
    for c in parse_clips(q.get("audio").copied().unwrap_or(""))? {
        let p = app.dir.join(format!("asset{}", c.id));
        if has_audio(&p) {
            clips.push((p, c));
        }
    }
    let out = app.dir.join("export.mp4");
    let mut slot = app.export.lock().unwrap();
    if let Some(mut old) = slot.take() {
        let _ = old.child.kill();
        let _ = old.child.wait();
    }
    let child = ffmpeg()
        .args(ffmpeg_args(fps, dur, &clips, &out, crf, abr))
        .stdin(Stdio::piped())
        .stderr(log_file(&app.dir.join("ffmpeg.log"))?)
        .spawn()
        .map_err(|e| format!("Could not start FFmpeg. Is it installed and on PATH? ({e})"))?;
    *slot = Some(Export { child, out });
    Ok(())
}

fn finish_export(app: &App) -> Result<PathBuf, String> {
    let mut ex = app.export.lock().unwrap().take().ok_or("no export running")?;
    drop(ex.child.stdin.take());
    let status = ex.child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(ex.out)
    } else {
        Err(failure(&app.dir.join("ffmpeg.log")))
    }
}

fn handle(app: &App, stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut r = BufReader::new(stream.try_clone()?);
    let mut w = stream;

    let mut line = String::new();
    (&mut r).take(16384).read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();

    let (mut len, mut host, mut token) = (0u64, String::new(), String::new());
    for _ in 0..100 {
        let mut h = String::new();
        (&mut r).take(16384).read_line(&mut h)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "content-length" => len = v.trim().parse().unwrap_or(0),
                "host" => host = v.trim().to_string(),
                "x-token" => token = v.trim().to_string(),
                _ => {}
            }
        }
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let q = parse_query(query);

    // Block other websites from driving the local server.
    if host != app.host {
        return respond(&mut w, "403 Forbidden", "text/plain", b"bad host");
    }
    if method == "GET" && path == "/" {
        return respond(&mut w, "200 OK", "text/html; charset=utf-8", UI.as_bytes());
    }
    if token != app.token {
        return respond(&mut w, "403 Forbidden", "text/plain", b"bad token");
    }
    *app.last_seen.lock().unwrap() = Instant::now();
    if len > MAX_BODY {
        return respond(&mut w, "413 Payload Too Large", "text/plain", b"file too large");
    }
    let mut body = (&mut r).take(len);

    let result: Result<Vec<u8>, String> = match (method.as_str(), path) {
        ("POST", "/asset") => (|| {
            let id: u64 = q.get("id").and_then(|v| v.parse().ok()).ok_or("bad id")?;
            let mut f = std::fs::File::create(app.dir.join(format!("asset{id}")))
                .map_err(|e| e.to_string())?;
            std::io::copy(&mut body, &mut f).map_err(|e| e.to_string())?;
            Ok(Vec::new())
        })(),
        ("POST", "/projects/list") => Ok(store::list(&store::root()).into_bytes()),
        ("POST", "/projects/write") => project_file(&q).and_then(|p| store::write(&p, &mut body, len)).map(|_| Vec::new()),
        ("POST", "/projects/read") => project_file(&q).and_then(|p| std::fs::read(p).map_err(|e| e.to_string())),
        ("POST", "/projects/delete") => store::delete(&store::root(), q.get("id").copied().unwrap_or("")).map(|_| Vec::new()),
        ("POST", "/projects/copy") => {
            let get = |k| q.get(k).copied().unwrap_or("");
            store::duplicate(&store::root(), get("id"), get("to")).map(|_| Vec::new())
        }
        ("POST", "/ping") => Ok(Vec::new()),
        ("POST", "/deadframes") => dead_frames(app, &q),
        ("POST", "/process") => process(app, &q),
        ("POST", "/export/start") => start_export(app, &q).map(|_| Vec::new()),
        ("POST", "/export/frame") => (|| {
            let mut slot = app.export.lock().unwrap();
            let pipe = slot
                .as_mut()
                .and_then(|e| e.child.stdin.as_mut())
                .ok_or("no export running")?;
            std::io::copy(&mut body, pipe).map_err(|e| format!("FFmpeg stopped: {e}"))?;
            Ok(Vec::new())
        })(),
        ("POST", "/export/finish") => {
            finish_export(app).and_then(|p| std::fs::read(p).map_err(|e| e.to_string()))
        }
        _ => return respond(&mut w, "404 Not Found", "text/plain", b"not found"),
    };
    match result {
        Ok(data) => respond(&mut w, "200 OK", "application/octet-stream", &data),
        Err(e) => respond(&mut w, "400 Bad Request", "text/plain; charset=utf-8", e.as_bytes()),
    }
}

fn random_token() -> String {
    (0..2)
        .map(|_| format!("{:016x}", RandomState::new().build_hasher().finish()))
        .collect()
}

/// Edge ships with Windows; its app mode gives a plain window with no tabs or address bar.
fn find_app_browser() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let roots = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"];
    let apps = [r"Microsoft\Edge\Application\msedge.exe", r"Google\Chrome\Application\chrome.exe"];
    apps.iter()
        .flat_map(|app| roots.iter().filter_map(move |r| Some(PathBuf::from(std::env::var_os(r)?).join(app))))
        .find(|p| p.is_file())
}

/// Opens the editor. Returns the window process when it runs as its own app window.
fn open_window(url: &str) -> Option<Child> {
    if let Some(exe) = find_app_browser() {
        let profile = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Tweenline\profile");
        let child = Command::new(exe)
            .arg(format!("--app={url}"))
            .arg(format!("--user-data-dir={}", profile.display()))
            .args(["--no-first-run", "--no-default-browser-check", "--window-size=1366,850"])
            .spawn();
        if let Ok(c) = child {
            return Some(c);
        }
    }
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    } else {
        let mut c = Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
        c.arg(url);
        c
    };
    let _ = cmd.spawn();
    None
}

/// Exit once the window has closed and the page has stopped checking in.
/// The wait covers timers that browsers slow to once a minute in hidden windows.
fn quit_when_closed(app: Arc<App>, window: Option<Child>) {
    std::thread::spawn(move || {
        if let Some(mut w) = window {
            let _ = w.wait();
        }
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let idle = app.last_seen.lock().unwrap().elapsed();
            if idle > Duration::from_secs(150) {
                let _ = std::fs::remove_dir_all(&app.dir);
                std::process::exit(0);
            }
        }
    });
}

fn main() -> std::io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let host = listener.local_addr()?.to_string();
    let token = random_token();
    let dir = std::env::temp_dir().join(format!("tweenline-{}", &token[..8]));
    std::fs::create_dir_all(&dir)?;
    let url = format!("http://{host}/#{token}");
    println!("Editor: {url}");
    let headless = std::env::var_os("TWEENLINE_NO_BROWSER").is_some();
    let window = if headless { None } else { open_window(&url) };
    let app = Arc::new(App { token, host, dir, export: Mutex::new(None), last_seen: Mutex::new(Instant::now()) });
    if !headless {
        quit_when_closed(app.clone(), window);
    }
    for stream in listener.incoming().flatten() {
        let app = app.clone();
        std::thread::spawn(move || {
            if let Err(e) = handle(&app, stream) {
                eprintln!("request failed: {e}");
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_parse_and_reject_bad_input() {
        let c = parse_clips("3:1.5:0:2:0.8:1:0:0").unwrap();
        assert_eq!(c, vec![Clip { id: 3, start: 1.5, trim: 0.0, len: 2.0, vol: 0.8, speed: 1.0, fade_in: 0.0, fade_out: 0.0 }]);
        assert!(parse_clips("").unwrap().is_empty());
        assert!(parse_clips("../x:0:0:1:1:1:0:0").is_err());
        assert!(parse_clips("1:0:0:NaN:1:1:0:0").is_err());
    }

    #[test]
    fn dead_frame_messages_are_read() {
        let log = "[blackdetect @ 1] black_start:2 black_end:3 black_duration:1\n\
                   lavfi.freezedetect.freeze_start: 1\nlavfi.freezedetect.freeze_end: 2\n\
                   lavfi.freezedetect.freeze_start: 5\n";
        assert_eq!(parse_dead(log), "black 2 3\nfrozen 1 2\nfrozen 5 -1\n");
    }

    #[test]
    fn audio_is_delayed_and_mixed() {
        let c = Clip { id: 1, start: 2.0, trim: 0.0, len: 3.0, vol: 1.0, speed: 0.25, fade_in: 1.0, fade_out: 1.0 };
        let args = ffmpeg_args(30, 5.0, &[("a".into(), c)], Path::new("o.mp4"), 23, 320).join(" ");
        assert!(args.contains("-crf 23") && args.contains("-b:a 320k"));
        assert!(args.contains("adelay=2000") && args.contains("amix=inputs=1"));
        assert!(args.contains("atempo=0.5,atempo=0.5,") && args.contains("afade=t=out:st=2"));
    }
}
