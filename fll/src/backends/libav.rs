use crate::Operation;
use fll_contracts::{ExecutionPlan, MediaFacts, ProcessingParameters, ResourceGrant};
use rusty_ffmpeg::ffi as av;
use std::{
    ffi::{CStr, CString},
    ptr,
};
pub(crate) type Result<T> = std::result::Result<T, String>;
fn cs(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| "路径包含 NUL 字符".into())
}
fn check(n: i32) -> Result<()> {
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
struct Codec(*mut av::AVCodecContext);
impl Drop for Codec {
    fn drop(&mut self) {
        unsafe { av::avcodec_free_context(&mut self.0) }
    }
}
struct Frame(*mut av::AVFrame);
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { av::av_frame_free(&mut self.0) }
    }
}
struct Packet(*mut av::AVPacket);
impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { av::av_packet_free(&mut self.0) }
    }
}
struct Output(*mut av::AVFormatContext);
impl Output {
    fn new(plan: &ExecutionPlan, path: &str, input: &Input, op: &Operation) -> Result<Self> {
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
            let output = Self(out);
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
            Ok(output)
        }
    }
    fn open(&self, path: &str) -> Result<()> {
        unsafe {
            let streams =
                std::slice::from_raw_parts((*self.0).streams, (*self.0).nb_streams as usize);
            if CStr::from_ptr((*(*self.0).oformat).name).to_bytes() == b"mp4"
                && streams.iter().any(|s| {
                    (*(**s).codecpar).codec_type == av::AVMEDIA_TYPE_VIDEO
                        && (*(**s).codecpar).color_range != av::AVCOL_RANGE_UNSPECIFIED
                })
            {
                // Preserve a known range even when the encoder omits otherwise unspecified VUI.
                check(av::av_opt_set(
                    (*self.0).priv_data,
                    c"movflags".as_ptr(),
                    c"+write_colr".as_ptr(),
                    0,
                ))?;
            }
            check(av::avio_open2(
                &mut (*self.0).pb,
                cs(path)?.as_ptr(),
                av::AVIO_FLAG_WRITE as i32,
                &(*self.0).interrupt_callback,
                ptr::null_mut(),
            ))?;
            check(av::avformat_write_header(self.0, ptr::null_mut()))
        }
    }
    fn finish(&self) -> Result<()> {
        unsafe {
            let trailer = av::av_write_trailer(self.0);
            av::avio_flush((*self.0).pb);
            let write = (*(*self.0).pb).error;
            let close = av::avio_closep(&mut (*self.0).pb);
            check(trailer)?;
            check(write)?;
            check(close)
        }
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                if !(*self.0).pb.is_null() {
                    av::avio_closep(&mut (*self.0).pb);
                }
                av::avformat_free_context(self.0)
            }
        }
    }
}
fn frame() -> Result<Frame> {
    let p = unsafe { av::av_frame_alloc() };
    if p.is_null() {
        Err("frame allocation failed".into())
    } else {
        Ok(Frame(p))
    }
}
fn packet() -> Result<Packet> {
    let p = unsafe { av::av_packet_alloc() };
    if p.is_null() {
        Err("packet allocation failed".into())
    } else {
        Ok(Packet(p))
    }
}
fn codec(c: *const av::AVCodec) -> Result<Codec> {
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
#[allow(clippy::too_many_arguments)]
fn encode_pass(
    input: &Input,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    path: &str,
    op: &Operation,
    pass: i32,
    stats: &str,
) -> Result<u64> {
    let ProcessingParameters::Transcode { video: parameters } = &plan.parameters else {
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
            .find(|m| m.mode == "copy")
            .map(|m| m.input as usize);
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
        let ec = av::avcodec_find_encoder_by_name(cs(&parameters.encoder)?.as_ptr());
        let encoder = codec(ec)?;
        (*encoder.0).width = parameters.width;
        (*encoder.0).height = parameters.height;
        (*encoder.0).pix_fmt = av::av_get_pix_fmt(cs(&parameters.pixel_format)?.as_ptr());
        (*encoder.0).time_base = (*vs).time_base;
        (*encoder.0).framerate = av::av_guess_frame_rate(input.0, vs, ptr::null_mut());
        (*encoder.0).sample_aspect_ratio = av::AVRational { num: 1, den: 1 };
        (*encoder.0).color_primaries = vp.color_primaries;
        (*encoder.0).color_trc = vp.color_trc;
        (*encoder.0).colorspace = vp.color_space;
        (*encoder.0).color_range = vp.color_range;
        (*encoder.0).thread_count = grant.threads as i32;
        // MP4 needs the final frame's duration to retain it in the presentation timeline.
        (*encoder.0).flags |= av::AV_CODEC_FLAG_FRAME_DURATION as i32;
        let output = Output::new(plan, path, input, op)?;
        let out = output.0;
        if (*(*out).oformat).flags & av::AVFMT_GLOBALHEADER as i32 != 0 {
            (*encoder.0).flags |= av::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        }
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
        let ov = av::avformat_new_stream(out, ptr::null());
        if ov.is_null() {
            return Err("output stream allocation failed".into());
        }
        check(av::avcodec_parameters_from_context(
            (*ov).codecpar,
            encoder.0,
        ))?;
        (*ov).time_base = (*vs).time_base;
        (*ov).disposition = (*vs).disposition;
        check(av::av_dict_copy(&mut (*ov).metadata, (*vs).metadata, 0))?;
        let oa = if let Some(ai) = audio_idx {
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
            output.open(path)?;
        }
        let pkt = packet()?;
        let encoded = packet()?;
        let frame = frame()?;
        let scaled = crate::backends::libav::frame()?;
        let mut scaler = Scale(ptr::null_mut());
        if parameters.width != vp.width || parameters.height != vp.height {
            scaler.0 = av::sws_getContext(
                vp.width,
                vp.height,
                av::AV_PIX_FMT_YUV420P,
                parameters.width,
                parameters.height,
                av::AV_PIX_FMT_YUV420P,
                av::SWS_BICUBIC as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if scaler.0.is_null() {
                return Err("scaler allocation failed".into());
            }
            (*scaled.0).format = av::AV_PIX_FMT_YUV420P;
            (*scaled.0).width = parameters.width;
            (*scaled.0).height = parameters.height;
            check(av::av_frame_get_buffer(scaled.0, 32))?;
        }
        let payload = std::cell::Cell::new(0u64);
        let drain_encoder = || -> Result<()> {
            loop {
                let n = av::avcodec_receive_packet(encoder.0, encoded.0);
                if n == -35 || n == -11 || n == av::AVERROR_EOF {
                    break;
                }
                check(n)?;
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
        let drain_decoder = || -> Result<()> {
            loop {
                op.check().map_err(|e| e.message)?;
                let n = av::avcodec_receive_frame(decoder.0, frame.0);
                if n == -35 || n == -11 || n == av::AVERROR_EOF {
                    break;
                }
                check(n)?;
                if (*frame.0).decode_error_flags != 0
                    || (*frame.0).flags & av::AV_FRAME_FLAG_CORRUPT as i32 != 0
                {
                    return Err("视频帧损坏".into());
                }
                if (*frame.0).format != av::AV_PIX_FMT_YUV420P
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
                op.progress(
                    "running",
                    Some(
                        ((t - start) as f64
                            / *media.duration_us.get().ok_or("duration unknown")? as f64)
                            .clamp(0.0, 0.98),
                    ),
                    Some(t - start),
                );
                let send = if scaler.0.is_null() {
                    frame.0
                } else {
                    check(av::av_frame_make_writable(scaled.0))?;
                    check(av::sws_scale(
                        scaler.0,
                        (*frame.0).data.as_ptr().cast(),
                        (*frame.0).linesize.as_ptr(),
                        0,
                        vp.height,
                        (*scaled.0).data.as_mut_ptr(),
                        (*scaled.0).linesize.as_mut_ptr(),
                    ))?;
                    check(av::av_frame_copy_props(scaled.0, frame.0))?;
                    scaled.0
                };
                check(av::avcodec_send_frame(encoder.0, send))?;
                drain_encoder()?;
                av::av_frame_unref(frame.0);
            }
            Ok(())
        };
        loop {
            op.check().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, pkt.0);
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            let idx = (*pkt.0).stream_index as usize;
            if idx == vi {
                check(av::avcodec_send_packet(decoder.0, pkt.0))?;
                drain_decoder()?;
            } else if pass != 1 && Some(idx) == audio_idx {
                let a = oa.unwrap();
                av::av_packet_rescale_ts(pkt.0, (*streams(input)[idx]).time_base, (*a).time_base);
                (*pkt.0).stream_index = (*a).index;
                (*pkt.0).pos = -1;
                check(av::av_interleaved_write_frame(out, pkt.0))?;
            }
            av::av_packet_unref(pkt.0);
        }
        check(av::avcodec_send_packet(decoder.0, ptr::null()))?;
        drain_decoder()?;
        check(av::avcodec_send_frame(encoder.0, ptr::null()))?;
        drain_encoder()?;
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
        let output = Output::new(plan, path, input, op)?;
        for mapping in &plan.stream_map {
            let source = streams(input)[mapping.input as usize];
            let target = av::avformat_new_stream(output.0, ptr::null());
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
        let packet = packet()?;
        let frame = frame()?;
        let drain = || -> Result<()> {
            loop {
                op.check().map_err(|e| e.message)?;
                let n = av::avcodec_receive_frame(decoder.0, frame.0);
                if n == -35 || n == -11 || n == av::AVERROR_EOF {
                    break;
                }
                check(n)?;
                // Copying packets still requires checking that the source video decodes intact.
                if (*frame.0).decode_error_flags != 0
                    || (*frame.0).flags & av::AV_FRAME_FLAG_CORRUPT as i32 != 0
                    || (*frame.0).format != av::AV_PIX_FMT_YUV420P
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
                return Err("数据包损坏".into());
            }
            let mapping = plan
                .stream_map
                .iter()
                .find(|m| m.input as i32 == (*packet.0).stream_index)
                .ok_or("unmapped stream")?;
            let source = streams(input)[mapping.input as usize];
            if mapping.input as usize == vi {
                check(av::avcodec_send_packet(decoder.0, packet.0))?;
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
                op.progress(
                    "running",
                    Some(
                        (time as f64 / *media.duration_us.get().ok_or("duration unknown")? as f64)
                            .clamp(0.0, 0.98),
                    ),
                    Some(time),
                );
            }
            let target = *(*output.0).streams.add(mapping.output as usize);
            av::av_packet_rescale_ts(packet.0, (*source).time_base, (*target).time_base);
            (*packet.0).stream_index = mapping.output as i32;
            (*packet.0).pos = -1;
            check(av::av_interleaved_write_frame(output.0, packet.0))?;
            av::av_packet_unref(packet.0);
        }
        check(av::avcodec_send_packet(decoder.0, ptr::null()))?;
        drain()?;
        output.finish()
    }
}

struct Scale(*mut av::SwsContext);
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
    let ProcessingParameters::Transcode { video } = &plan.parameters else {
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
        let ProcessingParameters::Transcode { video: parameters } = &mut actual.parameters else {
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
        let budget = limit.saturating_sub(overhead).saturating_sub(4096);
        if budget == 0 || bytes == 0 {
            break;
        }
        *bitrate = ((*bitrate as u128 * budget as u128 / bytes as u128)
            .min(bitrate.saturating_sub(1) as u128)) as i64;
    }
    Err("target_size_unreachable: 有界修正后仍超出目标体积".into())
}
