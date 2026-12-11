//! The picture of a song: every part a tile, redrawn on its hits, piped as raw
//! frames into one ffmpeg together with the mix (`render._render_ytpmv`'s
//! second half).
//!
//! That is deliberately not a filter graph. A song is thousands of notes, and
//! the sentence renderer already found where "one ffmpeg input per clip"
//! ends: out of file handles well before a single verse.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::decode::Frames;
use crate::mix::{threads, Hit, Mixed, Prepared, Tile};
use crate::samples::Env;
use crate::{msg, say, scope, screen, Error, Progress, Result, FPS};

/// What a tile shows at `t`: `(take, frame, flipped, brightness)`.
///
/// Equal states draw equal pictures, so a tile whose state has not changed
/// since the last frame need not be drawn again — which, in a song of three
/// hundred parts, is most of them most of the time.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TileState {
    pub take: usize,
    pub frame: usize,
    pub flip: bool,
    pub brightness: f64,
}

/// The index of the last hit that has started by `t`.
fn last_started(starts: &[f64], t: f64) -> Option<usize> {
    starts.partition_point(|s| *s <= t).checked_sub(1)
}

fn brightness(since: f64, dur: f64, flash: bool, dim: bool) -> f64 {
    if flash && since < 2.0 / FPS as f64 {
        1.25
    } else if dim && since > dur {
        (1.0 - (since - dur) / 0.3 * 0.55).max(0.45)
    } else {
        1.0
    }
}

pub fn tile_state(takes: &[Arc<Frames>], hits: &[Hit], starts: &[f64], t: f64, flash: bool, dim: bool) -> TileState {
    let Some(i) = last_started(starts, t) else {
        return TileState { take: 0, frame: 0, flip: false, brightness: if dim { 0.35 } else { 1.0 } };
    };
    let h = &hits[i];
    let take = h.take % takes.len();
    let since = t - h.start;
    let at = since.min(h.dur);
    let src = h.warp.map_or(at, |w| w.src(at));
    let frame = ((src * FPS as f64) as i64).clamp(0, takes[take].n as i64 - 1) as usize;
    TileState { take, frame, flip: h.flip, brightness: brightness(since, h.dur, flash, dim) }
}

#[inline]
fn brightness_q8(k: f64) -> u32 {
    (k.max(0.0) * 256.0).round() as u32
}

/// Draw `state` into the canvas rectangle `cell`.
fn draw_tile(canvas: &mut [u8], cw: usize, cell: (usize, usize, usize, usize), takes: &[Arc<Frames>], state: &TileState) {
    let (x0, y0, w, h) = cell;
    let img = takes[state.take].frame(state.frame);
    let scale_q8 = brightness_q8(state.brightness);
    let row_bytes = w * 3;
    for row in 0..h {
        let src = &img[row * row_bytes..(row + 1) * row_bytes];
        let dst = &mut canvas[((y0 + row) * cw + x0) * 3..][..row_bytes];
        if !state.flip {
            if scale_q8 == 256 {
                dst.copy_from_slice(src);
            } else if scale_q8 < 256 {
                let q = scale_q8 as u16;
                for (d, &s) in dst.iter_mut().zip(src.iter()) {
                    *d = ((s as u16 * q) >> 8) as u8;
                }
            } else {
                for (d, &s) in dst.iter_mut().zip(src.iter()) {
                    *d = ((s as u32 * scale_q8) >> 8).min(255) as u8;
                }
            }
        } else if scale_q8 == 256 {
            for (d, s) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src.as_chunks::<3>().0.iter().rev()) {
                *d = *s;
            }
        } else if scale_q8 < 256 {
            let q = scale_q8 as u16;
            for (d, s) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src.as_chunks::<3>().0.iter().rev()) {
                d[0] = ((s[0] as u16 * q) >> 8) as u8;
                d[1] = ((s[1] as u16 * q) >> 8) as u8;
                d[2] = ((s[2] as u16 * q) >> 8) as u8;
            }
        } else {
            for (d, s) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src.as_chunks::<3>().0.iter().rev()) {
                d[0] = ((s[0] as u32 * scale_q8) >> 8).min(255) as u8;
                d[1] = ((s[1] as u32 * scale_q8) >> 8).min(255) as u8;
                d[2] = ((s[2] as u32 * scale_q8) >> 8).min(255) as u8;
            }
        }
    }
}

