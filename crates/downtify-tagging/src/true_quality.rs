//! A file's real quality, judged from the audio rather than its header.
//!
//! Ports `downtify/upgrade/true_quality.py`. A file's bitrate says how it was
//! *saved*, not how good the audio is: YouTube audio converted to "MP3 320" is
//! still YouTube audio (about 128–160 kbps of Opus or AAC), and a 128 kbps MP3
//! re-encoded at 320 is still a 128 kbps MP3. [`analyse`] looks for two kinds of
//! evidence:
//!
//! 1. **The YouTube Opus signature** (container metadata only, nothing is
//!    decoded). YouTube's Opus stream is full-band (sound up to 20 kHz, like a
//!    real MP3 320), so its frequencies give it away nowhere. But it is 48 kHz
//!    audio, and Downtify converts it with ffmpeg: an MP3 at 48000 Hz whose
//!    encoder tag starts with `Lavf`/`Lavc` came from there. Real MP3s are
//!    almost always 44100 Hz; ffmpeg's tag alone proves nothing (plenty of good
//!    320s were written by ffmpeg). An Opus file still tagged
//!    `google/video-file` is YouTube's stream itself.
//! 2. **A frequency cutoff.** Every lossy encoder throws away the highest
//!    frequencies first, so a file has a "cliff" where the sound suddenly
//!    stops: about 16 kHz for 128 kbps MP3 and YouTube's AAC, about 19 kHz for
//!    192 kbps, 20 kHz and above for 256–320 kbps. Three 10-second windows (at
//!    20 %, 50 % and 80 % of the song) are decoded to mono 44.1 kHz and split
//!    into 500 Hz bands from 13 kHz up with ffmpeg's `afftfilt` (a brick-wall
//!    FFT filter: ordinary high-pass filters leak so much that they measure how
//!    the music fades, not where a codec cut it). `volumedetect` measures each
//!    band, and the cliff is the edge with the largest drop into near-silence.
//!
//! A wrong "low" would make Downtify replace or reject good audio, so the
//! verdict is [`VerdictKind::Unsure`] whenever the evidence is weak: a quiet
//! file, an unreadable one, windows that disagree, or no cliff and no high
//! frequencies either (an old recording simply has little treble).
//!
//! The ffmpeg and ffprobe runs sit behind the [`Tools`] trait so the suite
//! never needs a real FFmpeg, exactly like [`crate::cover`]'s sources and
//! `downtify-library`'s `acoustid`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

/// A cutoff below this (Hz) means about 128 kbps ([`VerdictKind::Low`]).
pub const LOW_CUTOFF_HZ: i64 = 17500;
/// A cutoff at or above this (Hz) means a full-quality file; between the two
/// means about 192 kbps ([`VerdictKind::Low`]).
pub const FULL_CUTOFF_HZ: i64 = 19500;

/// Where the three windows sit, as shares of the length.
const WINDOW_AT: [f64; 3] = [0.2, 0.5, 0.8];
const WINDOW_SECONDS: f64 = 10.0;
const RATE: i64 = 44100;
const FFT_SIZE: i64 = 4096;
/// The 500 Hz bands measured: each starts here and is 500 Hz wide.
const BAND_HZ: i64 = 500;
/// A window whose full band averages under this (dB) is too quiet to judge.
const QUIET_DB: f64 = -50.0;
/// A cliff: the band below the edge sits at least this many dB above everything
/// from one band past the edge upwards …
const CLIFF_DB: f64 = 25.0;
/// … and everything past the edge is this quiet (dB, absolute: ffmpeg's digital
/// silence is -91 dB).
const ABOVE_CLIFF_MAX_DB: f64 = -78.0;
/// A band this many dB above the silence past a cliff still has sound.
const TRANSITION_DB: f64 = 10.0;
/// With no cliff, a band at or above [`FULL_CUTOFF_HZ`] at least this loud (dB
/// below the full band) shows the high frequencies are there.
const HIGH_PRESENT_DB: f64 = -75.0;

/// The detail of a [`VerdictKind::Low`] verdict found from the encoder tag.
pub const SIGNATURE: &str = "youtube-opus-signature";
const OPUS_SUFFIXES: [&str; 3] = [".opus", ".webm", ".ogg"];
const PROBE_TIMEOUT_SECONDS: u64 = 60;
const DECODE_TIMEOUT_SECONDS: u64 = 180;

/// The bands measured, from 13 kHz up in 500 Hz steps (`range(13000, 22000,
/// 500)`).
static BANDS: LazyLock<Vec<i64>> = LazyLock::new(|| (13000..22000).step_by(500).collect());

/// `[volumedetect@<label> @ …] mean_volume: <dB> dB` in ffmpeg's log.
static MEAN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[volumedetect@(\w+) @ [^\]]*\] mean_volume: (\S+) dB").expect("valid regex")
});

