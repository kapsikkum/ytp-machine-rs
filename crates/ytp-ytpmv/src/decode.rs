//! Decoding source audio and video through the ffmpeg CLI
//! (`pitch.decode_audio` and `Sample._frames_ffmpeg`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use ytp_media::proc::{run, trim_stderr, RunError};

use crate::{Error, Result, FPS, SR};

const FRAME_CACHE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Hash, PartialEq, Eq)]
struct FrameCacheKey {
    path: PathBuf,
    mtime_secs: u64,
    mtime_nanos: u32,
    file_len: u64,
    offset_ms: u64,
    duration_ms: u64,
    w: usize,
    h: usize,
    cover: bool,
    pa_bits: u64,
    fps: usize,
}

#[derive(Default)]
struct FrameCache {
    entries: VecDeque<(FrameCacheKey, Arc<Frames>, usize)>,
    bytes: usize,
}

impl FrameCache {
    fn get(&mut self, key: &FrameCacheKey) -> Option<Arc<Frames>> {
        let pos = self.entries.iter().position(|(k, _, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        let out = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(out)
    }

    fn insert(&mut self, key: FrameCacheKey, frames: Arc<Frames>, budget: usize) {
        let size = frames.data.len();
        if size > budget {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| *k == key) {
            if let Some((_, _, old_size)) = self.entries.remove(pos) {
                self.bytes = self.bytes.saturating_sub(old_size);
            }
        }
        while self.bytes + size > budget {
            let Some((_, _, old_size)) = self.entries.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(old_size);
        }
        self.bytes += size;
        self.entries.push_back((key, frames, size));
    }
}

fn frame_cache() -> &'static Mutex<FrameCache> {
    static CACHE: OnceLock<Mutex<FrameCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(FrameCache::default()))
}

fn in_flight_map() -> &'static Mutex<HashMap<FrameCacheKey, Arc<Mutex<()>>>> {
    static IN_FLIGHT: OnceLock<Mutex<HashMap<FrameCacheKey, Arc<Mutex<()>>>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(
    path: &Path,
    offset: f64,
    duration: f64,
    w: usize,
    h: usize,
    cover: bool,
    pixel_aspect: f64,
) -> FrameCacheKey {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let (mtime_secs, mtime_nanos, file_len) = std::fs::metadata(&canon)
        .ok()
        .map(|m| {
            let (secs, nanos) = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
            (secs, nanos, m.len())
        })
        .unwrap_or((0, 0, 0));
    FrameCacheKey {
        path: canon,
        mtime_secs,
        mtime_nanos,
        file_len,
        offset_ms: (offset.max(0.0) * 1000.0).round() as u64,
        duration_ms: ((duration + 0.1).max(0.0) * 1000.0).round() as u64,
        w,
        h,
        cover,
        pa_bits: pixel_aspect.to_bits(),
        fps: FPS,
    }
}

fn run_err(e: RunError, ffmpeg: &Path) -> Error {
    match e {
        RunError::Cancelled => Error::Cancelled,
        RunError::Timeout => Error::Msg("ffmpeg took too long".into()),
        RunError::Spawn(e) => Error::Internal(format!("cannot run {}: {e}", ffmpeg.display())),
    }
}

/// Mono float32 audio at [`SR`] from anything ffmpeg can read.
pub fn decode_audio(
    ffmpeg: &Path,
    path: &str,
    start: Option<f64>,
    duration: Option<f64>,
    keep_going: &dyn Fn() -> bool,
) -> Result<Vec<f32>> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-threads", "2", "-filter_threads", "2"]);
    if let Some(s) = start {
        cmd.args(["-ss", &format!("{:.4}", s.max(0.0))]);
    }
    if let Some(d) = duration {
        cmd.args(["-t", &format!("{d:.4}")]);
    }
    cmd.args(["-i", path, "-vn", "-ac", "1", "-ar", &SR.to_string(), "-threads", "2", "-f", "f32le", "-"]);
    let out = run(&mut cmd, Duration::from_secs(60), keep_going).map_err(|e| run_err(e, ffmpeg))?;
    if !out.success {
        return Err(Error::Msg(format!("FFmpeg failed: {}", trim_stderr(&out.stderr, 400))));
    }
    let raw = &out.stdout[..out.stdout.len() / 4 * 4];
    Ok(raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

/// Decoded RGB24 frames, one every 1/[`FPS`] s.
pub struct Frames {
    pub n: usize,
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Frames {
    pub fn frame(&self, i: usize) -> &[u8] {
        let size = self.w * self.h * 3;
        let i = i.min(self.n.saturating_sub(1));
        &self.data[i * size..(i + 1) * size]
    }
}

/// The picture at `w`x`h`, from `offset` for `duration` seconds.
///
/// Retro canvases can have non-square display pixels, so the picture is fitted
/// against the final picture's aspect (`pixel_aspect`) and the later canvas
/// upscale does not stretch it again.
pub fn decode_video(
    ffmpeg: &Path,
    path: &Path,
    offset: f64,
    duration: f64,
    w: usize,
    h: usize,
    cover: bool,
    pixel_aspect: f64,
    keep_going: &dyn Fn() -> bool,
) -> Result<Arc<Frames>> {
    let w = w.max(2);
    let h = h.max(2);
    let key = cache_key(path, offset, duration, w, h, cover, pixel_aspect);
    let cached = frame_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key);
    if let Some(cached) = cached {
        return Ok(cached);
    }

    let flight = {
        let mut map = in_flight_map().lock().unwrap_or_else(|e| e.into_inner());
        map.entry(key.clone()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    };
    let _flight_guard = flight.lock().unwrap_or_else(|e| e.into_inner());

    let cached = frame_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key);
    let res = if let Some(cached) = cached {
        Ok(cached)
    } else {
        decode_video_uncached(ffmpeg, path, offset, duration, w, h, cover, pixel_aspect, keep_going).map(|frames| {
            let arc = Arc::new(frames);
            frame_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone(), Arc::clone(&arc), FRAME_CACHE_BYTES);
            arc
        })
    };

    {
        let mut map = in_flight_map().lock().unwrap_or_else(|e| e.into_inner());
        if Arc::strong_count(&flight) == 2 {
            map.remove(&key);
        }
    }
    res
}

