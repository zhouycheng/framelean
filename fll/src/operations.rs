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
    let actual =
        analysis::analyze_profile(input, Some(media), plan.intent.target_bytes.is_some(), op)?;
    if actual.source_stamp != media.source_stamp {
        return Err(MediaError::new(
            "source_changed",
            "execute",
            "源文件已变化，请重新分析",
        ));
    }
    let expected = planning::plan(&actual, &plan.intent, &plan.selection)?;
    if expected != *plan {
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
    let encoding_report = match &plan.parameters {
        ProcessingParameters::Transcode { .. } => {
            libav::transcode(&opened, &actual, plan, grant, temp, workspace, input, op)
        }
        ProcessingParameters::Remux {} => libav::remux(&opened, &actual, plan, grant, temp, op)
            .map(|_| serde_json::json!({"mode":"remux"})),
    }
    .map_err(|e| {
        let code = if e == "source_changed" {
            "source_changed"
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
    let output = analysis::analyze(temp, None, op)?;
    let mut report = validation::validate(&actual, &output, plan)?;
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