/// A voiceless part's tile: its waveform, lit on the hit and dimmed after.
fn scope_tile(trace: &[f32], hits: &[Hit], starts: &[f64], t: f64, w: usize, h: usize, flash: bool, dim: bool, screen_name: &str) -> Vec<u8> {
    let Some(i) = last_started(starts, t) else {
        return scope::draw(trace, w, h, if dim { 0.35 } else { 1.0 }, false, screen_name);
    };
    let hit = &hits[i];
    let since = t - hit.start;
    let level = if dim && since > hit.dur { (1.0 - (since - hit.dur) / 0.3 * 0.55).max(0.45) } else { 1.0 };
    scope::draw(trace, w, h, level as f32, flash && since < 2.0 / FPS as f64, screen_name)
}

fn escape_label(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\'', "’").replace(':', "\\:")
}

/// The ffmpeg filter chain for the finished picture.
fn filter_chain(prep: &Prepared, font: Option<&str>) -> String {
    let (cw, ch) = prep.canvas;
    let (out_w, out_h) = prep.out_size;
    let retro = prep.opts.screen() != "none";
    let mut vf: Vec<String> = Vec::new();
    // Blown back up first, so the labels are still placed in the full-size
    // picture and stay readable rather than becoming eight chunky squares.
    if retro {
        vf.push(format!("scale={out_w}:{out_h}:flags=neighbor"));
    } else if (cw, ch) != (out_w, out_h) {
        vf.push(format!("scale={out_w}:{out_h}:flags=bilinear"));
    }
    if let (true, Some(font)) = (prep.opts.labels, font) {
        let f = font.replace('\\', "/").replace(':', "\\:").replace('\'', "'\\''");
        for t in &prep.tiles {
            let (x, y, _w, lh) = t.out_cell;
            let text = escape_label(prep.settings[&t.id].text.as_deref().unwrap_or(""));
            vf.push(format!(
                "drawtext=fontfile='{f}':text='{text}':expansion=none:fontcolor=white:fontsize={}:borderw=2:bordercolor=black:x={}:y={}",
                (lh / 12).max(12),
                x + 8,
                y + lh - lh / 12 - 10
            ));
        }
    }
    vf.push("format=yuv420p".into());
    vf.join(",")
}

