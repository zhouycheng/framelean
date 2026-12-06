//! Local visual analysis. All times use the same origin as accurate splitting.
#[cfg(target_os = "macos")]
mod vision;

use super::libav::{self, Input, Result, Scale, check};
use crate::Operation;
use fll_contracts::{MediaError, MediaFacts, TimeRange};
use rusty_ffmpeg::ffi as av;
use serde::Serialize;
use serde_json::{Value, json};
use std::ptr;

const WIDTH: usize = 64;
const HEIGHT: usize = 36;
const MIN_SHOT_US: i64 = 250_000;

#[derive(Default)]
struct Metrics {
    frames: u64,
    detail: u64,
    change: u64,
    transitions: u64,
}

impl Metrics {
    fn add(&mut self, detail: u32, change: Option<u32>) {
        self.frames += 1;
        self.detail += u64::from(detail);
        if let Some(delta) = change {
            self.change += u64::from(delta);
            self.transitions += 1;
        }
    }

    fn scores(&self) -> (u64, u64) {
        (
            self.detail / self.frames,
            self.change / self.transitions.max(1),
        )
    }
}

#[derive(Serialize)]
struct Shot {
    start_us: i64,
    end_us: i64,
    complexity: u64,
    motion: u64,
}

fn recommendation(complexity: u64, motion: u64, flat_edges: bool) -> (&'static str, &'static str) {
    match (complexity, motion) {
        (60.., _) => ("quality", "high_spatial_detail"),
        (_, 35..) => ("quality", "high_motion"),
        _ if flat_edges => ("quality", "edges_on_flat_background"),
        (0..=15, 0..=5) => ("small", "low_detail_and_motion"),
        _ => ("balanced", "moderate_detail_or_motion"),
    }
}

// Mean absolute RGB differences in thousandths of full scale. Ignore alpha.
fn difference(a: &[u8], b: &[u8]) -> u32 {
    let sum: u32 = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .map(|(x, y)| {
            u32::from(x[0].abs_diff(y[0]))
                + u32::from(x[1].abs_diff(y[1]))
                + u32::from(x[2].abs_diff(y[2]))
        })
        .sum();
    sum * 1000 / (255 * 3 * (a.len() as u32 / 4))
}

fn detail(pixels: &[u8]) -> u32 {
    let stride = WIDTH * 4;
    let vertical = difference(&pixels[stride..], pixels);
    let horizontal = pixels
        .chunks_exact(stride)
        .map(|row| difference(&row[4..], row))
        .sum::<u32>()
        / HEIGHT as u32;
    (horizontal + vertical) / 2
}

// Thin strokes on a uniform background can disappear in the frame-wide mean.
fn edges_on_flat_background(pixels: &[u8]) -> bool {
    let mut histogram = [0usize; 32];
    let mut edges = 0;
    let mut row = [0i32; WIDTH];
    for (i, &[r, g, b, _]) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let luma = (i32::from(r) + 2 * i32::from(g) + i32::from(b)) / 4;
        histogram[luma as usize / 8] += 1;
        let above = &mut row[i % WIDTH];
        if i >= WIDTH && luma.abs_diff(*above) > 18 {
            edges += 1;
        }
        *above = luma;
    }
    histogram.iter().any(|&n| n * 3 >= WIDTH * HEIGHT) && edges * 40 >= WIDTH * HEIGHT
}

struct Scan {
    edge_frames: u64,
    duration: i64,
    last_time: Option<i64>,
    previous: Vec<u8>,
    current: Vec<u8>,
    last_delta: u32,
    shot: Metrics,
    total: Metrics,
    shots: Vec<Shot>,
}

impl Scan {
    fn start(&self) -> i64 {
        self.shots.last().map_or(0, |s| s.end_us)
    }

    fn close_shot(&mut self, end_us: i64) {
        let (complexity, motion) = self.shot.scores();
        self.shots.push(Shot {
            start_us: self.start(),
            end_us,
            complexity,
            motion,
        });
        self.shot = Metrics::default();
    }

    fn observe(&mut self, time: i64, next: Option<(i64, &[u8])>) -> Result<Option<bool>> {
        if self.last_time.is_some_and(|last| time < last) {
            return Err("视频时间戳顺序异常".into());
        }
        let delta = self
            .last_time
            .map(|_| difference(&self.current, &self.previous));
        // A sudden change must exceed both the noise floor and recent camera motion.
        let cut = delta.is_some_and(|d| d >= 140 && d > self.last_delta * 2)
            && time - self.start() >= MIN_SHOT_US
            && self.duration - time >= MIN_SHOT_US;
        let spatial = detail(&self.current);
        self.last_time = Some(time);
        // Reject a one-frame flash only if the image promptly returns to the previous scene.
        if cut
            && next.is_some_and(|(t, pixels)| {
                t - time < MIN_SHOT_US && difference(pixels, &self.previous) < 70
            })
        {
            self.shot.add(spatial, None);
            self.total.add(spatial, None);
            return Ok(None);
        }
        if cut {
            if self.shots.len() >= 4095 {
                return Err("镜头数量超过 4096，请分段分析".into());
            }
            self.close_shot(time);
        }
        if edges_on_flat_background(&self.current) {
            self.edge_frames += 1;
        }
        let motion = delta.filter(|_| !cut);
        self.shot.add(spatial, motion);
        self.total.add(spatial, motion);
        self.last_delta = motion.unwrap_or(0);
        std::mem::swap(&mut self.current, &mut self.previous);
        Ok(Some(cut))
    }
}

