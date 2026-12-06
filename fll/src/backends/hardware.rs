//! Hardware-only H.264 sessions. Auto fallback starts a fresh software pass.
use super::libav::{self, Codec, Input, Result, check};
use crate::Operation;
use fll_contracts::{
    EncodingParameters, ExecutionPlan, MediaError, MediaFacts, ProcessingParameters, RateControl,
    ResourceGrant,
};
use rusty_ffmpeg::ffi as av;
use serde_json::{Value, json};
use std::{cell::RefCell, collections::VecDeque, path::Path, ptr};

const VT: &str = "h264_videotoolbox";

pub(crate) fn select(
    requested: Option<&str>,
    software_encoder: &str,
    pixel_format: &str,
) -> fll_contracts::Result<String> {
    match requested {
        None | Some("software") => Ok(software_encoder.into()),
        Some("auto" | "videotoolbox")
            if software_encoder == "libx264" && matches!(pixel_format, "yuv420p" | "yuvj420p") =>
        {
            Ok(VT.into())
        }
        Some("auto") => Ok(software_encoder.into()),
        Some("videotoolbox") => Err(MediaError::new(
            "hardware_unavailable",
            "planning",
            "VideoToolbox 硬件编码需要 8 位 4:2:0 输出。保留 10 位 HDR 请使用 --encoder auto 或 software",
        )),
        Some(_) => Err(MediaError::new(
            "invalid_request",
            "planning",
            "未知视频编码器",
        )),
    }
}

fn encoder() -> *const av::AVCodec {
    if cfg!(target_os = "macos") {
        unsafe { av::avcodec_find_encoder_by_name(c"h264_videotoolbox".as_ptr()) }
    } else {
        ptr::null()
    }
}

pub(crate) fn probe() -> bool {
    let Ok(context) = libav::codec(encoder()) else {
        return false;
    };
    unsafe {
        (*context.0).width = 640;
        (*context.0).height = 360;
        (*context.0).pix_fmt = av::AV_PIX_FMT_YUV420P;
        (*context.0).time_base = av::AVRational { num: 1, den: 30 };
        (*context.0).framerate = av::AVRational { num: 30, den: 1 };
    }
    configure(&context, &RateControl::Crf { crf: 23 }).is_ok()
}

fn quality(crf: u8) -> i32 {
    match crf {
        18 => 70,
        28 => 40,
        _ => 57,
    }
}

fn configure(codec: &Codec, rate: &RateControl) -> Result<()> {
    unsafe {
        let context = &mut *codec.0;
        // YUVJ420P has the same planes as YUV420P. VT uses a separate full-range flag.
        if context.pix_fmt == av::AV_PIX_FMT_YUVJ420P {
            context.pix_fmt = av::AV_PIX_FMT_YUV420P;
            context.color_range = av::AVCOL_RANGE_JPEG;
        }
        // FFmpeg sets RequireHardwareAcceleratedVideoEncoder only with both switches off.
        for option in [c"allow_sw", c"require_sw"] {
            check(av::av_opt_set_int(context.priv_data, option.as_ptr(), 0, 0))?;
        }
        context.max_b_frames = 0;
        // The default 12-frame GOP spends too much of a small byte budget on keyframes.
        context.gop_size = 120;
        match *rate {
            RateControl::Crf { crf } => {
                context.flags |= av::AV_CODEC_FLAG_QSCALE as i32;
                context.global_quality = quality(crf) * av::FF_QP2LAMBDA as i32;
            }
            RateControl::TwoPass { bitrate, .. } => {
                // VideoToolbox takes a signed 32-bit average bitrate.
                context.bit_rate = bitrate.min(i64::from(i32::MAX));
                // Allow complex frames more headroom. The closed file still has to fit.
                context.rc_max_rate = context.bit_rate * 7 / 4;
            }
        }
        check(av::avcodec_open2(codec.0, encoder(), ptr::null_mut()))
    }
}