/// The bands measured ([`BANDS`] as a slice).
fn bands() -> &'static [i64] {
    &BANDS
}

/// What [`analyse`] concluded about a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The verdict (see [`VerdictKind`]).
    pub kind: VerdictKind,
    /// The bitrate the audio really has, roughly (kbps); 0 when unsure.
    pub est_kbps: i64,
    /// Where the sound stops (Hz); 0 when no cutoff was measured.
    pub cutoff_hz: i64,
    /// Why, in a few words.
    pub detail: String,
}

/// What [`analyse`] made of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerdictKind {
    /// The audio really is about 128–192 kbps.
    Low,
    /// The audio is full quality.
    Full,
    /// The evidence was too weak to say.
    Unsure,
}

impl VerdictKind {
    /// The verdict as the Python spelling (`'low'`, `'full'`, `'unsure'`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Full => "full",
            Self::Unsure => "unsure",
        }
    }
}

/// What an ffprobe run read from a file (the Python `_probe` dict).
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeInfo {
    /// The first audio stream's codec name.
    pub codec: String,
    /// Its sample rate (Hz); 0 when unknown.
    pub rate: i64,
    /// The container's duration in seconds; 0.0 when unknown.
    pub duration: f64,
    /// Every `encoder` tag value, format tags first.
    pub encoders: Vec<String>,
}

/// One window's mean volume (dB): the whole band and each of [`bands()`].
#[derive(Debug, Clone, PartialEq)]
pub struct WindowLevels {
    /// The full band's mean volume.
    pub full: f64,
    /// One mean volume per band in [`bands()`] order.
    pub bands: Vec<f64>,
}

/// One window's reading (the Python `_judge_window` pair): what the sound looks
/// like, and its cutoff in Hz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Reading {
    /// The window is too quiet to judge.
    Quiet,
    /// A cutoff below [`LOW_CUTOFF_HZ`] / in the 192 kbps range.
    Low,
    /// A cutoff at or above [`FULL_CUTOFF_HZ`], or clear high frequencies.
    Full,
    /// No cliff and no high frequencies either.
    None,
}

impl Reading {
    /// The reading as the Python spelling.
    fn as_str(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Low => "low",
            Self::Full => "full",
            Self::None => "none",
        }
    }
}

/// How ffmpeg and ffprobe are located and run — behind a trait so the suite
/// never needs a real FFmpeg.
pub trait Tools: Send + Sync {
    /// The ffmpeg and ffprobe paths for *ffmpeg*; each `""` when not found
    /// (ffprobe is looked for beside the ffmpeg in use first, then on `PATH`).
    fn locate(&self, ffmpeg: &str) -> (String, String);

    /// ffprobe's reading of *path*, or a message when it can't be read.
    fn probe(&self, path: &Path, ffprobe: &str) -> std::result::Result<ProbeInfo, String>;

    /// One window's band levels, or a message when it can't be measured.
    fn window_levels(
        &self,
        path: &Path,
        start: f64,
        ffmpeg: &str,
    ) -> std::result::Result<WindowLevels, String>;
}

/// The real tools: `PATH`, and `ffmpeg` / `ffprobe` as subprocesses.
pub struct System;

impl System {
    /// The real tools.
    pub fn new() -> Self {
        System
    }
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}

impl Tools for System {
    fn locate(&self, ffmpeg: &str) -> (String, String) {
        let Some(found) = which(ffmpeg) else {
            return (String::new(), String::new());
        };
        // `ffprobe(.exe)` beside the ffmpeg in use, else `ffprobe` on `PATH`.
        let sibling = sibling_probe(&found);
        let probe = if Path::new(&sibling).is_file() {
            sibling
        } else {
            which("ffprobe").unwrap_or_default()
        };
        (found, probe)
    }

    fn probe(&self, path: &Path, ffprobe: &str) -> std::result::Result<ProbeInfo, String> {
        let args = vec![
            "-v".to_string(),
            "error".to_string(),
            "-select_streams".to_string(),
            "a:0".to_string(),
            "-show_entries".to_string(),
            "format=duration:format_tags=encoder".to_string(),
            "-show_entries".to_string(),
            "stream=codec_name,sample_rate:stream_tags".to_string(),
            "-of".to_string(),
            "json".to_string(),
            path.to_string_lossy().into_owned(),
        ];
        let (ok, stdout, stderr, _code) = run(ffprobe, &args, PROBE_TIMEOUT_SECONDS)?;
        decode_probe_json(&stdout, &stderr, ok)
    }