fn ranges(boundaries: &[i64], duration: i64) -> Vec<TimeRange> {
    // The planner accepts at most 100 ranges. Coalesce adjacent shots evenly.
    let count = boundaries.len().min(100);
    (0..count)
        .map(|i| TimeRange {
            start_us: boundaries[i * boundaries.len() / count],
            end_us: boundaries
                .get((i + 1) * boundaries.len() / count)
                .copied()
                .unwrap_or(duration),
        })
        .collect()
}

fn thumbnail(
    scale: &mut Scale,
    f: &av::AVFrame,
    pixels: &mut [u8],
    width: usize,
    height: usize,
) -> Result<()> {
    assert_eq!(pixels.len(), width * height * 4);
    unsafe {
        if scale.0.is_null() {
            scale.0 = av::sws_getContext(
                f.width,
                f.height,
                f.format,
                width as i32,
                height as i32,
                av::AV_PIX_FMT_RGBA,
                av::SWS_BILINEAR as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if scale.0.is_null() {
                return Err("无法创建分析缩放器".into());
            }
        }
        let mut planes = [ptr::null_mut(); 4];
        planes[0] = pixels.as_mut_ptr();
        let strides = [(width * 4) as i32, 0, 0, 0];
        let rows = av::sws_scale(
            scale.0,
            f.data.as_ptr().cast(),
            f.linesize.as_ptr(),
            0,
            f.height,
            planes.as_mut_ptr(),
            strides.as_ptr(),
        );
        check(rows)?;
        if rows != height as i32 {
            return Err("分析缩略图不完整".into());
        }
    }
    Ok(())
}

fn decode(
    input: &Input,
    media: &MediaFacts,
    op: &Operation,
    mut visit: impl FnMut(i64, &av::AVFrame) -> Result<()>,
) -> Result<()> {
    let mut videos = media.tracks.iter().filter(|t| t.kind == "video");
    let track = videos.next().ok_or("分析需要视频轨")?;
    if media.media_kind != "video" || videos.next().is_some() {
        return Err("分析需要单视频轨素材".into());
    }
    unsafe {
        let stream = &*libav::streams(input)[track.index as usize];
        let codec = av::avcodec_find_decoder((*stream.codecpar).codec_id);
        let decoder = libav::codec(codec)?;
        check(av::avcodec_parameters_to_context(
            decoder.0,
            stream.codecpar,
        ))?;
        (*decoder.0).pkt_timebase = stream.time_base;
        (*decoder.0).thread_count = 1;
        (*decoder.0).err_recognition = av::AV_EF_EXPLODE as i32;
        check(av::avcodec_open2(decoder.0, codec, ptr::null_mut()))?;
        let mut source_format = None;
        let packet = libav::packet()?;
        let frame = libav::frame()?;
        loop {
            op.check().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, packet.0);
            let eof = n == av::AVERROR_EOF;
            if eof {
                check(av::avcodec_send_packet(decoder.0, ptr::null()))?;
            } else {
                check(n)?;
                if (*packet.0).stream_index != track.index as i32 {
                    av::av_packet_unref(packet.0);
                    continue;
                }
                if (*packet.0).flags & av::AV_PKT_FLAG_CORRUPT as i32 != 0 {
                    return Err("视频数据包损坏".into());
                }
                check(av::avcodec_send_packet(decoder.0, packet.0))?;
                av::av_packet_unref(packet.0);
            }
            loop {
                op.check().map_err(|e| e.message)?;
                let n = av::avcodec_receive_frame(decoder.0, frame.0);
                if matches!(n, -35 | -11 | av::AVERROR_EOF) {
                    break;
                }
                check(n)?;
                let f = &*frame.0;
                if f.decode_error_flags != 0
                    || f.flags & av::AV_FRAME_FLAG_CORRUPT as i32 != 0
                    || f.best_effort_timestamp == av::AV_NOPTS_VALUE
                {
                    return Err("视频帧或时间戳无效".into());
                }
                let format = (f.width, f.height, f.format);
                if *source_format.get_or_insert(format) != format {
                    return Err("视频中途改变格式或尺寸".into());
                }
                let pts = av::av_rescale_q(
                    f.best_effort_timestamp,
                    stream.time_base,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                );
                let time = pts
                    .checked_sub(media.timeline_start_us)
                    .ok_or("视频时间戳溢出")?;
                if time >= 0 {
                    visit(time, f)?;
                }
            }
            if eof {
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn analyze(
    input: &Input,
    media: &MediaFacts,
    ai: bool,
    op: &Operation,
) -> fll_contracts::Result<Value> {
    let error = |message| MediaError::new("advice_failed", "analysis", message);
    let duration = media
        .duration_us
        .get()
        .copied()
        .filter(|d| *d > 0)
        .ok_or_else(|| error("需要已知视频时长".to_owned()))?;
    #[cfg(target_os = "macos")]
    let mut classifier = ai
        .then(|| vision::Classifier::new(media))
        .transpose()
        .map_err(error)?;
    #[cfg(not(target_os = "macos"))]
    if ai {
        return Err(MediaError::new(
            "ai_unavailable",
            "analysis",
            "本地模型不可用",
        ));
    }
    let mut scale = Scale(ptr::null_mut());
    let mut scan = Scan {
        duration,
        edge_frames: 0,
        last_time: None,
        previous: vec![0; WIDTH * HEIGHT * 4],
        current: vec![0; WIDTH * HEIGHT * 4],
        last_delta: 0,
        shot: Metrics::default(),
        total: Metrics::default(),
        shots: vec![],
    };
    let mut next = vec![0; WIDTH * HEIGHT * 4];
    let held = libav::frame().map_err(error)?;
    let mut held_time = None;
    let mut process = |scan: &mut Scan, time, lookahead: Option<(i64, &[u8])>| -> Result<()> {
        if let Some(cut) = scan.observe(time, lookahead)? {
            #[cfg(target_os = "macos")]
            if let Some(model) = &mut classifier {
                model.observe(unsafe { &*held.0 }, time, cut, duration)?;
            }
            #[cfg(not(target_os = "macos"))]
            let _ = cut;
        }
        Ok(())
    };
    let result = decode(input, media, op, |time, frame| {
        if time >= duration {
            return Ok(());
        }
        thumbnail(&mut scale, frame, &mut next, WIDTH, HEIGHT)?;
        if let Some(previous) = held_time {
            process(&mut scan, previous, Some((time, &next)))?;
        }
        std::mem::swap(&mut scan.current, &mut next);
        // Vision needs the original frame after the next thumbnail confirms the boundary.
        if ai {
            unsafe {
                av::av_frame_unref(held.0);
                check(av::av_frame_ref(held.0, frame))?;
            }
        }
        held_time = Some(time);
        op.progress("scanning", Some(time as f64 / duration as f64), Some(time));
        Ok(())
    });
    op.check()?;
    result.map_err(error)?;
    if let Some(time) = held_time {
        process(&mut scan, time, None).map_err(error)?;
    }
    if scan.total.frames == 0 {
        return Err(error("视频没有可用帧".to_owned()));
    }
    scan.close_shot(duration);
    let (complexity, motion) = scan.total.scores();
    let (preset, rationale) = recommendation(
        complexity,
        motion,
        scan.edge_frames * 2 >= scan.total.frames,
    );
    let mut advice = json!({
        "shots": scan.shots, "frames": scan.total.frames, "complexity": complexity,
        "motion": motion, "score_scale": 1000, "preset": preset, "rationale": rationale,
    });
    #[cfg(target_os = "macos")]
    if let Some(model) = classifier {
        let starts: Vec<_> = model.topics.iter().map(|t| t.start_us).collect();
        advice["model"] = json!({"name": "VNClassifyImageRequest", "revision": model.revision,
            "inferences": model.inferences});
        advice["topics"] = json!(model.topics);
        advice["ranges"] = json!(ranges(&starts, duration));
        return Ok(advice);
    }
    let starts: Vec<_> = scan.shots.iter().map(|s| s.start_us).collect();
    advice["ranges"] = json!(ranges(&starts, duration));
    Ok(advice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_uses_only_visible_channels() {
        assert_eq!(difference(&[0, 0, 0, 0], &[0, 0, 0, 255]), 0);
        assert_eq!(difference(&[0, 0, 0, 255], &[255; 4]), 1000);
    }

    #[test]
    fn many_shots_keep_complete_split_coverage() {
        let starts = (0..257).map(|i| i * 300_000).collect::<Vec<_>>();
        let segments = ranges(&starts, 77_100_000);
        assert_eq!(segments.len(), 100);
        assert_eq!(segments[0].start_us, 0);
        assert_eq!(segments[99].end_us, 77_100_000);
        for pair in segments.windows(2) {
            assert_eq!(pair[0].end_us, pair[1].start_us);
            assert!(starts.contains(&pair[1].start_us));
        }
    }
}
