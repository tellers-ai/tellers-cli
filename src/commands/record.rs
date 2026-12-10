//! `tellers record`: record the screen (optionally with audio) to a local file
//! through ffmpeg, then optionally upload it to Tellers.
//!
//! Capture goes through ffmpeg's platform grabbers: AVFoundation on macOS,
//! GDI on Windows and X11 on Linux (Wayland sessions are not supported by
//! ffmpeg's grabbers). Recording stops on Enter, on Ctrl-C, or after
//! `--duration`; in every case ffmpeg is asked to quit so it writes the file's
//! trailer, and the file stays playable.

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use regex::Regex;
use tokio::sync::oneshot;

use crate::commands::upload::{self, UploadArgs, UploadCmdArgs, UploadCommand};
use crate::media::ffmpeg::ensure_ffmpeg_available;
use crate::media::video_quality::VideoQuality;

/// How long ffmpeg gets to write the file's trailer after being asked to stop.
const STOP_GRACE: Duration = Duration::from_secs(15);
/// How many of ffmpeg's last stderr lines an error message carries.
const STDERR_TAIL_LINES: usize = 20;

#[derive(Args, Debug, Clone)]
pub struct RecordArgs {
    /// File to write. Default: tellers-recording-<UTC timestamp>.mp4 (.mov for
    /// ProRes) in the current directory.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Stop after this many seconds. Without it, recording runs until Enter or
    /// Ctrl-C.
    #[arg(short, long, value_name = "SECONDS")]
    pub duration: Option<f64>,

    /// Frames per second to capture.
    #[arg(long, default_value_t = 30)]
    pub fps: u32,

    /// Which display to record, counted from 0 (macOS).
    #[arg(long, default_value_t = 0)]
    pub display: u32,

    /// Record only this region of the screen, as WIDTHxHEIGHT+X+Y in captured
    /// pixels (on a Retina display these are physical pixels: twice the
    /// points).
    #[arg(long, value_name = "WxH+X+Y", value_parser = parse_region)]
    pub region: Option<Region>,

    /// Record audio from this input too: an AVFoundation audio device index
    /// or name on macOS, a DirectShow audio device name on Windows, a
    /// PulseAudio source on Linux ("default" for the default one). See
    /// --list-devices.
    #[arg(long, value_name = "DEVICE")]
    pub audio: Option<String>,

    /// Codec: h264 (MP4, small files) or prores (ProRes 422 HQ in a MOV, for
    /// editing).
    #[arg(long, value_enum, default_value_t = RecordCodec::H264)]
    pub codec: RecordCodec,

    /// Replace the output file if it exists.
    #[arg(long)]
    pub force: bool,

    /// List the screens and audio devices ffmpeg can capture, then exit.
    #[arg(long)]
    pub list_devices: bool,

    /// Upload the recording to Tellers once it is written.
    #[arg(long)]
    pub upload: bool,

    /// In-app folder to upload into (with --upload).
    #[arg(long, requires = "upload")]
    pub in_app_path: Option<String>,

