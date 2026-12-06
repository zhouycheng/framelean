use super::orientation::{Rotation, Rotator};
use crate::Operation;
use fll_contracts::{ExecutionPlan, MediaFacts, ProcessingParameters, ResourceGrant};
use rusty_ffmpeg::ffi as av;
use std::{
    ffi::{CStr, CString},
    path::{Path, PathBuf},
    ptr,
};
pub(crate) type Result<T> = std::result::Result<T, String>;
pub(super) fn cs(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| "路径包含 NUL 字符".into())
}
pub(crate) fn check(n: i32) -> Result<()> {
    if n >= 0 {
        return Ok(());
    }
    let mut b = [0i8; 256];
    unsafe { av::av_strerror(n, b.as_mut_ptr(), b.len()) };
    Err(unsafe { CStr::from_ptr(b.as_ptr()) }
        .to_string_lossy()
        .into_owned())
}
pub(crate) struct Input(pub(crate) *mut av::AVFormatContext);
impl Input {
    pub(crate) fn open(path: &str, op: &Operation) -> Result<Self> {
        let path = cs(path)?;
        let mut p = unsafe { av::avformat_alloc_context() };
        if p.is_null() {
            return Err("format allocation failed".into());
        }
        unsafe {
            (*p).interrupt_callback = av::AVIOInterruptCB {
                callback: Some(interrupt),
                opaque: (&op.cancel as *const std::sync::atomic::AtomicBool)
                    .cast_mut()
                    .cast(),
            };
        }
        let mut options = ptr::null_mut();
        unsafe {
            av::av_dict_set(
                &mut options,
                c"protocol_whitelist".as_ptr(),
                c"file".as_ptr(),
                0,
            );
        }
        let opened =
            unsafe { av::avformat_open_input(&mut p, path.as_ptr(), ptr::null(), &mut options) };
        unsafe {
            av::av_dict_free(&mut options);
        }
        if opened < 0 {
            if !p.is_null() {
                unsafe {
                    av::avformat_close_input(&mut p);
                }
            }
            check(opened)?;
        }
        let i = Self(p);
        check(unsafe { av::avformat_find_stream_info(p, ptr::null_mut()) })?;
        Ok(i)
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        unsafe { av::avformat_close_input(&mut self.0) }
    }
}
pub(crate) struct Codec(pub(crate) *mut av::AVCodecContext);
impl Drop for Codec {
    fn drop(&mut self) {
        unsafe { av::avcodec_free_context(&mut self.0) }
    }
}
pub(crate) struct Frame(pub(crate) *mut av::AVFrame);
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { av::av_frame_free(&mut self.0) }
    }
}
pub(crate) struct Packet(pub(crate) *mut av::AVPacket);
impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { av::av_packet_free(&mut self.0) }
    }
}
pub(super) struct Output {
    pub(super) context: *mut av::AVFormatContext,
    path: PathBuf,
    presentation: super::mp4::Presentation,
}
impl Output {
    pub(super) fn new(
        plan: &ExecutionPlan,
        path: &str,
        input: &Input,
        op: &Operation,
    ) -> Result<Self> {
        unsafe {
            let mut out = ptr::null_mut();
            check(av::avformat_alloc_output_context2(
                &mut out,
                ptr::null(),
                cs(&plan.output.muxer)?.as_ptr(),
                cs(path)?.as_ptr(),
            ))?;
            if out.is_null() {
                return Err("output allocation failed".into());
            }
            let mut output = Self {
                context: out,
                path: path.into(),
                presentation: Default::default(),
            };
            let input_format = CStr::from_ptr((*(*input.0).iformat).name);
            if plan.output.muxer == "mp4"
                && plan.segment.is_none()
                && input_format
                    .to_bytes()
                    .split(|b| *b == b',')
                    .any(|name| name == b"mov")
            {
                let source = CStr::from_ptr((*input.0).url)
                    .to_str()
                    .map_err(|e| e.to_string())?;
                let copies_aac = plan
                    .stream_map
                    .iter()
                    .any(|m| m.codec == "aac" && m.mode == "copy");
                let transcodes_video = plan.stream_map.iter().any(|m| {
                    m.mode == "transcode"
                        && (*(*streams(input)[m.input as usize]).codecpar).codec_type
                            == av::AVMEDIA_TYPE_VIDEO
                        && (*streams(input)[m.input as usize]).start_time == 0
                });
                output.presentation =
                    super::mp4::Presentation::read(Path::new(source), copies_aac, transcodes_video)
                        .map_err(|e| format!("读取 MP4 播放信息失败：{e}"))?;
                if output.presentation.implicit_aac {
                    // Native readers need a contiguous first chunk covering the AAC priming samples.
                    (*out).max_chunk_duration = 500_000;
                }
                if let Some(scale) = output.presentation.edit_timescale() {
                    // Keep the source edit exact, including offsets on other copied tracks.
                    let mut scale = i64::from(scale);
                    for stream in streams(input) {
                        let denominator = i64::from((**stream).time_base.den);
                        if denominator > 0 {
                            let combined = scale / av::av_gcd(scale, denominator) * denominator;
                            if combined <= i64::from(i32::MAX) {
                                scale = combined;
                            }
                        }
                    }
                    check(av::av_opt_set_int(
                        (*out).priv_data,
                        c"movie_timescale".as_ptr(),
                        scale,
                        0,
                    ))?;
                    check(av::av_opt_set_int(
                        (*out).priv_data,
                        c"use_editlist".as_ptr(),
                        1,
                        0,
                    ))?;
                }
            }
            (*out).avoid_negative_ts = av::AVFMT_AVOID_NEG_TS_DISABLED as i32;
            (*out).interrupt_callback = av::AVIOInterruptCB {
                callback: Some(interrupt),
                opaque: (&op.cancel as *const std::sync::atomic::AtomicBool)
                    .cast_mut()
                    .cast(),
            };
            check(av::av_dict_copy(
                &mut (*out).metadata,
                (*input.0).metadata,
                0,
            ))?;
            if plan.intent.operation == "compress"
                && plan.output.muxer == "mp4"
                && matches!(plan.parameters, ProcessingParameters::Transcode { .. })
                && !crate::analysis::metadata((*input.0).metadata).is_empty()
            {
                // Retain camera tags without advertising the source container's brands.
                for key in [
                    c"major_brand",
                    c"minor_version",
                    c"compatible_brands",
                    c"encoder",
                ] {
                    check(av::av_dict_set(
                        &mut (*out).metadata,
                        key.as_ptr(),
                        ptr::null(),
                        0,
                    ))?;
                }
                check(av::av_opt_set(
                    (*out).priv_data,
                    c"movflags".as_ptr(),
                    c"+use_metadata_tags".as_ptr(),
                    0,
                ))?;
            }
            Ok(output)
        }
    }
    pub(super) fn open(&self, path: &str) -> Result<()> {
        unsafe {
            let streams = std::slice::from_raw_parts(
                (*self.context).streams,
                (*self.context).nb_streams as usize,
            );
            if CStr::from_ptr((*(*self.context).oformat).name).to_bytes() == b"mp4"
                && streams.iter().any(|s| {
                    (*(**s).codecpar).codec_type == av::AVMEDIA_TYPE_VIDEO
                        && (*(**s).codecpar).color_range != av::AVCOL_RANGE_UNSPECIFIED
                })
            {
                // Preserve a known range even when the encoder omits otherwise unspecified VUI.
                check(av::av_opt_set(
                    (*self.context).priv_data,
                    c"movflags".as_ptr(),
                    c"+write_colr".as_ptr(),
                    0,
                ))?;
            }
            check(av::avio_open2(
                &mut (*self.context).pb,
                cs(path)?.as_ptr(),
                av::AVIO_FLAG_WRITE as i32,
                &(*self.context).interrupt_callback,
                ptr::null_mut(),
            ))?;
            check(av::avformat_write_header(self.context, ptr::null_mut()))
        }
    }
    pub(super) fn finish(&self) -> Result<()> {
        unsafe {
            let trailer = av::av_write_trailer(self.context);
            av::avio_flush((*self.context).pb);
            let write = (*(*self.context).pb).error;
            let close = av::avio_closep(&mut (*self.context).pb);
            check(trailer)?;
            check(write)?;
            check(close)?;
            self.presentation
                .finish(&self.path)
                .map_err(|e| format!("保留 MP4 播放信息失败：{e}"))
        }
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            if !self.context.is_null() {
                if !(*self.context).pb.is_null() {
                    av::avio_closep(&mut (*self.context).pb);
                }
                av::avformat_free_context(self.context)
            }
        }
    }
}
pub(crate) fn frame() -> Result<Frame> {
    let p = unsafe { av::av_frame_alloc() };
    if p.is_null() {
        Err("frame allocation failed".into())
    } else {
        Ok(Frame(p))
    }
}
pub(crate) fn packet() -> Result<Packet> {
    let p = unsafe { av::av_packet_alloc() };
    if p.is_null() {
        Err("packet allocation failed".into())
    } else {
        Ok(Packet(p))
    }
}
pub(crate) fn codec(c: *const av::AVCodec) -> Result<Codec> {
    if c.is_null() {
        return Err("所需编解码器不可用".into());
    }
    let p = unsafe { av::avcodec_alloc_context3(c) };
    if p.is_null() {
        Err("codec allocation failed".into())
    } else {
        Ok(Codec(p))
    }
}
pub(crate) fn compression_ready() -> bool {
    unsafe {
        let c = av::avcodec_find_encoder_by_name(c"libx264".as_ptr());
        let Ok(context) = codec(c) else {
            return false;
        };
        (*context.0).width = 16;
        (*context.0).height = 16;
        (*context.0).pix_fmt = av::AV_PIX_FMT_YUV420P;
        (*context.0).time_base = av::AVRational { num: 1, den: 24 };
        (*context.0).thread_count = 1;
        av::avcodec_open2(context.0, c, ptr::null_mut()) >= 0
    }
}
pub(crate) fn streams(i: &Input) -> &[*mut av::AVStream] {
    unsafe { std::slice::from_raw_parts((*i.0).streams, (*i.0).nb_streams as usize) }
}
unsafe extern "C" fn interrupt(opaque: *mut std::ffi::c_void) -> i32 {
    let cancel = unsafe { &*opaque.cast::<std::sync::atomic::AtomicBool>() };
    i32::from(cancel.load(std::sync::atomic::Ordering::Relaxed))
}
// Copy packets unchanged, but refuse to publish an AAC track that fails to decode.
struct AudioCopyCheck {
    index: u32,
    decoder: Codec,
    decoded: Frame,
}

