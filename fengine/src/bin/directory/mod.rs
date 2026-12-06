use super::*;
use std::{collections::BTreeSet, fs};

pub(super) struct Compression<'a> {
    pub output: &'a str,
    pub wait: bool,
    pub format: Option<&'a str>,
    pub preset: Option<&'a str>,
    pub intent: &'a Value,
}

fn issue(input: &Path, reason: impl ToString) -> Value {
    json!({"input":input.to_string_lossy(), "reason":reason.to_string()})
}

pub(super) fn compress(
    client: &Client,
    inputs: &[PathBuf],
    recursive: bool,
    options: &Compression<'_>,
    root: &str,
    urgent: Option<&Value>,
) -> Result<Value> {
    let output = fs::canonicalize(options.output)?;
    if !output.is_dir() {
        return Err(Error::new(
            "invalid_arguments",
            "cli",
            "输出路径必须是已有目录",
        ));
    }
    let mut files = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut directories = Vec::new();
    let mut skipped = Vec::new();
    let mut failed = Vec::new();
    for input in inputs {
        match fs::canonicalize(input) {
            Ok(path) if path == output => {
                return Err(Error::new(
                    "invalid_arguments",
                    "cli",
                    "输入目录与输出目录必须不同",
                ));
            }
            Ok(path) if path.is_dir() => directories.push(path),
            Ok(path) if path.is_file() => {
                files.insert(path);
            }
            Ok(_) => failed.push(failure(
                input,
                &Error::new("path", "cli", "输入不是普通文件或目录"),
            )),
            Err(e) => failed.push(failure(input, &e.into())),
        }
    }
    while let Some(dir) = directories.pop() {
        if !visited.insert(dir.clone()) {
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                failed.push(failure(&dir, &e.into()));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    failed.push(failure(&dir, &e.into()));
                    continue;
                }
            };
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if path != output && recursive {
                        directories.push(path);
                    }
                }
                Ok(kind)
                    if kind.is_file()
                        && path
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ["mp4", "mov", "mkv"]
                                    .iter()
                                    .any(|supported| ext.eq_ignore_ascii_case(supported))
                            }) =>
                {
                    files.insert(path);
                }
                Ok(_) => skipped.push(issue(&path, "非候选视频或链接")),
                Err(e) => failed.push(failure(&path, &e.into())),
            }
        }
    }

    if let Some(request) = urgent {
        let inputs = files
            .into_iter()
            .filter_map(|path| match path.into_os_string().into_string() {
                Ok(path) => Some(path),
                Err(path) => {
                    failed.push(failure(
                        Path::new(&path),
                        &Error::new("path", "cli", "路径不能表示为 UTF-8"),
                    ));
                    None
                }
            })
            .collect::<Vec<_>>();
        let accepted = if inputs.is_empty() {
            json!({"task_ids":[]})
        } else {
            let mut body = request.clone();
            body["inputs"] = json!(inputs);
            write(client, "compress/submit", body, root)?
        };
        return report(client, accepted, options.wait, skipped, failed);
    }
    let profile = if !options.intent["target_bytes"].is_null() {
        "size_budget"
    } else {
        "basic"
    };
    let mut analyses = Vec::new();
    for path in files {
        let Some(input) = path.to_str() else {
            failed.push(failure(
                &path,
                &Error::new("path", "cli", "路径不能表示为 UTF-8"),
            ));
            continue;
        };
        // 路径参与幂等键，扫描顺序或其他文件变化时不复用错项。
        let key = format!("dir-{}", fll_contracts::digest(&(root, input)));
        match write(
            client,
            "analyze",
            json!({"inputs":[input],"profile":profile}),
            &key,
        )
        .and_then(|r| ids(&r, "analysis_ids"))
        {
            Ok(ids) => analyses.push((path, key, ids)),
            Err(e) => failed.push(failure(&path, &e)),
        }
    }
    submit_analyses(client, analyses, options, skipped, failed)
}

fn failure(path: &Path, error: &Error) -> Value {
    json!({"input":path.to_string_lossy(),"reason":error.to_string(),"error":error})
}

