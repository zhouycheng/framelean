use crate::backends::orientation::Rotation;
use fll_contracts::*;
use serde_json::json;

// MP4 loci writes longitude with three integer digits, even for shorter mdta values.
fn padded_longitude(input: &str) -> Option<String> {
    let (coords, _) = input.split_once('/')?;
    let (lat, lon) = coords.split_at_checked(8)?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    let (degrees, fraction) = lat.strip_prefix(['+', '-'])?.split_once('.')?;
    if degrees.len() != 2
        || !digits(degrees)
        || !digits(fraction)
        || degrees > "90"
        || (degrees == "90" && fraction != "0000")
    {
        return None;
    }
    let (whole, rest) = lon.strip_prefix(['+', '-'])?.split_once('.')?;
    let (decimal, altitude) = rest.split_at_checked(4)?;
    if !(1..=2).contains(&whole.len()) || !digits(whole) || !digits(decimal) {
        return None;
    }
    if !altitude.is_empty() {
        let metres = altitude.strip_prefix(['+', '-'])?;
        if !metres
            .split_once('.')
            .map_or_else(|| digits(metres), |(a, b)| digits(a) && digits(b))
        {
            return None;
        }
    }
    let mut padded = input.to_owned();
    padded.insert_str(9, if whole.len() == 1 { "00" } else { "0" });
    Some(padded)
}

fn verify_tags(
    scope: &str,
    mp4_container: bool,
    input: &std::collections::BTreeMap<String, String>,
    output: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    if let Some((key, _)) = input.iter().find(|(k, v)| {
        !output.get(*k).is_some_and(|value| {
            value == *v
                || (*k == "creation_time" && crate::analysis::same_creation_time(v, value))
                || (mp4_container
                    && matches!(k.as_str(), "location" | "location-eng")
                    && padded_longitude(v).as_ref() == Some(value))
        })
    }) {
        return Err(MediaError::new(
            "metadata_loss_required",
            "validating",
            format!("{scope}的 {key} 标签未完整保留，已阻止发布，请保留原片或尝试其他封装"),
        ));
    }
    Ok(())
}

