mod directory;

use clap::{Parser, Subcommand};
use framelean_engine::{Error, Result, client::Client};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

#[derive(Parser)]
#[command(version, about = "FrameLean 本地媒体处理")]
struct Args {
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true)]
    request_id: Option<String>,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    Doctor,
    /// 查询已提交的分析
    Analysis {
        id: String,
    },
    Analyses {
        #[arg(long, default_value_t = 50)]
        limit: u16,
        #[arg(long)]
        cursor: Option<i64>,
    },
    /// 从标准输入读取已确认的方案和输出目录
    Execute {
        #[arg(long, required = true)]
        stdin: bool,
    },
    Analyze {
        #[arg(long, default_value="basic",value_parser=["basic","size_budget","split"])]
        profile: String,
        #[arg(long, conflicts_with = "profile")]
        advice: bool,
        #[arg(long, requires = "advice")]
        ai: bool,
        /// 按建议的区间和预设提交分段任务
        #[arg(long, requires_all = ["advice", "output"])]
        auto: bool,
        #[arg(long, short, requires = "auto")]
        output: Option<PathBuf>,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long)]
        wait: bool,
    },
    Options {
        #[arg(required = true)]
        analysis_ids: Vec<String>,
        #[arg(long, default_value = "compress", value_parser = ["compress", "convert", "split"])]
        operation: String,
        #[arg(long)]
        format: Option<String>,
        #[command(flatten)]
        video: VideoArgs,
        #[command(flatten)]
        split_args: SplitArgs,
    },
    Plan {
        #[arg(required = true)]
        analysis_ids: Vec<String>,
        #[arg(long)]
        preset: Option<String>,
        #[arg(long, default_value = "compress", value_parser = ["compress", "convert", "split"])]
        operation: String,
        #[arg(long)]
        format: Option<String>,
        #[command(flatten)]
        video: VideoArgs,
        #[command(flatten)]
        split_args: SplitArgs,
    },
    Compress {
        /// 将分析和压缩一起追加到队尾
        #[arg(long = "async", conflicts_with_all=["next","before","preempt","analysis_ids"])]
        enqueue: bool,
        /// 当前工作结束后优先分析并执行本批任务
        #[arg(long, conflicts_with = "before")]
        next: bool,
        /// 暂停当前 macOS H.264 压缩，优先执行本批任务
        #[arg(long, conflicts_with_all=["before","next"])]
        preempt: bool,
        /// 将分析和压缩一起插到指定的等待任务前
        #[arg(long, value_name = "TASK_ID")]
        before: Option<String>,
        files: Vec<PathBuf>,
        /// 递归扫描输入目录中的 MP4、MOV 和 MKV 视频
        #[arg(long, conflicts_with = "analysis_ids")]
        recursive: bool,
        #[arg(long = "analysis-id", conflicts_with = "files")]
        analysis_ids: Vec<String>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        preset: Option<String>,
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        format: Option<String>,
        #[command(flatten)]
        video: VideoArgs,
    },
    Convert {
        files: Vec<PathBuf>,
        #[arg(long = "analysis-id", conflicts_with = "files")]
        analysis_ids: Vec<String>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        format: String,
        #[arg(long)]
        wait: bool,
    },
    Split {
        files: Vec<PathBuf>,
        #[arg(long = "analysis-id", conflicts_with = "files")]
        analysis_ids: Vec<String>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        preset: Option<String>,
        #[arg(long, default_value = "mp4")]
        format: String,
        #[arg(long)]
        wait: bool,
        #[command(flatten)]
        split_args: SplitArgs,
    },
    Tasks {
        #[arg(long, default_value_t = 50)]
        limit: u16,
        #[arg(long)]
        cursor: Option<i64>,
    },
    Task {
        id: String,
        #[arg(long)]
        reconcile: bool,
        #[arg(long)]
        cursor: Option<i64>,
    },
    Watch {
        #[arg(required = true)]
        task_ids: Vec<String>,
    },
    /// 暂停正在编码的 H.264 压缩任务（macOS）
    Pause {
        task_id: String,
    },
    /// 继续同一次 H.264 压缩执行（macOS）
    Resume {
        task_id: String,
    },
    Cancel {
        #[arg(
            long,
            conflicts_with = "analysis_id",
            required_unless_present = "analysis_id"
        )]
        attempt_id: Option<String>,
        #[arg(long, required_unless_present = "attempt_id")]
        analysis_id: Option<String>,
    },
    Retry {
        task_id: String,
        #[arg(long)]
        wait: bool,
    },
    Queue {
        #[command(subcommand)]
        command: Queue,
    },
    Worker {
        #[command(subcommand)]
        command: Worker,
    },
}
#[derive(clap::Args, Default)]
struct VideoArgs {
    /// compatible 允许移除已识别的辅助元数据并逐项提示，strict 要求完整保留
    #[arg(long, value_parser=["compatible","strict"])]
    metadata: Option<String>,
    #[arg(long, value_parser=parse_size)]
    target_size: Option<u64>,
    #[arg(long)]
    max_height: Option<u32>,
    #[arg(long, value_parser=["sdr","preserve"])]
    hdr: Option<String>,
    #[arg(long, value_parser=["software","auto","videotoolbox"])]
    encoder: Option<String>,
}
impl VideoArgs {
    fn intent(&self, operation: &str, split: Option<Value>) -> Result<Value> {
        if operation != "compress"
            && (self.hdr.is_some() || self.encoder.is_some() || self.metadata.is_some())
        {
            return Err(Error::new(
                "invalid_arguments",
                "cli",
                "--metadata、--hdr 和 --encoder 仅用于压缩",
            ));
        }
        let preservation = if operation == "compress" && self.metadata.as_deref() != Some("strict")
        {
            "compatible"
        } else {
            "preserve"
        };
        let mut intent = json!({"operation":operation,"preservation":preservation,
            "target_bytes":self.target_size,"max_height":self.max_height});
        if let Some(rule) = split {
            intent["split"] = rule;
        }
        if let Some(hdr) = &self.hdr {
            intent["hdr"] = json!(hdr);
        }
        if let Some(encoder) = &self.encoder {
            intent["encoder"] = json!(encoder);
        }
        Ok(intent)
    }
}

