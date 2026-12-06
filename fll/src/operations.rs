use crate::{Operation, analysis, backends::libav, planning, source, validation};
use fll_contracts::*;
use std::path::Path;
pub(crate) fn execute(
    input: &str,
    temp: &str,
    workspace: &str,
    media: &MediaFacts,
    plan: &ExecutionPlan,
    grant: &ResourceGrant,
    op: &Operation,
) -> Result<ExecutionResult> {
    if grant.threads == 0 || grant.threads > plan.resource_hint.max_threads {
        return Err(MediaError::new(
            "resource_grant_invalid",
            "execute",
            "线程额度不在方案允许范围内",
        ));
    }
    let actual = analysis::analyze_profile(
        input,
        Some(media),
        if plan.intent.split.is_some() {
            "split"
        } else if plan.intent.target_bytes.is_some() {
            "size_budget"
        } else {
            "basic"
        },
        op,
    )?;
    if actual.source_stamp != media.source_stamp {
        return Err(MediaError::new(
            "source_changed",
            "execute",
            "源文件已变化，请重新分析",
        ));
    }
    let expected = planning::plan_set(&actual, &plan.intent, &plan.selection)?;
    if !expected.plans.contains(plan) {
        return Err(MediaError::new(
            "plan_stale",
            "execute",
            "处理方案或当前能力已变化，请重新规划",
        ));
    }
    if std::fs::canonicalize(input).ok() == std::fs::canonicalize(temp).ok()
        || source::stamp(Path::new(temp)).is_ok_and(|s| s.identity == actual.source_stamp.identity)
    {
        return Err(MediaError::new(
            "output_conflict",
            "execute",
            "输出不能覆盖输入",
        ));
    }
    let opened = libav::Input::open(input, op)
        .map_err(|e| MediaError::new("media_unreadable", "execute", e))?;
    if actual.media_kind == "video" && plan.intent.operation == "compress" {
        let opened_facts = analysis::inspect(&opened, actual.source_stamp.clone());
        if opened_facts.tracks.len() != actual.tracks.len()
            || opened_facts
                .tracks
                .iter()
                .zip(&actual.tracks)
                .any(|(a, b)| {
                    a.index != b.index
                        || a.kind != b.kind
                        || a.codec != b.codec
                        || !b.side_data.starts_with(&a.side_data)
                        || a.disposition != b.disposition
                })
        {
            return Err(MediaError::new(
                "source_changed",
                "execute",
                "轨道或附加信息已变化，请重新分析",
            ));
        }
    }
    let encoding_report = match &plan.parameters {
        ProcessingParameters::Transcode { .. } => crate::backends::hardware::transcode(
            &opened, &actual, plan, grant, temp, workspace, input, op,
        )
        .and_then(|mut report| {
            let video = actual
                .tracks
                .iter()
                .find_map(|t| t.video.as_ref())
                .ok_or("missing video")?;
            report["metadata_warnings"] = serde_json::json!(plan.metadata_warnings);
            if let Some(mode) = crate::adaptation::hdr_mode(video, &plan.intent)? {
                report["hdr"] = crate::hdr::report(&actual, mode);
            }
            Ok(report)
        }),
        ProcessingParameters::Audio { .. } => {
            crate::backends::audio::transcode(&opened, &actual, plan, grant, temp, op)
        }
        ProcessingParameters::Image { .. } => {
            crate::backends::image::encode(&opened, &actual, plan, grant, temp, input, op)
        }
        ProcessingParameters::Remux {} => libav::remux(&opened, &actual, plan, grant, temp, op)
            .map(|_| serde_json::json!({"mode":"remux"})),
    }
    .map_err(|e| {
        let code = if e == "source_changed" {
            "source_changed"
        } else if e.starts_with("hardware_unavailable:") {
            "hardware_unavailable"
        } else if e.starts_with("metadata_loss_required:") {
            "metadata_loss_required"
        } else if e.starts_with("target_size_unreachable:") {
            "target_size_unreachable"
        } else {
            "processing_failed"
        };
        MediaError::new(code, "execute", e)
    })?;
    drop(opened);
    op.check()?;
    op.progress("validating", None, None);
    // Only the actual encoder is authoritative after hardware fallback.
    let output =
        analysis::analyze_output(temp, encoding_report["encoder"] == "h264_videotoolbox", op)?;
    let mut report = validation::validate(&actual, &output, plan)?;
    if actual.media_kind == "audio"
        && matches!(plan.parameters,ProcessingParameters::Audio{ref audio} if audio.bitrate==0)
        && actual
            .tracks
            .first()
            .and_then(|t| t.codec.get())
            .is_some_and(|c| c == "flac" || c.starts_with("pcm_"))
    {
        let a = crate::backends::audio::pcm_digest(input, op)
            .map_err(|e| MediaError::new("validation_failed", "validating", e))?;
        let b = crate::backends::audio::pcm_digest(temp, op)
            .map_err(|e| MediaError::new("validation_failed", "validating", e))?;
        if a != b {
            return Err(MediaError::new(
                "validation_failed",
                "validating",
                "无损音频的解码 PCM 不一致",
            ));
        }
        report.checks.push(ValidationCheck {
            rule: "lossless_pcm".into(),
            passed: true,
            expected: serde_json::json!(a),
            actual: serde_json::json!(b),
        });
    }
    report.checks.push(ValidationCheck {
        rule: "encoding_report".into(),
        passed: true,
        expected: serde_json::json!(plan.intent.target_bytes),
        actual: encoding_report.clone(),
    });
    if source::stamp(Path::new(input))? != actual.source_stamp {
        return Err(MediaError::new(
            "source_changed",
            "validating",
            "处理期间源文件变化",
        ));
    }
    op.check()?;
    if plan
        .intent
        .target_bytes
        .is_some_and(|limit| output.source_stamp.size > limit)
    {
        return Err(MediaError::new(
            "target_size_exceeded",
            "validating",
            "结果超过体积上限",
        ));
    }
    Ok(ExecutionResult {
        encoding_report,
        media: output,
        validation: report,
    })
}