/// Decode every tile's picture(s), a few at a time.
fn load_frames(
    prep: &Prepared,
    env: &Env,
    progress: Progress,
    needed: Option<&HashSet<(String, usize)>>,
) -> Result<HashMap<String, Vec<Arc<Frames>>>> {
    let jobs: Vec<(&Tile, usize)> = prep
        .tiles
        .iter()
        .filter(|t| !prep.chip_parts.contains(&t.id))
        .flat_map(|t| (0..prep.sample_of[&t.id].len()).map(move |k| (t, k)))
        .collect();
    let total = jobs.len();
    let done = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<Arc<Frames>>>>> = Mutex::new((0..total).map(|_| None).collect());
    let next = AtomicUsize::new(0);
    let cover = prep.opts.cover;
    std::thread::scope(|s| {
        for _ in 0..threads().min(4).min(total.max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= total {
                    return;
                }
                let (tile, k) = jobs[i];
                let (_, _, w, h) = tile.cell;
                if needed.is_some_and(|n| !n.contains(&(tile.id.clone(), k))) {
                    // A take nothing in the window plays: a black stand-in keeps the indices.
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let r = if progress("tiles", n, total) {
                        Ok(Arc::new(Frames { n: 1, w, h, data: vec![0; w * h * 3] }))
                    } else {
                        Err(Error::Cancelled)
                    };
                    results.lock().unwrap()[i] = Some(r);
                    continue;
                }
                let (_, _, ow, oh) = tile.out_cell;
                let pixel_aspect = (ow as f64 / w as f64) / (oh as f64 / h as f64);
                let keep = || progress("tiles", done.load(Ordering::Relaxed), total);
                let r = prep.sample_of[&tile.id][k].frames(env, w, h, cover, pixel_aspect, &keep);
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                let r = match r {
                    Ok(_) if !progress("tiles", n, total) => Err(Error::Cancelled),
                    other => other,
                };
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    let mut out: HashMap<String, Vec<Arc<Frames>>> = HashMap::new();
    for ((tile, _), r) in jobs.iter().zip(results.into_inner().unwrap()) {
        out.entry(tile.id.clone()).or_default().push(r.expect("every job ran")?);
    }
    Ok(out)
}

/// Whether `render_video` needs a separate second pass through `finish_encode`.
///
/// Single-pass encodes straight to `out` when `encoder` is `None` or its
/// `web-default` preset matches the built-in default (which needs no resize or
/// fps change because `prep.out_size` and `FPS` are already exact).
fn needs_finish_encode(prep: &Prepared, encoder: Option<&ytp_encode::Encoder>, preview: bool) -> bool {
    if preview {
        return false;
    }
    let Some(enc) = encoder else {
        return false;
    };
    let builtin = ytp_encode::PresetSet::builtin().get("web-default");
    let current = enc.presets().get("web-default");
    match (builtin, current) {
        (Some(b), Some(c)) if b == c => prep.out_size.0 > 1920 || prep.out_size.1 > 1080,
        _ => true,
    }
}

/// Encode the picture and the mix.
///
/// Encodes in a single pass directly to `out` by default; only writes a
/// `<out>.master.mp4` and runs `finish_encode` when a customized `web-default`
/// preset requires a second pass.
pub fn render_video(
    prep: &Prepared,
    mixed: &Mixed,
    env: &Env,
    font: Option<&str>,
    encoder: Option<&ytp_encode::Encoder>,
    out: &Path,
    progress: Progress,
) -> Result<()> {
    render_frames(prep, mixed, env, font, encoder, out, progress, false)
}

/// The picture of `prep`'s window (it starts at `prep.t_from`) and its mix as
/// one small fast MP4 at `out`: for looking at, not keeping. Only the takes
/// the window plays are decoded, and nothing is finished or mastered.
pub fn render_preview(prep: &Prepared, mixed: &Mixed, env: &Env, font: Option<&str>, out: &Path, progress: Progress) -> Result<()> {
    render_frames(prep, mixed, env, font, None, out, progress, true)
}

/// The takes of each tile that the window `prep.t_from..prep.t_end` shows.
fn takes_in_window(prep: &Prepared, mixed: &Mixed) -> HashSet<(String, usize)> {
    let mut needed = HashSet::new();
    for tile in &prep.tiles {
        let Some(takes) = prep.sample_of.get(&tile.id).map(Vec::len).filter(|n| *n > 0) else { continue };
        needed.insert((tile.id.clone(), 0));
        let hits = mixed.hits.get(&tile.id).map(Vec::as_slice).unwrap_or(&[]);
        let before = hits.partition_point(|h| h.start <= prep.t_from).saturating_sub(1);
        for h in hits[before..].iter().take_while(|h| h.start < prep.t_end) {
            needed.insert((tile.id.clone(), h.take % takes));
        }
    }
    needed
}

fn push_single_pass_video_args(cmd: &mut Command, encoder: Option<&ytp_encode::Encoder>, retro: bool) {
    if !retro {
        if let Some(hw) = encoder.and_then(|e| e.hardware().preferred_h264()) {
            match hw {
                "h264_nvenc" => {
                    cmd.args(["-c:v", "h264_nvenc", "-preset", "p4", "-tune", "hq", "-rc", "vbr", "-cq", "23", "-b:v", "0"]);
                    return;
                }
                "h264_qsv" => {
                    cmd.args(["-c:v", "h264_qsv", "-preset", "veryfast", "-global_quality", "23"]);
                    return;
                }
                "h264_amf" => {
                    cmd.args(["-c:v", "h264_amf", "-rc", "cqp", "-qp_i", "23", "-qp_p", "23", "-qp_b", "23"]);
                    return;
                }
                _ => {}
            }
        }
    }
    cmd.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", if retro { "18" } else { "23" }]);
}

fn render_frames(
    prep: &Prepared,
    mixed: &Mixed,
    env: &Env,
    font: Option<&str>,
    encoder: Option<&ytp_encode::Encoder>,
    out: &Path,
    progress: Progress,
    preview: bool,
) -> Result<()> {
    let (cw, ch) = prep.canvas;
    let screen_name = prep.opts.screen();
    let retro = screen_name != "none";
    let needs_finish = needs_finish_encode(prep, encoder, preview);
    let target = if needs_finish { ytp_media::master_path(out) } else { out.to_path_buf() };
    say(progress, "tiles", 0, 1)?;
    let needed = preview.then(|| takes_in_window(prep, mixed));
    let frames_of = load_frames(prep, env, progress, needed.as_ref())?;
    let starts_of: HashMap<&str, Vec<f64>> =
        prep.tiles.iter().map(|t| (t.id.as_str(), mixed.hits.get(&t.id).map(|h| h.iter().map(|x| x.start).collect()).unwrap_or_default())).collect();
    let empty: Vec<Hit> = Vec::new();

    let wav_path = out.with_extension("mix.wav");
    std::fs::write(&wav_path, mixed.wav()).map_err(|e| Error::Internal(format!("cannot write the mix: {e}")))?;
    let cleanup = |e: Error| {
        let _ = std::fs::remove_file(&wav_path);
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_file(out);
        e
    };

    let mut cmd = Command::new(env.ffmpeg);
    cmd.args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", &format!("{cw}x{ch}"), "-r", &FPS.to_string(), "-i", "-"]);
    cmd.arg("-i").arg(&wav_path);
    cmd.args(["-map", "0:v", "-map", "1:a", "-vf", &filter_chain(prep, font)]);
    if preview {
        cmd.args(["-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-g", "25", "-crf", "30"]);
        cmd.args(["-c:a", "aac", "-b:a", "96k", "-ar", &crate::SR.to_string(), "-ac", "2", "-shortest", "-movflags", "+faststart"]);
    } else if needs_finish {
        cmd.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", if retro { "16" } else { "23" }]);
        cmd.args(["-c:a", "aac", "-b:a", "192k", "-ar", &crate::SR.to_string(), "-ac", "2", "-shortest", "-movflags", "+faststart"]);
    } else {
        push_single_pass_video_args(&mut cmd, encoder, retro);
        cmd.args(["-c:a", "aac", "-b:a", "192k", "-ar", &crate::SR.to_string(), "-ac", "2", "-shortest", "-movflags", "+faststart"]);
    }
    cmd.arg(&target);
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| cleanup(Error::Internal(format!("cannot run {}: {e}", env.ffmpeg.display()))))?;
    let mut stderr = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let stdin = child.stdin.take().expect("piped stdin");
    let mut result: Result<()> = Ok(());
    if !progress("frames", 0, prep.n_frames) {
        drop(stdin);
        result = Err(Error::Cancelled);
    } else {
        let n_frames = prep.n_frames;
        let frame_bytes = cw * ch * 3;
        let batch_len = if frame_bytes > 2_000_000 { 4 } else { 8 };
        let num_batches = n_frames.div_ceil(batch_len);
        let workers = threads().min(4).min(num_batches.max(1));
        let max_in_flight = (workers * 2).max(2);
        let pool_cap = max_in_flight * batch_len;
        let (flash, dim) = (prep.opts.flash, prep.opts.dim);

        struct Queue {
            next_batch: usize,
            active_batches: usize,
            ready: BTreeMap<usize, Vec<Arc<Vec<u8>>>>,
            stop: bool,
            cancelled: bool,
        }
        let queue = Mutex::new(Queue {
            next_batch: 0,
            active_batches: 0,
            ready: BTreeMap::new(),
            stop: false,
            cancelled: false,
        });
        let cv = Condvar::new();
        let frames_done = AtomicUsize::new(0);
        let pool: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

        std::thread::scope(|s| {
            s.spawn(|| {
                let mut stdin = stdin;
                for want in 0..num_batches {
                    let batch = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if let Some(b) = q.ready.remove(&want) {
                                break Some(b);
                            }
                            if q.stop {
                                break None;
                            }
                            q = cv.wait(q).unwrap();
                        }
                    };
                    let Some(batch) = batch else {
                        break;
                    };
                    let mut write_err = false;
                    for frame in batch {
                        if stdin.write_all(&frame).is_err() {
                            write_err = true;
                            break;
                        }
                        if let Ok(buf) = Arc::try_unwrap(frame) {
                            let mut p = pool.lock().unwrap();
                            if p.len() < pool_cap {
                                p.push(buf);
                            }
                        }
                    }
                    let mut q = queue.lock().unwrap();
                    q.active_batches = q.active_batches.saturating_sub(1);
                    if write_err {
                        q.stop = true;
                        cv.notify_all();
                        break;
                    }
                    cv.notify_all();
                }
                let mut q = queue.lock().unwrap();
                q.stop = true;
                cv.notify_all();
            });

            for _ in 0..workers {
                s.spawn(|| {
                    let mut canvas = vec![0u8; frame_bytes];
                    let mut drawn: Vec<Option<TileState>> = vec![None; prep.tiles.len()];
                    let mut prev_out: Option<Arc<Vec<u8>>> = None;

                    loop {
                        let b = {
                            let mut q = queue.lock().unwrap();
                            while q.active_batches >= max_in_flight && !q.stop {
                                q = cv.wait(q).unwrap();
                            }
                            if q.stop || q.next_batch >= num_batches {
                                cv.notify_all();
                                break;
                            }
                            let b = q.next_batch;
                            q.next_batch += 1;
                            q.active_batches += 1;
                            b
                        };
                        let f0 = b * batch_len;
                        let f1 = (f0 + batch_len).min(n_frames);
                        let mut batch_out = Vec::with_capacity(f1 - f0);
                        let mut aborted = false;

                        for f in f0..f1 {
                            if queue.lock().unwrap().stop {
                                aborted = true;
                                break;
                            }
                            let t = prep.t_from + f as f64 / FPS as f64;
                            let mut moved = false;
                            for (i, tile) in prep.tiles.iter().enumerate() {
                                let (x0, y0, tw, th) = tile.cell;
                                let hits = mixed.hits.get(&tile.id).unwrap_or(&empty);
                                let starts = &starts_of[tile.id.as_str()];
                                if prep.chip_parts.contains(&tile.id) {
                                    // A pixel of black between tiles, so the traces do not run together.
                                    let (w, h) = (tw.saturating_sub(1).max(1), th.saturating_sub(1).max(1));
                                    let Some(trace) = mixed.traces.get(&tile.id) else { continue };
                                    let tr = &trace[f * w * 2..(f + 1) * w * 2];
                                    let img = scope_tile(tr, hits, starts, t, w, h, flash, dim, screen_name);
                                    for row in 0..h {
                                        canvas[((y0 + row) * cw + x0) * 3..][..w * 3]
                                            .copy_from_slice(&img[row * w * 3..(row + 1) * w * 3]);
                                    }
                                    moved = true;
                                    continue;
                                }
                                let Some(takes) = frames_of.get(&tile.id) else { continue };
                                let state = tile_state(takes, hits, starts, t, flash, dim);
                                if drawn[i] == Some(state) {
                                    continue; // the canvas already shows it
                                }
                                drawn[i] = Some(state);
                                moved = true;
                                draw_tile(&mut canvas, cw, tile.cell, takes, &state);
                            }

                            let frame_arc = match (!moved, &prev_out) {
                                (true, Some(prev)) => Arc::clone(prev),
                                _ => {
                                    let mut buf = pool.lock().unwrap().pop().unwrap_or_default();
                                    if retro {
                                        screen::apply_into(&canvas, cw, ch, screen_name, &mut buf);
                                    } else {
                                        buf.resize(frame_bytes, 0);
                                        buf.copy_from_slice(&canvas);
                                    }
                                    let arc = Arc::new(buf);
                                    prev_out = Some(Arc::clone(&arc));
                                    arc
                                }
                            };
                            batch_out.push(frame_arc);

                            let done = frames_done.fetch_add(1, Ordering::Relaxed) + 1;
                            if done.is_multiple_of(25) && !progress("frames", done.min(n_frames), n_frames) {
                                let mut q = queue.lock().unwrap();
                                q.cancelled = true;
                                q.stop = true;
                                cv.notify_all();
                                aborted = true;
                                break;
                            }
                        }

                        let mut q = queue.lock().unwrap();
                        if aborted || q.stop {
                            q.active_batches = q.active_batches.saturating_sub(1);
                            q.stop = true;
                            cv.notify_all();
                            break;
                        }
                        q.ready.insert(b, batch_out);
                        cv.notify_all();
                    }
                });
            }
        });

        if queue.into_inner().unwrap().cancelled {
            result = Err(Error::Cancelled);
        }
    }

    if result.is_ok() {
        // Wait for the encoder, watching for a cancel.
        let _ = say(progress, "encoding", 0, 1);
        let deadline = std::time::Instant::now() + Duration::from_secs(3600);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) => {}
                Err(_) => break None,
            }
            if !progress("encoding", 0, 1) {
                result = Err(Error::Cancelled);
                break None;
            }
            if std::time::Instant::now() > deadline {
                result = msg("ffmpeg took too long");
                break None;
            }
            std::thread::sleep(Duration::from_millis(40));
        };
        match status {
            Some(s) if s.success() => {}
            Some(_) => {
                let log = err_reader.join().unwrap_or_default();
                let log = ytp_media::proc::trim_stderr(&log, 600);
                let _ = std::fs::remove_file(&wav_path);
                let _ = std::fs::remove_file(&target);
                let _ = std::fs::remove_file(out);
                return msg(format!("FFmpeg failed: {log}"));
            }
            None => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    } else {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = std::fs::remove_file(&wav_path);
    match result {
        Ok(()) => {
            if !target.is_file() {
                return msg("the encoder produced no video");
            }
            if !needs_finish {
                if !preview {
                    let _ = say(progress, "encoding", 100, 100);
                }
                return Ok(());
            }
            finish_encode(prep, env, encoder, &target, out, progress)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::remove_file(out);
            Err(e)
        }
    }
}