#[derive(clap::Args, Default)]
#[group(multiple = true)]
struct SplitArgs {
    #[arg(long,value_parser=parse_time,group="split_rule")]
    duration: Option<i64>,
    #[arg(long="range",value_parser=parse_range,group="split_rule")]
    ranges: Vec<fll_contracts::TimeRange>,
    #[arg(long, group = "split_rule")]
    chapters: bool,
    #[arg(long,default_value="accurate",value_parser=["accurate","fast"],group="split_mode")]
    mode: String,
}
impl SplitArgs {
    fn value(&self) -> Option<Value> {
        if let Some(duration) = self.duration {
            Some(json!({"rule":"duration","duration_us":duration,"mode":self.mode}))
        } else if !self.ranges.is_empty() {
            Some(json!({"rule":"ranges","ranges":self.ranges,"mode":self.mode}))
        } else if self.chapters {
            Some(json!({"rule":"chapters","mode":self.mode}))
        } else {
            None
        }
    }
}
fn parse_time(s: &str) -> std::result::Result<i64, String> {
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 6
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("时间使用最多六位小数的非负秒数".into());
    }
    let seconds = whole.parse::<i64>().map_err(|_| "时间超出范围")?;
    seconds
        .checked_mul(1_000_000)
        .and_then(|v| {
            v.checked_add(if fraction.is_empty() {
                0
            } else {
                fraction.parse::<i64>().unwrap() * 10i64.pow(6 - fraction.len() as u32)
            })
        })
        .ok_or("时间超出范围".into())
}
fn parse_range(s: &str) -> std::result::Result<fll_contracts::TimeRange, String> {
    let (a, b) = s.split_once(':').ok_or("区间需要 START:END 秒数")?;
    let r = fll_contracts::TimeRange {
        start_us: parse_time(a)?,
        end_us: parse_time(b)?,
    };
    if r.end_us <= r.start_us {
        return Err("区间终点必须大于起点".into());
    }
    Ok(r)
}
#[derive(Subcommand)]
enum Queue {
    /// 按执行顺序列出等待中的任务和队列版本
    List,
    /// 按给定顺序原子替换整个等待任务列表
    Reorder {
        #[arg(long)]
        revision: u64,
        #[arg(required = true)]
        task_ids: Vec<String>,
    },
    /// 移动一个等待任务，其他任务保持相对顺序
    Move {
        task_id: String,
        #[command(flatten)]
        placement: Placement,
        #[arg(long)]
        revision: Option<u64>,
    },
    /// Move a waiting task to the front of the queue.
    Top {
        task_id: String,
        #[arg(long)]
        revision: Option<u64>,
    },
    Pause,
    Resume,
    Status,
}
#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct Placement {
    #[arg(long)]
    first: bool,
    #[arg(long)]
    up: bool,
    #[arg(long)]
    down: bool,
    #[arg(long)]
    last: bool,
    #[arg(long, value_name = "TASK_ID")]
    before: Option<String>,
    #[arg(long, value_name = "TASK_ID")]
    after: Option<String>,
    #[arg(long, value_name = "POSITION")]
    at: Option<u64>,
}
#[derive(Subcommand)]
enum Worker {
    Start,
    Stop,
    Status,
}
fn absolute(path: &Path) -> Result<String> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Ok(std::fs::canonicalize(&path)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned())
}
fn write(client: &Client, name: &str, mut body: Value, root: &str) -> Result<Value> {
    body["request_id"] = json!(format!("{root}:{name}"));
    client.call(name, Some(body))
}
fn ids(value: &Value, key: &str) -> Result<Vec<String>> {
    value[key]
        .as_array()
        .ok_or_else(|| Error::new("response_invalid", "cli", format!("缺少 {key}")))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::new("response_invalid", "cli", "ID 无效"))
        })
        .collect()
}
fn wait_analysis(client: &Client, analysis_ids: &[String]) -> Result<Value> {
    let mut last = String::new();
    loop {
        let mut items = vec![];
        let mut pending = false;
        for id in analysis_ids {
            let a = client.call(&format!("analyses/{id}"), None)?;
            pending |= matches!(a["status"].as_str(), Some("queued" | "running"));
            items.push(a);
        }
        if !pending {
            return Ok(json!({"analysis_ids":analysis_ids,"items":items}));
        }
        let snapshot = client.call("snapshot", None)?;
        let message = if snapshot["paused"] == true {
            "分析等待中：队列已暂停，可执行 framelean queue resume"
        } else if snapshot["active"]["event"]["state"] == "scanning" {
            "正在扫描媒体"
        } else {
            "正在分析媒体"
        };
        if message != last {
            eprintln!("{message}");
            last = message.into();
        }
        thread::sleep(Duration::from_millis(300));
    }
}
fn recommended_split(advice: &Value) -> Result<(&str, Value)> {
    let invalid = || Error::new("advice_invalid", "planning", "需要有效的分段建议和压缩预设");
    let preset = advice["preset"]
        .as_str()
        .filter(|p| matches!(*p, "quality" | "balanced" | "small"))
        .ok_or_else(invalid)?;
    let ranges = advice["ranges"]
        .as_array()
        .filter(|r| (1..=100).contains(&r.len()))
        .ok_or_else(invalid)?;
    Ok((
        preset,
        json!({"rule":"ranges","ranges":ranges,"mode":"accurate"}),
    ))
}