pub(crate) fn validate(
    input: &MediaFacts,
    output: &MediaFacts,
    plan: &ExecutionPlan,
) -> Result<ValidationReport> {
    if input.media_kind != "video" {
        return validate_media(input, output, plan);
    }
    let mut adjusted = input.clone();
    if let Some(segment) = &plan.segment {
        adjusted.duration_us = Fact::known(segment.actual.end_us - segment.actual.start_us);
        adjusted.chapter_count = 0;
        adjusted.chapters.clear();
        for t in &mut adjusted.tracks {
            if let Some(start) = t.start_time_us.get().copied() {
                t.start_time_us =
                    Fact::known((start - input.timeline_start_us - segment.actual.start_us).max(0));
            }
        }
    }
    let input = &adjusted;
    let mut checks = Vec::new();
    let mut check =
        |rule: &str, passed: bool, expected: serde_json::Value, actual: serde_json::Value| {
            checks.push(ValidationCheck {
                rule: rule.into(),
                passed,
                expected,
                actual,
            })
        };
    check(
        "container",
        output.container.split(',').any(|c| c == plan.output.muxer),
        json!(plan.output.muxer),
        json!(output.container),
    );
    check(
        "extra_structures",
        output.chapter_count == input.chapter_count && output.program_count == input.program_count,
        json!([input.chapter_count, input.program_count]),
        json!([output.chapter_count, output.program_count]),
    );
    check(
        "track_count",
        output.tracks.len() == plan.stream_map.len(),
        json!(plan.stream_map.len()),
        json!(output.tracks.len()),
    );
    if plan.intent.operation == "compress" {
        let losses = crate::adaptation::losses(input);
        check(
            "metadata_policy",
            (losses.is_empty() || plan.intent.preservation == "compatible")
                && losses == plan.metadata_warnings
                && input.tracks.iter().all(|track| {
                    plan.stream_map.iter().any(|m| m.input == track.index)
                        == crate::adaptation::auxiliary(track).is_none()
                }),
            json!(losses),
            json!(plan.metadata_warnings),
        );
        verify_tags(
            "容器",
            plan.output.muxer == "mp4",
            &input.metadata,
            &output.metadata,
        )?;
    }
    let duration_ok = match (input.duration_us.get(), output.duration_us.get()) {
        (Some(a), Some(b)) => (*a - *b).abs() <= plan.validation.duration_tolerance_us,
        _ => false,
    };
    check(
        "duration",
        duration_ok,
        json!({"duration_us":input.duration_us,"tolerance_us":plan.validation.duration_tolerance_us}),
        json!(output.duration_us),
    );
    let input_video = input.tracks.iter().find(|t| t.kind == "video");
    let output_video = output.tracks.iter().find(|t| t.kind == "video");
    for m in &plan.stream_map {
        let a = input.tracks.iter().find(|t| t.index == m.input);
        let b = output.tracks.iter().find(|t| t.index == m.output);
        check(
            "stream_mapping",
            a.zip(b)
                .is_some_and(|(a, b)| a.kind == b.kind && b.codec.get() == Some(&m.codec)),
            json!(m),
            json!(b),
        );
        if let (Some(a), Some(b)) = (a, b) {
            if plan.intent.operation == "compress" {
                verify_tags(
                    &format!("轨道 #{}", a.index),
                    false,
                    &a.metadata,
                    &b.metadata,
                )?;
            }
            check(
                "track_semantics",
                a.language == b.language && (a.disposition & !1) == (b.disposition & !1),
                json!([a.language, a.disposition & !1]),
                json!([b.language, b.disposition & !1]),
            );
            if let (Some(av), Some(bv)) = (&a.video, &b.video) {
                check(
                    "display_size",
                    match &plan.parameters {
                        ProcessingParameters::Transcode { video, .. } => {
                            bv.width.get() == Some(&video.width)
                                && bv.height.get() == Some(&video.height)
                        }
                        _ => av.width == bv.width && av.height == bv.height,
                    } && av.sample_aspect_ratio == bv.sample_aspect_ratio,
                    match &plan.parameters {
                        ProcessingParameters::Transcode { video, .. } => json!([
                            Fact::known(video.width),
                            Fact::known(video.height),
                            av.sample_aspect_ratio
                        ]),
                        _ => json!([av.width, av.height, av.sample_aspect_ratio]),
                    },
                    json!([bv.width, bv.height, bv.sample_aspect_ratio]),
                );
                let mut expected = av.clone();
                if let ProcessingParameters::Transcode { video, .. } = &plan.parameters {
                    expected.pixel_format = Fact::known(video.pixel_format.clone());
                    expected.display_matrix = Fact::known(vec![]);
                    expected.rotate_tag = None;
                    if let Some(mode) =
                        crate::adaptation::hdr_mode(av, &plan.intent).map_err(|message| {
                            MediaError::new("hdr_unavailable", "validating", message)
                        })?
                    {
                        expected.color = mode.color(av);
                        expected.bit_depth =
                            Fact::known(if mode == crate::hdr::Mode::Sdr { 8 } else { 10 });
                        check(
                            "hdr_metadata",
                            !b.side_data.iter().any(|s| crate::hdr::handled_side_data(s)),
                            json!([]),
                            json!(b.side_data),
                        );
                    }
                }
                check(
                    "pixel_format",
                    bv.pixel_format == expected.pixel_format && bv.bit_depth == expected.bit_depth,
                    json!([expected.pixel_format, expected.bit_depth]),
                    json!([bv.pixel_format, bv.bit_depth]),
                );
                // Matroska stores the rotation angle without QuickTime's origin offset.
                let orientation_ok = if matches!(plan.parameters, ProcessingParameters::Remux {}) {
                    Rotation::read(av).is_some_and(|r| Some(r) == Rotation::read(bv))
                } else {
                    bv.display_matrix.get().is_some_and(Vec::is_empty) && bv.rotate_tag.is_none()
                };
                check(
                    "color_and_orientation",
                    expected.color == bv.color && orientation_ok,
                    json!([expected.color, expected.display_matrix, expected.rotate_tag]),
                    json!([bv.color, bv.display_matrix, bv.rotate_tag]),
                );
            }
            if let (Some(aa), Some(ba)) = (&a.audio, &b.audio) {
                check(
                    "audio_parameters",
                    aa.sample_rate == ba.sample_rate
                        && aa.channels == ba.channels
                        && aa.channel_layout == ba.channel_layout,
                    json!(aa),
                    json!(ba),
                );
                let offset = |t: &TrackFacts, v: Option<&TrackFacts>| {
                    t.start_time_us
                        .get()
                        .zip(v.and_then(|v| v.start_time_us.get()))
                        .map(|(a, b)| a - b)
                };
                let ai = offset(a, input_video);
                let bi = offset(b, output_video);
                check(
                    "av_offset",
                    ai.zip(bi).is_some_and(|(a, b)| {
                        (a - b).abs() <= plan.validation.av_offset_tolerance_us
                    }),
                    json!({"offset_us":ai,"tolerance_us":plan.validation.av_offset_tolerance_us}),
                    json!(bi),
                );
            }
        }
    }
    let report = ValidationReport {
        passed: checks.iter().all(|c| c.passed),
        checks,
    };
    if !report.passed {
        return Err(
            MediaError::new("validation_failed", "validating", "输出没有满足处理方案")
                .details(json!(report)),
        );
    }
    Ok(report)
}

