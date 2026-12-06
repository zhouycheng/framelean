use crate::{
    Operation,
    backends::libav::{Input, streams},
    source,
};
use fll_contracts::*;
use rusty_ffmpeg::ffi as av;
use std::{ffi::CStr, path::Path, ptr};
pub const ANALYZER: &str = "media-8";
// libav uses a zero numerator for an unspecified sample aspect ratio.
pub(crate) const UNSPECIFIED_SAR: Rational = Rational { num: 0, den: 1 };
unsafe fn name(p: *const std::ffi::c_char) -> Fact<String> {
    if p.is_null() {
        Fact::unknown("not reported")
    } else {
        let name = unsafe { CStr::from_ptr(p) }.to_string_lossy();
        if matches!(name.as_ref(), "unknown" | "unspecified") {
            Fact::unknown("not reported")
        } else {
            Fact::known(name.into_owned())
        }
    }
}
fn rational(r: av::AVRational) -> Fact<Rational> {
    if r.num > 0 && r.den > 0 {
        Fact::known(Rational {
            num: r.num,
            den: r.den,
        })
    } else {
        Fact::unknown("not reported")
    }
}
fn positive(n: i32) -> Fact<i32> {
    if n > 0 {
        Fact::known(n)
    } else {
        Fact::unknown("not reported")
    }
}
unsafe fn timestamp(n: i64, time: av::AVRational) -> Fact<i64> {
    if n == av::AV_NOPTS_VALUE || time.den <= 0 {
        Fact::unknown("not reported")
    } else {
        Fact::known(unsafe {
            av::av_rescale_q(
                n,
                time,
                av::AVRational {
                    num: 1,
                    den: 1_000_000,
                },
            )
        })
    }
}
// Native MOV times and mdta can express the same second with different precision.
pub(crate) fn same_creation_time(value: &str, expected: &str) -> bool {
    fn utc(s: &str) -> Option<&str> {
        s.strip_suffix(".000000Z").or_else(|| s.strip_suffix('Z'))
    }
    value
        .split(';')
        .all(|part| part == expected || utc(part).is_some_and(|time| Some(time) == utc(expected)))
}