fn prepare(
    client: &Client,
    analysis_ids: &[String],
    format: Option<&str>,
    preset: Option<&str>,
    intent: &Value,
) -> Result<Value> {
    if !intent["target_bytes"].is_null() && preset.is_some() {
        return Err(Error::new(
            "invalid_arguments",
            "cli",
            "--target-size 与 --preset 互斥",
        ));
    }
    let options = client.call(
        "options",
        Some(json!({"analysis_ids":analysis_ids,"intent":intent,"format":format})),
    )?;
    let selection = framelean_engine::select_option(&options, preset, format)?;
    let plans = client.call(
        "plan",
        Some(json!({"analysis_ids":analysis_ids,"selection":selection,"intent":intent})),
    )?;
    if plans["items"]
        .as_array()
        .is_none_or(|items| items.iter().any(|i| !i["error"].is_null()))
    {
        return Err(
            Error::new("no_viable_plan", "planning", "部分素材无法生成方案").details(plans),
        );
    }
    Ok(plans)
}
fn print_metadata(input: &str, warnings: &Value) {
    for warning in warnings.as_array().into_iter().flatten() {
        if let Some(message) = warning["message"].as_str() {
            eprintln!("元数据提示 {input}：{message}");
        }
    }
}
fn execute_plans(client: &Client, plans: &Value, directory: &str, root: &str) -> Result<Value> {
    for item in plans["items"].as_array().unwrap() {
        print_metadata(
            item["input"].as_str().unwrap_or(""),
            &item["result"]["plans"][0]["metadata_warnings"],
        );
    }
    let items = plans["items"].as_array().unwrap().iter().map(|p| json!({
        "analysis_id": p["analysis_id"], "intent": p["result"]["intent"],
        "selection": p["result"]["selection"], "expected_plan_set_digest": p["result"]["plan_set_digest"],
    })).collect::<Vec<_>>();
    write(
        client,
        "execute",
        json!({"items":items, "output_directory":directory}),
        root,
    )
}
fn watch(client: &Client, task_ids: &[String]) -> Result<Value> {
    let mut previous = String::new();
    let mut warned = std::collections::HashSet::new();
    loop {
        let mut tasks = vec![];
        let mut pending = false;
        for id in task_ids {
            let t = client.call(&format!("tasks/{id}"), None)?;
            pending |= matches!(
                t["latest_attempt"]["status"].as_str(),
                Some("queued" | "running" | "validating" | "publishing")
            );
            if t["metadata_warnings"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
                && warned.insert(id)
            {
                print_metadata(
                    t["task"]["input"].as_str().unwrap_or(id),
                    &t["metadata_warnings"],
                );
            }
            tasks.push(t);
        }
        let states = tasks
            .iter()
            .map(|t| {
                format!(
                    "{}: {}",
                    t["task"]["id"].as_str().unwrap_or(""),
                    if t["execution_preempted"] == true {
                        "已让位，等待恢复"
                    } else {
                        t["latest_attempt"]["status"].as_str().unwrap_or("unknown")
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(" | ");
        let snapshot = client.call("snapshot", None)?;
        let owns_progress = tasks
            .iter()
            .any(|t| t["latest_attempt"]["id"] == snapshot["active"]["id"]);
        let phase = if owns_progress && snapshot["active"]["event"]["state"] == "paused" {
            "执行已暂停"
        } else if owns_progress {
            match snapshot["active"]["event"]["phase"].as_str() {
                Some("pass1") => "首遍统计",
                Some("pass2") => "输出编码",
                Some("size_correction") => "体积修正",
                _ => "",
            }
        } else {
            ""
        };
        let progress = snapshot["active"]["event"]["progress"]
            .as_f64()
            .filter(|_| owns_progress)
            .map(|p| format!(" {:.0}%", p * 100.0))
            .unwrap_or_default();
        let line = format!("{states} {phase}{progress}");
        if line != previous {
            eprintln!("{line}");
            previous = line;
        }
        if !pending {
            return Ok(json!({"tasks":tasks}));
        }
        thread::sleep(Duration::from_secs(1));
    }
}
fn control_execution(client: &Client, task_id: &str, paused: bool, root: &str) -> Result<Value> {
    let name = if paused {
        "execution/pause"
    } else {
        "execution/resume"
    };
    let mut result = write(client, name, json!({"task_id":task_id}), root)?;
    let state = if paused { "paused" } else { "running" };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = client.call("snapshot", None)?;
        let active = &snap["active"];
        if active["id"] != result["attempt_id"]
            || active["event"]["operation_id"] != result["attempt_id"]
            || active["event"].get("state").is_some_and(|s| {
                matches!(
                    s.as_str(),
                    Some("validating" | "succeeded" | "canceled" | "failed")
                )
            })
        {
            return Err(Error::new(
                "execution_changed",
                "execute",
                "该次编码已离开可暂停阶段，请查看任务状态",
            ));
        }
        if active["event"]["state"] == state {
            result["state"] = json!(state);
            result["processed_time_us"] = active["event"]["processed_time_us"].clone();
            return Ok(result);
        }
        if std::time::Instant::now() >= deadline {
            return Err(Error::new(
                "control_pending",
                "execute",
                "已发送请求，尚未确认编码状态，可用 queue status 核对",
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}
fn run(args: &Args) -> Result<Value> {
    let start = !matches!(
        args.command,
        Action::Worker {
            command: Worker::Stop | Worker::Status
        }
    );
    let client = Client::connect(start)?;
    if matches!(
        args.command,
        Action::Doctor
            | Action::Worker {
                command: Worker::Status
            }
    ) {
        return client.call("health", None);
    }
    if !matches!(
        args.command,
        Action::Worker {
            command: Worker::Stop
        }
    ) {
        client.wait_ready()?;
    }
    let root = args
        .request_id
        .clone()
        .unwrap_or_else(framelean_engine::uid);
    if root.is_empty() || root.len() > 90 {
        return Err(Error::new(
            "request_id",
            "cli",
            "request-id 需要 1–90 个 UTF-8 字节",
        ));
    }
    match &args.command {
        Action::Doctor => unreachable!(),
        Action::Analysis { id } => client.call(&format!("analyses/{id}"), None),
        Action::Execute { .. } => {
            use std::io::Read;
            let mut bytes = Vec::new();
            std::io::stdin().take(65537).read_to_end(&mut bytes)?;
            if bytes.len() > 65536 {
                return Err(Error::new("request_size", "cli", "请求超过 64 KiB"));
            }
            let mut body: Value = serde_json::from_slice(&bytes)?;
            if !body.as_object().is_some_and(|v| {
                v.len() == 2 && v.contains_key("items") && v.contains_key("output_directory")
            }) {
                return Err(Error::new(
                    "invalid_arguments",
                    "cli",
                    "需要 items 和 output_directory 两个字段",
                ));
            }
            let path = body["output_directory"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::new("invalid_arguments", "cli", "需要输出目录"))?;
            body["output_directory"] = json!(absolute(Path::new(path))?);
            write(&client, "execute", body, &root)
        }
        Action::Analyze {
            files,
            wait,
            profile,
            advice,
            ai,
            auto,
            output,
        } => {
            if *auto && files.len() != 1 {
                return Err(Error::new(
                    "invalid_arguments",
                    "cli",
                    "--auto 需要单个输入文件",
                ));
            }
            let profile = if *ai {
                "advice_ai"
            } else if *advice {
                "advice"
            } else {
                profile
            };
            let inputs = files
                .iter()
                .map(|p| absolute(p))
                .collect::<Result<Vec<_>>>()?;
            let accepted = write(
                &client,
                "analyze",
                json!({"inputs":inputs,"profile":profile}),
                &root,
            )?;
            if !wait && !auto {
                return Ok(accepted);
            }
            let aids = ids(&accepted, "analysis_ids")?;
            let mut analyzed = wait_analysis(&client, &aids)?;
            if let Some(dir) = output {
                let item = &analyzed["items"][0];
                if item["status"] != "succeeded" {
                    return Ok(analyzed);
                }
                let (preset, split) = recommended_split(&item["media_json"]["advice"])?;
                let intent = VideoArgs::default().intent("split", Some(split))?;
                let plans = prepare(&client, &aids, Some("mp4"), Some(preset), &intent)?;
                let submitted = execute_plans(&client, &plans, &absolute(dir)?, &root)?;
                if *wait {
                    analyzed["tasks"] =
                        watch(&client, &ids(&submitted, "task_ids")?)?["tasks"].take();
                }
                for key in [
                    "request_id",
                    "accepted",
                    "task_ids",
                    "attempt_ids",
                    "outputs",
                ] {
                    analyzed[key] = submitted[key].clone();
                }
            }
            Ok(analyzed)
        }
        Action::Options {
            analysis_ids,
            operation,
            format,
            video,
            split_args,
        } => {
            let intent = video.intent(operation, split_args.value())?;
            client.call(
                "options",
                Some(json!({"analysis_ids":analysis_ids,"intent":intent,"format":format})),
            )
        }
        Action::Plan {
            analysis_ids,
            preset,
            operation,
            format,
            video,
            split_args,
        } => {
            let intent = video.intent(operation, split_args.value())?;
            prepare(
                &client,
                analysis_ids,
                format.as_deref(),
                preset.as_deref(),
                &intent,
            )
        }
        Action::Compress {
            files,
            analysis_ids,
            output,
            wait,
            ..
        }
        | Action::Convert {
            files,
            analysis_ids,
            output,
            wait,
            ..
        }
        | Action::Split {
            files,
            analysis_ids,
            output,
            wait,
            ..
        } => {
            let defaults = VideoArgs::default();
            let (operation, format, preset, video, split) = match &args.command {
                Action::Compress {
                    format,
                    preset,
                    video,
                    ..
                } => (
                    "compress",
                    format.as_deref(),
                    preset.as_deref(),
                    video,
                    None,
                ),
                Action::Convert { format, .. } => {
                    ("convert", Some(format.as_str()), None, &defaults, None)
                }
                Action::Split {
                    format,
                    preset,
                    split_args,
                    ..
                } => (
                    "split",
                    Some(format.as_str()),
                    preset.as_deref(),
                    &defaults,
                    split_args.value(),
                ),
                _ => unreachable!(),
            };
            let target = video.target_size;
            let height = video.max_height;
            if operation == "split" && split.is_none() {
                return Err(Error::new(
                    "invalid_arguments",
                    "cli",
                    "split 需要 --duration、--range 或 --chapters",
                ));
            }
            let profile = if operation == "split" {
                "split"
            } else if target.is_some() {
                "size_budget"
            } else {
                "basic"
            };
            let file_batch = operation == "compress" && files.len() > 1;
            if target.is_some() && preset.is_some() {
                return Err(Error::new(
                    "invalid_arguments",
                    "cli",
                    "--target-size 与 --preset 互斥",
                ));
            }
            if height.is_some_and(|h| ![480, 720, 1080].contains(&h)) {
                return Err(Error::new(
                    "invalid_arguments",
                    "cli",
                    "--max-height 仅支持 480/720/1080",
                ));
            }
            let output_path = absolute(output)?;
            let intent = video.intent(operation, split)?;
            let compression = directory::Compression {
                output: &output_path,
                wait: *wait,
                format,
                preset,
                intent: &intent,
            };
            if let Action::Compress {
                recursive,
                next,
                before,
                preempt,
                enqueue,
                ..
            } = &args.command
            {
                let placement = before
                    .as_ref()
                    .map(|id| json!({"before":id}))
                    .or_else(|| (*next || *preempt).then(|| json!("next")))
                    .or_else(|| enqueue.then(|| json!("last")));
                let mut urgent = placement.map(|placement|json!({
                    "placement":placement,"preset":preset,"format":format,"output_directory":output_path,
                    "intent":intent
                }));
                if *preempt && let Some(request) = urgent.as_mut() {
                    request["preempt"] = json!(true);
                }
                if files.iter().any(|path| path.is_dir()) {
                    return directory::compress(
                        &client,
                        files,
                        *recursive,
                        &compression,
                        &root,
                        urgent.as_ref(),
                    );
                }
                if *recursive {
                    return Err(Error::new(
                        "invalid_arguments",
                        "cli",
                        "--recursive 需要输入目录",
                    ));
                }
                if let Some(mut body) = urgent {
                    let mut inputs = files
                        .iter()
                        .map(|p| absolute(p))
                        .collect::<Result<Vec<_>>>()?;
                    for id in analysis_ids {
                        let a = client.call(&format!("analyses/{id}"), None)?;
                        inputs.push(
                            a["input"]
                                .as_str()
                                .ok_or_else(|| {
                                    Error::new("analysis_stale", "cli", "找不到素材路径")
                                })?
                                .into(),
                        );
                    }
                    body["inputs"] = json!(inputs);
                    let accepted = write(&client, "compress/submit", body, &root)?;
                    return if *wait {
                        directory::report(&client, accepted, true, vec![], vec![])
                    } else {
                        Ok(accepted)
                    };
                }
            }
            let analysis_ids = if !files.is_empty() {
                let inputs = files
                    .iter()
                    .map(|p| absolute(p))
                    .collect::<Result<Vec<_>>>()?;
                let accepted = write(
                    &client,
                    "analyze",
                    json!({"inputs":inputs,"profile":profile}),
                    &root,
                )?;
                let ids = ids(&accepted, "analysis_ids")?;
                eprintln!("分析 ID：{}", ids.join(", "));
                wait_analysis(&client, &ids)?;
                ids
            } else {
                if target.is_some() || operation == "split" {
                    let mut inputs = vec![];
                    for id in analysis_ids {
                        let a = client.call(&format!("analyses/{id}"), None)?;
                        inputs.push(a["input"].clone());
                    }
                    let accepted = write(
                        &client,
                        "analyze",
                        json!({"inputs":inputs,"profile":profile}),
                        &root,
                    )?;
                    let ids = ids(&accepted, "analysis_ids")?;
                    wait_analysis(&client, &ids)?;
                    ids
                } else {
                    analysis_ids.clone()
                }
            };
            if analysis_ids.is_empty() {
                return Err(Error::new(
                    "invalid_arguments",
                    "cli",
                    "提供文件或 --analysis-id",
                ));
            }
            let plans = match prepare(&client, &analysis_ids, format, preset, &intent) {
                Ok(plans) => plans,
                Err(error) if file_batch && error.code == "no_viable_plan" => {
                    let mut analyses = Vec::with_capacity(analysis_ids.len());
                    for (path, id) in files.iter().zip(&analysis_ids) {
                        let key = format!("file-{}", fll_contracts::digest(&(&root, id)));
                        analyses.push((PathBuf::from(absolute(path)?), key, vec![id.clone()]));
                    }
                    return directory::submit_analyses(
                        &client,
                        analyses,
                        &compression,
                        vec![],
                        vec![],
                    );
                }
                Err(error) => return Err(error),
            };
            for item in plans["items"].as_array().unwrap() {
                eprintln!(
                    "方案 {}：{} → {}",
                    item["analysis_id"],
                    item["result"]["plans"][0]["parameters"]["mode"],
                    item["result"]["plans"][0]["output"]["container"]
                );
            }
            let accepted = execute_plans(&client, &plans, &output_path, &root)?;
            if file_batch || (operation == "compress" && *wait) {
                return directory::report(&client, accepted, *wait, vec![], vec![]);
            }
            if *wait {
                eprintln!("任务已入队：{}", accepted["task_ids"]);
                watch(&client, &ids(&accepted, "task_ids")?)
            } else {
                Ok(accepted)
            }
        }
        Action::Analyses { limit, cursor } | Action::Tasks { limit, cursor } => client.call(
            &format!(
                "{}?limit={limit}{}",
                if matches!(args.command, Action::Analyses { .. }) {
                    "analyses"
                } else {
                    "tasks"
                },
                cursor.map(|c| format!("&cursor={c}")).unwrap_or_default()
            ),
            None,
        ),
        Action::Task {
            id,
            reconcile,
            cursor,
        } => {
            if *reconcile {
                let t = client.call(&format!("tasks/{id}"), None)?;
                write(
                    &client,
                    "reconcile",
                    json!({"attempt_id":t["latest_attempt"]["id"]}),
                    &root,
                )
            } else {
                client.call(
                    &format!(
                        "tasks/{id}{}",
                        cursor.map(|c| format!("?cursor={c}")).unwrap_or_default()
                    ),
                    None,
                )
            }
        }
        Action::Watch { task_ids } => watch(&client, task_ids),
        Action::Pause { task_id } => control_execution(&client, task_id, true, &root),
        Action::Resume { task_id } => control_execution(&client, task_id, false, &root),
        Action::Cancel {
            attempt_id,
            analysis_id,
        } => write(
            &client,
            "cancel",
            json!({"attempt_id":attempt_id,"analysis_id":analysis_id}),
            &root,
        ),
        Action::Retry { task_id, wait } => {
            let accepted = write(&client, "retry", json!({"task_id":task_id}), &root)?;
            if *wait {
                watch(&client, &ids(&accepted, "task_ids")?)
            } else {
                Ok(accepted)
            }
        }
        Action::Queue { command } => match command {
            Queue::List => client.call("queue/list", None),
            Queue::Reorder { revision, task_ids } => write(
                &client,
                "queue/reorder",
                json!({"revision":revision,"task_ids":task_ids}),
                &root,
            ),
            Queue::Move {
                task_id,
                placement,
                revision,
            } => {
                let mut body = if let Some(anchor) = &placement.before {
                    json!({"position":"before","anchor":anchor})
                } else if let Some(anchor) = &placement.after {
                    json!({"position":"after","anchor":anchor})
                } else if let Some(at) = placement.at {
                    json!({"position":"at","at":at})
                } else if placement.up {
                    json!({"position":"up"})
                } else if placement.down {
                    json!({"position":"down"})
                } else if placement.first {
                    json!({"position":"first"})
                } else {
                    json!({"position":"last"})
                };
                body["task_id"] = json!(task_id);
                if let Some(revision) = revision {
                    body["revision"] = json!(revision);
                }
                write(&client, "queue/move", body, &root)
            }
            Queue::Pause => write(&client, "queue/pause", json!({}), &root),
            Queue::Resume => write(&client, "queue/resume", json!({}), &root),
            Queue::Top { task_id, revision } => {
                let mut body = json!({"task_id":task_id});
                if let Some(revision) = revision {
                    body["revision"] = json!(revision);
                }
                write(&client, "queue/top", body, &root)
            }
            Queue::Status => client.call("snapshot", None),
        },
        Action::Worker { command } => match command {
            Worker::Start | Worker::Status => client.call("health", None),
            Worker::Stop => {
                let endpoint = framelean_engine::runtime_dir().join("endpoint.json");
                let stop = || write(&client, "shutdown", json!({}), &root);
                let mut receipt = stop();
                if receipt
                    .as_ref()
                    .is_err_and(|error| error.code == "command_timeout")
                {
                    if endpoint.try_exists()? {
                        receipt = stop();
                    }
                    if receipt.is_err() && !endpoint.try_exists()? {
                        return Ok(json!({"request_id":format!("{root}:shutdown"),"stopped":true}));
                    }
                }
                let response = receipt?;
                for _ in 0..150 {
                    if !endpoint.try_exists()? {
                        return Ok(response);
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                Err(Error::new(
                    "shutdown_pending",
                    "shutdown",
                    "后台仍在收尾，可用 worker status 查看",
                ))
            }
        },
    }
}
fn exit_code(value: &Value) -> i32 {
    if value["summary"]["failed"].as_u64().unwrap_or(0) > 0
        && value["failures"]
            .as_array()
            .is_none_or(|items| items.iter().any(|item| item["status"] != "canceled"))
    {
        return 4;
    }
    if value["lifecycle"] == "degraded" {
        return 3;
    }
    if let Some(tasks) = value["tasks"].as_array() {
        if tasks.iter().any(|t| {
            matches!(
                t["latest_attempt"]["status"].as_str(),
                Some("failed" | "interrupted" | "reconciling")
            )
        }) {
            return 4;
        }
        if tasks
            .iter()
            .any(|t| t["latest_attempt"]["status"] == "canceled")
        {
            return 5;
        }
    }
    if value.get("analysis_ids").is_none() {
        return 0;
    }
    if value["items"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|i| i["status"] == "failed" || i["status"] == "interrupted")
    }) {
        return 4;
    }
    if value["items"]
        .as_array()
        .is_some_and(|items| items.iter().any(|i| i["status"] == "canceled"))
    {
        return 5;
    }
    0
}
fn main() {
    let args = match Args::try_parse() {
        Ok(a) => a,
        Err(e) => {
            let help = matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            );
            if !help && std::env::args().any(|a| a == "--json") {
                println!(
                    "{}",
                    json!({"error":Error::new("invalid_arguments","cli",&e)})
                );
            } else {
                let _ = e.print();
            }
            std::process::exit(if help { 0 } else { 2 });
        }
    };
    match run(&args) {
        Ok(value) => {
            let code = exit_code(&value);
            if value["metadata_pending"] == true {
                for entry in value["metadata"].as_array().into_iter().flatten() {
                    if entry["metadata_pending"] == true {
                        eprintln!(
                            "{}：元数据检查待完成，使用 framelean watch {} 查看逐项提示",
                            entry["input"].as_str().unwrap_or(""),
                            entry["task_id"].as_str().unwrap_or("")
                        );
                    }
                }
            }
            if matches!(args.command, Action::Retry { .. } | Action::Execute { .. }) {
                for entry in value["metadata"].as_array().into_iter().flatten() {
                    print_metadata(
                        entry["input"].as_str().unwrap_or(""),
                        &entry["metadata_warnings"],
                    );
                }
            }
            if args.json {
                println!("{value}");
            } else if matches!(
                args.command,
                Action::Queue {
                    command: Queue::List
                }
            ) {
                println!("等待队列 · 版本 {}", value["queue_revision"]);
                for (i, item) in value["items"].as_array().unwrap().iter().enumerate() {
                    println!(
                        "{}  {}  {}",
                        i + 1,
                        item["task_id"].as_str().unwrap(),
                        item["input"].as_str().unwrap()
                    );
                }
            } else if value.get("summary").is_some() {
                directory::print_report(&value);
            } else {
                println!("{}", serde_json::to_string_pretty(&value).unwrap());
            }
            std::process::exit(code);
        }
        Err(e) => {
            let code = if matches!(
                e.code.as_str(),
                "query_busy"
                    | "worker_unavailable"
                    | "component_unavailable"
                    | "protocol_mismatch"
                    | "endpoint_invalid"
                    | "recovery_pending"
                    | "worker_not_ready"
                    | "worker_stopping"
                    | "database_unavailable"
                    | "command_timeout"
                    | "shutdown_pending"
            ) {
                3
            } else {
                2
            };
            if args.json {
                println!("{}", json!({"error":e}));
            } else {
                eprintln!("{e}");
                if !e.details.is_null() && e.code != "no_viable_plan" {
                    eprintln!("{}", serde_json::to_string_pretty(&e.details).unwrap());
                }
            }
            std::process::exit(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_policy_is_scoped_to_compression() {
        let defaults = VideoArgs::default();
        assert_eq!(
            defaults.intent("compress", None).unwrap()["preservation"],
            "compatible"
        );
        for op in ["convert", "split"] {
            assert_eq!(
                defaults.intent(op, None).unwrap()["preservation"],
                "preserve"
            );
        }
        let strict = VideoArgs {
            metadata: Some("strict".into()),
            ..Default::default()
        };
        assert_eq!(
            strict.intent("compress", None).unwrap()["preservation"],
            "preserve"
        );
        assert!(strict.intent("split", None).is_err());
    }
    #[test]
    fn explicit_media_options_and_automation() {
        for options in [
            vec!["analyze", "a", "--auto", "-o", "out"],
            vec!["analyze", "a", "--advice", "--auto"],
            vec!["analyze", "a", "--ai"],
            vec!["compress", "a", "-o", "out", "--async", "--next"],
            vec!["compress", "a", "-o", "out", "--hdr", "unknown"],
        ] {
            assert!(Args::try_parse_from(["framelean"].into_iter().chain(options)).is_err());
        }
        assert!(
            Args::try_parse_from([
                "framelean",
                "analyze",
                "a",
                "--advice",
                "--ai",
                "--auto",
                "-o",
                "out"
            ])
            .is_ok()
        );
        let video = VideoArgs {
            hdr: Some("sdr".into()),
            encoder: Some("auto".into()),
            ..Default::default()
        };
        assert_eq!(video.intent("compress", None).unwrap()["encoder"], "auto");
        assert!(video.intent("convert", None).is_err());
        assert!(recommended_split(&json!({"ranges":[],"preset":"small"})).is_err());
        let advice = json!({"ranges":[{"start_us":0,"end_us":1000000}],"preset":"balanced"});
        let (preset, rule) = recommended_split(&advice).unwrap();
        assert_eq!(preset, "balanced");
        assert_eq!(rule["ranges"], advice["ranges"]);
        assert_eq!(rule["mode"], "accurate");
    }
    #[test]
    fn cancel_target_and_terminal_exit_codes() {
        assert!(Args::try_parse_from(["framelean", "cancel"]).is_err());
        assert!(
            Args::try_parse_from([
                "framelean",
                "cancel",
                "--attempt-id",
                "e",
                "--analysis-id",
                "a"
            ])
            .is_err()
        );
        assert_eq!(
            exit_code(&json!({"tasks":[{"latest_attempt":{"status":"canceled"}}]})),
            5
        );
        assert_eq!(
            exit_code(&json!({"tasks":[{"latest_attempt":{"status":"reconciling"}}]})),
            4
        );
        assert_eq!(
            exit_code(&json!({"tasks":[{"latest_attempt":{"status":"succeeded"}}]})),
            0
        );
    }
}

fn parse_size(raw: &str) -> std::result::Result<u64, String> {
    let (number, multiplier) = if let Some(v) = raw.strip_suffix("MiB") {
        (v, 1048576u64)
    } else if let Some(v) = raw.strip_suffix("MB") {
        (v, 1_000_000)
    } else if let Some(v) = raw.strip_suffix('B') {
        (v, 1)
    } else {
        return Err("大小需要 B、MB 或 MiB 单位".into());
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err("大小需要正整数".into());
    }
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .filter(|n| *n > 0)
        .ok_or("大小为零或溢出".into())
}

#[cfg(test)]
mod size_tests {
    use super::*;
    #[test]
    fn units_are_exact_and_invalid_sizes_fail() {
        assert_eq!(parse_size("20MB").unwrap(), 20_000_000);
        assert_eq!(parse_size("20MiB").unwrap(), 20 * 1048576);
        for v in ["0B", "-1MB", "1", "1.5MB", "18446744073709551615MiB"] {
            assert!(parse_size(v).is_err());
        }
    }
}