    /// With --upload, keep the local file instead of deleting it.
    #[arg(long, requires = "upload")]
    pub keep: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum RecordCodec {
    H264,
    Prores,
}

impl RecordCodec {
    fn extension(self) -> &'static str {
        match self {
            RecordCodec::H264 => "mp4",
            RecordCodec::Prores => "mov",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

pub fn parse_region(value: &str) -> Result<Region, String> {
    let re = Regex::new(r"^(\d+)x(\d+)\+(\d+)\+(\d+)$").expect("valid region regex");
    let caps = re
        .captures(value.trim())
        .ok_or_else(|| format!("region must look like 1280x720+0+0, got '{}'", value))?;
    let num = |i: usize| -> Result<u32, String> {
        caps[i]
            .parse::<u32>()
            .map_err(|e| format!("invalid number in region '{}': {}", value, e))
    };
    let region = Region {
        width: num(1)?,
        height: num(2)?,
        x: num(3)?,
        y: num(4)?,
    };
    if region.width < 2 || region.height < 2 {
        return Err("region must be at least 2x2 pixels".to_string());
    }
    Ok(region)
}

/// The grabber ffmpeg uses, one per platform.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
}

impl Platform {
    fn current() -> Result<Platform, String> {
        if cfg!(target_os = "macos") {
            Ok(Platform::MacOs)
        } else if cfg!(target_os = "windows") {
            Ok(Platform::Windows)
        } else if cfg!(target_os = "linux") {
            Ok(Platform::Linux)
        } else {
            Err("screen recording is supported on macOS, Windows and Linux (X11) only".to_string())
        }
    }
}

/// Everything ffmpeg needs to know about one recording.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureSpec {
    pub platform: Platform,
    /// macOS: the AVFoundation video device index of the screen. Windows:
    /// unused ("desktop"). Linux: the X11 display, e.g. ":0.0".
    pub screen: String,
    pub audio: Option<String>,
    pub fps: u32,
    pub region: Option<Region>,
    pub codec: RecordCodec,
    pub duration: Option<f64>,
    pub output: PathBuf,
}

/// ffmpeg's arguments for a recording, without the program name.
pub fn ffmpeg_args(spec: &CaptureSpec) -> Vec<String> {
    let mut args: Vec<String> = vec!["-hide_banner", "-loglevel", "error", "-nostats"]
        .into_iter()
        .map(String::from)
        .collect();
    let fps = spec.fps.to_string();
    let mut push = |items: &[&str]| args.extend(items.iter().map(|s| s.to_string()));

    // Inputs. With a separate audio input, the video is input 0 and the audio
    // input 1; AVFoundation takes both in one input.
    let separate_audio_input = match spec.platform {
        Platform::MacOs => {
            let audio = spec.audio.as_deref().unwrap_or("none");
            push(&[
                "-f",
                "avfoundation",
                "-capture_cursor",
                "1",
                "-framerate",
                &fps,
                "-i",
                &format!("{}:{}", spec.screen, audio),
            ]);
            false
        }
        Platform::Windows => {
            push(&[
                "-f",
                "gdigrab",
                "-draw_mouse",
                "1",
                "-framerate",
                &fps,
                "-i",
                "desktop",
            ]);
            if let Some(audio) = &spec.audio {
                push(&["-f", "dshow", "-i", &format!("audio={}", audio)]);
            }
            spec.audio.is_some()
        }
        Platform::Linux => {
            push(&[
                "-f",
                "x11grab",
                "-draw_mouse",
                "1",
                "-framerate",
                &fps,
                "-i",
                &spec.screen,
            ]);
            if let Some(audio) = &spec.audio {
                push(&["-f", "pulse", "-i", audio]);
            }
            spec.audio.is_some()
        }
    };
    if separate_audio_input {
        push(&["-map", "0:v", "-map", "1:a"]);
    }

    if let Some(duration) = spec.duration {
        push(&["-t", &format!("{}", duration)]);
    }

    // Crop to the region, then round to even dimensions: 4:2:0 and 4:2:2
    // encoders refuse odd widths (and 4:2:0 odd heights).
    let mut filters: Vec<String> = Vec::new();
    if let Some(r) = spec.region {
        filters.push(format!("crop={}:{}:{}:{}", r.width, r.height, r.x, r.y));
    }
    filters.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string());
    push(&["-vf", &filters.join(",")]);

    match spec.codec {
        RecordCodec::H264 => {
            push(&[
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
            ]);
            if spec.audio.is_some() {
                push(&["-c:a", "aac", "-b:a", "192k"]);
            }
            push(&["-movflags", "+faststart"]);
        }
        RecordCodec::Prores => {
            push(&[
                "-c:v",
                "prores_ks",
                "-profile:v",
                "3",
                "-pix_fmt",
                "yuv422p10le",
            ]);
            if spec.audio.is_some() {
                push(&["-c:a", "pcm_s16le"]);
            }
        }
    }

    // run() has already refused to replace an existing file without --force.
    push(&["-y", &spec.output.to_string_lossy()]);
    args
}

/// One device in AVFoundation's `-list_devices` output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvFoundationDevice {
    pub index: u32,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AvFoundationDevices {
    pub video: Vec<AvFoundationDevice>,
    pub audio: Vec<AvFoundationDevice>,
}

impl AvFoundationDevices {
    /// The video device index of "Capture screen N".
    pub fn screen_index(&self, display: u32) -> Option<u32> {
        let name = format!("Capture screen {}", display);
        self.video.iter().find(|d| d.name == name).map(|d| d.index)
    }
}