pub(crate) unsafe fn metadata(
    dict: *const av::AVDictionary,
) -> std::collections::BTreeMap<String, String> {
    let mut result = std::collections::BTreeMap::new();
    let mut entry = ptr::null();
    loop {
        entry =
            unsafe { av::av_dict_get(dict, c"".as_ptr(), entry, av::AV_DICT_IGNORE_SUFFIX as i32) };
        if entry.is_null() {
            break;
        }
        let key = unsafe { CStr::from_ptr((*entry).key) }
            .to_string_lossy()
            .to_lowercase();
        if ![
            "encoder",
            "major_brand",
            "minor_version",
            "compatible_brands",
            "duration",
            "vendor_id",
            "handler_name",
            "language",
        ]
        .contains(&key.as_str())
        {
            result.insert(
                key,
                unsafe { CStr::from_ptr((*entry).value) }
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    result
}
pub(crate) fn inspect(input: &Input, stamp: SourceStamp) -> MediaFacts {
    unsafe {
        let context = &*input.0;
        let tracks = streams(input)
            .iter()
            .enumerate()
            .map(|(index, &s)| {
                let stream = &*s;
                let p = &*stream.codecpar;
                let kind = match p.codec_type {
                    av::AVMEDIA_TYPE_VIDEO => "video",
                    av::AVMEDIA_TYPE_AUDIO => "audio",
                    av::AVMEDIA_TYPE_SUBTITLE => "subtitle",
                    av::AVMEDIA_TYPE_ATTACHMENT => "attachment",
                    av::AVMEDIA_TYPE_DATA => "data",
                    _ => "unknown",
                }
                .to_string();
                let video = if p.codec_type == av::AVMEDIA_TYPE_VIDEO {
                    let side = av::av_packet_side_data_get(
                        p.coded_side_data,
                        p.nb_coded_side_data,
                        av::AV_PKT_DATA_DISPLAYMATRIX,
                    );
                    let matrix = if side.is_null() {
                        Fact::known(Vec::new())
                    } else if (*side).size == 36 && !(*side).data.is_null() {
                        Fact::known(
                            std::slice::from_raw_parts((*side).data.cast::<i32>(), 9).to_vec(),
                        )
                    } else {
                        Fact::unknown("invalid display matrix")
                    };
                    let rotation =
                        av::av_dict_get(stream.metadata, c"rotate".as_ptr(), ptr::null(), 0);
                    let descriptor = av::av_pix_fmt_desc_get(p.format);
                    Some(VideoFacts {
                        width: positive(p.width),
                        height: positive(p.height),
                        pixel_format: name(av::av_get_pix_fmt_name(p.format)),
                        bit_depth: if descriptor.is_null() {
                            Fact::unknown("pixel format unknown")
                        } else {
                            Fact::known((*descriptor).comp[0].depth)
                        },
                        sample_aspect_ratio: if stream.sample_aspect_ratio.num == 0
                            && p.sample_aspect_ratio.num == 0
                        {
                            Fact::known(UNSPECIFIED_SAR)
                        } else {
                            rational(av::av_guess_sample_aspect_ratio(
                                input.0,
                                s,
                                ptr::null_mut(),
                            ))
                        },
                        frame_rate: rational(av::av_guess_frame_rate(input.0, s, ptr::null_mut())),
                        display_matrix: matrix,
                        rotate_tag: if rotation.is_null() {
                            None
                        } else {
                            Some(
                                CStr::from_ptr((*rotation).value)
                                    .to_string_lossy()
                                    .into_owned(),
                            )
                        },
                        color: ColorFacts {
                            primaries: name(av::av_color_primaries_name(p.color_primaries)),
                            transfer: name(av::av_color_transfer_name(p.color_trc)),
                            space: name(av::av_color_space_name(p.color_space)),
                            range: name(av::av_color_range_name(p.color_range)),
                        },
                    })
                } else {
                    None
                };
                TrackFacts {
                    chapter_track: context.nb_chapters > 0
                        && p.codec_type == av::AVMEDIA_TYPE_DATA
                        && p.codec_id == av::AV_CODEC_ID_BIN_DATA
                        && p.codec_tag == u32::from_le_bytes(*b"text")
                        && stream.discard == av::AVDISCARD_ALL,
                    index: index as u32,
                    kind,
                    codec: if p.codec_type == av::AVMEDIA_TYPE_DATA
                        && [*b"mebx", *b"mett", *b"tmcd"].contains(&p.codec_tag.to_le_bytes())
                    {
                        Fact::known(
                            String::from_utf8_lossy(&p.codec_tag.to_le_bytes()).into_owned(),
                        )
                    } else {
                        name(av::avcodec_get_name(p.codec_id))
                    },
                    profile: name(av::avcodec_profile_name(p.codec_id, p.profile)),
                    time_base: rational(stream.time_base),
                    start_time_us: timestamp(stream.start_time, stream.time_base),
                    duration_us: timestamp(stream.duration, stream.time_base),
                    video,
                    audio: if p.codec_type == av::AVMEDIA_TYPE_AUDIO {
                        Some(AudioFacts {
                            sample_rate: positive(p.sample_rate),
                            channels: positive(p.ch_layout.nb_channels),
                            channel_layout: if p.ch_layout.order == av::AV_CHANNEL_ORDER_UNSPEC
                                && [1, 2].contains(&p.ch_layout.nb_channels)
                            {
                                Fact::known(
                                    if p.ch_layout.nb_channels == 1 {
                                        "mono"
                                    } else {
                                        "stereo"
                                    }
                                    .into(),
                                )
                            } else {
                                let mut b = [0i8; 128];
                                if av::av_channel_layout_describe(
                                    &p.ch_layout,
                                    b.as_mut_ptr(),
                                    b.len(),
                                ) >= 0
                                {
                                    Fact::known(
                                        CStr::from_ptr(b.as_ptr()).to_string_lossy().into_owned(),
                                    )
                                } else {
                                    Fact::unknown("channel layout unknown")
                                }
                            },
                            bits_per_sample: positive(
                                p.bits_per_raw_sample
                                    .max(av::av_get_bits_per_sample(p.codec_id)),
                            ),
                        })
                    } else {
                        None
                    },
                    language: {
                        let entry =
                            av::av_dict_get(stream.metadata, c"language".as_ptr(), ptr::null(), 0);
                        if entry.is_null() {
                            None
                        } else {
                            let value = CStr::from_ptr((*entry).value)
                                .to_string_lossy()
                                .into_owned();
                            if value == "und" || value.is_empty() {
                                None
                            } else {
                                Some(value)
                            }
                        }
                    },
                    disposition: stream.disposition,
                    metadata: {
                        let mut tags = metadata(stream.metadata);
                        if p.codec_type == av::AVMEDIA_TYPE_VIDEO {
                            tags.remove("rotate"); // Validated as display geometry.
                        }
                        tags
                    },
                    side_data: (0..p.nb_coded_side_data)
                        .map(|i| {
                            let data = &*p.coded_side_data.add(i as usize);
                            let value = av::av_packet_side_data_name(data.type_);
                            if value.is_null() {
                                format!("unknown:{}", data.type_)
                            } else {
                                CStr::from_ptr(value).to_string_lossy().into_owned()
                            }
                        })
                        .collect(),
                }
            })
            .collect::<Vec<_>>();
        let container = CStr::from_ptr((*context.iformat).name)
            .to_string_lossy()
            .into_owned();
        let image = container.split(',').any(|c| {
            matches!(
                c,
                "jpeg_pipe" | "png_pipe" | "webp_pipe" | "image2" | "apng"
            )
        });
        let timeline_start_us = if context.start_time != av::AV_NOPTS_VALUE {
            context.start_time
        } else {
            tracks
                .iter()
                .filter_map(|t| t.start_time_us.get().copied())
                .min()
                .unwrap_or(0)
        };
        let mut facts = MediaFacts {
            media_kind: if image {
                "image"
            } else if tracks.iter().any(|t| t.kind == "video") {
                "video"
            } else {
                "audio"
            }
            .into(),
            timeline_start_us,
            metadata: metadata(context.metadata),
            image: None,
            advice: None,
            split_index: None,
            chapters: (0..context.nb_chapters)
                .map(|i| {
                    let c = &**context.chapters.add(i as usize);
                    Chapter {
                        start_us: *timestamp(c.start, c.time_base).get().unwrap_or(&-1)
                            - timeline_start_us,
                        end_us: *timestamp(c.end, c.time_base).get().unwrap_or(&-1)
                            - timeline_start_us,
                        metadata: metadata(c.metadata),
                    }
                })
                .collect(),
            size_budget: None,
            schema_version: FACTS_VERSION,
            analyzer_version: ANALYZER.into(),
            source_stamp: stamp,
            read_status: "probed".into(),
            container: CStr::from_ptr((*context.iformat).name)
                .to_string_lossy()
                .into_owned(),
            duration_us: if context.duration > 0 {
                Fact::known(context.duration)
            } else {
                Fact::unknown("duration not reported")
            },
            tracks,
            chapter_count: context.nb_chapters,
            program_count: context.nb_programs,
            warnings: vec![],
            facts_digest: String::new(),
        };
        if facts.media_kind != "image" && facts.duration_us.get().is_none() {
            facts.read_status = "partial".into();
            facts.warnings.push("duration_unknown".into());
        }
        facts.facts_digest = digest(&facts);
        facts
    }
}
pub(crate) fn analyze_output(path: &str, generated_vt: bool, op: &Operation) -> Result<MediaFacts> {
    analyze(path, None, "basic", op, generated_vt)
}
pub(crate) fn analyze_profile(
    path: &str,
    cached: Option<&MediaFacts>,
    profile: &str,
    op: &Operation,
) -> Result<MediaFacts> {
    analyze(path, cached, profile, op, false)
}
fn analyze(
    path: &str,
    cached: Option<&MediaFacts>,
    profile: &str,
    op: &Operation,
    generated_vt: bool,
) -> Result<MediaFacts> {
    op.check()?;
    let before = source::stamp(Path::new(path))?;
    let advice = matches!(profile, "advice" | "advice_ai");
    if let Some(c) = cached
        && !advice
        && (profile != "size_budget" || c.size_budget.is_some())
        && (profile != "split" || c.split_index.is_some())
        && c.source_stamp == before
        && c.schema_version == FACTS_VERSION
        && c.analyzer_version == ANALYZER
    {
        let mut verified = c.clone();
        verified.facts_digest.clear();
        if digest(&verified) == c.facts_digest {
            return Ok(c.clone());
        }
    }
    crate::backends::image::preflight(path)
        .map_err(|e| MediaError::new("media_unreadable", "analysis", e))?;
    let input =
        Input::open(path, op).map_err(|e| MediaError::new("media_unreadable", "analysis", e))?;
    op.check()?;
    let mut facts = inspect(&input, before.clone());
    if facts.media_kind == "video" {
        crate::hdr::scan_metadata(path, &mut facts, op, generated_vt)?;
    }
    if facts.media_kind == "image" {
        facts.image = Some(
            crate::backends::image::inspect(path, &facts, op)
                .map_err(|e| MediaError::new("image_invalid", "analysis", e))?,
        );
    }
    if advice {
        let decoded = Input::open(path, op)
            .map_err(|e| MediaError::new("media_unreadable", "analysis", e))?;
        facts.advice = Some(crate::backends::advice::analyze(
            &decoded,
            &facts,
            profile == "advice_ai",
            op,
        )?);
    }
    if profile == "split" || advice {
        op.progress("scanning", None, None);
        facts.split_index = Some(
            crate::backends::libav::scan_split(&input, &facts, op)
                .map_err(|e| MediaError::new("split_analysis_failed", "analysis", e))?,
        );
    }
    if profile == "size_budget" {
        op.progress("scanning", None, None);
        facts.size_budget = Some(
            crate::backends::libav::scan_budget(&input, op)
                .map_err(|e| MediaError::new("budget_analysis_failed", "analysis", e))?,
        );
        facts.facts_digest.clear();
        facts.facts_digest = digest(&facts);
    }
    facts.facts_digest.clear();
    facts.facts_digest = digest(&facts);
    if source::stamp(Path::new(path))? != before {
        return Err(MediaError::new(
            "source_changed",
            "analysis",
            "分析期间源文件变化",
        ));
    }
    Ok(facts)
}
