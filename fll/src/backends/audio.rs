use super::libav::{Codec, Input, Output, Result, check, codec, cs, frame, packet, streams};
use crate::Operation;
use fll_contracts::{
    AudioEncodingParameters, ExecutionPlan, MediaFacts, ProcessingParameters, ResourceGrant,
};
use rusty_ffmpeg::ffi as av;
use sha2::{Digest, Sha256};
use std::{ffi::c_void, ptr};

struct Resampler(*mut av::SwrContext);
impl Drop for Resampler {
    fn drop(&mut self) {
        unsafe { av::swr_free(&mut self.0) }
    }
}
struct Fifo(*mut av::AVAudioFifo);
impl Drop for Fifo {
    fn drop(&mut self) {
        unsafe { av::av_audio_fifo_free(self.0) }
    }
}
fn again(n: i32) -> bool {
    n == -35 || n == -11 || n == av::AVERROR_EOF
}
fn sample_format(name: &str, bits: i32) -> av::AVSampleFormat {
    match name {
        "pcm_s16le" => av::AV_SAMPLE_FMT_S16,
        "pcm_s24le" => av::AV_SAMPLE_FMT_S32,
        "flac" => {
            if bits == 16 {
                av::AV_SAMPLE_FMT_S16
            } else {
                av::AV_SAMPLE_FMT_S32
            }
        }
        "libmp3lame" => av::AV_SAMPLE_FMT_FLTP,
        _ => av::AV_SAMPLE_FMT_FLTP,
    }
}
pub(crate) fn supported(name: &str, rate: i32, channels: i32, bits: i32) -> bool {
    unsafe {
        let Ok(c) = cs(name) else { return false };
        let enc = av::avcodec_find_encoder_by_name(c.as_ptr());
        let Ok(context) = codec(enc) else {
            return false;
        };
        (*context.0).sample_rate = rate;
        (*context.0).sample_fmt = sample_format(name, bits);
        av::av_channel_layout_default(&mut (*context.0).ch_layout, channels);
        (*context.0).time_base = av::AVRational { num: 1, den: rate };
        (*context.0).bits_per_raw_sample = bits;
        (*context.0).bit_rate = if channels == 1 { 96_000 } else { 192_000 };
        av::avcodec_open2(context.0, enc, ptr::null_mut()) >= 0
    }
}