/// Parses ffmpeg's stderr for `-f avfoundation -list_devices true -i ""`.
pub fn parse_avfoundation_devices(stderr: &str) -> AvFoundationDevices {
    let device = Regex::new(r"\]\s*\[(\d+)\]\s*(.+?)\s*$").expect("valid device regex");
    let mut devices = AvFoundationDevices::default();
    let mut in_audio = false;
    for line in stderr.lines() {
        if line.contains("AVFoundation video devices") {
            in_audio = false;
            continue;
        }
        if line.contains("AVFoundation audio devices") {
            in_audio = true;
            continue;
        }
        let Some(caps) = device.captures(line) else {
            continue;
        };
        let Ok(index) = caps[1].parse::<u32>() else {
            continue;
        };
        // Newer ffmpeg appends the device's unique id: "Name [uid:...]".
        let name = caps[2]
            .split(" [uid:")
            .next()
            .unwrap_or(&caps[2])
            .trim()
            .to_string();
        let entry = AvFoundationDevice { index, name };
        if in_audio {
            devices.audio.push(entry);
        } else {
            devices.video.push(entry);
        }
    }
    devices
}

fn ffmpeg_program() -> PathBuf {
    ffmpeg_sidecar::paths::ffmpeg_path()
}

/// Runs ffmpeg to list devices and returns its stderr (where they are
/// printed; ffmpeg exits with an error because there is no real input).
fn list_devices_stderr(format: &str, input: &str) -> Result<String, String> {
    let output = Command::new(ffmpeg_program())
        .args([
            "-hide_banner",
            "-f",
            format,
            "-list_devices",
            "true",
            "-i",
            input,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run ffmpeg: {}", e))?;
    Ok(String::from_utf8_lossy(&output.stderr).into_owned())
}

fn avfoundation_devices() -> Result<AvFoundationDevices, String> {
    Ok(parse_avfoundation_devices(&list_devices_stderr(
        "avfoundation",
        "",
    )?))
}

fn print_devices(platform: Platform) -> Result<(), String> {
    match platform {
        Platform::MacOs => {
            let devices = avfoundation_devices()?;
            let screens: Vec<&AvFoundationDevice> = devices
                .video
                .iter()
                .filter(|d| d.name.starts_with("Capture screen "))
                .collect();
            println!("Screens (--display):");
            if screens.is_empty() {
                println!("  none found: allow Screen Recording for this terminal in System Settings > Privacy & Security");
            }
            for screen in screens {
                let display = screen.name.trim_start_matches("Capture screen ");
                println!("  {}  {}", display, screen.name);
            }
            println!("Audio devices (--audio, index or name):");
            if devices.audio.is_empty() {
                println!("  none found");
            }
            for device in &devices.audio {
                println!("  {}  {}", device.index, device.name);
            }
        }
        Platform::Windows => {
            println!("Screen: the whole desktop (use --region to record part of it).");
            println!("Audio devices (--audio, by name), as DirectShow reports them:");
            let stderr = list_devices_stderr("dshow", "dummy")?;
            for line in stderr.lines().filter(|l| l.contains("(audio)")) {
                println!("  {}", line.split(']').nth(1).unwrap_or(line).trim());
            }
        }
        Platform::Linux => {
            let display = std::env::var("DISPLAY").unwrap_or_else(|_| "(not set)".to_string());
            println!(
                "Screen: the X11 display {} (use --region to record part of it).",
                display
            );
            println!("Audio (--audio): a PulseAudio source; \"default\" for the default one.");
            println!("List sources with: pactl list short sources");
        }
    }
    Ok(())
}

fn default_output(codec: RecordCodec) -> PathBuf {
    let now = time::OffsetDateTime::now_utc();
    PathBuf::from(format!(
        "tellers-recording-{:04}{:02}{:02}-{:02}{:02}{:02}.{}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        codec.extension()
    ))
}

fn resolve_screen(platform: Platform, display: u32) -> Result<String, String> {
    match platform {
        Platform::MacOs => {
            let devices = avfoundation_devices()?;
            devices
                .screen_index(display)
                .map(|index| index.to_string())
                .ok_or_else(|| {
                    if devices.video.iter().any(|d| d.name.starts_with("Capture screen ")) {
                        format!(
                            "no display {}: see `tellers record --list-devices`",
                            display
                        )
                    } else {
                        "ffmpeg sees no screen to capture. Allow Screen Recording for this terminal app in System Settings > Privacy & Security, then restart the terminal".to_string()
                    }
                })
        }
        Platform::Windows => Ok("desktop".to_string()),
        Platform::Linux => match std::env::var("DISPLAY") {
            Ok(display) if !display.is_empty() => Ok(display),
            _ if std::env::var_os("WAYLAND_DISPLAY").is_some() => Err(
                "recording needs an X11 display; ffmpeg cannot capture a Wayland session"
                    .to_string(),
            ),
            _ => Err("no X11 display: set DISPLAY".to_string()),
        },
    }
}

/// Why a recording stopped.
enum StopReason {
    /// ffmpeg exited on its own: --duration reached, or an error.
    Exited(std::io::Result<ExitStatus>),
    Requested,
}

pub fn run(args: RecordArgs) -> Result<(), String> {
    let platform = Platform::current()?;
    if args.fps == 0 || args.fps > 240 {
        return Err("--fps must be between 1 and 240".to_string());
    }
    if let Some(duration) = args.duration {
        if !(duration > 0.0 && duration.is_finite()) {
            return Err("--duration must be a positive number of seconds".to_string());
        }
    }

    ensure_ffmpeg_available()?;

    if args.list_devices {
        return print_devices(platform);
    }

    let output = args
        .output
        .clone()
        .unwrap_or_else(|| default_output(args.codec));
    if output.exists() && !args.force {
        return Err(format!(
            "{} already exists (pass --force to replace it)",
            output.display()
        ));
    }
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
    }

    let spec = CaptureSpec {
        platform,
        screen: resolve_screen(platform, args.display)?,
        audio: args.audio.clone(),
        fps: args.fps,
        region: args.region,
        codec: args.codec,
        duration: args.duration,
        output: output.clone(),
    };

    record(&spec)?;

    let size = std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "Saved {} ({:.1} MB)",
        output.display(),
        size as f64 / 1_000_000.0
    );

    if args.upload {
        upload_recording(&output, args.in_app_path.clone())?;
        if !args.keep {
            std::fs::remove_file(&output).map_err(|e| {
                format!("uploaded, but could not delete {}: {}", output.display(), e)
            })?;
        }
    } else {
        println!("{}", output.display());
    }
    Ok(())
}