impl AudioCopyCheck {
    fn new(input: &Input, plan: &ExecutionPlan) -> Result<Option<Self>> {
        let Some(track) = plan
            .stream_map
            .iter()
            .find(|m| m.mode == "copy" && m.codec == "aac")
        else {
            return Ok(None);
        };
        unsafe {
            let stream = &*streams(input)[track.input as usize];
            let dc = av::avcodec_find_decoder((*stream.codecpar).codec_id);
            let decoder = codec(dc)?;
            check(av::avcodec_parameters_to_context(
                decoder.0,
                stream.codecpar,
            ))?;
            (*decoder.0).pkt_timebase = stream.time_base;
            (*decoder.0).thread_count = 1;
            (*decoder.0).err_recognition = av::AV_EF_EXPLODE as i32;
            check(av::avcodec_open2(decoder.0, dc, ptr::null_mut()))?;
            Ok(Some(Self {
                index: track.input,
                decoder,
                decoded: frame()?,
            }))
        }
    }

    fn feed(&mut self, packet: *const av::AVPacket) -> Result<()> {
        let error = |e: String| format!("音轨 #{} 的 AAC 数据解码失败：{e}", self.index);
        unsafe {
            check(av::avcodec_send_packet(self.decoder.0, packet)).map_err(error)?;
            loop {
                let n = av::avcodec_receive_frame(self.decoder.0, self.decoded.0);
                if matches!(n, -35 | -11 | av::AVERROR_EOF) {
                    return Ok(());
                }
                check(n).map_err(error)?;
                if (*self.decoded.0).decode_error_flags != 0
                    || (*self.decoded.0).flags & av::AV_FRAME_FLAG_CORRUPT as i32 != 0
                {
                    return Err(error("音频帧损坏".into()));
                }
                av::av_frame_unref(self.decoded.0);
            }
        }
    }
}