pub(super) struct AudioWriter {
    decoder: Codec,
    encoder: Codec,
    swr: Resampler,
    fifo: Fifo,
    source: *mut av::AVStream,
    target: *mut av::AVStream,
    out: *mut av::AVFormatContext,
    range: Option<(i64, i64)>,
    origin: i64,
    next_pts: Option<i64>,
    decoded_end: Option<i64>,
    rate: i32,
}
impl AudioWriter {
    pub(super) fn new(
        input: &Input,
        index: usize,
        out: *mut av::AVFormatContext,
        p: &AudioEncodingParameters,
        range: Option<(i64, i64)>,
        origin: i64,
        grant: &ResourceGrant,
    ) -> Result<Self> {
        unsafe {
            let source = streams(input)[index];
            let cp = (*source).codecpar;
            let dc = av::avcodec_find_decoder((*cp).codec_id);
            let decoder = codec(dc)?;
            check(av::avcodec_parameters_to_context(decoder.0, cp))?;
            if (*decoder.0).ch_layout.order == av::AV_CHANNEL_ORDER_UNSPEC {
                let channels = (*decoder.0).ch_layout.nb_channels;
                av::av_channel_layout_default(&mut (*decoder.0).ch_layout, channels);
            }
            (*decoder.0).pkt_timebase = (*source).time_base;
            (*decoder.0).thread_count = grant.threads as i32;
            (*decoder.0).err_recognition = av::AV_EF_EXPLODE as i32;
            check(av::avcodec_open2(decoder.0, dc, ptr::null_mut()))?;
            let ec = av::avcodec_find_encoder_by_name(cs(&p.encoder)?.as_ptr());
            let encoder = codec(ec)?;
            (*encoder.0).sample_rate = p.sample_rate;
            (*encoder.0).sample_fmt = sample_format(&p.encoder, p.bits_per_sample);
            (*encoder.0).bits_per_raw_sample = p.bits_per_sample;
            (*encoder.0).bit_rate = p.bitrate;
            (*encoder.0).time_base = av::AVRational {
                num: 1,
                den: p.sample_rate,
            };
            av::av_channel_layout_default(&mut (*encoder.0).ch_layout, p.channels);
            if (*(*out).oformat).flags & av::AVFMT_GLOBALHEADER as i32 != 0 {
                (*encoder.0).flags |= av::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            }
            check(av::avcodec_open2(encoder.0, ec, ptr::null_mut()))?;
            let target = av::avformat_new_stream(out, ptr::null());
            if target.is_null() {
                return Err("audio stream allocation failed".into());
            }
            check(av::avcodec_parameters_from_context(
                (*target).codecpar,
                encoder.0,
            ))?;
            (*target).time_base = (*encoder.0).time_base;
            (*target).disposition = (*source).disposition;
            check(av::av_dict_copy(
                &mut (*target).metadata,
                (*source).metadata,
                0,
            ))?;
            let mut swr = Resampler(ptr::null_mut());
            check(av::swr_alloc_set_opts2(
                &mut swr.0,
                &(*encoder.0).ch_layout,
                (*encoder.0).sample_fmt,
                p.sample_rate,
                &(*decoder.0).ch_layout,
                (*decoder.0).sample_fmt,
                (*decoder.0).sample_rate,
                0,
                ptr::null_mut(),
            ))?;
            check(av::swr_init(swr.0))?;
            let fifo = Fifo(av::av_audio_fifo_alloc(
                (*encoder.0).sample_fmt,
                p.channels,
                4096,
            ));
            if fifo.0.is_null() {
                return Err("audio FIFO allocation failed".into());
            }
            Ok(Self {
                decoder,
                encoder,
                swr,
                fifo,
                source,
                target,
                out,
                range,
                origin,
                next_pts: None,
                decoded_end: None,
                rate: p.sample_rate,
            })
        }
    }
    pub(super) fn feed(&mut self, pkt: *const av::AVPacket, op: &Operation) -> Result<()> {
        unsafe {
            check(av::avcodec_send_packet(self.decoder.0, pkt))?;
        }
        self.receive(op)
    }
    fn receive(&mut self, op: &Operation) -> Result<()> {
        unsafe {
            let decoded = frame()?;
            loop {
                op.check().map_err(|e| e.message)?;
                let n = av::avcodec_receive_frame(self.decoder.0, decoded.0);
                if again(n) {
                    break;
                }
                check(n)?;
                let f = &*decoded.0;
                if f.decode_error_flags != 0
                    || f.sample_rate != self.rate
                    || av::av_channel_layout_compare(&f.ch_layout, &(*self.encoder.0).ch_layout)
                        != 0
                {
                    return Err("音频损坏或中途改变采样率/声道".into());
                }
                let rate = av::AVRational {
                    num: 1,
                    den: self.rate,
                };
                let mut start = if f.best_effort_timestamp != av::AV_NOPTS_VALUE {
                    av::av_rescale_q(f.best_effort_timestamp, (*self.source).time_base, rate)
                } else {
                    self.decoded_end.unwrap_or(0)
                };
                let count = f.nb_samples as i64;
                let quantum = av::av_rescale_rnd(
                    (*self.source).time_base.num as i64,
                    self.rate as i64,
                    (*self.source).time_base.den as i64,
                    av::AV_ROUND_UP,
                )
                .max(1);
                if let Some(end) = self.decoded_end {
                    if (end - start).abs() > quantum {
                        return Err("音频时间线存在不连续采样".into());
                    }
                    start = end;
                }
                self.decoded_end = Some(start + count);
                let bounds = self.range.map(|(a, b)| {
                    (
                        av::av_rescale_rnd(
                            a.saturating_add(self.origin),
                            self.rate as i64,
                            1_000_000,
                            av::AV_ROUND_UP,
                        ),
                        av::av_rescale_rnd(
                            b.saturating_add(self.origin),
                            self.rate as i64,
                            1_000_000,
                            av::AV_ROUND_UP,
                        ),
                    )
                });
                let lo = bounds.map_or(0, |(a, _)| (a - start).clamp(0, count)) as i32;
                let hi = bounds.map_or(count, |(_, b)| (b - start).clamp(0, count)) as i32;
                if hi > lo {
                    let converted = frame()?;
                    (*converted.0).format = (*self.encoder.0).sample_fmt;
                    (*converted.0).sample_rate = self.rate;
                    check(av::av_channel_layout_copy(
                        &mut (*converted.0).ch_layout,
                        &(*self.encoder.0).ch_layout,
                    ))?;
                    (*converted.0).nb_samples = f.nb_samples;
                    check(av::av_frame_get_buffer(converted.0, 0))?;
                    let n = av::swr_convert(
                        self.swr.0,
                        (*converted.0).extended_data,
                        f.nb_samples,
                        f.extended_data.cast(),
                        f.nb_samples,
                    );
                    check(n)?;
                    if n != f.nb_samples {
                        return Err("采样格式转换改变样本数量".into());
                    }
                    let planar = av::av_sample_fmt_is_planar((*self.encoder.0).sample_fmt) != 0;
                    let channels = (*self.encoder.0).ch_layout.nb_channels as usize;
                    let stride = av::av_get_bytes_per_sample((*self.encoder.0).sample_fmt) as usize
                        * if planar { 1 } else { channels };
                    let mut planes = (0..if planar { channels } else { 1 })
                        .map(|i| {
                            (*(*converted.0).extended_data.add(i))
                                .add(lo as usize * stride)
                                .cast::<c_void>()
                        })
                        .collect::<Vec<_>>();
                    check(av::av_audio_fifo_realloc(
                        self.fifo.0,
                        av::av_audio_fifo_size(self.fifo.0) + hi - lo,
                    ))?;
                    if av::av_audio_fifo_write(self.fifo.0, planes.as_mut_ptr(), hi - lo) != hi - lo
                    {
                        return Err("audio FIFO short write".into());
                    }
                    if self.next_pts.is_none() {
                        self.next_pts = Some(if let Some((a, _)) = bounds {
                            start + lo as i64 - a
                        } else {
                            0
                        });
                    }
                    self.encode(false, op)?;
                }
                av::av_frame_unref(decoded.0);
            }
        }
        Ok(())
    }
    fn encode(&mut self, final_frame: bool, op: &Operation) -> Result<()> {
        unsafe {
            let size = (*self.encoder.0).frame_size.max(1024);
            while av::av_audio_fifo_size(self.fifo.0) >= size
                || (final_frame && av::av_audio_fifo_size(self.fifo.0) > 0)
            {
                op.check().map_err(|e| e.message)?;
                let f = frame()?;
                let n = av::av_audio_fifo_size(self.fifo.0).min(size);
                (*f.0).nb_samples = n;
                (*f.0).format = (*self.encoder.0).sample_fmt;
                (*f.0).sample_rate = self.rate;
                check(av::av_channel_layout_copy(
                    &mut (*f.0).ch_layout,
                    &(*self.encoder.0).ch_layout,
                ))?;
                check(av::av_frame_get_buffer(f.0, 0))?;
                if av::av_audio_fifo_read(self.fifo.0, (*f.0).extended_data.cast(), n) != n {
                    return Err("audio FIFO short read".into());
                }
                (*f.0).pts = self.next_pts.unwrap_or(0);
                self.next_pts = Some((*f.0).pts + n as i64);
                check(av::avcodec_send_frame(self.encoder.0, f.0))?;
                self.drain()?;
            }
        }
        Ok(())
    }
    fn drain(&self) -> Result<()> {
        unsafe {
            let pkt = packet()?;
            loop {
                let n = av::avcodec_receive_packet(self.encoder.0, pkt.0);
                if again(n) {
                    break;
                }
                check(n)?;
                av::av_packet_rescale_ts(
                    pkt.0,
                    (*self.encoder.0).time_base,
                    (*self.target).time_base,
                );
                (*pkt.0).stream_index = (*self.target).index;
                check(av::av_interleaved_write_frame(self.out, pkt.0))?;
                av::av_packet_unref(pkt.0);
            }
        }
        Ok(())
    }
    pub(super) fn finish(&mut self, op: &Operation) -> Result<()> {
        self.feed(ptr::null(), op)?;
        self.encode(true, op)?;
        unsafe {
            check(av::avcodec_send_frame(self.encoder.0, ptr::null()))?;
        }
        self.drain()
    }
}
pub(crate) fn transcode(
    input: &Input,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    path: &str,
    op: &Operation,
) -> Result<serde_json::Value> {
    let ProcessingParameters::Audio { audio: p } = &plan.parameters else {
        return Err("audio parameters required".into());
    };
    let output = Output::new(plan, path, input, op)?;
    let mut writer = AudioWriter::new(
        input,
        0,
        output.context,
        p,
        None,
        media.timeline_start_us,
        grant,
    )?;
    output.open(path)?;
    unsafe {
        let pkt = packet()?;
        loop {
            op.check().map_err(|e| e.message)?;
            let n = av::av_read_frame(input.0, pkt.0);
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            writer.feed(pkt.0, op)?;
            if let Some(duration) = media.duration_us.get() {
                let t = av::av_rescale_q(
                    (*pkt.0).pts,
                    (*streams(input)[0]).time_base,
                    av::AVRational {
                        num: 1,
                        den: 1_000_000,
                    },
                ) - media.timeline_start_us;
                op.progress(
                    "running",
                    Some((t as f64 / *duration as f64).clamp(0.0, 0.98)),
                    Some(t),
                );
            }
            av::av_packet_unref(pkt.0);
        }
    }
    writer.finish(op)?;
    output.finish()?;
    Ok(serde_json::json!({"mode":"audio_transcode"}))
}