fn record(spec: &CaptureSpec) -> Result<(), String> {
    let mut child: Child = Command::new(ffmpeg_program())
        .args(ffmpeg_args(spec))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to start ffmpeg: {}", e))?;

    let stdin: ChildStdin = child.stdin.take().ok_or("ffmpeg stdin is not piped")?;
    let stderr_tail = collect_stderr(child.stderr.take().ok_or("ffmpeg stderr is not piped")?);

    let interactive = std::io::stdin().is_terminal();
    match spec.duration {
        Some(duration) if interactive => eprintln!(
            "Recording to {} for {}s. Press Enter or Ctrl-C to stop early.",
            spec.output.display(),
            duration
        ),
        Some(duration) => eprintln!("Recording to {} for {}s.", spec.output.display(), duration),
        None if interactive => eprintln!(
            "Recording to {}. Press Enter or Ctrl-C to stop.",
            spec.output.display()
        ),
        None => eprintln!(
            "Recording to {}. Press Ctrl-C to stop.",
            spec.output.display()
        ),
    }

    let child = Arc::new(Mutex::new(child));
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let started = Instant::now();
    let reason = runtime.block_on(wait_for_stop(Arc::clone(&child), interactive, started));
    // Clear the elapsed-time line.
    if std::io::stderr().is_terminal() {
        eprint!("\r\x1b[2K");
    }

    let status = match reason {
        StopReason::Exited(status) => status.map_err(|e| format!("ffmpeg failed: {}", e))?,
        StopReason::Requested => {
            // `q` makes ffmpeg finish the file; on Ctrl-C ffmpeg got SIGINT
            // too and is already doing so, and the extra `q` is harmless.
            let mut stdin = stdin;
            let _ = stdin.write_all(b"q");
            let _ = stdin.flush();
            drop(stdin);
            wait_with_grace(&child)?
        }
    };

    let written = std::fs::metadata(&spec.output)
        .map(|m| m.len() > 0)
        .unwrap_or(false);
    // ffmpeg exits with 255 when interrupted by SIGINT even after writing a
    // complete file, so the file decides, not the status alone.
    if written && (status.success() || status.code() == Some(255)) {
        return Ok(());
    }
    let tail = stderr_tail.lock().map(|t| t.join("\n")).unwrap_or_default();
    let mut message = format!("ffmpeg could not record ({})", status);
    if !tail.trim().is_empty() {
        message.push_str(":\n");
        message.push_str(tail.trim());
    }
    let looks_like_permission = tail.trim().is_empty()
        || tail.contains("Input/output error")
        || tail.contains("not permitted")
        || tail.contains("not authorized");
    if spec.platform == Platform::MacOs && looks_like_permission {
        message.push_str("\nOn macOS the terminal app needs Screen Recording (and Microphone, for --audio) permission in System Settings > Privacy & Security.");
    }
    Err(message)
}

