//! Explicit processing of limited-range BT.2100 base layers.
mod metadata;
mod tone_map;

pub(crate) use metadata::{frame_item, handled_side_data, loss_consequence, scan_metadata};

use fll_contracts::{ColorFacts, Fact, MediaFacts, VideoFacts};
use rusty_ffmpeg::ffi as av;
use serde_json::{Value, json};
use std::ptr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Sdr,
    Preserve,
}

pub(crate) fn mode(v: &VideoFacts, requested: Option<&str>) -> Result<Option<Mode>, String> {
    let transfer = match v.color.transfer.get().map(String::as_str) {
        Some("arib-std-b67") => "HLG",
        Some("smpte2084") => "PQ",
        _ if v.color.primaries.get().is_some_and(|p| p == "bt2020")
            || v.color.space.get().is_some_and(|s| s.starts_with("bt2020")) =>
        {
            return Err("BT.2020 视频需要明确的 HLG 或 PQ 传递函数".into());
        }
        _ => return Ok(None),
    };
    let selected = match requested {
        Some("sdr") => Mode::Sdr,
        Some("preserve") => Mode::Preserve,
        _ => {
            return Err(format!(
                "{transfer} HDR 视频需要选择 --hdr sdr 或 --hdr preserve"
            ));
        }
    };
    if v.pixel_format.get().map(String::as_str) != Some("yuv420p10le")
        || v.bit_depth.get() != Some(&10)
        || v.color.primaries.get().map(String::as_str) != Some("bt2020")
        || v.color.space.get().map(String::as_str) != Some("bt2020nc")
        || v.color.range.get().map(String::as_str) != Some("tv")
    {
        return Err(format!(
            "{transfer} HDR 需要 10 位 yuv420p10le、BT.2020 非恒定亮度矩阵和有限范围"
        ));
    }
    if selected == Mode::Preserve && !high10_available() {
        return Err("当前 libx264 编码器缺少 10 位 HDR 支持".into());
    }
    Ok(Some(selected))
}

fn high10_available() -> bool {
    unsafe {
        let codec = av::avcodec_find_encoder_by_name(c"libx264".as_ptr());
        let mut formats = ptr::null();
        let mut count = 0;
        !codec.is_null()
            && av::avcodec_get_supported_config(
                ptr::null(),
                codec,
                av::AV_CODEC_CONFIG_PIX_FORMAT,
                0,
                &mut formats,
                &mut count,
            ) >= 0
            && !formats.is_null()
            && count > 0
            && std::slice::from_raw_parts(formats.cast::<av::AVPixelFormat>(), count as usize)
                .contains(&av::AV_PIX_FMT_YUV420P10LE)
    }
}

const DOVI: &str = "DOVI configuration record";

// The caller holds an open stream with valid coded side data.
pub(crate) unsafe fn check_source(vp: &av::AVCodecParameters) -> Result<(), String> {
    let side = unsafe {
        av::av_packet_side_data_get(
            vp.coded_side_data,
            vp.nb_coded_side_data,
            av::AV_PKT_DATA_DOVI_CONF,
        )
        .as_ref()
    };
    let Some(side) = side else { return Ok(()) };
    if side.data.is_null() || side.size < size_of::<av::AVDOVIDecoderConfigurationRecord>() {
        return Err("Dolby Vision 配置信息不完整".into());
    }
    let config = unsafe {
        side.data
            .cast::<av::AVDOVIDecoderConfigurationRecord>()
            .read_unaligned()
    };
    if config.dv_profile != 8
        || config.bl_present_flag != 1
        || config.el_present_flag != 0
        || !matches!(
            (config.dv_bl_signal_compatibility_id, vp.color_trc),
            (4, av::AVCOL_TRC_ARIB_STD_B67) | (1, av::AVCOL_TRC_SMPTE2084)
        )
    {
        return Err("仅支持带兼容 HLG 或 PQ 基础层的 Dolby Vision 8.4 或 8.1 视频".into());
    }
    Ok(())
}

