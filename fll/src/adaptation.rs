//! Central media constraints; diagnostics are separate from probe success.
use fll_contracts::*;
pub const RULES_VERSION: &str = "metadata-7";

pub(crate) fn hdr_mode(
    video: &VideoFacts,
    intent: &Intent,
) -> std::result::Result<Option<crate::hdr::Mode>, String> {
    if intent.operation != "compress"
        && matches!(
            video.color.transfer.get().map(String::as_str),
            Some("arib-std-b67" | "smpte2084")
        )
    {
        let action = if intent.operation == "split" {
            "分段"
        } else {
            "转换封装"
        };
        return Err(format!(
            "当前无法直接对 HDR 视频{action}。请先查看 compress 的兼容压缩方案和元数据提示。如需 SDR，请在压缩时明确选择 compress --hdr sdr"
        ));
    }
    let default = (intent.operation == "compress" && intent.preservation == "compatible")
        .then_some("preserve");
    crate::hdr::mode(video, intent.hdr.as_deref().or(default))
}

pub(crate) fn auxiliary(track: &TrackFacts) -> Option<&str> {
    let codec = track.codec.get()?.as_str();
    (track.kind == "data"
        && matches!(codec, "mett" | "mebx")
        && track.side_data.is_empty()
        && track.disposition & !1 == 0)
        .then_some(codec)
}