    fn window_levels(
        &self,
        path: &Path,
        start: f64,
        ffmpeg: &str,
    ) -> std::result::Result<WindowLevels, String> {
        let bands = bands();
        let count = bands.len() + 1;
        let split: String = (0..count).map(|i| format!("[s{i}]")).collect();
        let mut branches = vec!["[s0]volumedetect@full[o0]".to_string()];
        for (i, low) in bands.iter().enumerate() {
            branches.push(format!(
                "[s{}]{},volumedetect@b{}[o{}]",
                i + 1,
                band_filter(*low),
                low,
                i + 1
            ));
        }
        // Float all the way to the bands: if ffmpeg picked 16-bit for the split
        // (volumedetect's format), loud songs would clip there and the
        // clipping's hiss would fill the bands above any cutoff.
        let graph = format!(
            "[0:a:0]aresample={RATE},aformat=channel_layouts=mono:sample_fmts=fltp,asplit={count}{split};{}",
            branches.join(";"),
        );
        let mut args: Vec<String> = vec![
            "-nostdin".to_string(),
            "-hide_banner".to_string(),
            "-nostats".to_string(),
            "-ss".to_string(),
            format!("{start:.2}"),
            "-t".to_string(),
            WINDOW_SECONDS.to_string(),
            "-i".to_string(),
            path.to_string_lossy().into_owned(),
            "-filter_complex".to_string(),
            graph,
        ];
        for i in 0..count {
            args.push("-map".to_string());
            args.push(format!("[o{i}]"));
            args.push("-f".to_string());
            args.push("null".to_string());
            args.push("-".to_string());
        }
        let (_ok, _stdout, stderr, code) = run(ffmpeg, &args, DECODE_TIMEOUT_SECONDS)?;
        parse_levels(&stderr, code)
    }
}

/// Run *program* with *args*, answering `(exit code 0?, stdout, stderr, code)`;
/// `Err` when it couldn't be started or ran past *timeout_seconds*.
fn run(
    program: &str,
    args: &[String],
    timeout_seconds: u64,
) -> std::result::Result<(bool, String, String, i32), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| err.to_string())?;
    // A stuck ffprobe/ffmpeg must not hang the caller (`_PROBE_TIMEOUT` /
    // `_DECODE_TIMEOUT`; Python raises `TimeoutExpired`).
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("timed out".to_string());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    let output = child.wait_with_output().map_err(|err| err.to_string())?;
    let code = output.status.code().unwrap_or(-1);
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        code,
    ))
}