pub(super) fn open(codec: &Codec, parameters: &EncodingParameters) -> Result<()> {
    configure(codec, &parameters.rate_control)
        .map_err(|error| format!("hardware_unavailable: VideoToolbox 初始化失败 ({error})"))
}

// VideoToolbox and Matroska can both omit square SAR. Preserve explicit 1:1 in the SPS.
pub(super) fn preserve_sar(parameters: &mut av::AVCodecParameters) -> Result<()> {
    let sar = parameters.sample_aspect_ratio;
    if sar.num <= 0 || sar.num != sar.den {
        return Ok(());
    }
    unsafe {
        let mut filter = ptr::null_mut();
        check(av::av_bsf_list_parse_str(
            c"h264_metadata=sample_aspect_ratio=1/1".as_ptr(),
            &mut filter,
        ))?;
        let result = (|| {
            check(av::avcodec_parameters_copy((*filter).par_in, parameters))?;
            check(av::av_bsf_init(filter))?;
            check(av::avcodec_parameters_copy(parameters, (*filter).par_out))
        })();
        av::av_bsf_free(&mut filter);
        result
    }
}

// VideoToolbox returns PTS without sample duration. No B frames means FIFO order.
pub(super) struct Timing(Option<RefCell<VecDeque<(i64, i64)>>>);

impl Timing {
    pub(super) fn new(parameters: &EncodingParameters) -> Self {
        Self((parameters.encoder == VT).then(RefCell::default))
    }

    pub(super) fn submit(&self, frame: &mut av::AVFrame) {
        if let Some(queue) = &self.0 {
            if frame.format == av::AV_PIX_FMT_YUVJ420P {
                frame.format = av::AV_PIX_FMT_YUV420P;
                frame.color_range = av::AVCOL_RANGE_JPEG;
            }
            queue.borrow_mut().push_back((frame.pts, frame.duration));
        }
    }