pub(super) fn submit_analyses(
    client: &Client,
    analyses: Vec<(PathBuf, String, Vec<String>)>,
    options: &Compression<'_>,
    skipped: Vec<Value>,
    mut failed: Vec<Value>,
) -> Result<Value> {
    let mut task_ids = Vec::new();
    let mut metadata = Vec::new();
    for (path, key, analysis_ids) in analyses {
        let mut submit = || -> Result<Vec<String>> {
            let checked = wait_analysis(client, &analysis_ids)?;
            for item in checked["items"].as_array().unwrap() {
                if item["status"] != "succeeded" {
                    let error =
                        serde_json::from_value(item["error_json"].clone()).unwrap_or_else(|_| {
                            Error::new("analysis_failed", "analysis", "素材分析未完成")
                        });
                    return Err(error);
                }
            }
            let plans = prepare(
                client,
                &analysis_ids,
                options.format,
                options.preset,
                options.intent,
            )?;
            let receipt = execute_plans(client, &plans, options.output, &key)?;
            metadata.extend(
                receipt["metadata"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
            ids(&receipt, "task_ids")
        };
        match submit() {
            Ok(accepted) => task_ids.extend(accepted),
            Err(e) => failed.push(failure(&path, &e)),
        }
    }
    report(
        client,
        json!({"task_ids":task_ids,"metadata":metadata,"metadata_pending":false}),
        options.wait,
        skipped,
        failed,
    )
}

fn published_output(task: &Value) -> Option<&Value> {
    let attempt = &task["latest_attempt"];
    task["outputs"].as_array()?.iter().find(|output| {
        attempt["status"] == "succeeded"
            && output["attempt_id"] == attempt["id"]
            && output["status"] == "succeeded"
    })
}

pub(super) fn report(
    client: &Client,
    mut result: Value,
    wait: bool,
    skipped: Vec<Value>,
    mut failed: Vec<Value>,
) -> Result<Value> {
    let task_ids = ids(&result, "task_ids")?;
    let mut succeeded = 0;
    let mut saved: i64 = 0;
    if wait {
        let mut watched = if task_ids.is_empty() {
            json!({"tasks":[]})
        } else {
            watch(client, &task_ids)?
        };
        result["tasks"] = watched["tasks"].take();
        result["metadata_pending"] = json!(false);
        result["metadata"] = Value::Array(result["tasks"].as_array().unwrap().iter().map(|t|
            json!({"input":t["task"]["input"],"task_id":t["task"]["id"],"metadata_pending":false,"metadata_warnings":t["metadata_warnings"]})).collect());
        for task in result["tasks"].as_array().unwrap() {
            let attempt = &task["latest_attempt"];
            if let Some(artifact) = published_output(task) {
                saved += task["task"]["source_fingerprint"]["size"].as_i64().unwrap()
                    - artifact["size_bytes"].as_i64().unwrap();
                succeeded += 1;
            } else {
                failed.push(json!({
                    "input":task["task"]["input"], "status":attempt["status"], "error":attempt["error_json"],
                    "reason":attempt["error_json"]["message"].as_str().unwrap_or(attempt["status"].as_str().unwrap_or("任务未完成"))
                }));
            }
        }
    }
    result["summary"] = json!({"submitted":task_ids.len(), "succeeded":wait.then_some(succeeded),
        "failed":failed.len(), "skipped":skipped.len(),"saved_bytes":wait.then_some(saved)});
    result["failures"] = json!(failed);
    result["skipped"] = json!(skipped);
    Ok(result)
}

pub(super) fn print_report(report: &Value) {
    for item in report["failures"].as_array().unwrap() {
        eprintln!(
            "失败 {}：{}",
            item["input"].as_str().unwrap(),
            item["reason"].as_str().unwrap()
        );
    }
    for artifact in report["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(published_output)
    {
        println!(
            "成品 {}（{} 字节）",
            artifact["final_path"].as_str().unwrap(),
            artifact["size_bytes"]
        );
    }
    let s = &report["summary"];
    println!(
        "入队 {} 项，跳过 {} 项，失败 {} 项",
        s["submitted"], s["skipped"], s["failed"]
    );
    if let Some(count) = s["succeeded"].as_i64() {
        println!("成功 {count} 项，净节省 {} 字节", s["saved_bytes"]);
    } else {
        println!("任务 ID：{}", report["task_ids"]);
    }
}
