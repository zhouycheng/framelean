use crate::{adaptation, backends::orientation::Rotation, capabilities};
use fll_contracts::*;
use serde_json::json;

pub const PLANNER: &str = "toolbox-6";

fn output_dimensions(v: &VideoFacts, max_height: Option<u32>) -> Option<(i32, i32)> {
    let (width, height) = Rotation::read(v)?.dimensions(*v.width.get()?, *v.height.get()?);
    if let Some(max) = max_height.and_then(|h| i32::try_from(h).ok())
        && height > max
    {
        return Some((
            (width as i64 * max as i64 / height as i64 / 2 * 2) as i32,
            max,
        ));
    }
    Some((width, height))
}
fn preset(id: &str) -> Option<(u8, &str)> {
    match id {
        "quality" => Some((18, "画质优先")),
        "balanced" | "h264_crf23" => Some((23, "均衡")),
        "small" => Some((28, "体积优先")),
        _ => None,
    }
}
fn video_options(media: &MediaFacts, intent: &Intent) -> Result<Choices> {
    let mut check = media.clone();
    check.facts_digest.clear();
    if media.schema_version != FACTS_VERSION
        || media.analyzer_version != crate::analysis::ANALYZER
        || digest(&check) != media.facts_digest
    {
        return Err(MediaError::new(
            "analysis_stale",
            "planning",
            "分析版本或摘要不匹配，请重新分析",
        ));
    }
    let caps = capabilities::snapshot();
    let mut compatible = media.clone();
    if intent.operation == "split" {
        compatible.chapter_count = 0;
        compatible.tracks.retain(|t| !t.chapter_track);
    }
    let mut metadata_warnings = Vec::new();
    let mut diagnostics = Vec::new();
    if intent.operation == "compress" {
        metadata_warnings = adaptation::losses(media);
        if intent.preservation == "preserve" {
            for warning in metadata_warnings.drain(..) {
                diagnostics.push(Diagnostic {
                    code: "metadata_loss_required".into(),
                    message: format!(
                        "严格保留无法完成压缩。{}。接受此损失可使用 --metadata compatible",
                        warning.message
                    ),
                    required_facts: vec![],
                });
            }
        }
        compatible
            .tracks
            .retain(|t| adaptation::auxiliary(t).is_none());
    }
    diagnostics.extend(adaptation::evaluate(&compatible, intent));
    let codec = media
        .tracks
        .iter()
        .find(|t| t.kind == "video")
        .and_then(|t| t.codec.get());
    let remux = (intent.operation == "convert"
        || intent.split.as_ref().is_some_and(|s| s.mode() == "fast"))
        && codec.is_some_and(|c| c == "h264");
    if !remux
        && caps.backend_versions["orientation"] != true
        && media
            .tracks
            .iter()
            .filter_map(|t| t.video.as_ref())
            .any(|v| Rotation::read(v).is_some_and(|r| r != Rotation::Upright))
    {
        diagnostics.push(Diagnostic {
            code: "orientation_unavailable".into(),
            message: "当前构建缺少视频方向滤镜".into(),
            required_facts: vec![],
        });
    }
    if !codec.is_some_and(|c| caps.video_decoders.contains(c))
        || (!remux && !caps.h264_encoder)
        || caps.output_containers.is_empty()
    {
        diagnostics.push(Diagnostic {
            code: "component_unavailable".into(),
            message: "当前构建缺少所需解码、编码或封装能力".into(),
            required_facts: vec![],
        });
    }
    if intent
        .max_height
        .is_some_and(|h| ![480, 720, 1080].contains(&h))
        || (intent.operation != "compress"
            && (intent.target_bytes.is_some() || intent.max_height.is_some()))
    {
        diagnostics.push(Diagnostic {
            code: "intent_unsupported".into(),
            message: "压缩尺寸上限仅支持 480/720/1080".into(),
            required_facts: vec![],
        });
    }
    if let Some(limit) = intent.target_bytes {
        let valid = media.size_budget.as_ref().is_some_and(|b| {
            b.video_duration_us > 0
                && limit > b.audio_bytes.saturating_add((limit / 50).max(65536))
                && (limit - b.audio_bytes - (limit / 50).max(65536)) as u128 * 8 * 1_000_000
                    / b.video_duration_us as u128
                    >= 1000
        });
        if !valid {
            diagnostics.push(Diagnostic {
                code: if media.size_budget.is_none() {
                    "needs_size_analysis"
                } else {
                    "size_budget_insufficient"
                }
                .into(),
                message: if media.size_budget.is_none() {
                    "请先分析视频的体积预算"
                } else {
                    "目标大小过小，保留音轨并计入封装开销后，剩余容量不足以编码视频。请提高大小上限。"
                }
                .into(),
                required_facts: vec!["size_budget".into()],
            });
        }
    }
    if let Some(v) = media.tracks.iter().find_map(|t| t.video.as_ref())
        && output_dimensions(v, intent.max_height).is_some_and(|(w, _)| w < 2)
    {
        diagnostics.push(Diagnostic {
            code: "dimensions_unsupported".into(),
            message: "缩放后宽度不足 2 像素".into(),
            required_facts: vec![],
        });
    }
    let presets = if intent.target_bytes.is_some() {
        vec![Preset {
            id: "target_size".into(),
            label: "目标体积".into(),
            aliases: vec![],
        }]
    } else if intent.operation == "convert"
        || intent.split.as_ref().is_some_and(|s| s.mode() == "fast")
    {
        vec![Preset {
            id: "auto".into(),
            label: "通用 H.264".into(),
            aliases: vec![],
        }]
    } else {
        ["balanced", "quality", "small"]
            .into_iter()
            .map(|id| Preset {
                id: id.into(),
                label: preset(id).unwrap().1.into(),
                aliases: if id == "balanced" {
                    vec!["h264_crf23".into()]
                } else {
                    vec![]
                },
            })
            .collect()
    };
    let mut available_choices = vec![];
    if diagnostics.is_empty() {
        for container in &caps.output_containers {
            if let Some(reason) = adaptation::output_diagnostic(&compatible, container) {
                diagnostics.push(reason);
                continue;
            }
            for p in &presets {
                available_choices.push(Selection {
                    preset: p.id.clone(),
                    container: container.clone(),
                });
            }
        }
    }
    Ok(Choices {
        metadata_warnings,
        context_digest: digest(&(
            media.facts_digest.clone(),
            caps.capability_digest,
            PLANNER,
            adaptation::RULES_VERSION,
            intent,
        )),
        default_selection: available_choices.first().cloned(),
        available_choices,
        presets,
        diagnostics,
    })
}
fn video_plan(media: &MediaFacts, intent: &Intent, selection: &Selection) -> Result<ExecutionPlan> {
    let selection = Selection {
        preset: if selection.preset == "h264_crf23" {
            "balanced".into()
        } else {
            selection.preset.clone()
        },
        container: selection.container.clone(),
    };
    let choices = options(media, intent)?;
    if !choices.available_choices.contains(&selection) {
        return Err(
            MediaError::new("no_viable_plan", "planning", "该配置没有完整可执行方案")
                .details(json!(choices)),
        );
    }
    let video = media.tracks.iter().find(|t| t.kind == "video").unwrap();
    let v = video.video.as_ref().unwrap();
    let remux = (intent.operation == "convert"
        || intent.split.as_ref().is_some_and(|s| s.mode() == "fast"))
        && video.codec.get().is_some_and(|c| c == "h264");
    let mut map = vec![StreamMap {
        input: video.index,
        output: 0,
        mode: if remux { "copy" } else { "transcode" }.into(),
        codec: "h264".into(),
    }];
    if let Some(a) = media.tracks.iter().find(|t| t.kind == "audio") {
        map.push(StreamMap {
            input: a.index,
            output: 1,
            mode: if intent.operation == "split" && !remux {
                "transcode_audio"
            } else {
                "copy"
            }
            .into(),
            codec: "aac".into(),
        });
    }
    let output = OutputSpec {
        muxer: if selection.container == "mkv" {
            "matroska"
        } else {
            "mp4"
        }
        .into(),
        extension: selection.container.clone(),
        container: selection.container.clone(),
    };
    let (width, height) = output_dimensions(v, intent.max_height).unwrap();
    let hdr = adaptation::hdr_mode(v, intent)
        .map_err(|message| MediaError::new("hdr_unavailable", "planning", message))?;
    let pixel_format = hdr.map_or(v.pixel_format.get().unwrap().as_str(), |mode| {
        mode.pixel_format()
    });
    let audio_bytes = media.size_budget.as_ref().map_or(0, |b| b.audio_bytes);
    let bitrate = intent.target_bytes.map(|limit| {
        let bytes = limit - audio_bytes - (limit / 50).max(65536);
        ((bytes as u128 * 8 * 1_000_000
            / media.size_budget.as_ref().unwrap().video_duration_us as u128)
            .min(i64::MAX as u128)) as i64
    });
    if bitrate.is_some_and(|b| b < 1000) {
        return Err(MediaError::new(
            "size_budget_insufficient",
            "planning",
            "视频预算不足 1 kbit/s",
        ));
    }
    let mut p = ExecutionPlan {
        metadata_warnings: choices.metadata_warnings,
        segment: None,
        schema_version: PLAN_VERSION,
        planner_version: PLANNER.into(),
        rules_version: adaptation::RULES_VERSION.into(),
        facts_digest: media.facts_digest.clone(),
        source_stamp: media.source_stamp.clone(),
        capability_digest: capabilities::snapshot().capability_digest,
        intent: intent.clone(),
        selection: selection.clone(),
        stream_map: map,
        steps: if remux {
            vec!["demux", "copy_streams", "mux"]
        } else {
            vec![
                "demux",
                "decode_video",
                "encode_video",
                if intent.operation == "split" {
                    "trim_and_encode_audio"
                } else {
                    "copy_audio_if_present"
                },
                "mux",
            ]
        }
        .into_iter()
        .map(str::to_owned)
        .collect(),
        parameters: if remux {
            ProcessingParameters::Remux {}
        } else {
            ProcessingParameters::Transcode {
                audio: if intent.operation == "split" {
                    media.tracks.iter().find_map(|t| t.audio.as_ref()).map(|a| {
                        AudioEncodingParameters {
                            encoder: "aac".into(),
                            codec: "aac".into(),
                            sample_rate: *a.sample_rate.get().unwrap(),
                            channels: *a.channels.get().unwrap(),
                            bits_per_sample: 0,
                            bitrate: if a.channels.get() == Some(&1) {
                                96_000
                            } else {
                                192_000
                            },
                        }
                    })
                } else {
                    None
                },
                video: EncodingParameters {
                    encoder: crate::backends::hardware::select(
                        intent.encoder.as_deref(),
                        "libx264",
                        pixel_format,
                    )?,
                    rate_control: if let Some(bitrate) = bitrate {
                        RateControl::TwoPass {
                            bitrate,
                            target_bytes: intent.target_bytes.unwrap(),
                            audio_bytes,
                            max_corrections: 1,
                        }
                    } else {
                        RateControl::Crf {
                            crf: preset(if selection.preset == "auto" {
                                "balanced"
                            } else {
                                &selection.preset
                            })
                            .unwrap()
                            .0,
                        }
                    },
                    preset: "medium".into(),
                    pixel_format: pixel_format.into(),
                    width,
                    height,
                },
            }
        },
        output,
        effects: vec![
            if intent.max_height.is_some() {
                "explicit_size_limit"
            } else {
                "preserve_display_size"
            },
            "preserve_relative_timing",
            if intent.operation == "split" && !remux {
                "reencode_audio"
            } else {
                "copy_audio"
            },
            if remux {
                "copy_video"
            } else {
                "reencode_video"
            },
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        validation: ValidationRules {
            duration_tolerance_us: 250_000,
            av_offset_tolerance_us: 50_000,
        },
        resource_hint: ResourceHint {
            max_threads: 2,
            output_bytes: intent.target_bytes,
            workspace_bytes: if intent.target_bytes.is_some() {
                media
                    .size_budget
                    .as_ref()
                    .unwrap()
                    .packet_count
                    .saturating_mul(
                        (width as u64)
                            .div_ceil(16)
                            .saturating_mul((height as u64).div_ceil(16))
                            .saturating_mul(2)
                            .saturating_add(1024),
                    )
            } else {
                0
            },
            work: if remux { "remux" } else { "video_transcode" }.into(),
        },
        plan_digest: String::new(),
    };
    if let Some(mode) = hdr {
        p.steps.insert(
            2,
            match mode {
                crate::hdr::Mode::Sdr => "tone_map_to_sdr",
                crate::hdr::Mode::Preserve => "preserve_hdr_base_layer",
            }
            .into(),
        );
    }
    if !p.metadata_warnings.is_empty() {
        p.effects.push("omit_auxiliary_metadata".into());
    }
    if !media.tracks.iter().any(|t| t.kind == "audio") {
        p.effects
            .retain(|effect| effect != "copy_audio" && effect != "reencode_audio");
    }
    if !remux && Rotation::read(v) != Some(Rotation::Upright) {
        p.steps.insert(2, "normalize_orientation".into());
        p.effects.push("normalize_orientation".into());
    }
    p.plan_digest = digest(&p);
    Ok(p)
}

pub(crate) fn options(media: &MediaFacts, intent: &Intent) -> Result<Choices> {
    let mut check = media.clone();
    check.facts_digest.clear();
    if media.schema_version != FACTS_VERSION || digest(&check) != media.facts_digest {
        return Err(MediaError::new(
            "analysis_stale",
            "planning",
            "需要重新分析媒体",
        ));
    }
    if !(intent.preservation == "preserve"
        || (intent.preservation == "compatible" && intent.operation == "compress"))
        || !matches!(intent.operation.as_str(), "compress" | "convert" | "split")
        || (intent.operation == "split") != intent.split.is_some()
        || ((intent.hdr.is_some() || intent.encoder.is_some())
            && (media.media_kind != "video" || intent.operation != "compress"))
        || !matches!(intent.hdr.as_deref(), None | Some("sdr" | "preserve"))
    {
        return Err(MediaError::new(
            "intent_unsupported",
            "planning",
            "处理目标无效",
        ));
    }
    if media.media_kind == "video" {
        if intent.operation == "split" {
            segments(media, intent)?;
        }
        let mut result = video_options(media, intent)?;
        if intent.operation == "split"
            && intent
                .split
                .as_ref()
                .is_some_and(|s| s.mode() == "accurate")
            && let Some(a) = media.tracks.iter().find_map(|t| t.audio.as_ref())
            && (!a.channels.get().is_some_and(|c| [1, 2].contains(c))
                || !a
                    .channel_layout
                    .get()
                    .is_some_and(|l| matches!(l.as_str(), "mono" | "stereo"))
                || a.sample_rate.get().is_none_or(|r| {
                    !crate::backends::audio::supported(
                        "aac",
                        *r,
                        *a.channels.get().unwrap_or(&0),
                        0,
                    )
                }))
        {
            result.available_choices.clear();
            result.default_selection = None;
            result.diagnostics.push(Diagnostic {
                code: "audio_format_unsupported".into(),
                message: "精确分段需要可保留采样率和布局的单/双声道 AAC".into(),
                required_facts: vec![],
            });
        }
        return Ok(result);
    }
    if intent.operation == "split" || intent.target_bytes.is_some() || intent.max_height.is_some() {
        return Err(MediaError::new(
            "intent_unsupported",
            "planning",
            "当前媒体不支持该分段、体积或尺寸目标",
        ));
    }
    let caps = capabilities::snapshot();
    let mut diagnostics = vec![];
    fn reject(diagnostics: &mut Vec<Diagnostic>, code: &str, message: &str) {
        diagnostics.push(Diagnostic {
            code: code.into(),
            message: message.into(),
            required_facts: vec![],
        });
    }
    let mut choices = vec![];
    let presets = [
        ("balanced", "均衡"),
        ("quality", "画质优先"),
        ("small", "体积优先"),
        ("lossless", "无损编码"),
        ("auto", "自动转换"),
    ]
    .into_iter()
    .map(|(id, label)| Preset {
        id: id.into(),
        label: label.into(),
        aliases: vec![],
    })
    .collect();
    if media.media_kind == "audio" {
        let a = media.tracks.first().and_then(|t| t.audio.as_ref());
        if media.tracks.len() != 1
            || a.is_none()
            || media.chapter_count != 0
            || media.program_count != 0
        {
            reject(
                &mut diagnostics,
                "audio_structure_unsupported",
                "需要单音轨且没有封面、章节或节目结构",
            );
        } else if let Some(a) = a {
            let t = &media.tracks[0];
            if !t
                .codec
                .get()
                .is_some_and(|c| caps.audio_decoders.contains(c))
                || !a.channels.get().is_some_and(|c| [1, 2].contains(c))
                || !a
                    .channel_layout
                    .get()
                    .is_some_and(|l| matches!(l.as_str(), "mono" | "stereo"))
                || a.sample_rate.get().is_none()
                || !t.side_data.is_empty()
            {
                reject(
                    &mut diagnostics,
                    "audio_format_unsupported",
                    "音频编码、声道或附加信息没有完整处理链",
                );
            }
            if t.language.is_some() || t.disposition & !1 != 0 || !t.metadata.is_empty() {
                reject(
                    &mut diagnostics,
                    "audio_metadata_unsupported",
                    "音轨附加信息没有完整跨容器保留链",
                );
            }
            if media.duration_us.get().is_none_or(|d| *d <= 0) {
                reject(&mut diagnostics, "needs_analysis", "需要有效音频时长");
            }
        }
        if diagnostics.is_empty() {
            for container in ["m4a", "mp3", "flac", "wav"] {
                let (encoder, _, _, bits) = audio_parameters(media, container, "balanced")?;
                if !caps.audio_encoders.contains(&encoder)
                    || !crate::backends::audio::supported(
                        &encoder,
                        *a.unwrap().sample_rate.get().unwrap(),
                        *a.unwrap().channels.get().unwrap(),
                        bits,
                    )
                {
                    continue;
                }
                let allowed = match container {
                    "wav" => [
                        "title",
                        "artist",
                        "album",
                        "date",
                        "genre",
                        "comment",
                        "copyright",
                        "track",
                    ]
                    .as_slice(),
                    _ => [
                        "title",
                        "artist",
                        "album",
                        "date",
                        "genre",
                        "comment",
                        "copyright",
                        "track",
                        "disc",
                        "album_artist",
                        "composer",
                    ]
                    .as_slice(),
                };
                if media
                    .metadata
                    .keys()
                    .any(|k| !allowed.contains(&k.as_str()))
                {
                    continue;
                }
                for preset in if intent.operation == "convert" {
                    vec!["auto"]
                } else if ["flac", "wav"].contains(&container) {
                    vec!["lossless"]
                } else {
                    vec!["balanced", "quality", "small"]
                } {
                    choices.push(Selection {
                        preset: preset.into(),
                        container: container.into(),
                    });
                }
            }
        }
    } else if media.media_kind == "image" {
        let image = media
            .image
            .as_ref()
            .ok_or_else(|| MediaError::new("needs_analysis", "planning", "缺少图片分析"))?;
        let video = media.tracks.first().and_then(|t| t.video.as_ref());
        if image.animated {
            reject(
                &mut diagnostics,
                "animation_unsupported",
                "当前仅支持静态图片",
            );
        }
        if !image.unsupported_metadata.is_empty() {
            reject(
                &mut diagnostics,
                "image_metadata_unsupported",
                "图片附加信息没有完整保留链",
            );
        }
        if media.tracks.len() != 1 || video.is_none_or(|v| v.bit_depth.get() != Some(&8)) {
            reject(
                &mut diagnostics,
                "image_format_unsupported",
                "需要单张 8-bit 灰度或 RGB 图片",
            );
        }
        if !media
            .tracks
            .first()
            .and_then(|t| t.codec.get())
            .is_some_and(|c| caps.image_decoders.contains(c))
        {
            reject(&mut diagnostics, "component_unavailable", "缺少图片解码器");
        }
        if diagnostics.is_empty() {
            for (container, encoder) in [("webp", "libwebp"), ("png", "png"), ("jpeg", "mjpeg")] {
                if container == "webp"
                    && video.is_some_and(|v| {
                        v.width.get().is_some_and(|w| *w > 16383)
                            || v.height.get().is_some_and(|h| *h > 16383)
                    })
                {
                    continue;
                }
                if !caps.image_encoders.iter().any(|e| e == encoder)
                    || (container == "jpeg" && image.alpha)
                {
                    continue;
                }
                for preset in if intent.operation == "convert" {
                    vec!["auto"]
                } else if container == "png" {
                    vec!["lossless"]
                } else if container == "webp" {
                    vec!["balanced", "quality", "small", "lossless"]
                } else {
                    vec!["balanced", "quality", "small"]
                } {
                    choices.push(Selection {
                        preset: preset.into(),
                        container: container.into(),
                    });
                }
            }
        }
    } else {
        reject(&mut diagnostics, "media_unsupported", "未知媒体类型");
    }
    if choices.is_empty() && diagnostics.is_empty() {
        reject(
            &mut diagnostics,
            "no_viable_plan",
            "当前构建或元数据没有可保留的输出方案",
        );
    }
    Ok(Choices {
        metadata_warnings: vec![],
        context_digest: digest(&(media.facts_digest.clone(), caps.capability_digest, intent)),
        default_selection: choices.first().cloned(),
        available_choices: choices,
        presets,
        diagnostics,
    })
}

pub(crate) fn audio_parameters(
    media: &MediaFacts,
    container: &str,
    preset: &str,
) -> Result<(String, String, i64, i32)> {
    let audio = media
        .tracks
        .iter()
        .find_map(|t| t.audio.as_ref())
        .ok_or_else(|| MediaError::new("audio_required", "planning", "缺少音轨"))?;
    let lossless = media
        .tracks
        .first()
        .and_then(|t| t.codec.get())
        .is_some_and(|c| c == "flac" || c.starts_with("pcm_"));
    let bits = if lossless {
        *audio.bits_per_sample.get().unwrap_or(&24)
    } else {
        24
    };
    if ![16, 24].contains(&bits) {
        return Err(MediaError::new(
            "audio_depth_unsupported",
            "planning",
            "无损链仅支持 16/24-bit PCM",
        ));
    }
    let bitrate = match preset {
        "quality" => 256_000,
        "small" => 128_000,
        _ => 192_000,
    } / if audio.channels.get() == Some(&1) {
        2
    } else {
        1
    };
    Ok(match container {
        "wav" => (format!("pcm_s{bits}le"), format!("pcm_s{bits}le"), 0, bits),
        "flac" => ("flac".into(), "flac".into(), 0, bits),
        "mp3" => ("libmp3lame".into(), "mp3".into(), bitrate, 0),
        "m4a" => ("aac".into(), "aac".into(), bitrate, 0),
        _ => {
            return Err(MediaError::new(
                "invalid_format",
                "planning",
                "音频目标格式无效",
            ));
        }
    })
}

pub(crate) fn plan_set(
    media: &MediaFacts,
    intent: &Intent,
    selection: &Selection,
) -> Result<PlanSet> {
    let choices = options(media, intent)?;
    let selection = Selection {
        preset: if selection.preset == "h264_crf23" {
            "balanced".into()
        } else {
            selection.preset.clone()
        },
        container: selection.container.clone(),
    };
    if !choices.available_choices.contains(&selection) {
        return Err(
            MediaError::new("no_viable_plan", "planning", "该配置没有完整执行方案")
                .details(json!(choices)),
        );
    }
    let mut plans = if media.media_kind == "video" {
        let base = video_plan(media, intent, &selection)?;
        if intent.operation == "split" {
            segments(media, intent)?
                .into_iter()
                .map(|segment| {
                    let mut p = base.clone();
                    p.segment = Some(segment);
                    p
                })
                .collect()
        } else {
            vec![base]
        }
    } else {
        let (parameters, codec, muxer, extension, steps, effects) = if media.media_kind == "audio" {
            let (encoder, codec, bitrate, bits) =
                audio_parameters(media, &selection.container, &selection.preset)?;
            let a = media.tracks[0].audio.as_ref().unwrap();
            (
                ProcessingParameters::Audio {
                    audio: AudioEncodingParameters {
                        encoder,
                        codec: codec.clone(),
                        sample_rate: *a.sample_rate.get().unwrap(),
                        channels: *a.channels.get().unwrap(),
                        bits_per_sample: bits,
                        bitrate,
                    },
                },
                codec,
                if selection.container == "m4a" {
                    "ipod"
                } else {
                    selection.container.as_str()
                },
                selection.container.as_str(),
                vec![
                    "decode_audio",
                    "convert_sample_format",
                    "encode_audio",
                    "mux",
                ],
                vec![
                    if bitrate == 0 {
                        "lossless_encoding"
                    } else {
                        "lossy_encoding"
                    },
                    "preserve_sample_rate_and_layout",
                    "preserve_metadata",
                ],
            )
        } else {
            let encoder = match selection.container.as_str() {
                "jpeg" => "mjpeg",
                "webp" => "libwebp",
                _ => "png",
            };
            let lossless = selection.container == "png" || selection.preset == "lossless";
            let quality = if selection.container == "jpeg" {
                match selection.preset.as_str() {
                    "quality" => 2,
                    "small" => 8,
                    _ => 4,
                }
            } else {
                match selection.preset.as_str() {
                    "quality" => 90,
                    "small" => 65,
                    _ => 80,
                }
            };
            (
                ProcessingParameters::Image {
                    encoder: encoder.into(),
                    quality,
                    lossless,
                },
                if encoder == "libwebp" {
                    "webp"
                } else {
                    encoder
                }
                .into(),
                "image2",
                if selection.container == "jpeg" {
                    "jpg"
                } else {
                    selection.container.as_str()
                },
                vec!["decode_image", "encode_image", "preserve_metadata"],
                vec![
                    if lossless {
                        "lossless_pixels"
                    } else {
                        "lossy_encoding"
                    },
                    "preserve_alpha_orientation_and_metadata",
                ],
            )
        };
        vec![ExecutionPlan {
            metadata_warnings: vec![],
            segment: None,
            schema_version: PLAN_VERSION,
            planner_version: PLANNER.into(),
            rules_version: adaptation::RULES_VERSION.into(),
            facts_digest: media.facts_digest.clone(),
            source_stamp: media.source_stamp.clone(),
            capability_digest: capabilities::snapshot().capability_digest,
            intent: intent.clone(),
            selection: selection.clone(),
            stream_map: vec![StreamMap {
                input: 0,
                output: 0,
                mode: "transcode".into(),
                codec,
            }],
            steps: steps.into_iter().map(str::to_owned).collect(),
            parameters,
            output: OutputSpec {
                container: selection.container.clone(),
                muxer: muxer.into(),
                extension: extension.into(),
            },
            effects: effects.into_iter().map(str::to_owned).collect(),
            validation: ValidationRules {
                duration_tolerance_us: 50_000,
                av_offset_tolerance_us: 50_000,
            },
            resource_hint: ResourceHint {
                max_threads: 2,
                output_bytes: None,
                workspace_bytes: 0,
                work: media.media_kind.clone(),
            },
            plan_digest: String::new(),
        }]
    };
    for p in &mut plans {
        p.plan_digest.clear();
        p.plan_digest = digest(p);
    }
    let mut set = PlanSet {
        intent: intent.clone(),
        selection,
        plans,
        plan_set_digest: String::new(),
    };
    set.plan_set_digest = digest(&set);
    Ok(set)
}

fn segments(media: &MediaFacts, intent: &Intent) -> Result<Vec<Segment>> {
    let invalid = |m: &str| MediaError::new("invalid_split", "planning", m);
    let rule = intent
        .split
        .as_ref()
        .ok_or_else(|| invalid("缺少分段规则"))?;
    if !matches!(rule.mode(), "accurate" | "fast") {
        return Err(invalid("分段模式需要 accurate 或 fast"));
    }
    let index = media.split_index.as_ref().ok_or_else(|| {
        MediaError::new("needs_split_analysis", "planning", "需要 split 分析档位")
    })?;
    let duration = *media
        .duration_us
        .get()
        .ok_or_else(|| invalid("需要有效时长"))?;
    let mut ranges = vec![];
    match rule {
        SplitRule::Duration { duration_us, .. } => {
            if *duration_us <= 0 || duration <= 0 || (1 + (duration - 1) / duration_us) > 100 {
                return Err(invalid("时长必须为正且分段总数不超过 100"));
            }
            let mut start = 0;
            while start < duration {
                let end = start.saturating_add(*duration_us).min(duration);
                ranges.push((
                    TimeRange {
                        start_us: start,
                        end_us: end,
                    },
                    None,
                ));
                start = end;
            }
        }
        SplitRule::Ranges { ranges: r, .. } => {
            ranges = r.iter().cloned().map(|r| (r, None)).collect()
        }
        SplitRule::Chapters { .. } => {
            ranges = media
                .chapters
                .iter()
                .map(|c| {
                    (
                        TimeRange {
                            start_us: c.start_us,
                            end_us: c.end_us,
                        },
                        c.metadata.get("title").cloned(),
                    )
                })
                .collect()
        }
    }
    if ranges.is_empty() || ranges.len() > 100 {
        return Err(invalid("需要 1–100 个有效区间或章节"));
    }
    let fast = rule.mode() == "fast";
    if fast
        && media
            .tracks
            .iter()
            .find(|t| t.kind == "video")
            .and_then(|t| t.codec.get())
            .is_none_or(|c| c != "h264")
    {
        return Err(invalid("快速分段需要 H.264 独立解码边界"));
    }
    let snap = |t: i64| -> Result<i64> {
        if !fast || t == duration {
            return Ok(t);
        }
        index
            .keyframes_us
            .iter()
            .copied()
            .chain(std::iter::once(duration))
            .min_by_key(|k| (((*k as i128) - (t as i128)).abs(), *k))
            .ok_or_else(|| invalid("没有可验证的独立关键帧"))
    };
    ranges
        .into_iter()
        .enumerate()
        .map(|(i, (requested, title))| {
            if requested.start_us < 0
                || requested.end_us > duration
                || requested.end_us <= requested.start_us
            {
                return Err(invalid("分段范围必须位于媒体时间线内"));
            }
            let actual = TimeRange {
                start_us: snap(requested.start_us)?,
                end_us: snap(requested.end_us)?,
            };
            if actual.end_us <= actual.start_us {
                return Err(invalid("关键帧对齐后区间为空"));
            }
            Ok(Segment {
                index: i as u32 + 1,
                requested,
                actual,
                title,
            })
        })
        .collect()
}