/// Find *name* on `PATH` (`shutil.which`).
fn which(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// `ffprobe` with *ffmpeg*'s own suffix, beside it (the Python
/// `Path(found).with_name('ffprobe' + Path(found).suffix)`).
fn sibling_probe(ffmpeg: &str) -> String {
    let path = Path::new(ffmpeg);
    let suffix = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    path.with_file_name(format!("ffprobe{suffix}"))
        .to_string_lossy()
        .into_owned()
}

/// Whether ffmpeg and ffprobe are installed.
pub fn can_analyse() -> bool {
    can_analyse_with(&System::new())
}

/// [`can_analyse`] over injected *tools*.
pub fn can_analyse_with(tools: &dyn Tools) -> bool {
    let (ffmpeg, ffprobe) = tools.locate("ffmpeg");
    !ffmpeg.is_empty() && !ffprobe.is_empty()
}

/// A [`VerdictKind::Unsure`] verdict carrying *detail* and, when a cutoff was
/// measured before giving up, *cutoff_hz*.
fn unsure(detail: impl Into<String>, cutoff_hz: i64) -> Verdict {
    Verdict {
        kind: VerdictKind::Unsure,
        est_kbps: 0,
        cutoff_hz,
        detail: detail.into(),
    }
}

/// Judge *path*'s real quality (see the module docs). Never fails: anything
/// that cannot be judged is [`VerdictKind::Unsure`].
pub fn analyse(path: &Path) -> Verdict {
    analyse_with(&System::new(), path, "ffmpeg")
}

/// [`analyse`] over injected *tools* and an *ffmpeg* command name (the Python
/// `analyse(path, *, ffmpeg=...)`).
pub fn analyse_with(tools: &dyn Tools, path: &Path, ffmpeg: &str) -> Verdict {
    let (ffmpeg_bin, ffprobe) = tools.locate(ffmpeg);
    if ffmpeg_bin.is_empty() || ffprobe.is_empty() {
        return unsure("ffmpeg or ffprobe is not installed", 0);
    }
    let info = match tools.probe(path, &ffprobe) {
        Ok(info) => info,
        Err(error) => return unsure(format!("unreadable: {error}"), 0),
    };
    if youtube_signature(path, &info) {
        return Verdict {
            kind: VerdictKind::Low,
            est_kbps: 160,
            cutoff_hz: 0,
            detail: SIGNATURE.to_string(),
        };
    }

    let mut readings: Vec<(Reading, i64)> = Vec::new();
    for start in window_starts(info.duration) {
        match tools.window_levels(path, start, &ffmpeg_bin) {
            Ok(levels) => readings.push(judge_window(&levels)),
            Err(error) => return unsure(format!("unreadable: {error}"), 0),
        }
    }

    let heard: Vec<(Reading, i64)> = readings
        .iter()
        .copied()
        .filter(|(kind, _)| *kind != Reading::Quiet)
        .collect();
    if heard.is_empty() {
        return unsure("too quiet to judge", 0);
    }
    if heard.len() < readings.len().min(2) {
        return unsure("mostly too quiet to judge", 0);
    }
    let kinds: HashSet<Reading> = heard.iter().map(|(kind, _)| *kind).collect();
    let cutoffs: Vec<i64> = heard.iter().map(|(_, cutoff)| *cutoff).collect();
    if kinds.len() == 1 && kinds.contains(&Reading::None) {
        return unsure("no high frequencies, but no clear cutoff either", 0);
    }
    let estimated: HashSet<i64> = cutoffs.iter().map(|&cutoff| est_kbps(cutoff)).collect();
    if kinds.len() > 1 || estimated.len() > 1 {
        let lowest = cutoffs.iter().copied().min().unwrap_or(0);
        return unsure(
            format!("windows disagree: {}", readings_debug(&readings)),
            lowest,
        );
    }
    let cutoff = cutoffs.iter().copied().min().unwrap_or(0);
    if kinds.len() == 1 && kinds.contains(&Reading::Low) {
        return Verdict {
            kind: VerdictKind::Low,
            est_kbps: est_kbps(cutoff),
            cutoff_hz: cutoff,
            detail: format!("cutoff {cutoff} Hz"),
        };
    }
    Verdict {
        kind: VerdictKind::Full,
        est_kbps: 320,
        cutoff_hz: cutoff,
        detail: format!("sound up to {cutoff} Hz"),
    }
}

/// The Python `list` spelling of a readings list, e.g. `[('low', 16000)]`.
fn readings_debug(readings: &[(Reading, i64)]) -> String {
    let inner: Vec<String> = readings
        .iter()
        .map(|(kind, cutoff)| format!("('{}', {cutoff})", kind.as_str()))
        .collect();
    format!("[{}]", inner.join(", "))
}

/// Whether *path*'s container tags give away YouTube's Opus stream.
fn youtube_signature(path: &Path, info: &ProbeInfo) -> bool {
    if info.codec == "mp3" && info.rate == 48000 {
        return info
            .encoders
            .iter()
            .any(|tag| tag.starts_with("Lavf") || tag.starts_with("Lavc"));
    }
    if info.codec == "opus" {
        let suffix = path
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        if OPUS_SUFFIXES.contains(&suffix.as_str()) {
            return info
                .encoders
                .iter()
                .any(|tag| tag.to_lowercase().contains("google"));
        }
    }
    false
}

/// Where the windows start, as shares of *duration* (the Python
/// `_window_starts`).
fn window_starts(duration: f64) -> Vec<f64> {
    if duration <= WINDOW_SECONDS * 1.5 {
        return vec![0.0];
    }
    let latest = duration - WINDOW_SECONDS;
    WINDOW_AT
        .iter()
        .map(|&share| (duration * share - WINDOW_SECONDS / 2.0).clamp(0.0, latest))
        .collect()
}

/// The brick-wall band filter that keeps one 500 Hz band (the Python
/// `_band_filter`).
fn band_filter(low_hz: i64) -> String {
    let first = (low_hz as f64 / RATE as f64 * FFT_SIZE as f64).round() as i64;
    let last =
        ((low_hz as f64 + BAND_HZ as f64) / RATE as f64 * FFT_SIZE as f64).round() as i64 - 1;
    let keep = format!("between(b,{first},{last})");
    format!("afftfilt=win_size={FFT_SIZE}:real='re*{keep}':imag='im*{keep}'")
}

/// One window's reading: (`quiet`|`low`|`full`|`none`, cutoff) — the Python
/// `_judge_window`. `none` is no cliff and no high frequencies either.
fn judge_window(levels: &WindowLevels) -> (Reading, i64) {
    let full = levels.full;
    if full < QUIET_DB {
        return (Reading::Quiet, 0);
    }
    let absolute = &levels.bands;
    let mut best = 0usize;
    let mut best_drop = 0.0f64;
    // The cliff between band i-1 and everything from band i+1 up, which must be
    // silent (band i may hold the encoder's transition).
    for i in 1..absolute.len().saturating_sub(1) {
        let below = absolute[i - 1];
        let above = max_of(&absolute[i + 1..]).unwrap_or(f64::NEG_INFINITY);
        let drop = below - above;
        if drop >= CLIFF_DB && above <= ABOVE_CLIFF_MAX_DB && drop > best_drop {
            best = i;
            best_drop = drop;
        }
    }
    if best != 0 {
        // The sound stops at the top of the last band clearly above the silence
        // past the cliff.
        let silence = max_of(&absolute[best + 1..]).unwrap_or(f64::NEG_INFINITY);
        let mut last = None;
        for (j, &value) in absolute.iter().enumerate().skip(best - 1) {
            if value > silence + TRANSITION_DB {
                last = Some(j);
            }
        }
        let last = last.expect("the band below the cliff is above the silence");
        let cutoff = bands()[last] + BAND_HZ;
        let kind = if cutoff >= FULL_CUTOFF_HZ {
            Reading::Full
        } else {
            Reading::Low
        };
        return (kind, cutoff);
    }
    let high = bands()
        .iter()
        .zip(absolute.iter())
        .filter(|(low, _)| **low >= FULL_CUTOFF_HZ)
        .map(|(_, level)| level - full)
        .fold(f64::NEG_INFINITY, f64::max);
    if high >= HIGH_PRESENT_DB {
        return (Reading::Full, bands()[bands().len() - 1] + BAND_HZ);
    }
    (Reading::None, 0)
}

/// The highest value in *values*, `None` when it is empty.
fn max_of(values: &[f64]) -> Option<f64> {
    values.iter().copied().reduce(f64::max)
}

/// The bitrate a cutoff implies (kbps) — the Python `_est_kbps`.
fn est_kbps(cutoff_hz: i64) -> i64 {
    if cutoff_hz < LOW_CUTOFF_HZ {
        128
    } else if cutoff_hz < FULL_CUTOFF_HZ {
        192
    } else {
        320
    }
}

/// The Python `_probe` body over ffprobe's *stdout* / *stderr* and whether it
/// exited 0.
fn decode_probe_json(
    stdout: &str,
    stderr: &str,
    returncode_ok: bool,
) -> std::result::Result<ProbeInfo, String> {
    let parsed: std::result::Result<Value, _> =
        serde_json::from_str(if stdout.is_empty() { "{}" } else { stdout });
    let data = match parsed {
        Ok(value) => value,
        Err(err) => return Err(err.to_string()),
    };
    let streams = data.get("streams").and_then(Value::as_array);
    let empty: Vec<Value> = Vec::new();
    let streams = streams.unwrap_or(&empty);
    if !returncode_ok || streams.is_empty() {
        let message = stderr.trim();
        return Err(if message.is_empty() {
            "no audio stream".to_string()
        } else {
            message.to_string()
        });
    }
    let stream = &streams[0];
    let format = data.get("format");
    let mut encoders = Vec::new();
    for tags in [format.and_then(|fmt| fmt.get("tags")), stream.get("tags")] {
        if let Some(Value::Object(map)) = tags {
            for (key, value) in map {
                if key.to_lowercase() == "encoder" {
                    encoders.push(json_text(value));
                }
            }
        }
    }
    Ok(ProbeInfo {
        codec: stream.get("codec_name").map(json_text).unwrap_or_default(),
        rate: json_int(stream.get("sample_rate")),
        duration: json_float(format.and_then(|fmt| fmt.get("duration"))),
        encoders,
    })
}

/// The Python `_window_levels` body over ffmpeg's *stderr* and its *exit code*.
fn parse_levels(stderr: &str, returncode: i32) -> std::result::Result<WindowLevels, String> {
    let mut found: HashMap<String, f64> = HashMap::new();
    for caps in MEAN_RE.captures_iter(stderr) {
        let name = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
        let text = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let value = text
            .parse::<f64>()
            .map_err(|_| format!("ffmpeg measured nothing (exit {returncode})"))?;
        found.insert(name, value);
    }
    let bands = bands();
    let expected: Vec<String> = std::iter::once("full".to_string())
        .chain(bands.iter().map(|low| format!("b{low}")))
        .collect();
    if found.len() != expected.len() || !expected.iter().all(|name| found.contains_key(name)) {
        return Err(format!("ffmpeg measured nothing (exit {returncode})"));
    }
    let full = found["full"];
    let values = bands
        .iter()
        .map(|low| found[format!("b{low}").as_str()])
        .collect();
    Ok(WindowLevels {
        full,
        bands: values,
    })
}

/// `str(value)`: the text of a JSON value, `""` for anything else.
fn json_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => if *flag { "True" } else { "False" }.to_string(),
        _ => String::new(),
    }
}

