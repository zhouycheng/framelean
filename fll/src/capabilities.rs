use fll_contracts::*;
use rusty_ffmpeg::ffi as av;
use serde_json::json;
pub(crate) fn snapshot() -> Capabilities {
    static SNAPSHOT: std::sync::OnceLock<Capabilities> = std::sync::OnceLock::new();
    SNAPSHOT.get_or_init(probe).clone()
}
fn probe() -> Capabilities {
    unsafe {
        let compatible = av::avcodec_version() >> 16 == av::LIBAVCODEC_VERSION_MAJOR
            && av::avformat_version() >> 16 == av::LIBAVFORMAT_VERSION_MAJOR
            && av::avutil_version() >> 16 == av::LIBAVUTIL_VERSION_MAJOR
            && av::avfilter_version() >> 16 == av::LIBAVFILTER_VERSION_MAJOR;
        let orientation = compatible
            && [c"buffer", c"buffersink", c"transpose", c"hflip", c"vflip"]
                .iter()
                .all(|name| !av::avfilter_get_by_name(name.as_ptr()).is_null());
        let mut c = Capabilities {
            json_version: JSON_VERSION,
            build: format!("{}-{}", env!("CARGO_PKG_VERSION"), crate::planning::PLANNER),
            backend_versions: json!({
                "avcodec":av::avcodec_version(), "avformat":av::avformat_version(),
                "avutil":av::avutil_version(), "avfilter":av::avfilter_version(),
                "orientation":orientation, "compatible":compatible,
                "compiled_majors":[av::LIBAVCODEC_VERSION_MAJOR,av::LIBAVFORMAT_VERSION_MAJOR,
                    av::LIBAVUTIL_VERSION_MAJOR,av::LIBAVFILTER_VERSION_MAJOR]
            }),
            audio_encoders: ["pcm_s16le", "pcm_s24le", "flac", "libmp3lame", "aac"]
                .into_iter()
                .filter(|n| {
                    compatible
                        && !av::avcodec_find_encoder_by_name(
                            std::ffi::CString::new(*n).unwrap().as_ptr(),
                        )
                        .is_null()
                })
                .map(str::to_owned)
                .collect(),
            audio_decoders: ["pcm_s16le", "pcm_s24le", "pcm_s32le", "flac", "mp3", "aac"]
                .into_iter()
                .filter(|n| {
                    compatible
                        && !av::avcodec_find_decoder_by_name(
                            std::ffi::CString::new(*n).unwrap().as_ptr(),
                        )
                        .is_null()
                })
                .map(str::to_owned)
                .collect(),
            image_encoders: ["mjpeg", "png", "libwebp"]
                .into_iter()
                .filter(|n| {
                    compatible
                        && !av::avcodec_find_encoder_by_name(
                            std::ffi::CString::new(*n).unwrap().as_ptr(),
                        )
                        .is_null()
                })
                .map(str::to_owned)
                .collect(),
            image_decoders: ["mjpeg", "png", "webp"]
                .into_iter()
                .filter(|n| {
                    compatible
                        && !av::avcodec_find_decoder_by_name(
                            std::ffi::CString::new(*n).unwrap().as_ptr(),
                        )
                        .is_null()
                })
                .map(str::to_owned)
                .collect(),
            h264_encoder: compatible && crate::backends::libav::compression_ready(),
            video_decoders: [
                ("h264", av::AV_CODEC_ID_H264),
                ("hevc", av::AV_CODEC_ID_HEVC),
            ]
            .into_iter()
            .filter(|(_, id)| compatible && !av::avcodec_find_decoder(*id).is_null())
            .map(|(name, _)| name.into())
            .collect(),
            output_containers: [("mp4", c"mp4"), ("mkv", c"matroska")]
                .into_iter()
                .filter(|(_, name)| {
                    let muxer =
                        av::av_guess_format(name.as_ptr(), std::ptr::null(), std::ptr::null());
                    compatible
                        && !muxer.is_null()
                        && av::avformat_query_codec(
                            muxer,
                            av::AV_CODEC_ID_H264,
                            av::FF_COMPLIANCE_NORMAL as i32,
                        ) > 0
                        && av::avformat_query_codec(
                            muxer,
                            av::AV_CODEC_ID_AAC,
                            av::FF_COMPLIANCE_NORMAL as i32,
                        ) > 0
                })
                .map(|(name, _)| name.into())
                .collect(),
            capability_digest: String::new(),
        };
        c.capability_digest = digest(&c);
        c
    }
}