/// Keeps the last lines ffmpeg writes to stderr, for error messages.
fn collect_stderr(stderr: impl Read + Send + 'static) -> Arc<Mutex<Vec<String>>> {
    let tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&tail);
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Ok(mut lines) = writer.lock() {
                lines.push(line);
                let excess = lines.len().saturating_sub(STDERR_TAIL_LINES);
                lines.drain(..excess);
            }
        }
    });
    tail
}

async fn wait_for_stop(
    child: Arc<Mutex<Child>>,
    interactive: bool,
    started: Instant,
) -> StopReason {
    let (enter_tx, enter_rx) = oneshot::channel::<()>();
    if interactive {
        // Not joined: a blocked stdin read cannot be cancelled, and the
        // process exits soon after recording anyway.
        std::thread::spawn(move || {
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_ok() {
                let _ = enter_tx.send(());
            }
        });
    } else {
        drop(enter_tx);
    }
    let enter = async move {
        if enter_rx.await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(enter);

    let show_timer = std::io::stderr().is_terminal();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return StopReason::Requested,
            _ = &mut enter => return StopReason::Requested,
            _ = tick.tick() => {
                let exited = child.lock().map(|mut c| c.try_wait()).unwrap_or(Ok(None));
                match exited {
                    Ok(Some(status)) => return StopReason::Exited(Ok(status)),
                    Ok(None) => {}
                    Err(e) => return StopReason::Exited(Err(e)),
                }
                if show_timer {
                    let secs = started.elapsed().as_secs();
                    eprint!("\r\x1b[2K\x1b[31m●\x1b[0m REC {:02}:{:02}", secs / 60, secs % 60);
                }
            }
        }
    }
}