/// `float(value or 0)`: a JSON number (or numeric string) as a float, else 0.
fn json_float(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// `int(value or 0)`: a JSON number (or numeric string) as an integer, else 0.
fn json_int(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    //! Ports `tests/test_true_quality.py`. Python builds real audio with
    //! ffmpeg and asserts the verdicts; here every ffprobe answer and window
    //! reading is injected through [`Tools`], so the suite runs without ffmpeg
    //! and the *decisions* are checked 1:1. The real `ffmpeg -f lavfi`
    //! fixtures (`_make`) stay with the [`System`] tools, exercised by hand.

    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    /// `_noise`/`_brick_wall`'s effect, expressed directly as band levels: the
    /// full band at *full* dB and each band from `present`'s predicate.
    fn window(full: f64, band: impl Fn(usize) -> f64) -> WindowLevels {
        WindowLevels {
            full,
            bands: (0..bands().len()).map(band).collect(),
        }
    }

    /// A wideband 320: sound to 19.5 kHz, then silence (cutoff 20000).
    fn full_bands() -> WindowLevels {
        window(-30.0, |i| if i <= 13 { -30.0 } else { -91.0 })
    }

    /// A 16 kHz brick wall: sound to 15.5 kHz (cutoff 16000 → 128 kbps).
    fn low16_bands() -> WindowLevels {
        window(-30.0, |i| if i <= 5 { -30.0 } else { -91.0 })
    }

    /// An 18.8 kHz brick wall: sound to 18.5 kHz (cutoff 19000 → 192 kbps).
    fn low19_bands() -> WindowLevels {
        window(-30.0, |i| if i <= 11 { -30.0 } else { -91.0 })
    }

    /// A quiet window (`volume=-45dB`): the full band under [`QUIET_DB`].
    fn quiet_bands() -> WindowLevels {
        window(-60.0, |_| -91.0)
    }

    /// Little treble, no cliff: the top bands well under `full - 75`.
    fn none_bands() -> WindowLevels {
        window(-10.0, |_| -90.0)
    }

    fn probe(codec: &str, rate: i64, duration: f64, encoders: &[&str]) -> ProbeInfo {
        ProbeInfo {
            codec: codec.to_string(),
            rate,
            duration,
            encoders: encoders.iter().map(|tag| tag.to_string()).collect(),
        }
    }

    /// Scripted tools: a fixed ffprobe reading and one window reading per call.
    #[derive(Default)]
    struct FakeTools {
        ffmpeg: String,
        ffprobe: String,
        probe: Option<std::result::Result<ProbeInfo, String>>,
        windows: Mutex<VecDeque<std::result::Result<WindowLevels, String>>>,
    }

    impl FakeTools {
        /// Tools present, with a probe reading and a queue of window readings.
        fn ready(
            probe: std::result::Result<ProbeInfo, String>,
            windows: Vec<std::result::Result<WindowLevels, String>>,
        ) -> Self {
            FakeTools {
                ffmpeg: "ffmpeg".to_string(),
                ffprobe: "ffprobe".to_string(),
                probe: Some(probe),
                windows: Mutex::new(windows.into()),
            }
        }

        /// Tools absent (neither ffmpeg nor ffprobe on `PATH`).
        fn missing() -> Self {
            FakeTools::default()
        }
    }

    impl Tools for FakeTools {
        fn locate(&self, _ffmpeg: &str) -> (String, String) {
            (self.ffmpeg.clone(), self.ffprobe.clone())
        }

        fn probe(&self, _path: &Path, _ffprobe: &str) -> std::result::Result<ProbeInfo, String> {
            self.probe
                .clone()
                .unwrap_or_else(|| Err("no probe".to_string()))
        }

        fn window_levels(
            &self,
            _path: &Path,
            _start: f64,
            _ffmpeg: &str,
        ) -> std::result::Result<WindowLevels, String> {
            self.windows
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err("no window".to_string()))
        }
    }

    /// Three identical windows (a 30-second file).
    fn thrice(window: WindowLevels) -> Vec<std::result::Result<WindowLevels, String>> {
        vec![Ok(window.clone()), Ok(window.clone()), Ok(window)]
    }

    // ── The cutoff verdicts (`_judge_window`) ───────────────────────────

    #[test]
    fn test_wideband_mp3_320_is_full() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                thrice(full_bands()),
            ),
            Path::new("wide.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "full", "{verdict:?}");
        assert_eq!(verdict.est_kbps, 320);
        assert!(verdict.cutoff_hz >= FULL_CUTOFF_HZ);
    }

    #[test]
    fn test_16k_lowpassed_mp3_320_is_low() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                thrice(low16_bands()),
            ),
            Path::new("cut16.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "low", "{verdict:?}");
        assert!(verdict.est_kbps <= 160);
        assert!(verdict.cutoff_hz < LOW_CUTOFF_HZ);
    }

    #[test]
    fn test_19k_lowpassed_mp3_320_is_low_192() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                thrice(low19_bands()),
            ),
            Path::new("cut19.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "low", "{verdict:?}");
        assert_eq!(verdict.est_kbps, 192);
    }

    #[test]
    fn test_quiet_full_band_file_is_unsure_not_low() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                thrice(quiet_bands()),
            ),
            Path::new("quiet.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure", "{verdict:?}");
    }

    #[test]
    fn test_silence_is_unsure() {
        // `anullsrc`'s mean volume is digital silence, under `QUIET_DB`.
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                thrice(quiet_bands()),
            ),
            Path::new("silence.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure", "{verdict:?}");
    }

    #[test]
    fn test_unreadable_file_is_unsure_with_detail() {
        let verdict = analyse_with(
            &FakeTools::ready(Err("bad header".to_string()), Vec::new()),
            Path::new("broken.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure");
        assert!(!verdict.detail.is_empty());
    }

    #[test]
    fn test_missing_file_is_unsure_with_detail() {
        let verdict = analyse_with(
            &FakeTools::ready(Err("No such file".to_string()), Vec::new()),
            Path::new("gone.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure");
        assert!(!verdict.detail.is_empty());
    }

    // ── The encoder signature (`_youtube_signature`) ────────────────────

    #[test]
    fn test_48k_ffmpeg_mp3_is_low_by_signature() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 48000, 30.0, &["Lavf60.16.100"])),
                Vec::new(),
            ),
            Path::new("yt48.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "low", "{verdict:?}");
        assert_eq!(verdict.est_kbps, 160);
        assert_eq!(verdict.detail, "youtube-opus-signature");
    }

    #[test]
    fn test_44k_lavf_mp3_without_cutoff_is_not_low() {
        // Plenty of real 320s were written by ffmpeg too; the tag alone must
        // not count.
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                thrice(full_bands()),
            ),
            Path::new("lavf44.mp3"),
            "ffmpeg",
        );
        assert_ne!(verdict.kind.as_str(), "low", "{verdict:?}");
    }

    #[test]
    fn test_youtube_opus_file_is_low_by_signature() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("opus", 48000, 30.0, &["google/video-file"])),
                Vec::new(),
            ),
            Path::new("yt.opus"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "low", "{verdict:?}");
        assert_eq!(verdict.detail, "youtube-opus-signature");
    }

    #[test]
    fn test_can_analyse_with_ffmpeg_on_path() {
        assert!(can_analyse_with(&FakeTools::ready(
            Ok(probe("mp3", 44100, 30.0, &[])),
            Vec::new()
        )));
        assert!(!can_analyse_with(&FakeTools::missing()));
    }

    #[test]
    fn test_missing_ffmpeg_is_unsure() {
        let verdict = analyse_with(
            &FakeTools::missing(),
            Path::new("any.mp3"),
            "no-such-ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure");
        assert!(verdict.detail.contains("ffmpeg"));
    }

    // ── The pure helpers, mirrored directly ─────────────────────────────

    #[test]
    fn window_starts_spread_three_windows_but_pin_a_short_file() {
        // `duration <= _WINDOW_SECONDS * 1.5` → one window at the start.
        assert_eq!(window_starts(15.0), vec![0.0]);
        assert_eq!(window_starts(10.0), vec![0.0]);
        // A 30-second file: 1 s, 10 s, 19 s.
        assert_eq!(window_starts(30.0), vec![1.0, 10.0, 19.0]);
    }

    #[test]
    fn band_filter_keeps_one_500_hz_band() {
        assert_eq!(
            band_filter(13000),
            "afftfilt=win_size=4096:real='re*between(b,1207,1253)':imag='im*between(b,1207,1253)'"
        );
    }

    #[test]
    fn est_kbps_buckets_by_the_cutoff() {
        assert_eq!(est_kbps(16000), 128);
        assert_eq!(est_kbps(LOW_CUTOFF_HZ), 192);
        assert_eq!(est_kbps(19000), 192);
        assert_eq!(est_kbps(FULL_CUTOFF_HZ), 320);
        assert_eq!(est_kbps(20000), 320);
    }

    #[test]
    fn youtube_signature_needs_the_rate_the_container_and_the_tag() {
        // A 48 kHz ffmpeg MP3 is YouTube's Opus stream.
        assert!(youtube_signature(
            Path::new("x.mp3"),
            &probe("mp3", 48000, 0.0, &["Lavf60"])
        ));
        // An ffmpeg tag at 44100 proves nothing.
        assert!(!youtube_signature(
            Path::new("x.mp3"),
            &probe("mp3", 44100, 0.0, &["Lavf60"])
        ));
        // An Opus file whose encoder tag is YouTube's own.
        assert!(youtube_signature(
            Path::new("x.opus"),
            &probe("opus", 48000, 0.0, &["google/video-file"])
        ));
        // …but only in an Opus container.
        assert!(!youtube_signature(
            Path::new("x.mp3"),
            &probe("opus", 48000, 0.0, &["google/video-file"])
        ));
    }

    #[test]
    fn judge_window_reads_the_cliff_and_the_quiet_band() {
        assert_eq!(judge_window(&full_bands()), (Reading::Full, 20000));
        assert_eq!(judge_window(&low16_bands()), (Reading::Low, 16000));
        assert_eq!(judge_window(&low19_bands()), (Reading::Low, 19000));
        assert_eq!(judge_window(&quiet_bands()), (Reading::Quiet, 0));
        assert_eq!(judge_window(&none_bands()), (Reading::None, 0));
    }

    #[test]
    fn windows_that_disagree_are_unsure() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                vec![Ok(low16_bands()), Ok(full_bands()), Ok(full_bands())],
            ),
            Path::new("x.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure", "{verdict:?}");
        assert!(verdict.detail.contains("disagree"));
    }

    #[test]
    fn mostly_quiet_windows_are_unsure() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                vec![Ok(quiet_bands()), Ok(full_bands()), Ok(quiet_bands())],
            ),
            Path::new("x.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure", "{verdict:?}");
        assert!(verdict.detail.contains("too quiet"));
    }

    #[test]
    fn no_treble_and_no_cliff_is_unsure() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                thrice(none_bands()),
            ),
            Path::new("x.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure", "{verdict:?}");
        assert!(verdict.detail.contains("no high frequencies"));
    }

    #[test]
    fn a_measured_window_that_cannot_be_read_is_unsure() {
        let verdict = analyse_with(
            &FakeTools::ready(
                Ok(probe("mp3", 44100, 30.0, &["Lavf60"])),
                vec![Err("ffmpeg measured nothing (exit 1)".to_string())],
            ),
            Path::new("short.mp3"),
            "ffmpeg",
        );
        assert_eq!(verdict.kind.as_str(), "unsure");
        assert!(verdict.detail.starts_with("unreadable:"));
    }

    // ── The ffprobe / ffmpeg output parsers ─────────────────────────────

    #[test]
    fn probe_json_is_read_like_ffprobe_writes_it() {
        let stdout = r#"{
            "streams": [{"codec_name": "mp3", "sample_rate": "44100",
                         "tags": {"encoder": "LAME"}}],
            "format": {"duration": "30.023", "tags": {"encoder": "Lavf60"}}
        }"#;
        let info = decode_probe_json(stdout, "", true).unwrap();
        assert_eq!(info.codec, "mp3");
        assert_eq!(info.rate, 44100);
        assert_eq!(info.duration, 30.023);
        // Format tags first, then stream tags.
        assert_eq!(
            info.encoders,
            vec!["Lavf60".to_string(), "LAME".to_string()]
        );
    }

    #[test]
    fn probe_json_refusals_mirror_the_python_raises() {
        // No streams (or a non-zero exit) is `no audio stream`.
        assert_eq!(
            decode_probe_json(r#"{"streams": []}"#, "", true).unwrap_err(),
            "no audio stream"
        );
        assert_eq!(
            decode_probe_json(r#"{"streams": [{}]}"#, "boom", false).unwrap_err(),
            "boom"
        );
        // Broken JSON is an error too.
        assert!(decode_probe_json("not json", "", true).is_err());
    }

    #[test]
    fn window_levels_are_parsed_from_ffmpeg_stderr() {
        let mut stderr = String::from("[volumedetect@full @ 0x55] mean_volume: -30.0 dB\n");
        for low in bands() {
            stderr.push_str(&format!(
                "[volumedetect@b{low} @ 0x55] mean_volume: -30.0 dB\n"
            ));
        }
        let levels = parse_levels(&stderr, 0).unwrap();
        assert_eq!(levels.full, -30.0);
        assert_eq!(levels.bands.len(), bands().len());
        assert!(levels.bands.iter().all(|&value| value == -30.0));
    }

    #[test]
    fn a_window_without_every_band_is_ffmpeg_measuring_nothing() {
        let stderr = "[volumedetect@full @ 0x55] mean_volume: -30.0 dB\n";
        let error = parse_levels(stderr, 1).unwrap_err();
        assert_eq!(error, "ffmpeg measured nothing (exit 1)");
    }

    #[test]
    fn sibling_probe_keeps_the_ffmpeg_suffix() {
        assert_eq!(sibling_probe("/usr/bin/ffmpeg"), "/usr/bin/ffprobe");
        assert_eq!(sibling_probe("C:/tools/ffmpeg.exe"), "C:/tools/ffprobe.exe");
    }
}