pub(crate) fn losses(media: &MediaFacts) -> Vec<MetadataWarning> {
    let mut warnings = Vec::new();
    for track in &media.tracks {
        let mut warn = |item: &str, consequence: &str| {
            warnings.push(MetadataWarning {
                code: "metadata_loss".into(),
                track_index: track.index,
                item: item.into(),
                message: format!("轨道 #{} 的 {item} 将被移除，{consequence}", track.index),
            });
        };
        if let Some(codec) = auxiliary(track) {
            warn(codec, "成品将缺少该轨道按时间记录的附加信息");
        }
        if track.kind == "video" {
            for item in &track.side_data {
                if let Some(consequence) = crate::hdr::loss_consequence(item) {
                    warn(item, consequence);
                }
            }
        }
    }
    warnings
}
pub(crate) fn output_diagnostic(media: &MediaFacts, container: &str) -> Option<Diagnostic> {
    // MP4's packed language field preserves three lowercase ASCII letters.
    (container == "mp4"
        && media.tracks.iter().any(|t| {
            t.language.as_ref().is_some_and(|language| {
                language.len() != 3 || !language.bytes().all(|b| b.is_ascii_lowercase())
            })
        }))
    .then(|| Diagnostic {
        code: "mp4_language_unsupported".into(),
        message: "MP4 无法完整保留当前轨道语言标记".into(),
        required_facts: vec![],
    })
}
pub(crate) fn evaluate(media: &MediaFacts, intent: &Intent) -> Vec<Diagnostic> {
    let mut result = Vec::new();
    let mut reject = |code: &str, message: &str, required: Vec<String>| {
        result.push(Diagnostic {
            code: code.into(),
            message: message.into(),
            required_facts: required,
        })
    };
    if !media
        .container
        .split(',')
        .any(|c| matches!(c, "mov" | "mp4" | "matroska"))
    {
        reject(
            "container_unsupported",
            "当前处理链需要 MP4/MOV/MKV 容器",
            vec![],
        );
    }
    if media.chapter_count != 0 || media.program_count != 0 {
        reject(
            "extra_structure_unsupported",
            "章节或节目结构保留链尚未接通",
            vec![],
        );
    }
    if media.duration_us.get().is_none_or(|d| *d <= 0) {
        reject("needs_analysis", "需要有效时长", vec!["duration_us".into()]);
    }
    let video = media
        .tracks
        .iter()
        .filter(|t| t.kind == "video")
        .collect::<Vec<_>>();
    let audio = media
        .tracks
        .iter()
        .filter(|t| t.kind == "audio")
        .collect::<Vec<_>>();
    let mut hdr_track = None;
    for t in &video {
        if !matches!(t.codec.get().map(String::as_str), Some("h264" | "hevc")) {
            reject(
                "video_codec_unsupported",
                "当前处理链需要 H.264 或 HEVC 视频",
                vec![],
            );
        }
        if let Some(v) = &t.video {
            if t.side_data
                .iter()
                .any(|s| s == "Unsupported Dolby Vision configuration")
            {
                reject(
                    "hdr_unavailable",
                    "无法确认 Dolby Vision 具有兼容的单层 HLG 或 PQ 基础画面",
                    vec![],
                );
            }
            let mode = hdr_mode(v, intent);
            match &mode {
                Err(message) => reject("hdr_unavailable", message, vec![]),
                Ok(Some(_)) => hdr_track = Some(t.index),
                Ok(None) => {}
            }
            if let Ok(mode) = mode
                && let Some(format) = v.pixel_format.get()
                && let Err(error) = crate::backends::hardware::select(
                    intent.encoder.as_deref(),
                    "libx264",
                    mode.map_or(format.as_str(), |m| m.pixel_format()),
                )
            {
                reject(&error.code, &error.message, vec![]);
            }
            if crate::backends::orientation::Rotation::read(v).is_none() {
                reject(
                    "orientation_unavailable",
                    "视频方向变换无法保留，仅支持无镜像的 90 度整数倍旋转",
                    vec![],
                );
            }
            if matches!(mode, Ok(None))
                && (!matches!(
                    v.pixel_format.get().map(String::as_str),
                    Some("yuv420p" | "yuvj420p")
                ) || v.bit_depth.get() != Some(&8))
            {
                reject(
                    "pixel_format_unsupported",
                    "当前处理链需要 8-bit yuv420p",
                    vec![],
                );
            }
            if v.width.get().is_none_or(|v| *v <= 0 || v % 2 != 0)
                || v.height.get().is_none_or(|v| *v <= 0 || v % 2 != 0)
            {
                reject(
                    "dimensions_unsupported",
                    "保持尺寸的处理需要已知偶数宽高",
                    vec![],
                );
            }
            if v.sample_aspect_ratio.get().is_none_or(|r| {
                *r != crate::analysis::UNSPECIFIED_SAR && (r.num <= 0 || r.num != r.den)
            }) {
                reject(
                    "aspect_ratio_unavailable",
                    "当前无法保留该视频的像素宽高比",
                    vec![],
                );
            }
        } else {
            reject(
                "needs_analysis",
                "缺少视频事实",
                vec![format!("tracks.{}.video", t.index)],
            );
        }
    }
    if video.len() != 1 || audio.len() > 1 || media.tracks.len() != video.len() + audio.len() {
        let extra = media
            .tracks
            .iter()
            .filter(|t| match t.kind.as_str() {
                "video" => video.len() > 1,
                "audio" => audio.len() > 1,
                _ => true,
            })
            .map(|t| {
                format!(
                    "#{} {} ({})",
                    t.index,
                    t.kind,
                    t.codec.get().map_or("unknown", String::as_str)
                )
            })
            .collect::<Vec<_>>();
        let mut reason = "当前只支持一个视频轨和至多一个 AAC 音轨，无法保留其余轨道".to_owned();
        if !extra.is_empty() {
            reason.push_str(&format!("：{}", extra.join("、")));
        }
        reject("track_mapping_unavailable", &reason, vec![]);
    }
    for t in &media.tracks {
        let supported = t.side_data.iter().all(|s| {
            s == "CPB properties"
                || (t.kind == "video" && s == "Display Matrix")
                || (intent.operation == "compress"
                    && t.kind == "video"
                    && s == "H.26[45] User Data Unregistered SEI message")
                || (hdr_track == Some(t.index) && crate::hdr::handled_side_data(s))
        });
        if t.disposition & !1 != 0 || !supported {
            reject(
                "track_semantics_unsupported",
                "当前无法完整保留轨道附加信息",
                vec![],
            );
        }
        if t.time_base.get().is_none() {
            reject(
                "needs_analysis",
                "需要轨道时间基",
                vec![format!("tracks.{}.time_base", t.index)],
            );
        }
        if matches!(t.kind.as_str(), "video" | "audio") && t.start_time_us.get().is_none() {
            reject(
                "needs_analysis",
                "需要音视频起始时间",
                vec![format!("tracks.{}.start_time_us", t.index)],
            );
        }
    }
    for t in audio {
        if t.codec.get().map(String::as_str) != Some("aac") {
            reject(
                "audio_codec_unsupported",
                "当前处理链仅复制 AAC 音轨",
                vec![],
            );
        }
    }
    result
}