fn wait_with_grace(child: &Arc<Mutex<Child>>) -> Result<ExitStatus, String> {
    let deadline = Instant::now() + STOP_GRACE;
    loop {
        {
            let mut guard = child
                .lock()
                .map_err(|_| "ffmpeg handle poisoned".to_string())?;
            if let Some(status) = guard
                .try_wait()
                .map_err(|e| format!("ffmpeg failed: {}", e))?
            {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                let _ = guard.kill();
                return guard.wait().map_err(|e| format!("ffmpeg failed: {}", e));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn upload_recording(path: &Path, in_app_path: Option<String>) -> Result<(), String> {
    eprintln!("Uploading {}…", path.display());
    upload::run(UploadArgs {
        command: UploadCommand::Upload(UploadCmdArgs {
            local_encoding: false,
            qualities: vec![VideoQuality::P1080],
            preset: None,
            path: path.to_string_lossy().into_owned(),
            in_app_path,
            auth_bearer: std::env::var("TELLERS_AUTH_BEARER").ok(),
            api_key: std::env::var("TELLERS_API_KEY").ok(),
            // A new recording is never a duplicate of an earlier upload.
            force_upload: true,
            parallel_uploads: 4,
            ext: Vec::new(),
            regex: Vec::new(),
            dry_run: false,
            disable_description_generation: false,
            show_status_until_done: false,
            show_status_until_analysed: false,
            show_status_until_transcoded: false,
            machine_readable: false,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(platform: Platform) -> CaptureSpec {
        CaptureSpec {
            platform,
            screen: match platform {
                Platform::MacOs => "3".to_string(),
                Platform::Windows => "desktop".to_string(),
                Platform::Linux => ":0.0".to_string(),
            },
            audio: None,
            fps: 30,
            region: None,
            codec: RecordCodec::H264,
            duration: None,
            output: PathBuf::from("out.mp4"),
        }
    }

    fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
        args.windows(2).any(|w| w[0] == flag && w[1] == value)
    }

    #[test]
    fn region_parses_x11_geometry() {
        assert_eq!(
            parse_region("1280x720+10+20"),
            Ok(Region {
                width: 1280,
                height: 720,
                x: 10,
                y: 20
            })
        );
        assert!(parse_region("1280x720").is_err());
        assert!(parse_region("1x720+0+0").is_err());
        assert!(parse_region("-5x720+0+0").is_err());
    }

    #[test]
    fn macos_captures_screen_and_audio_in_one_input() {
        let mut s = spec(Platform::MacOs);
        s.audio = Some("0".to_string());
        let args = ffmpeg_args(&s);
        assert!(has_pair(&args, "-f", "avfoundation"));
        assert!(has_pair(&args, "-i", "3:0"));
        assert!(!args.contains(&"-map".to_string()));
        assert!(has_pair(&args, "-c:a", "aac"));
        assert_eq!(args.last().map(String::as_str), Some("out.mp4"));
    }

    #[test]
    fn macos_without_audio_uses_none() {
        let args = ffmpeg_args(&spec(Platform::MacOs));
        assert!(has_pair(&args, "-i", "3:none"));
        assert!(!args.contains(&"-c:a".to_string()));
    }

    #[test]
    fn windows_maps_separate_audio_input() {
        let mut s = spec(Platform::Windows);
        s.audio = Some("Microphone (USB)".to_string());
        let args = ffmpeg_args(&s);
        assert!(has_pair(&args, "-f", "gdigrab"));
        assert!(has_pair(&args, "-i", "desktop"));
        assert!(has_pair(&args, "-i", "audio=Microphone (USB)"));
        assert!(has_pair(&args, "-map", "0:v"));
        assert!(has_pair(&args, "-map", "1:a"));
    }

    #[test]
    fn linux_records_the_display() {
        let args = ffmpeg_args(&spec(Platform::Linux));
        assert!(has_pair(&args, "-f", "x11grab"));
        assert!(has_pair(&args, "-i", ":0.0"));
    }

    #[test]
    fn region_duration_and_prores() {
        let mut s = spec(Platform::Linux);
        s.region = Some(Region {
            width: 640,
            height: 480,
            x: 5,
            y: 6,
        });
        s.duration = Some(2.5);
        s.codec = RecordCodec::Prores;
        s.audio = Some("default".to_string());
        let args = ffmpeg_args(&s);
        assert!(has_pair(
            &args,
            "-vf",
            "crop=640:480:5:6,scale=trunc(iw/2)*2:trunc(ih/2)*2"
        ));
        assert!(has_pair(&args, "-t", "2.5"));
        assert!(has_pair(&args, "-c:v", "prores_ks"));
        assert!(has_pair(&args, "-c:a", "pcm_s16le"));
        assert!(!args.contains(&"+faststart".to_string()));
    }

    #[test]
    fn parses_avfoundation_device_list() {
        let stderr = "\
[AVFoundation indev @ 0x7f8] AVFoundation video devices:
[AVFoundation indev @ 0x7f8] [0] FaceTime HD Camera
[AVFoundation indev @ 0x7f8] [1] OBS Virtual Camera
[AVFoundation indev @ 0x7f8] [2] Capture screen 0
[AVFoundation indev @ 0x7f8] [3] Capture screen 1
[AVFoundation indev @ 0x7f8] AVFoundation audio devices:
[AVFoundation indev @ 0x7f8] [0] MacBook Pro Microphone
[AVFoundation indev @ 0x7f8] [1] BlackHole 2ch [uid:BlackHole2ch_UID]
[in#0 @ 0x600] Error opening input: Input/output error
";
        let devices = parse_avfoundation_devices(stderr);
        assert_eq!(devices.video.len(), 4);
        assert_eq!(devices.audio.len(), 2);
        assert_eq!(devices.audio[1].name, "BlackHole 2ch");
        assert_eq!(devices.screen_index(0), Some(2));
        assert_eq!(devices.screen_index(1), Some(3));
        assert_eq!(devices.screen_index(2), None);
    }

    #[test]
    fn default_output_follows_codec() {
        assert!(default_output(RecordCodec::H264)
            .to_string_lossy()
            .ends_with(".mp4"));
        assert!(default_output(RecordCodec::Prores)
            .to_string_lossy()
            .ends_with(".mov"));
    }
}