fn validate_media(
    input: &MediaFacts,
    output: &MediaFacts,
    plan: &ExecutionPlan,
) -> Result<ValidationReport> {
    let mut checks = vec![];
    let mut check =
        |rule: &str, passed: bool, expected: serde_json::Value, actual: serde_json::Value| {
            checks.push(ValidationCheck {
                rule: rule.into(),
                passed,
                expected,
                actual,
            })
        };
    check(
        "media_kind",
        input.media_kind == output.media_kind,
        json!(input.media_kind),
        json!(output.media_kind),
    );
    check(
        "stream_count",
        output.tracks.len() == 1,
        json!(1),
        json!(output.tracks.len()),
    );
    check(
        "codec",
        output.tracks.first().and_then(|t| t.codec.get()) == Some(&plan.stream_map[0].codec),
        json!(plan.stream_map[0].codec),
        json!(output.tracks.first().and_then(|t| t.codec.get())),
    );
    if input.media_kind == "audio" {
        let format = if plan.output.container == "m4a" {
            "mp4"
        } else {
            &plan.output.container
        };
        check(
            "container",
            output.container.split(',').any(|c| c == format),
            json!(plan.output.container),
            json!(output.container),
        );
        let a = input.tracks.first().and_then(|t| t.audio.as_ref());
        let b = output.tracks.first().and_then(|t| t.audio.as_ref());
        check(
            "sample_rate_and_layout",
            a.zip(b).is_some_and(|(a, b)| {
                a.sample_rate == b.sample_rate
                    && a.channels == b.channels
                    && a.channel_layout == b.channel_layout
            }),
            json!(a),
            json!(b),
        );
        check(
            "duration",
            input
                .duration_us
                .get()
                .zip(output.duration_us.get())
                .is_some_and(|(a, b)| (a - b).abs() <= plan.validation.duration_tolerance_us),
            json!(input.duration_us),
            json!(output.duration_us),
        );
        check(
            "metadata",
            input.metadata == output.metadata,
            json!(input.metadata),
            json!(output.metadata),
        );
        if let ProcessingParameters::Audio { audio } = &plan.parameters
            && audio.bitrate == 0
        {
            check(
                "sample_depth",
                b.and_then(|a| a.bits_per_sample.get()) == Some(&audio.bits_per_sample),
                json!(audio.bits_per_sample),
                json!(b),
            );
        }
    } else {
        let a = input.tracks.first().and_then(|t| t.video.as_ref());
        let b = output.tracks.first().and_then(|t| t.video.as_ref());
        check(
            "dimensions",
            a.zip(b)
                .is_some_and(|(a, b)| a.width == b.width && a.height == b.height),
            json!(a),
            json!(b),
        );
        check(
            "image_metadata",
            input.image == output.image,
            json!(input.image),
            json!(output.image),
        );
    }
    let report = ValidationReport {
        passed: checks.iter().all(|c| c.passed),
        checks,
    };
    if !report.passed {
        return Err(
            MediaError::new("validation_failed", "validating", "输出没有满足媒体方案")
                .details(json!(report)),
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mp4_longitude_zero_padding_is_equivalent() {
        let accepts = |key: &str, mp4, src: &str, dst: &str| {
            let tags = |value: &str| [(key.to_owned(), value.to_owned())].into();
            verify_tags("test", mp4, &tags(src), &tags(dst)).is_ok()
        };
        let src = "+12.5000-3.2500+4.00/test";
        let padded = "+12.5000-003.2500+4.00/test";
        for key in ["location", "location-eng"] {
            assert!(accepts(key, true, src, padded));
            assert!(accepts(
                key,
                true,
                "-90.0000+12.0000/",
                "-90.0000+012.0000/"
            ));
            assert!(!accepts(key, false, src, padded));
            for changed in [
                "+12.5001-003.2500+4.00/test",
                "+12.5000-003.2501+4.00/test",
                "+12.5000+003.2500+4.00/test",
                "-12.5000-003.2500+4.00/test",
                "+12.5000-003.2500+4.01/test",
                "+12.5000-003.2500/test",
                "+12.5000-003.2500+4.00/other",
            ] {
                assert!(!accepts(key, true, src, changed));
            }
        }
        for key in ["title", "com.apple.quicktime.location.iso6709"] {
            assert!(!accepts(key, true, src, padded));
        }
        for bad in [
            "+90.0001+3.0000/",
            "+12.5000+3.2500junk/",
            "+12.5000+3.2500",
            "+12.5000+3.x500/",
        ] {
            assert!(padded_longitude(bad).is_none());
        }
    }
}