impl Mode {
    pub(crate) fn pixel_format(self) -> &'static str {
        match self {
            Self::Sdr => "yuv420p",
            Self::Preserve => "yuv420p10le",
        }
    }

    pub(crate) fn color(self, v: &VideoFacts) -> ColorFacts {
        match self {
            Self::Sdr => ColorFacts {
                primaries: Fact::known("bt709".into()),
                transfer: Fact::known("bt709".into()),
                space: Fact::known("bt709".into()),
                range: Fact::known("tv".into()),
            },
            Self::Preserve => v.color.clone(),
        }
    }

    pub(crate) fn configure(self, encoder: &mut av::AVCodecContext) {
        // Keep the final VFR sample duration on the last MP4 decode timestamp.
        encoder.max_b_frames = 0;
        if self == Self::Sdr {
            encoder.color_primaries = av::AVCOL_PRI_BT709;
            encoder.color_trc = av::AVCOL_TRC_BT709;
            encoder.colorspace = av::AVCOL_SPC_BT709;
            encoder.color_range = av::AVCOL_RANGE_MPEG;
        }
    }

    // src is a decoded or transformed libav frame. dst is a separate, reusable AVFrame.
    pub(crate) unsafe fn prepare(
        self,
        src: &av::AVFrame,
        dst: &mut av::AVFrame,
    ) -> Result<(), String> {
        if src.format != av::AV_PIX_FMT_YUV420P10LE
            || src.width <= 0
            || src.height <= 0
            || src.width % 2 != 0
            || src.height % 2 != 0
            || !matches!(
                src.color_trc,
                av::AVCOL_TRC_ARIB_STD_B67 | av::AVCOL_TRC_SMPTE2084
            )
            || src.color_primaries != av::AVCOL_PRI_BT2020
            || src.colorspace != av::AVCOL_SPC_BT2020_NCL
            || src.color_range != av::AVCOL_RANGE_MPEG
        {
            return Err("HDR 帧格式或色彩信息不匹配".into());
        }
        unsafe {
            if self == Self::Preserve {
                av::av_frame_unref(dst);
                if av::av_frame_ref(dst, src) < 0 {
                    return Err("无法引用 HDR 视频帧".into());
                }
                // Share pixel buffers only. Dynamic metadata describes the original bitstream.
                av::av_frame_side_data_free(&mut dst.side_data, &mut dst.nb_side_data);
                av::av_dict_free(&mut dst.metadata);
                return Ok(());
            }
            if dst.width != src.width
                || dst.height != src.height
                || dst.format != av::AV_PIX_FMT_YUV420P
            {
                av::av_frame_unref(dst);
                dst.width = src.width;
                dst.height = src.height;
                dst.format = av::AV_PIX_FMT_YUV420P;
                if av::av_frame_get_buffer(dst, 32) < 0 {
                    return Err("无法分配 SDR 视频帧".into());
                }
            }
            if av::av_frame_make_writable(dst) < 0 {
                return Err("SDR 视频帧不可写".into());
            }
            tone_map::convert(src, dst);
        }
        dst.pts = src.pts;
        dst.duration = src.duration;
        dst.time_base = src.time_base;
        dst.sample_aspect_ratio = src.sample_aspect_ratio;
        dst.color_primaries = av::AVCOL_PRI_BT709;
        dst.color_trc = av::AVCOL_TRC_BT709;
        dst.colorspace = av::AVCOL_SPC_BT709;
        dst.color_range = av::AVCOL_RANGE_MPEG;
        Ok(())
    }
}

pub(crate) fn report(media: &MediaFacts, mode: Mode) -> Value {
    let Some(track) = media.tracks.iter().find(|t| t.video.is_some()) else {
        return Value::Null;
    };
    let transfer = track
        .video
        .as_ref()
        .and_then(|v| v.color.transfer.get())
        .map(String::as_str);
    let sdr = mode == Mode::Sdr;
    let dropped: Vec<_> = media
        .tracks
        .iter()
        .filter(|t| crate::adaptation::auxiliary(t).is_some())
        .map(|t| t.index)
        .collect();
    json!({
        "mode": if sdr { "sdr" } else { "preserve" },
        "input_transfer": transfer,
        "output_transfer": if sdr { Some("bt709") } else { transfer },
        "bit_depth": if sdr { 8 } else { 10 },
        "dolby_vision": if track.side_data.iter().any(|s| s == DOVI) { "base_layer_only" } else { "no_configuration" },
        "dropped_tracks": dropped,
        "dropped_side_data": track.side_data.iter().filter(|s| handled_side_data(s)).collect::<Vec<_>>(),
        "metadata_policy": "omit_listed_items",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dolby_vision_requires_a_matching_single_layer() {
        unsafe {
            let mut vp = av::avcodec_parameters_alloc();
            assert!(!vp.is_null());
            (*vp).color_trc = av::AVCOL_TRC_ARIB_STD_B67;
            let side = av::av_packet_side_data_new(
                &mut (*vp).coded_side_data,
                &mut (*vp).nb_coded_side_data,
                av::AV_PKT_DATA_DOVI_CONF,
                size_of::<av::AVDOVIDecoderConfigurationRecord>(),
                0,
            );
            assert!(!side.is_null());
            let config = (*side).data.cast::<av::AVDOVIDecoderConfigurationRecord>();
            *config = std::mem::zeroed();
            (*config).dv_profile = 8;
            (*config).bl_present_flag = 1;
            (*config).dv_bl_signal_compatibility_id = 4;
            assert!(check_source(&*vp).is_ok());
            (*vp).color_trc = av::AVCOL_TRC_SMPTE2084;
            assert!(check_source(&*vp).is_err());
            (*config).dv_bl_signal_compatibility_id = 1;
            assert!(check_source(&*vp).is_ok());
            (*config).dv_profile = 5;
            assert!(check_source(&*vp).is_err());
            (*side).size = 1;
            assert!(check_source(&*vp).is_err());
            av::avcodec_parameters_free(&mut vp);
        }
    }
}