    pub(super) fn restore(&self, packet: &mut av::AVPacket) -> Result<()> {
        if let Some(queue) = &self.0 {
            let (pts, duration) = queue
                .borrow_mut()
                .pop_front()
                .ok_or("VideoToolbox 输出了额外帧")?;
            if packet.pts != pts {
                return Err("VideoToolbox 输出时间戳与输入不一致".into());
            }
            packet.duration = duration;
        }
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<()> {
        if self
            .0
            .as_ref()
            .is_some_and(|queue| !queue.borrow().is_empty())
        {
            return Err("VideoToolbox 未输出全部视频帧".into());
        }
        Ok(())
    }
}

fn corrected_rate(rate: i64, limit: u64, size: u64, payload: u64) -> Option<i64> {
    let budget = limit.saturating_sub(size.saturating_sub(payload));
    let usable = budget.saturating_sub(4096.max(budget / 10));
    let next = (rate as u128 * usable as u128).checked_div(payload as u128)?;
    (next >= 1000 && next < rate as u128).then_some(next as i64)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transcode(
    input: &Input,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    path: &str,
    workspace: &str,
    source_path: &str,
    op: &Operation,
) -> Result<Value> {
    let ProcessingParameters::Transcode { video, .. } = &plan.parameters else {
        return Err("transcode required".into());
    };
    let requested = plan.intent.encoder.as_deref().unwrap_or("software");
    let reopen = || {
        op.check().map_err(|e| e.message)?;
        if crate::source::stamp(Path::new(source_path)).map_err(|e| e.message)?
            != media.source_stamp
        {
            return Err("source_changed".into());
        }
        Input::open(source_path, op)
    };
    let software = |input: &Input, plan: &ExecutionPlan, actual: &str, reason: Option<&str>| {
        let mut report =
            libav::transcode(input, media, plan, grant, path, workspace, source_path, op)?;
        report["encoder"] = json!(actual);
        report["requested_encoder"] = json!(requested);
        report["hardware_accelerated"] = json!(false);
        report["fallback_reason"] = json!(reason);
        Ok(report)
    };
    if video.encoder != VT {
        let reason = (requested == "auto").then_some("unsupported_output_format");
        return software(input, plan, &video.encoder, reason);
    }
    let mut actual = plan.clone();
    let mut outputs = Vec::new();
    let mut reopened = None;
    loop {
        let result = if encoder().is_null() {
            Err("hardware_unavailable: 当前运行环境缺少 VideoToolbox H.264 编码器".into())
        } else {
            libav::encode_pass(
                reopened.as_ref().unwrap_or(input),
                media,
                &actual,
                grant,
                path,
                op,
                0,
                "",
            )
        };
        let payload = match result {
            Err(error) if requested == "auto" && error.starts_with("hardware_unavailable:") => {
                let mut fallback = plan.clone();
                let ProcessingParameters::Transcode { video, .. } = &mut fallback.parameters else {
                    unreachable!()
                };
                video.encoder = "libx264".into();
                return software(&reopen()?, &fallback, "libx264", Some(&error));
            }
            other => other?,
        };
        if payload == 0 {
            return Err("VideoToolbox 未输出视频数据".into());
        }
        let mut report = json!({
            "requested_encoder": requested, "encoder": VT, "hardware_accelerated": true,
            "fallback_reason": null, "allow_sw": false, "require_sw": false,
            "passes": outputs.len() + 1,
        });
        let ProcessingParameters::Transcode { video, .. } = &mut actual.parameters else {
            unreachable!()
        };
        match &mut video.rate_control {
            RateControl::Crf { crf } => {
                report["mode"] = json!("videotoolbox_quality");
                report["quality"] = json!(quality(*crf));
                return Ok(report);
            }
            RateControl::TwoPass {
                bitrate,
                target_bytes,
                max_corrections,
                ..
            } => {
                let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
                *bitrate = (*bitrate).min(i64::from(i32::MAX));
                outputs.push(json!({"bitrate": bitrate, "size": size, "video_bytes": payload}));
                op.report(json!({"encoding_outputs": outputs, "passes": outputs.len()}));
                if size <= *target_bytes {
                    report["mode"] = json!("videotoolbox_bitrate");
                    report["outputs"] = json!(outputs);
                    report["target_bytes"] = json!(target_bytes);
                    return Ok(report);
                }
                if outputs.len() > usize::from(*max_corrections) {
                    break;
                }
                let Some(next) = corrected_rate(*bitrate, *target_bytes, size, payload) else {
                    break;
                };
                *bitrate = next;
                reopened = Some(reopen()?);
                op.progress("size_correction", None, None);
            }
        }
    }
    Err("target_size_unreachable: VideoToolbox 无法满足目标体积".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_preserves_software_and_rejects_incompatible_hardware() {
        assert_eq!(select(None, "libx264", "yuv420p").unwrap(), "libx264");
        assert_eq!(select(Some("auto"), "libx264", "yuvj420p").unwrap(), VT);
        assert_eq!(
            select(Some("auto"), "libx264", "yuv420p10le").unwrap(),
            "libx264"
        );
        assert_eq!(
            select(Some("videotoolbox"), "libx264", "yuv420p10le")
                .unwrap_err()
                .code,
            "hardware_unavailable"
        );
        assert_eq!(
            select(Some("videotoolbox"), "libx264", "yuv420p").unwrap(),
            VT
        );
        assert!(quality(18) > quality(23) && quality(23) > quality(28));
    }

    #[test]
    fn correction_reserves_mux_and_audio_overhead() {
        assert_eq!(
            corrected_rate(100_000, 100_000, 120_000, 100_000),
            Some(72_000)
        );
        assert_eq!(corrected_rate(100_000, 10_000, 120_000, 100_000), None);
        assert_eq!(corrected_rate(100_000, 100_000, 120_000, 0), None);
    }
}