pub(crate) fn pcm_digest(path: &str, op: &Operation) -> Result<(String, u64)> {
    let input = Input::open(path, op)?;
    unsafe {
        let s = streams(&input)
            .iter()
            .copied()
            .find(|s| (*(**s).codecpar).codec_type == av::AVMEDIA_TYPE_AUDIO)
            .ok_or("audio missing")?;
        let c = av::avcodec_find_decoder((*(*s).codecpar).codec_id);
        let d = codec(c)?;
        check(av::avcodec_parameters_to_context(d.0, (*s).codecpar))?;
        (*d.0).pkt_timebase = (*s).time_base;
        check(av::avcodec_open2(d.0, c, ptr::null_mut()))?;
        let mut swr = Resampler(ptr::null_mut());
        check(av::swr_alloc_set_opts2(
            &mut swr.0,
            &(*d.0).ch_layout,
            av::AV_SAMPLE_FMT_S32,
            (*d.0).sample_rate,
            &(*d.0).ch_layout,
            (*d.0).sample_fmt,
            (*d.0).sample_rate,
            0,
            ptr::null_mut(),
        ))?;
        check(av::swr_init(swr.0))?;
        let pkt = packet()?;
        let f = frame()?;
        let mut hash = Sha256::new();
        let mut samples = 0u64;
        let mut drain = || -> Result<()> {
            loop {
                op.check().map_err(|e| e.message)?;
                let n = av::avcodec_receive_frame(d.0, f.0);
                if again(n) {
                    break;
                }
                check(n)?;
                let mut bytes =
                    vec![
                        0u8;
                        (*f.0).nb_samples as usize * (*f.0).ch_layout.nb_channels as usize * 4
                    ];
                let out = bytes.as_mut_ptr();
                let n = av::swr_convert(
                    swr.0,
                    &out,
                    (*f.0).nb_samples,
                    (*f.0).extended_data.cast(),
                    (*f.0).nb_samples,
                );
                check(n)?;
                if n != (*f.0).nb_samples {
                    return Err("PCM conversion lost samples".into());
                }
                samples += n as u64;
                hash.update(&bytes);
                av::av_frame_unref(f.0);
            }
            Ok(())
        };
        loop {
            let n = av::av_read_frame(input.0, pkt.0);
            if n == av::AVERROR_EOF {
                break;
            }
            check(n)?;
            if (*pkt.0).stream_index == (*s).index {
                check(av::avcodec_send_packet(d.0, pkt.0))?;
                drain()?;
            }
            av::av_packet_unref(pkt.0);
        }
        check(av::avcodec_send_packet(d.0, ptr::null()))?;
        drain()?;
        Ok((
            hash.finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            samples,
        ))
    }
}