fn decode_video_uncached(
    ffmpeg: &Path,
    path: &Path,
    offset: f64,
    duration: f64,
    w: usize,
    h: usize,
    cover: bool,
    pixel_aspect: f64,
    keep_going: &dyn Fn() -> bool,
) -> Result<Frames> {
    let bound = if cover { "max" } else { "min" };
    let pa = pixel_aspect;
    let mut framing = format!("scale=w='max(1,{bound}({w},{h}*dar/{pa}))':h='max(1,{bound}({h},{w}*{pa}/dar))'");
    if cover {
        framing += &format!(",crop={w}:{h}:exact=1");
    } else {
        framing += &format!(",pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black");
    }
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-threads", "2", "-filter_threads", "2"]);
    cmd.args(["-ss", &format!("{offset:.3}")]);
    cmd.arg("-i").arg(path);
    cmd.args(["-t", &format!("{:.3}", duration + 0.1)]);
    cmd.args(["-vf", &format!("format=rgb24,{framing},setsar=1,fps={FPS}")]);
    cmd.args(["-threads", "2", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
    let out = run(&mut cmd, Duration::from_secs(120), keep_going).map_err(|e| run_err(e, ffmpeg))?;
    if !out.success {
        return Err(Error::Msg(format!("FFmpeg failed: {}", trim_stderr(&out.stderr, 400))));
    }
    let size = w * h * 3;
    let n = out.stdout.len() / size;
    if n == 0 {
        return Ok(Frames { n: 1, w, h, data: vec![0; size] });
    }
    let mut data = out.stdout;
    data.truncate(n * size);
    Ok(Frames { n, w, h, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_key(id: u64) -> FrameCacheKey {
        FrameCacheKey {
            path: PathBuf::from(format!("clip_{id}.mp4")),
            mtime_secs: id,
            mtime_nanos: 0,
            file_len: 100,
            offset_ms: 0,
            duration_ms: 1000,
            w: 4,
            h: 4,
            cover: true,
            pa_bits: 1.0f64.to_bits(),
            fps: FPS,
        }
    }

    #[test]
    fn frame_cache_evicts_lru_within_budget() {
        let mut cache = FrameCache::default();
        let f1 = Arc::new(Frames { n: 1, w: 2, h: 2, data: vec![1; 40] });
        let f2 = Arc::new(Frames { n: 1, w: 2, h: 2, data: vec![2; 40] });
        let f3 = Arc::new(Frames { n: 1, w: 2, h: 2, data: vec![3; 40] });
        let k1 = dummy_key(1);
        let k2 = dummy_key(2);
        let k3 = dummy_key(3);

        cache.insert(k1.clone(), f1, 80);
        cache.insert(k2.clone(), f2, 80);
        // Touch k1 so k2 becomes LRU.
        assert!(cache.get(&k1).is_some());
        cache.insert(k3.clone(), f3, 80);

        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
        assert_eq!(cache.bytes, 80);
    }

    #[test]
    fn decode_video_clamps_zero_dims_and_caches() {
        if !Command::new("ffmpeg").arg("-version").output().is_ok_and(|o| o.status.success()) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tiny.mp4");
        let ok = Command::new("ffmpeg")
            .args([
                "-y", "-v", "error", "-nostdin", "-f", "lavfi", "-i", "color=c=red:size=16x16:rate=25:d=0.4",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
            ])
            .arg(&src)
            .status()
            .unwrap()
            .success();
        assert!(ok);

        let a = decode_video(Path::new("ffmpeg"), &src, 0.0, 0.2, 0, 0, true, 1.0, &|| true).unwrap();
        assert_eq!((a.w, a.h), (2, 2));
        let b = decode_video(Path::new("ffmpeg"), &src, 0.0, 0.2, 1, 1, true, 1.0, &|| true).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }
}