fn check_frame_metadata(frame: &av::AVFrame, index: u32, plan: &ExecutionPlan) -> Result<()> {
    if unsafe { av::av_dict_count(frame.metadata) } != 0 {
        return Err(format!(
            "metadata_loss_required: 轨道 #{index} 含有未支持的逐帧标签，请保留原片"
        ));
    }
    for i in 0..frame.nb_side_data {
        let side = unsafe { &**frame.side_data.add(i as usize) };
        if side.type_ == av::AV_FRAME_DATA_DISPLAYMATRIX {
            continue; // Rotation::normalize_frame checks the matrix against the plan.
        }
        let item = match unsafe { crate::hdr::frame_item(side) } {
            Some(item)
                if plan
                    .metadata_warnings
                    .iter()
                    .any(|w| w.track_index == index && w.item == item) =>
            {
                continue;
            }
            Some(item) => item,
            None if side.type_ == av::AV_FRAME_DATA_SEI_UNREGISTERED => continue,
            None => unsafe {
                let name = av::av_frame_side_data_name(side.type_);
                if name.is_null() {
                    "unknown"
                } else {
                    CStr::from_ptr(name).to_str().unwrap_or("unknown")
                }
            },
        };
        return Err(format!(
            "metadata_loss_required: 轨道 #{index} 含有方案未覆盖的帧附加信息 {item}，无法安全压缩，请保留原片"
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn encode_pass(
    input: &Input,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    path: &str,
    op: &Operation,
    pass: i32,
    stats: &str,
) -> Result<u64> {
    let ProcessingParameters::Transcode {
        video: parameters, ..
    } = &plan.parameters
    else {
        return Err("transcode parameters required".into());
    };
    unsafe {
        let vi = plan
            .stream_map
            .iter()
            .find(|m| m.mode == "transcode")
            .ok_or("missing video mapping")?
            .input as usize;
        let audio_idx = plan
            .stream_map
            .iter()
            .find(|m| m.codec == "aac")
            .map(|m| m.input as usize);
        let vs = streams(input)[vi];
        let vp = &*(*vs).codecpar;
        let video = media.tracks[vi]
            .video
            .as_ref()
            .ok_or("missing video facts")?;
        let rotation = Rotation::read(video).ok_or("不支持的视频方向变换")?;
        let hdr = crate::adaptation::hdr_mode(video, &plan.intent)?;
        if hdr.is_some() {
            crate::hdr::check_source(vp)?;
        }
        let rotator = Rotator::new(rotation, vp, (*vs).time_base, grant.threads as i32)?;
        let (width, height) = rotation.dimensions(vp.width, vp.height);
        let dc = av::avcodec_find_decoder(vp.codec_id);
        let decoder = codec(dc)?;
        check(av::avcodec_parameters_to_context(decoder.0, (*vs).codecpar))?;
        (*decoder.0).pkt_timebase = (*vs).time_base;
        (*decoder.0).thread_count = grant.threads as i32;
        (*decoder.0).err_recognition =
            (av::AV_EF_CRCCHECK | av::AV_EF_BITSTREAM | av::AV_EF_BUFFER | av::AV_EF_EXPLODE)
                as i32;
        check(av::avcodec_open2(decoder.0, dc, ptr::null_mut()))?;
        let ec = av::avcodec_find_encoder_by_name(cs(&parameters.encoder)?.as_ptr());
        let encoder = codec(ec)?;
        (*encoder.0).width = parameters.width;
        (*encoder.0).height = parameters.height;
        (*encoder.0).pix_fmt = av::av_get_pix_fmt(cs(&parameters.pixel_format)?.as_ptr());
        (*encoder.0).time_base = (*vs).time_base;
        (*encoder.0).framerate = av::av_guess_frame_rate(input.0, vs, ptr::null_mut());
        (*encoder.0).sample_aspect_ratio =
            av::av_guess_sample_aspect_ratio(input.0, vs, ptr::null_mut());
        (*encoder.0).color_primaries = vp.color_primaries;
        (*encoder.0).color_trc = vp.color_trc;
        (*encoder.0).colorspace = vp.color_space;
        (*encoder.0).color_range = vp.color_range;
        if let Some(mode) = hdr {
            mode.configure(&mut *encoder.0);
        }
        (*encoder.0).thread_count = grant.threads as i32;
        // MP4 needs the final frame's duration to retain it in the presentation timeline.
        (*encoder.0).flags |= av::AV_CODEC_FLAG_FRAME_DURATION as i32;
        seek_segment(input, media, plan)?;
        let output = Output::new(plan, path, input, op)?;
        let out = output.context;
        if output.presentation.holds_last_frame() {
            // Keep decode and display order aligned so the last VFR sample retains its own duration.
            (*encoder.0).max_b_frames = 0;
        }
        if (*(*out).oformat).flags & av::AVFMT_GLOBALHEADER as i32 != 0 {
            (*encoder.0).flags |= av::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        }
        if parameters.encoder == "h264_videotoolbox" {
            super::hardware::open(&encoder, parameters)?;
        } else {
            if let fll_contracts::RateControl::TwoPass { bitrate, .. } = parameters.rate_control {
                (*encoder.0).bit_rate = bitrate;
                (*encoder.0).flags |= if pass == 1 {
                    av::AV_CODEC_FLAG_PASS1
                } else {
                    av::AV_CODEC_FLAG_PASS2
                } as i32;
                check(av::av_opt_set(
                    (*encoder.0).priv_data,
                    c"stats".as_ptr(),
                    cs(stats)?.as_ptr(),
                    0,
                ))?;
            } else {
                check(av::av_opt_set(
                    (*encoder.0).priv_data,
                    c"crf".as_ptr(),
                    cs(&match parameters.rate_control {
                        fll_contracts::RateControl::Crf { crf } => crf,
                        _ => unreachable!(),
                    }
                    .to_string())?
                    .as_ptr(),
                    0,
                ))?;
            }
            check(av::av_opt_set(
                (*encoder.0).priv_data,
                c"preset".as_ptr(),
                cs(&parameters.preset)?.as_ptr(),
                0,
            ))?;
            check(av::avcodec_open2(encoder.0, ec, ptr::null_mut()))?;
        }
        let ov = av::avformat_new_stream(out, ptr::null());
        if ov.is_null() {
            return Err("output stream allocation failed".into());
        }
        check(av::avcodec_parameters_from_context(
            (*ov).codecpar,
            encoder.0,
        ))?;
        if parameters.encoder == "h264_videotoolbox" {
            super::hardware::preserve_sar(&mut *(*ov).codecpar)?;
        }
        (*ov).time_base = (*vs).time_base;
        (*ov).disposition = (*vs).disposition;
        check(av::av_dict_copy(&mut (*ov).metadata, (*vs).metadata, 0))?;
        // The MP4 muxer takes the compressor name from the video stream metadata.
        check(av::av_dict_set(
            &mut (*ov).metadata,
            c"encoder".as_ptr(),
            (*ec).name,
            0,
        ))?;
        check(av::av_dict_set(
            &mut (*ov).metadata,
            c"rotate".as_ptr(),
            ptr::null(),
            0,
        ))?;
        let mut audio_writer =
            if let ProcessingParameters::Transcode { audio: Some(p), .. } = &plan.parameters {
                Some(super::audio::AudioWriter::new(
                    input,
                    audio_idx.ok_or("missing audio stream")?,
                    out,
                    p,
                    plan.segment
                        .as_ref()
                        .map(|s| (s.actual.start_us, s.actual.end_us)),
                    media.timeline_start_us,
                    grant,
                )?)
            } else {
                None
            };
        let oa = if audio_writer.is_none()
            && let Some(ai) = audio_idx
        {
            let a = av::avformat_new_stream(out, ptr::null());
            if a.is_null() {
                return Err("audio allocation failed".into());
            }
            check(av::avcodec_parameters_copy(
                (*a).codecpar,
                (*streams(input)[ai]).codecpar,
            ))?;
            (*(*a).codecpar).codec_tag = 0;
            (*a).time_base = (*streams(input)[ai]).time_base;
            (*a).disposition = (*streams(input)[ai]).disposition;
            check(av::av_dict_copy(
                &mut (*a).metadata,
                (*streams(input)[ai]).metadata,
                0,
            ))?;
            Some(a)
        } else {
            None
        };
        if pass != 1 {
            // MOV can expose the same timestamp from both mvhd and mdta, joined by ';'.
            let created = media
                .metadata
                .get("creation_time")
                .filter(|_| plan.intent.operation == "compress" && plan.output.muxer == "mp4");
            if let Some(time) = created {
                let first = time.split(';').next().unwrap_or_default();
                if crate::analysis::same_creation_time(time, first) {
                    check(av::av_dict_set(
                        &mut (*out).metadata,
                        c"creation_time".as_ptr(),
                        cs(first)?.as_ptr(),
                        0,
                    ))?;
                }
            }
            output.open(path)?;
            // The header captured native movie and track times. Avoid a duplicate mdta entry.
            if created.is_some() {
                check(av::av_dict_set(
                    &mut (*out).metadata,
                    c"creation_time".as_ptr(),
                    ptr::null(),
                    0,
                ))?;
            }
        }
        let pkt = packet()?;
        let encoded = packet()?;
        let hdr_frame = frame()?;
        let frame = frame()?;
        let scaled = crate::backends::libav::frame()?;
        let mut scaler = Scale(ptr::null_mut());
        if parameters.width != width || parameters.height != height {
            scaler.0 = av::sws_getContext(
                width,
                height,
                vp.format,
                parameters.width,
                parameters.height,
                vp.format,
                av::SWS_BICUBIC as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if scaler.0.is_null() {
                return Err("scaler allocation failed".into());
            }
            (*scaled.0).format = vp.format;
            (*scaled.0).width = parameters.width;
            (*scaled.0).height = parameters.height;
            check(av::av_frame_get_buffer(scaled.0, 32))?;
        }
        let payload = std::cell::Cell::new(0u64);
        let timing = super::hardware::Timing::new(parameters);
        let drain_encoder = || -> Result<()> {
            loop {
                let n = av::avcodec_receive_packet(encoder.0, encoded.0);
                if n == -35 || n == -11 || n == av::AVERROR_EOF {
                    break;
                }
                check(n)?;
                timing.restore(&mut *encoded.0)?;
                av::av_packet_rescale_ts(encoded.0, (*encoder.0).time_base, (*ov).time_base);
                (*encoded.0).stream_index = (*ov).index;
                payload.set(payload.get() + (*encoded.0).size as u64);
                if pass != 1 {
                    check(av::av_interleaved_write_frame(out, encoded.0))?;
                }
                av::av_packet_unref(encoded.0);
            }
            Ok(())
        };
        let mut audio_check = if pass != 1 {
            AudioCopyCheck::new(input, plan)?
        } else {
            None
        };
        let video_error = |e: String| format!("视频轨 #{vi} 解码失败：{e}");
        let drain_decoder = || -> Result<()> {
            loop {
                op.encoding_checkpoint().map_err(|e| e.message)?;
                let n = av::avcodec_receive_frame(decoder.0, frame.0);
                if n == -35 || n == -11 || n == av::AVERROR_EOF {
                    break;
                }
                check(n).map_err(video_error)?;
                if (*frame.0).decode_error_flags != 0
                    || (*frame.0).flags & av::AV_FRAME_FLAG_CORRUPT as i32 != 0
                {
                    return Err(video_error("视频帧损坏".into()));
                }
                if (*frame.0).format != vp.format
                    || (*frame.0).width != vp.width
                    || (*frame.0).height != vp.height
                {
                    return Err("视频中途改变格式或尺寸".into());
                }
                if (*frame.0).color_primaries != vp.color_primaries
                    || (*frame.0).color_trc != vp.color_trc
                    || (*frame.0).colorspace != vp.color_space
                    || (*frame.0).color_range != vp.color_range
                {
                    return Err("视频帧色彩信息与分析结果不一致".into());
                }
                (*frame.0).pts = (*frame.0).best_effort_timestamp;
                if (*frame.0).pts == av::AV_NOPTS_VALUE {
                    return Err("视频帧缺少时间戳".into());
                }
                if (*frame.0).duration <= 0 {
                    return Err("视频帧缺少有效时长，无法保证完整时间线".into());
                }
                (*frame.0).pict_type = av::AV_PICTURE_TYPE_NONE;
                let t = av::av_rescale_q(
                    (*frame.0).pts,
                    (*vs).time_base,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                );
                if let Some(segment) = &plan.segment {
                    let relative = t - media.timeline_start_us;
                    if relative < segment.actual.start_us || relative >= segment.actual.end_us {
                        av::av_frame_unref(frame.0);
                        continue;
                    }
                    let shift = av::av_rescale_q(
                        segment.actual.start_us + media.timeline_start_us,
                        av::AVRational {
                            num: 1,
                            den: 1_000_000,
                        },
                        (*vs).time_base,
                    );
                    let end = av::av_rescale_q(
                        segment.actual.end_us + media.timeline_start_us,
                        av::AVRational {
                            num: 1,
                            den: 1_000_000,
                        },
                        (*vs).time_base,
                    );
                    (*frame.0).duration = (*frame.0).duration.min(end - (*frame.0).pts);
                    (*frame.0).pts -= shift;
                }
                let start = if (*vs).start_time == av::AV_NOPTS_VALUE {
                    0
                } else {
                    av::av_rescale_q(
                        (*vs).start_time,
                        (*vs).time_base,
                        av::AVRational {
                            num: 1,
                            den: 1_000_000,
                        },
                    )
                };
                let (start, total) = plan.segment.as_ref().map_or(
                    (start, *media.duration_us.get().ok_or("duration unknown")?),
                    |s| {
                        (
                            s.actual.start_us + media.timeline_start_us,
                            s.actual.end_us - s.actual.start_us,
                        )
                    },
                );
                op.progress(
                    "running",
                    Some(((t - start) as f64 / total as f64).clamp(0.0, 0.98)),
                    Some(t - start),
                );
                if plan.intent.operation == "compress" {
                    check_frame_metadata(&*frame.0, vi as u32, plan)?;
                }
                rotation.normalize_frame(&mut *frame.0)?;
                if let Some(rotator) = &rotator {
                    rotator.apply(&mut *frame.0)?;
                    if ((*frame.0).width, (*frame.0).height, (*frame.0).format)
                        != (width, height, vp.format)
                    {
                        return Err("方向滤镜输出格式或尺寸不符".into());
                    }
                }
                let send = if scaler.0.is_null() {
                    frame.0
                } else {
                    check(av::av_frame_make_writable(scaled.0))?;
                    check(av::sws_scale(
                        scaler.0,
                        (*frame.0).data.as_ptr().cast(),
                        (*frame.0).linesize.as_ptr(),
                        0,
                        height,
                        (*scaled.0).data.as_mut_ptr(),
                        (*scaled.0).linesize.as_mut_ptr(),
                    ))?;
                    av::av_frame_side_data_free(
                        &mut (*scaled.0).side_data,
                        &mut (*scaled.0).nb_side_data,
                    );
                    check(av::av_frame_copy_props(scaled.0, frame.0))?;
                    scaled.0
                };
                let send = if let Some(mode) = hdr {
                    mode.prepare(&*send, &mut *hdr_frame.0)?;
                    hdr_frame.0
                } else {
                    send
                };
                timing.submit(&mut *send);
                check(av::avcodec_send_frame(encoder.0, send))?;
                drain_encoder()?;
                av::av_frame_unref(frame.0);
            }
            Ok(())
        };
        loop {
            op.encoding_checkpoint().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, pkt.0);
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            let idx = (*pkt.0).stream_index as usize;
            if (*pkt.0).flags & av::AV_PKT_FLAG_CORRUPT as i32 != 0 {
                return Err(format!("轨道 #{idx} 的数据包损坏"));
            }
            if plan.intent.operation == "compress" && (idx == vi || Some(idx) == audio_idx) {
                for i in 0..(*pkt.0).side_data_elems {
                    let kind = (*(*pkt.0).side_data.add(i as usize)).type_;
                    if Some(idx) == audio_idx && kind == av::AV_PKT_DATA_SKIP_SAMPLES {
                        continue;
                    }
                    let name = av::av_packet_side_data_name(kind);
                    let item = if name.is_null() {
                        "unknown"
                    } else {
                        CStr::from_ptr(name).to_str().unwrap_or("unknown")
                    };
                    return Err(format!(
                        "metadata_loss_required: 轨道 #{idx} 含有未支持的数据包附加信息 {item}，请保留原片"
                    ));
                }
            }
            if idx == vi && past_segment(pkt.0, vs, media, plan) {
                av::av_packet_unref(pkt.0);
                break;
            }
            if idx == vi {
                check(av::avcodec_send_packet(decoder.0, pkt.0)).map_err(video_error)?;
                drain_decoder()?;
            } else if pass != 1 && Some(idx) == audio_idx {
                if let Some(writer) = &mut audio_writer {
                    writer.feed(pkt.0, op)?;
                    av::av_packet_unref(pkt.0);
                    continue;
                }
                let a = oa.unwrap();
                if let Some(check) = &mut audio_check {
                    check.feed(pkt.0)?;
                }
                av::av_packet_rescale_ts(pkt.0, (*streams(input)[idx]).time_base, (*a).time_base);
                (*pkt.0).stream_index = (*a).index;
                (*pkt.0).pos = -1;
                check(av::av_interleaved_write_frame(out, pkt.0))?;
            }
            av::av_packet_unref(pkt.0);
        }
        if let Some(check) = &mut audio_check {
            check.feed(ptr::null())?;
        }
        check(av::avcodec_send_packet(decoder.0, ptr::null())).map_err(video_error)?;
        drain_decoder()?;
        check(av::avcodec_send_frame(encoder.0, ptr::null()))?;
        drain_encoder()?;
        timing.finish()?;
        if let Some(writer) = &mut audio_writer {
            writer.finish(op)?;
        }
        if pass != 1 {
            output.finish()?;
        }
        Ok(payload.get())
    }
}

pub(crate) fn remux(
    input: &Input,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    path: &str,
    op: &Operation,
) -> Result<()> {
    unsafe {
        let vi = media
            .tracks
            .iter()
            .find(|t| t.kind == "video")
            .ok_or("video required")?
            .index as usize;
        let vs = streams(input)[vi];
        let vp = &*(*vs).codecpar;
        let dc = av::avcodec_find_decoder(vp.codec_id);
        let decoder = codec(dc)?;
        check(av::avcodec_parameters_to_context(decoder.0, (*vs).codecpar))?;
        (*decoder.0).pkt_timebase = (*vs).time_base;
        (*decoder.0).thread_count = grant.threads as i32;
        (*decoder.0).err_recognition =
            (av::AV_EF_CRCCHECK | av::AV_EF_BITSTREAM | av::AV_EF_BUFFER | av::AV_EF_EXPLODE)
                as i32;
        check(av::avcodec_open2(decoder.0, dc, ptr::null_mut()))?;
        seek_segment(input, media, plan)?;
        let output = Output::new(plan, path, input, op)?;
        for mapping in &plan.stream_map {
            let source = streams(input)[mapping.input as usize];
            let target = av::avformat_new_stream(output.context, ptr::null());
            if target.is_null() {
                return Err("stream allocation failed".into());
            }
            check(av::avcodec_parameters_copy(
                (*target).codecpar,
                (*source).codecpar,
            ))?;
            (*(*target).codecpar).codec_tag = 0;
            (*target).time_base = (*source).time_base;
            (*target).avg_frame_rate = (*source).avg_frame_rate;
            (*target).disposition = (*source).disposition;
            check(av::av_dict_copy(
                &mut (*target).metadata,
                (*source).metadata,
                0,
            ))?;
        }
        output.open(path)?;
        let mut audio_check = AudioCopyCheck::new(input, plan)?;
        let video_error = |e: String| format!("视频轨 #{vi} 解码失败：{e}");
        let packet = packet()?;
        let frame = frame()?;
        let drain = || -> Result<()> {
            loop {
                op.check().map_err(|e| e.message)?;
                let n = av::avcodec_receive_frame(decoder.0, frame.0);
                if n == -35 || n == -11 || n == av::AVERROR_EOF {
                    break;
                }
                check(n).map_err(video_error)?;
                // Copying packets still requires checking that the source video decodes intact.
                if (*frame.0).decode_error_flags != 0
                    || (*frame.0).flags & av::AV_FRAME_FLAG_CORRUPT as i32 != 0
                    || (*frame.0).format != vp.format
                    || (*frame.0).width != vp.width
                    || (*frame.0).height != vp.height
                    || (*frame.0).color_primaries != vp.color_primaries
                    || (*frame.0).color_trc != vp.color_trc
                    || (*frame.0).colorspace != vp.color_space
                    || (*frame.0).color_range != vp.color_range
                {
                    return Err("视频帧损坏或媒体参数发生变化".into());
                }
                av::av_frame_unref(frame.0);
            }
            Ok(())
        };
        loop {
            op.check().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, packet.0);
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            if (*packet.0).flags & av::AV_PKT_FLAG_CORRUPT as i32 != 0 {
                return Err(format!("轨道 #{} 的数据包损坏", (*packet.0).stream_index));
            }
            let Some(mapping) = plan
                .stream_map
                .iter()
                .find(|m| m.input as i32 == (*packet.0).stream_index)
            else {
                if plan.segment.is_some()
                    && media
                        .tracks
                        .iter()
                        .any(|t| t.index as i32 == (*packet.0).stream_index && t.chapter_track)
                {
                    av::av_packet_unref(packet.0);
                    continue;
                }
                return Err("unmapped stream".into());
            };
            let source = streams(input)[mapping.input as usize];
            if mapping.input as usize == vi && past_segment(packet.0, vs, media, plan) {
                av::av_packet_unref(packet.0);
                break;
            }
            if mapping.input as usize == vi {
                check(av::avcodec_send_packet(decoder.0, packet.0)).map_err(video_error)?;
                drain()?;
                if (*packet.0).pts == av::AV_NOPTS_VALUE {
                    return Err("视频数据包缺少时间戳".into());
                }
                let time = av::av_rescale_q(
                    (*packet.0).pts - (*source).start_time,
                    (*source).time_base,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                );
                let (time, total) = plan.segment.as_ref().map_or(
                    (time, *media.duration_us.get().ok_or("duration unknown")?),
                    |s| {
                        (
                            time + if (*source).start_time == av::AV_NOPTS_VALUE {
                                0
                            } else {
                                av::av_rescale_q(
                                    (*source).start_time,
                                    (*source).time_base,
                                    av::AVRational {
                                        num: 1,
                                        den: 1_000_000,
                                    },
                                )
                            } - media.timeline_start_us
                                - s.actual.start_us,
                            s.actual.end_us - s.actual.start_us,
                        )
                    },
                );
                op.progress(
                    "running",
                    Some((time as f64 / total as f64).clamp(0.0, 0.98)),
                    Some(time),
                );
            }
            if let Some(segment) = &plan.segment {
                let from = av::av_rescale_q(
                    segment.actual.start_us + media.timeline_start_us,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                    (*source).time_base,
                );
                let until = av::av_rescale_q(
                    segment.actual.end_us + media.timeline_start_us,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                    (*source).time_base,
                );
                if (*packet.0).pts == av::AV_NOPTS_VALUE || (*packet.0).dts == av::AV_NOPTS_VALUE {
                    return Err("快速分段缺少时间戳".into());
                }
                if (*packet.0).pts >= until || (*packet.0).pts + (*packet.0).duration <= from {
                    av::av_packet_unref(packet.0);
                    continue;
                }
                (*packet.0).pts -= from;
                (*packet.0).dts -= from;
            }
            if let Some(check) = &mut audio_check
                && check.index == mapping.input
            {
                check.feed(packet.0)?;
            }
            let target = *(*output.context).streams.add(mapping.output as usize);
            av::av_packet_rescale_ts(packet.0, (*source).time_base, (*target).time_base);
            (*packet.0).stream_index = mapping.output as i32;
            (*packet.0).pos = -1;
            check(av::av_interleaved_write_frame(output.context, packet.0))?;
            av::av_packet_unref(packet.0);
        }
        if let Some(check) = &mut audio_check {
            check.feed(ptr::null())?;
        }
        check(av::avcodec_send_packet(decoder.0, ptr::null())).map_err(video_error)?;
        drain()?;
        output.finish()
    }
}

pub(super) struct Scale(pub(super) *mut av::SwsContext);
impl Drop for Scale {
    fn drop(&mut self) {
        unsafe { av::sws_freeContext(self.0) }
    }
}

pub(crate) fn scan_budget(input: &Input, op: &Operation) -> Result<fll_contracts::SizeBudget> {
    unsafe {
        let packet = packet()?;
        let mut audio = 0u64;
        let mut count = 0u64;
        let mut start = i64::MAX;
        let mut end = i64::MIN;
        loop {
            op.check().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, packet.0);
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            if (*packet.0).flags & av::AV_PKT_FLAG_CORRUPT as i32 != 0 {
                return Err("数据包损坏".into());
            }
            let stream = streams(input)[(*packet.0).stream_index as usize];
            count += 1;
            if (*(*stream).codecpar).codec_type == av::AVMEDIA_TYPE_AUDIO {
                audio = audio
                    .checked_add((*packet.0).size as u64)
                    .ok_or("音频大小溢出")?;
            }
            if (*(*stream).codecpar).codec_type == av::AVMEDIA_TYPE_VIDEO {
                if (*packet.0).pts == av::AV_NOPTS_VALUE {
                    return Err("视频时间戳缺失".into());
                }
                let t = av::av_rescale_q(
                    (*packet.0).pts,
                    (*stream).time_base,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                );
                let d = av::av_rescale_q(
                    (*packet.0).duration.max(0),
                    (*stream).time_base,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                );
                start = start.min(t);
                end = end.max(t.saturating_add(d));
                op.progress("scanning", None, Some(t));
            }
            av::av_packet_unref(packet.0);
        }
        let duration = end
            .checked_sub(start)
            .filter(|d| *d > 0)
            .ok_or("无法确定视频时间跨度")?;
        Ok(fll_contracts::SizeBudget {
            audio_bytes: audio,
            packet_count: count,
            video_duration_us: duration,
        })
    }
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
) -> Result<serde_json::Value> {
    let ProcessingParameters::Transcode { video, .. } = &plan.parameters else {
        return Err("transcode required".into());
    };
    let stats = std::path::Path::new(workspace).join("pass.log");
    let stats = stats.to_str().ok_or("统计路径需要 UTF-8")?;
    if matches!(video.rate_control, fll_contracts::RateControl::Crf { .. }) {
        encode_pass(input, media, plan, grant, path, op, 0, stats)?;
        return Ok(serde_json::json!({"mode":"crf","passes":1}));
    }
    op.progress("pass1", None, None);
    encode_pass(input, media, plan, grant, path, op, 1, stats)?;
    let mut actual = plan.clone();
    let mut reports = vec![];
    let fll_contracts::RateControl::TwoPass {
        max_corrections,
        target_bytes: limit,
        ..
    } = video.rate_control
    else {
        unreachable!()
    };
    for correction in 0..=max_corrections {
        op.check().map_err(|e| e.message)?;
        if crate::source::stamp(std::path::Path::new(source_path)).map_err(|e| e.message)?
            != media.source_stamp
        {
            return Err("source_changed".into());
        }
        let reopened = Input::open(source_path, op)?;
        op.progress(
            if correction == 0 {
                "pass2"
            } else {
                "size_correction"
            },
            None,
            None,
        );
        let bytes = encode_pass(&reopened, media, &actual, grant, path, op, 2, stats)?;
        let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        let ProcessingParameters::Transcode {
            video: parameters, ..
        } = &mut actual.parameters
        else {
            unreachable!()
        };
        let fll_contracts::RateControl::TwoPass { bitrate, .. } = &mut parameters.rate_control
        else {
            unreachable!()
        };
        reports.push(serde_json::json!({"bitrate":bitrate,"size":size,"video_bytes":bytes}));
        op.report(serde_json::json!({"encoding_outputs":reports,"passes":reports.len()+1}));
        if size <= limit {
            return Ok(
                serde_json::json!({"mode":"two_pass","passes":reports.len()+1,"outputs":reports,"target_bytes":limit}),
            );
        }
        let overhead = size.saturating_sub(bytes);
        let video_budget = limit.saturating_sub(overhead);
        // x264's second pass can vary by several percent after a small bitrate change on VFR footage.
        let reserve = 4096.max(video_budget / 20);
        let budget = video_budget.saturating_sub(reserve);
        if budget == 0 || bytes == 0 {
            break;
        }
        *bitrate = ((*bitrate as u128 * budget as u128 / bytes as u128)
            .min(bitrate.saturating_sub(1) as u128)) as i64;
    }
    Err("target_size_unreachable: 有界修正后仍超出目标体积".into())
}

fn image_frame(input: &Input, op: &Operation) -> Result<Frame> {
    unsafe {
        let s = *streams(input).first().ok_or("image stream missing")?;
        let dc = av::avcodec_find_decoder((*(*s).codecpar).codec_id);
        let d = codec(dc)?;
        check(av::avcodec_parameters_to_context(d.0, (*s).codecpar))?;
        (*d.0).max_pixels = 64_000_000;
        (*d.0).err_recognition = av::AV_EF_EXPLODE as i32;
        check(av::avcodec_open2(d.0, dc, ptr::null_mut()))?;
        let p = packet()?;
        let f = frame()?;
        let mut found = None;
        loop {
            op.check().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, p.0);
            if n == av::AVERROR_EOF {
                check(av::avcodec_send_packet(d.0, ptr::null()))?;
            } else {
                check(n)?;
                check(av::avcodec_send_packet(d.0, p.0))?;
            }
            loop {
                let r = av::avcodec_receive_frame(d.0, f.0);
                if r == -35 || r == -11 || r == av::AVERROR_EOF {
                    break;
                }
                check(r)?;
                if found.is_some() {
                    return Err("图片包含多个帧".into());
                }
                if (*f.0).decode_error_flags != 0 {
                    return Err("图片解码损坏".into());
                }
                let copy = frame()?;
                check(av::av_frame_ref(copy.0, f.0))?;
                found = Some(copy);
                av::av_frame_unref(f.0);
            }
            av::av_packet_unref(p.0);
            if n == av::AVERROR_EOF {
                break;
            }
        }
        found.ok_or("图片没有可解码像素".into())
    }
}
fn converted_image(input: &Frame, format: av::AVPixelFormat) -> Result<Frame> {
    unsafe {
        let source = &*input.0;
        let target = frame()?;
        (*target.0).width = source.width;
        (*target.0).height = source.height;
        (*target.0).format = format;
        check(av::av_frame_get_buffer(target.0, 32))?;
        let scale = Scale(av::sws_getContext(
            source.width,
            source.height,
            source.format,
            source.width,
            source.height,
            format,
            av::SWS_BICUBIC as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        ));
        if scale.0.is_null() {
            return Err("image scaler allocation failed".into());
        }
        check(av::sws_scale(
            scale.0,
            source.data.as_ptr().cast(),
            source.linesize.as_ptr(),
            0,
            source.height,
            (*target.0).data.as_mut_ptr(),
            (*target.0).linesize.as_mut_ptr(),
        ))?;
        (*target.0).pts = 0;
        Ok(target)
    }
}
pub(crate) fn image_pixels(path: &str, op: &Operation) -> Result<Vec<u8>> {
    let input = Input::open(path, op)?;
    let decoded = image_frame(&input, op)?;
    let f = converted_image(&decoded, av::AV_PIX_FMT_RGBA)?;
    unsafe {
        let width = (*f.0).width as usize * 4;
        let mut bytes = Vec::with_capacity(width * (*f.0).height as usize);
        for y in 0..(*f.0).height {
            op.check().map_err(|e| e.message)?;
            bytes.extend_from_slice(std::slice::from_raw_parts(
                (*f.0).data[0].offset(y as isize * (*f.0).linesize[0] as isize),
                width,
            ));
        }
        Ok(bytes)
    }
}
pub(crate) fn encode_image(
    input: &Input,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    path: &str,
    op: &Operation,
) -> Result<()> {
    let ProcessingParameters::Image {
        encoder,
        quality,
        lossless,
    } = &plan.parameters
    else {
        return Err("image parameters required".into());
    };
    let decoded = image_frame(input, op)?;
    unsafe {
        let alpha = media.image.as_ref().is_some_and(|i| i.alpha);
        let fmt = match encoder.as_str() {
            "png" => {
                if alpha {
                    av::AV_PIX_FMT_RGBA
                } else {
                    av::AV_PIX_FMT_RGB24
                }
            }
            "mjpeg" => av::AV_PIX_FMT_YUVJ444P,
            _ => av::AV_PIX_FMT_BGRA,
        };
        let f = converted_image(&decoded, fmt)?;
        let ec = av::avcodec_find_encoder_by_name(cs(encoder)?.as_ptr());
        let e = codec(ec)?;
        (*e.0).width = (*f.0).width;
        (*e.0).height = (*f.0).height;
        (*e.0).pix_fmt = fmt;
        (*e.0).time_base = av::AVRational { num: 1, den: 1 };
        (*e.0).thread_count = grant.threads as i32;
        if encoder == "libwebp" {
            check(av::av_opt_set_int(
                (*e.0).priv_data,
                c"lossless".as_ptr(),
                i64::from(*lossless),
                0,
            ))?;
            check(av::av_opt_set_double(
                (*e.0).priv_data,
                c"quality".as_ptr(),
                *quality as f64,
                0,
            ))?;
        }
        if encoder == "mjpeg" {
            (*e.0).flags |= av::AV_CODEC_FLAG_QSCALE as i32;
            (*e.0).global_quality = *quality as i32 * av::FF_QP2LAMBDA as i32;
            (*f.0).quality = (*e.0).global_quality;
            (*e.0).color_range = av::AVCOL_RANGE_JPEG;
        }
        check(av::avcodec_open2(e.0, ec, ptr::null_mut()))?;
        check(av::avcodec_send_frame(e.0, f.0))?;
        let pkt = packet()?;
        let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        use std::io::Write;
        loop {
            let n = av::avcodec_receive_packet(e.0, pkt.0);
            if n == -35 || n == -11 {
                check(av::avcodec_send_frame(e.0, ptr::null()))?;
                continue;
            }
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            op.check().map_err(|e| e.message)?;
            file.write_all(std::slice::from_raw_parts(
                (*pkt.0).data,
                (*pkt.0).size as usize,
            ))
            .map_err(|e| e.to_string())?;
            av::av_packet_unref(pkt.0);
        }
        file.sync_all().map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn scan_split(
    input: &Input,
    media: &MediaFacts,
    op: &Operation,
) -> Result<fll_contracts::SplitIndex> {
    unsafe {
        let packet = packet()?;
        let mut keys = vec![];
        loop {
            op.check().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, packet.0);
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            if (*packet.0).flags & av::AV_PKT_FLAG_CORRUPT as i32 != 0 {
                return Err("分段索引遇到损坏数据包".into());
            }
            let s = streams(input)[(*packet.0).stream_index as usize];
            let p = &*(*s).codecpar;
            if p.codec_type == av::AVMEDIA_TYPE_VIDEO
                && p.codec_id == av::AV_CODEC_ID_H264
                && (*packet.0).flags & av::AV_PKT_FLAG_KEY as i32 != 0
            {
                let bytes = std::slice::from_raw_parts((*packet.0).data, (*packet.0).size as usize);
                let annex = bytes.starts_with(&[0, 0, 1]) || bytes.starts_with(&[0, 0, 0, 1]);
                let idr = if annex {
                    bytes
                        .windows(4)
                        .any(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 5)
                } else if p.extradata_size > 4 && *p.extradata == 1 {
                    let len = (*p.extradata.add(4) & 3) as usize + 1;
                    let mut i = 0;
                    let mut found = false;
                    while i + len <= bytes.len() {
                        let n = bytes[i..i + len]
                            .iter()
                            .fold(0usize, |v, b| (v << 8) | *b as usize);
                        i += len;
                        if n == 0 || n > bytes.len() - i {
                            break;
                        }
                        if bytes[i] & 31 == 5 {
                            found = true;
                        }
                        i += n;
                    }
                    found
                } else {
                    false
                };
                if idr && (*packet.0).pts != av::AV_NOPTS_VALUE {
                    let t = av::av_rescale_q(
                        (*packet.0).pts,
                        (*s).time_base,
                        av::AVRational {
                            num: 1,
                            den: 1_000_000,
                        },
                    ) - media.timeline_start_us;
                    if t >= 0 {
                        keys.push(t);
                    }
                }
                if keys.len() > 200_000 {
                    return Err("关键帧索引超过 200000 项上限".into());
                }
            }
            av::av_packet_unref(packet.0);
            op.progress("scanning", None, None);
        }
        keys.sort_unstable();
        keys.dedup();
        Ok(fll_contracts::SplitIndex { keyframes_us: keys })
    }
}

fn seek_segment(input: &Input, media: &MediaFacts, plan: &ExecutionPlan) -> Result<()> {
    if let Some(segment) = &plan.segment
        && segment.actual.start_us > 1_000_000
    {
        // shortcut: coarse audio time bases decode from start; add a sample index before enabling seeks.
        if matches!(
            &plan.parameters,
            ProcessingParameters::Transcode { audio: Some(_), .. }
        ) && media
            .tracks
            .iter()
            .filter_map(|t| t.audio.as_ref().zip(t.time_base.get()))
            .any(|(a, t)| {
                a.sample_rate
                    .get()
                    .is_some_and(|rate| t.num as i64 * *rate as i64 > t.den as i64)
            })
        {
            return Ok(());
        }
        unsafe {
            let target = segment.actual.start_us - 1_000_000 + media.timeline_start_us;
            check(av::avformat_seek_file(
                input.0,
                -1,
                i64::MIN,
                target,
                target,
                av::AVSEEK_FLAG_BACKWARD as i32,
            ))?;
        }
    }
    Ok(())
}
fn past_segment(
    packet: *const av::AVPacket,
    stream: *const av::AVStream,
    media: &MediaFacts,
    plan: &ExecutionPlan,
) -> bool {
    unsafe {
        plan.segment.as_ref().is_some_and(|segment| {
            (*packet).dts != av::AV_NOPTS_VALUE
                && av::av_rescale_q(
                    (*packet).dts,
                    (*stream).time_base,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                ) - media.timeline_start_us
                    > segment.actual.end_us.saturating_add(1_000_000)
        })
    }
}