/// Turn the master into the result with `web-default`, at the size the role's
/// quota decided.
fn finish_encode(
    prep: &Prepared,
    env: &Env,
    encoder: Option<&ytp_encode::Encoder>,
    master: &Path,
    out: &Path,
    progress: Progress,
) -> Result<()> {
    let own;
    let encoder = match encoder {
        Some(e) => e,
        None => {
            own = ytp_encode::Encoder::new(env.ffmpeg);
            &own
        }
    };
    let Some(preset) = encoder.presets().get("web-default") else {
        let _ = std::fs::remove_file(master);
        return msg("the web-default preset is missing");
    };
    let last = AtomicUsize::new(0);
    let report = |f: f32| {
        let done = (f.clamp(0.0, 1.0) * 100.0) as usize;
        last.store(done, Ordering::Relaxed);
        progress("encoding", done, 100);
    };
    let cancel = || !progress("encoding", last.load(Ordering::Relaxed), 100);
    let overrides = ytp_encode::Overrides { max_width: 0, max_height: prep.out_size.1 as u32 };
    match encoder.encode(master, preset, overrides, out, &report, &cancel) {
        Ok(_) => {
            let _ = say(progress, "encoding", 100, 100);
            Ok(())
        }
        Err(ytp_encode::EncodeError::Cancelled) => {
            let _ = std::fs::remove_file(master);
            Err(Error::Cancelled)
        }
        Err(e) => {
            let _ = std::fs::remove_file(master);
            let _ = std::fs::remove_file(out);
            msg(format!("the final encode failed: {e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_point_brightness_and_flip_draw_correctly() {
        let takes = vec![Arc::new(Frames {
            n: 1,
            w: 2,
            h: 1,
            data: vec![100, 200, 240, 10, 20, 30],
        })];
        let mut canvas = vec![0u8; 2 * 3];
        draw_tile(&mut canvas, 2, (0, 0, 2, 1), &takes, &TileState { take: 0, frame: 0, flip: false, brightness: 1.0 });
        assert_eq!(canvas, vec![100, 200, 240, 10, 20, 30]);

        draw_tile(&mut canvas, 2, (0, 0, 2, 1), &takes, &TileState { take: 0, frame: 0, flip: true, brightness: 0.5 });
        assert_eq!(canvas, vec![5, 10, 15, 50, 100, 120]);

        draw_tile(&mut canvas, 2, (0, 0, 2, 1), &takes, &TileState { take: 0, frame: 0, flip: false, brightness: 1.25 });
        assert_eq!(canvas, vec![125, 250, 255, 12, 25, 37]);
    }

    fn test_song() -> ytp_music::music::Song {
        ytp_music::music::Song {
            title: "t".into(),
            duration: 1.0,
            bpm: 120.0,
            time_signature: (4, 4),
            key: "C".into(),
            key_confidence: 1.0,
            tempo_changes: 0,
            parts: vec![ytp_music::music::Part {
                id: "p1".into(),
                name: "P1".into(),
                track: 0,
                channel: 0,
                program: None,
                drum_group: None,
                role: "lead".into(),
                pan: None,
                notes: vec![ytp_music::music::Note { start: 0.0, dur: 0.5, pitch: 60, velocity: 100 }],
            }],
        }
    }

    #[test]
    fn needs_finish_encode_skips_second_pass_for_default_web() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::recommend::AnalysisStore::new(dir.path());
        let renderer = ytp_media::FfmpegRenderer::new("ffmpeg");
        let ffmpeg = std::path::PathBuf::from("ffmpeg");
        let env = Env { ffmpeg: &ffmpeg, renderer: &renderer, samples_dir: dir.path() };
        let banks = crate::samples::Banks::new();
        let song = test_song();
        let opts = crate::settings::Options::from_json(&serde_json::json!({ "synth": true, "chip": "nes" }), 10.0);
        let req = crate::mix::Request {
            song: &song,
            parts: &[],
            options: opts,
            default_corpus: "",
            banks: &banks,
            env: &env,
            store: &store,
            audition: None,
            audio_only: false,
            start_seconds: 0.0,
            only_part: None,
            out_size: (1280, 720),
        };
        let prep = crate::mix::prepare(&req, &|_, _, _| true).unwrap();
        let default_enc = ytp_encode::Encoder::new("ffmpeg");
        assert!(!needs_finish_encode(&prep, None, false));
        assert!(!needs_finish_encode(&prep, Some(&default_enc), false));

        let mut custom_set = ytp_encode::PresetSet::builtin().clone();
        custom_set
            .merge_document("[web-default]\nquality = \"crf\"\ncrf = 18\n", "test")
            .unwrap();
        let custom_enc = ytp_encode::Encoder::with_presets("ffmpeg", custom_set);
        assert!(needs_finish_encode(&prep, Some(&custom_enc), false));
    }

    #[test]
    fn filter_chain_escapes_font_single_quotes() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::recommend::AnalysisStore::new(dir.path());
        let renderer = ytp_media::FfmpegRenderer::new("ffmpeg");
        let ffmpeg = std::path::PathBuf::from("ffmpeg");
        let env = Env { ffmpeg: &ffmpeg, renderer: &renderer, samples_dir: dir.path() };
        let banks = crate::samples::Banks::new();
        let song = test_song();
        let opts = crate::settings::Options::from_json(&serde_json::json!({ "synth": true, "labels": true }), 10.0);
        let req = crate::mix::Request {
            song: &song,
            parts: &[],
            options: opts,
            default_corpus: "",
            banks: &banks,
            env: &env,
            store: &store,
            audition: None,
            audio_only: false,
            start_seconds: 0.0,
            only_part: None,
            out_size: (1280, 720),
        };
        let prep = crate::mix::prepare(&req, &|_, _, _| true).unwrap();
        let chain = filter_chain(&prep, Some("/tmp/user's/font.ttf"));
        assert!(chain.contains("fontfile='/tmp/user'\\''s/font.ttf'"), "got: {chain}");
    }
}
