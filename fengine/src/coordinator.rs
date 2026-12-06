use crate::{Error, Result, events::Events, host, publisher, queries, repository as db, storage};
use fll_contracts::{
    ExecutionPlan, FllCommand, FllRequest, JSON_VERSION, MediaFacts, ResourceGrant,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

#[derive(Clone)]
pub struct Config {
    pub engine: PathBuf,
    pub library: PathBuf,
    pub runtime: PathBuf,
    pub database: PathBuf,
}
pub struct Service {
    pub config: Config,
    pub events: Arc<Events>,
    pub token: String,
    pub ready: AtomicBool,
    pub stopped: AtomicBool,
    pub stopping: AtomicBool,
    tx: mpsc::SyncSender<Message>,
    pub query_slot: Mutex<()>,
}
#[derive(Clone)]
pub struct PreparedTask {
    pub analysis_id: String,
    pub plan: ExecutionPlan,
    pub output: String,
}
pub enum Preparation {
    None,
    Inputs(Vec<String>),
    Submission(Vec<String>, String),
    DeferredRetry,
    Tasks(Vec<PreparedTask>),
}
enum Message {
    Command {
        name: String,
        body: Value,
        prepared: Preparation,
        reply: mpsc::Sender<Result<Value>>,
    },
    Internal(Internal, mpsc::Sender<Result<Value>>),
}
pub enum Internal {
    Analyzed {
        analysis_id: String,
        facts: Value,
    },
    Planned {
        attempt_id: String,
        task_id: String,
        plan: Box<ExecutionPlan>,
        temp: PathBuf,
    },

    Temp {
        id: String,
        identity: Value,
        workspace: String,
        workspace_identity: Value,
    },
    Phase {
        id: String,
    },
    Validation {
        id: String,
        report: Value,
    },
    Publishing {
        id: String,
        path: String,
        size: u64,
        hash: String,
        identity: Value,
    },
    Finish {
        id: String,
        kind: String,
        result: Result<Value>,
    },
    Cleanup {
        id: String,
        error: Option<Error>,
    },
    Recovered(Vec<Value>),
}
impl Service {
    pub fn start(config: Config) -> (Arc<Self>, thread::JoinHandle<()>) {
        let (tx, rx) = mpsc::sync_channel(64);
        let service = Arc::new(Self {
            config,
            events: Arc::new(Events::new()),
            token: crate::uid(),
            ready: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            tx,
            query_slot: Mutex::new(()),
        });
        let copy = service.clone();
        let handle = thread::spawn(move || run(copy, rx));
        (service, handle)
    }
    pub fn command(&self, name: &str, body: Value, prepared: Preparation) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Message::Command {
                name: name.into(),
                body,
                prepared,
                reply: tx,
            })
            .map_err(|_| Error::new("worker_stopped", "gateway", "后台已停止"))?;
        rx.recv_timeout(Duration::from_secs(15)).map_err(|_| {
            Error::new(
                "command_timeout",
                "gateway",
                "命令回执超时，可使用相同 request_id 重试",
            )
        })?
    }
    pub fn internal(&self, operation: Internal) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Message::Internal(operation, tx))
            .map_err(|_| Error::new("worker_stopped", "runtime", "后台已停止"))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| Error::new("coordinator_timeout", "runtime", "状态提交超时"))?
    }
    pub fn query_fll(&self, operation: FllCommand) -> Result<Value> {
        let _guard = self
            .query_slot
            .try_lock()
            .map_err(|_| Error::new("query_busy", "planning", "方案查询忙，请稍后重试"))?;
        host::run(
            &self.config.engine,
            &self.config.library,
            &self.config.runtime.join("logs"),
            &FllRequest {
                schema_version: JSON_VERSION,
                operation_id: crate::uid(),
                operation,
            },
            &self.stopping,
            Some(Duration::from_secs(10)),
            None,
            |_, _| {},
        )
    }
}
struct ActiveJob {
    id: String,
    cancel: Arc<AtomicBool>,
    pause: Arc<host::PauseControl>,
    manual_pause: bool,
    preempt_group: Option<String>,
}
struct Coordinator {
    db: Connection,
    service: Arc<Service>,
    active: Option<ActiveJob>,
    suspended: Option<ActiveJob>,
    preempt_head: Option<String>,
    recovering: bool,
    cleaning: HashSet<String>,
    health: Value,
}
fn run(service: Arc<Service>, rx: mpsc::Receiver<Message>) {
    let started = (|| -> Result<Coordinator> {
        let db = db::open(&service.config.database)?;
        let health = match service.query_fll(FllCommand::Capabilities {}) {
            Ok(v) => json!({"available":true,"capabilities":v}),
            Err(e) => json!({"available":false,"error":e}),
        };
        Ok(Coordinator {
            db,
            service: service.clone(),
            active: None,
            suspended: None,
            preempt_head: None,
            recovering: false,
            cleaning: HashSet::new(),
            health,
        })
    })();
    let mut coordinator = match started {
        Ok(c) => c,
        Err(e) => {
            service
                .events
                .lifecycle("degraded", json!({"available":false,"error":e}));
            while let Ok(message) = rx.recv() {
                match message {
                    Message::Command {
                        name, body, reply, ..
                    } if name == "shutdown" => {
                        let _ = reply
                            .send(Ok(json!({"request_id":body["request_id"],"accepted":true})));
                        break;
                    }
                    Message::Command { reply, .. } | Message::Internal(_, reply) => {
                        let _ = reply.send(Err(Error::new(
                            "database_unavailable",
                            "database",
                            "数据库无法打开，任务写入已停止",
                        )));
                    }
                }
            }
            service.stopped.store(true, Ordering::SeqCst);
            return;
        }
    };
    if let Err(e) = coordinator.recover(None) {
        coordinator.degrade(&e);
    }
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(message) => {
                let (result, reply) = match message {
                    Message::Command {
                        name,
                        body,
                        prepared,
                        reply,
                    } => (coordinator.command(&name, &body, prepared), reply),
                    Message::Internal(command, reply) => (coordinator.internal(command), reply),
                };
                if let Err(e) = &result
                    && e.code == "database_error"
                {
                    coordinator.degrade(e);
                }
                let _ = reply.send(result);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if service.stopping.load(Ordering::SeqCst)
            && coordinator.active.is_none()
            && coordinator.suspended.is_none()
            && !coordinator.recovering
            && coordinator.cleaning.is_empty()
        {
            break;
        }
        if service.ready.load(Ordering::SeqCst)
            && !service.stopping.load(Ordering::SeqCst)
            && let Err(e) = coordinator.dispatch()
        {
            coordinator.degrade(&e);
        }
    }
    service.events.lifecycle("stopped", coordinator.health);
    service.stopped.store(true, Ordering::SeqCst);
}
impl Coordinator {
    fn degrade(&mut self, e: &Error) {
        self.service.ready.store(false, Ordering::SeqCst);
        self.service
            .events
            .lifecycle("degraded", json!({"available":false,"error":e}));
        let _ = self.db.execute("UPDATE worker_state SET paused=1", []);
    }
    fn notify(&mut self) -> Result<()> {
        self.preempt_head = if cfg!(target_os = "macos")
            && self.health["capabilities"]["h264_execution_pause"] == true
            && let Some((kind, id)) = queries::next_queued(&self.db)?
            && kind == "execute"
        {
            self.db.query_row("SELECT CASE WHEN e.attempt_number=1 AND w.paused=0 THEN json_extract(a.submission_json,'$.preempt_group') END
                FROM execution_attempt e JOIN processing_task t ON t.id=e.task_id JOIN analysis a ON a.id=t.analysis_id
                CROSS JOIN worker_state w WHERE e.id=?1",[id],|r|r.get(0))?
        } else {
            None
        };
        let revision: i64 =
            self.db
                .query_row("SELECT revision FROM worker_state WHERE id=1", [], |r| {
                    r.get(0)
                })?;
        self.service.events.state_changed(revision);
        Ok(())
    }
    fn recover(&mut self, only: Option<&str>) -> Result<()> {
        if self.recovering {
            return Err(Error::new("reconcile_busy", "recovery", "已有结果正在核对"));
        }
        let rows = db::rows(
            &self.db,
            "SELECT e.*,o.final_path,o.size_bytes,o.sha256,o.file_identity_json FROM execution_attempt e LEFT JOIN output_artifact o ON o.attempt_id=e.id WHERE e.status IN ('running','validating','publishing','reconciling') AND (?1 IS NULL OR e.id=?1)",
            [only],
        )?;
        if only.is_none() {
            let tx = self.db.transaction()?;
            let queued = db::rows(
                &tx,
                "SELECT e.id,t.plan_json FROM execution_attempt e JOIN processing_task t ON t.id=e.task_id JOIN analysis a ON a.id=t.analysis_id WHERE e.status='queued' AND (a.submission_json IS NULL OR t.plan_json IS NOT NULL)",
                [],
            )?;
            for row in queued {
                if serde_json::from_value::<ExecutionPlan>(row["plan_json"].clone()).is_err()
                    || row["plan_json"]["schema_version"] != fll_contracts::PLAN_VERSION
                {
                    tx.execute("UPDATE execution_attempt SET status='interrupted',error_json=?1,finished_at=unixepoch() WHERE id=?2 AND status='queued'",
                        params![json!(Error::new("plan_required", "upgrade", "处理方案版本已变化，请重新分析并创建任务")).to_string(),row["id"].as_str()])?;
                }
            }
            tx.execute("UPDATE analysis SET status=CASE WHEN cancel_requested_at IS NULL THEN 'interrupted' ELSE 'canceled' END,error_json=CASE WHEN cancel_requested_at IS NULL THEN ?1 ELSE ?2 END WHERE status='running'",
                params![json!(Error::new("interrupted","recovery","后台中断，请重新分析").retryable()).to_string(),
                        json!(Error::new("canceled","recovery","分析已取消")).to_string()])?;
            tx.execute("UPDATE worker_state SET paused=1 WHERE EXISTS(SELECT 1 FROM analysis WHERE status='queued') OR EXISTS(SELECT 1 FROM execution_attempt WHERE status IN ('queued','running','validating','publishing','reconciling'))",[])?;
            db::bump(&tx)?;
            tx.commit()?;
            self.service
                .events
                .lifecycle("recovering", self.health.clone());
        }
        self.recovering = true;
        let service = self.service.clone();
        thread::spawn(move || {
            let outcomes = rows
                .iter()
                .map(|r| publisher::reconcile(r, &service.stopping))
                .collect();
            let _ = service.internal(Internal::Recovered(outcomes));
        });
        Ok(())
    }
    fn command(&mut self, name: &str, body: &Value, prepared: Preparation) -> Result<Value> {
        if name == "queue/list" {
            return crate::queue::list(&self.db);
        }
        if name == "snapshot" {
            let mut value = self.service.events.snapshot();
            for (k, v) in queries::summary(&self.db)?.as_object().unwrap() {
                value[k] = v.clone();
            }
            return Ok(value);
        }
        if name == "receipt" {
            return Ok(queries::receipt(
                &self.db,
                body["operation"].as_str().unwrap_or(""),
                &body["body"],
            )?
            .unwrap_or(Value::Null));
        }
        if let Some(value) = queries::receipt(&self.db, name, body)? {
            return Ok(value);
        }
        if self.service.stopping.load(Ordering::SeqCst) {
            return Err(Error::new("worker_stopping", "command", "后台正在退出"));
        }
        if !self.service.ready.load(Ordering::SeqCst) && !matches!(name, "shutdown" | "reconcile") {
            return Err(Error::new(
                "worker_not_ready",
                "command",
                "后台正在恢复或组件不可用",
            ));
        }
        let mut pause_request = None;
        let mut signals = Vec::new();
        let mut reconcile_id = None;
        let tx = self.db.transaction()?;
        let mut response = json!({"request_id":body["request_id"],"accepted":true});
        match name {
            "analyze" | "compress/submit" => {
                let (inputs, output) = match prepared {
                    Preparation::Inputs(inputs) => (inputs, None),
                    Preparation::Submission(inputs, dir) => (inputs, Some(dir)),
                    _ => return Err(Error::new("invalid_request", "command", "缺少预检查输入")),
                };
                if body.get("profile").is_some_and(|p| !p.is_string()) {
                    return Err(Error::new(
                        "invalid_profile",
                        "analysis",
                        "分析档位需要字符串",
                    ));
                }
                let profile = if output.is_some() && !body["intent"]["target_bytes"].is_null() {
                    "size_budget"
                } else {
                    body["profile"].as_str().unwrap_or("basic")
                };
                if !["basic", "size_budget", "split", "advice", "advice_ai"].contains(&profile) {
                    return Err(Error::new("invalid_profile", "analysis", "分析档位无效"));
                }
                let mut ids = vec![];
                let mut tasks = vec![];
                let mut attempts = vec![];
                for input in inputs {
                    let source = crate::uid();
                    let id = crate::uid();
                    tx.execute(
                        "INSERT INTO media_source VALUES(?1,?2,unixepoch())",
                        params![source, input],
                    )?;
                    let order = db::order(&tx)?;
                    tx.execute("INSERT INTO analysis(id,source_id,source_fingerprint,status,queue_order,created_at,analysis_profile) VALUES(?1,?2,'null','queued',?3,unixepoch(),?4)",params![id,source,order,profile])?;
                    if let Some(output) = &output {
                        let task = crate::uid();
                        let mut options = json!({"preset":body["preset"],"format":body["format"]});
                        if let Some(flag) = body.get("preempt") {
                            if flag != true || body["placement"] != "next" {
                                return Err(Error::new(
                                    "invalid_arguments",
                                    "queue",
                                    "抢占需要队首位置",
                                ));
                            }
                            if !cfg!(target_os = "macos")
                                || self.health["capabilities"]["h264_execution_pause"] != true
                            {
                                return Err(Error::new(
                                    "control_unsupported",
                                    "queue",
                                    "当前运行组件不支持抢占 H.264 压缩",
                                ));
                            }
                            options["preempt_group"] = body["request_id"].clone();
                        }
                        tx.execute(
                            "UPDATE analysis SET submission_json=?1 WHERE id=?2",
                            params![options.to_string(), id],
                        )?;
                        tx.execute("INSERT INTO processing_task(id,analysis_id,preset_json,output_directory,created_at,intent_json) VALUES(?1,?2,?3,?4,unixepoch(),?5)",params![task,id,options.to_string(),output,body["intent"].to_string()])?;
                        attempts.push(enqueue(&tx, &task)?);
                        tasks.push(task);
                    }
                    ids.push(id);
                }
                if output.is_some() {
                    crate::queue::insert_batch(&tx, &attempts, &body["placement"])?;
                    response["task_ids"] = json!(tasks);
                    response["attempt_ids"] = json!(attempts);
                }
                response["analysis_ids"] = json!(ids);
            }
            "execute" => {
                let Preparation::Tasks(tasks) = prepared else {
                    return Err(Error::new("invalid_request", "command", "缺少处理方案"));
                };
                let mut mapping = vec![];
                let mut tids = vec![];
                let mut aids = vec![];
                for p in tasks {
                    let a = queries::analysis(&tx, &p.analysis_id)?;
                    if a["status"] != "succeeded" || a["facts_digest"] != p.plan.facts_digest {
                        return Err(Error::new("analysis_stale", "command", "分析结果失效"));
                    }
                    let task = crate::uid();
                    tx.execute("INSERT INTO processing_task(id,analysis_id,preset_json,output_directory,created_at,intent_json,plan_json,plan_digest) VALUES(?1,?2,?3,?4,unixepoch(),?5,?6,?7)",params![task,p.analysis_id,serde_json::to_string(&p.plan.selection)?,p.output,serde_json::to_string(&p.plan.intent)?,serde_json::to_string(&p.plan)?,p.plan.plan_digest])?;
                    aids.push(enqueue(&tx, &task)?);
                    mapping.push(json!({"analysis_id":p.analysis_id,"segment":p.plan.segment,"task_id":task}));
                    tids.push(task);
                }
                response["outputs"] = json!(mapping);
                response["task_ids"] = json!(tids);
                response["attempt_ids"] = json!(aids);
            }
            "retry" => {
                let task = text(body, "task_id")?;
                match prepared {
                    Preparation::Tasks(plans) => {
                        let saved: String = tx.query_row(
                            "SELECT COALESCE(plan_digest,'') FROM processing_task WHERE id=?1",
                            [task],
                            |r| r.get(0),
                        )?;
                        if plans.first().is_none_or(|p| p.plan.plan_digest != saved) {
                            return Err(Error::new("plan_stale", "command", "原任务需要重新规划"));
                        }
                    }
                    Preparation::DeferredRetry => {
                        let aid = crate::uid();
                        let order = db::order(&tx)?;
                        let changed=tx.execute("INSERT INTO analysis(id,source_id,source_fingerprint,status,queue_order,created_at,analysis_profile,submission_json) SELECT ?1,a.source_id,'null','queued',?2,unixepoch(),a.analysis_profile,a.submission_json FROM processing_task t JOIN analysis a ON t.analysis_id=a.id WHERE t.id=?3 AND t.plan_json IS NULL AND a.submission_json IS NOT NULL",params![aid,order,task])?;
                        if changed != 1 {
                            return Err(Error::new("plan_stale", "command", "任务方案已变化"));
                        }
                        tx.execute(
                            "UPDATE processing_task SET analysis_id=?1 WHERE id=?2",
                            params![aid, task],
                        )?;
                        response["analysis_ids"] = json!([aid]);
                    }
                    _ => return Err(Error::new("plan_required", "command", "缺少重试核验")),
                }
                let status:String=tx.query_row("SELECT status FROM execution_attempt WHERE task_id=?1 ORDER BY attempt_number DESC LIMIT 1",[task],|r|r.get(0))?;
                if !matches!(status.as_str(), "failed" | "canceled" | "interrupted") {
                    return Err(Error::new(
                        "task_active",
                        "command",
                        "仅失败、取消或中断任务可重试",
                    ));
                }
                response["task_ids"] = json!([task]);
                response["attempt_ids"] = json!([enqueue(&tx, task)?]);
            }
            "cancel" => {
                let analysis = body["analysis_id"].as_str();
                let attempt = body["attempt_id"].as_str();
                if analysis.is_some() == attempt.is_some() {
                    return Err(Error::new(
                        "cancel_target",
                        "command",
                        "指定一个 analysis_id 或 attempt_id",
                    ));
                }
                let owner: Option<String> = if let Some(a) = analysis {
                    tx.query_row("SELECT e.id FROM analysis a JOIN processing_task t ON t.analysis_id=a.id JOIN execution_attempt e ON e.task_id=t.id WHERE a.id=?1 AND a.submission_json IS NOT NULL AND a.status IN ('queued','running') ORDER BY e.attempt_number DESC LIMIT 1",[a],|r|r.get(0)).optional()?
                } else {
                    None
                };
                let attempt = attempt.or(owner.as_deref());
                let analysis = analysis.filter(|_| owner.is_none());
                let id = analysis.or(attempt).unwrap();
                let table = if analysis.is_some() {
                    "analysis"
                } else {
                    "execution_attempt"
                };
                let status: Option<String> = tx
                    .query_row(
                        &format!("SELECT status FROM {table} WHERE id=?1"),
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let status =
                    status.ok_or_else(|| Error::new("not_found", "command", "取消目标不存在"))?;
                if matches!(status.as_str(), "publishing" | "reconciling") {
                    response["accepted"] = json!(false);
                    response["result"] = json!(status);
                } else if matches!(status.as_str(), "queued" | "running" | "validating") {
                    tx.execute(&format!("UPDATE {table} SET cancel_requested_at=unixepoch(),status=CASE WHEN status='queued' THEN 'canceled' ELSE status END WHERE id=?1"),[id])?;
                    if attempt.is_some() && status == "queued" {
                        tx.execute("UPDATE analysis SET status='canceled',cancel_requested_at=unixepoch() WHERE submission_json IS NOT NULL AND status='queued' AND id=(SELECT t.analysis_id FROM processing_task t JOIN execution_attempt e ON e.task_id=t.id WHERE e.id=?1)",[id])?;
                        tx.execute(
                            "UPDATE execution_attempt SET finished_at=unixepoch() WHERE id=?1",
                            [id],
                        )?;
                    }
                    signals.push(id.to_string());
                    response["result"] = json!("accepted");
                } else {
                    response["accepted"] = json!(false);
                    response["result"] = json!("already_terminal");
                }
            }
            "execution/pause" | "execution/resume" => {
                if !cfg!(target_os = "macos")
                    || self.health["capabilities"]["h264_execution_pause"] != true
                {
                    return Err(Error::new(
                        "control_unsupported",
                        "execute",
                        "当前运行组件不支持 macOS H.264 执行暂停",
                    ));
                }
                let task = text(body, "task_id")?;
                let invalid = || {
                    Error::new(
                        "execution_not_encoding",
                        "execute",
                        "任务须处于 H.264 压缩编码阶段",
                    )
                };
                let active = self.active.as_ref().ok_or_else(invalid)?;
                if pausable_task(&tx, &self.service.events, active)?.as_deref() != Some(task) {
                    return Err(invalid());
                }
                let paused = name == "execution/pause";
                pause_request = Some(paused);
                response["attempt_id"] = json!(active.id);
            }
            "queue/move" | "queue/reorder" => {
                crate::queue::edit(&tx, name, body)?;
                response["queue_revision"] = json!(crate::queue::revision(&tx)?);
            }
            "queue/top" => {
                crate::queue::check_revision(&tx, name, body)?;
                let task = text(body, "task_id")?;
                let order = db::order(&tx)?;
                if tx.execute(
                    "UPDATE execution_attempt SET promoted_order=?1 WHERE task_id=?2 AND status='queued'",
                    params![order, task],
                )? == 0 {
                    return Err(Error::new("task_not_queued", "command", "仅等待中的任务可置顶"));
                }
                response["task_id"] = json!(task);
            }
            "queue/pause" | "queue/resume" => {
                tx.execute("UPDATE worker_state SET paused=?1", [name == "queue/pause"])?;
            }
            "reconcile" => {
                let id = text(body, "attempt_id")?;
                let status: String = tx.query_row(
                    "SELECT status FROM execution_attempt WHERE id=?1",
                    [id],
                    |r| r.get(0),
                )?;
                if status != "reconciling" || self.recovering {
                    return Err(Error::new(
                        "reconcile_state",
                        "command",
                        "该执行当前无法重新核对",
                    ));
                }
                response["reconcile_id"] = json!(crate::uid());
                reconcile_id = Some(id.to_owned());
            }
            "shutdown" => {
                tx.execute("UPDATE worker_state SET paused=1", [])?;
                for active in self.active.iter().chain(&self.suspended) {
                    let id = &active.id;
                    let state: Option<String> = tx
                        .query_row(
                            "SELECT status FROM execution_attempt WHERE id=?1",
                            [id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if state.as_deref() != Some("publishing") {
                        tx.execute("UPDATE execution_attempt SET cancel_requested_at=unixepoch() WHERE id=?1",[id])?;
                        tx.execute(
                            "UPDATE analysis SET cancel_requested_at=unixepoch() WHERE id=?1",
                            [id],
                        )?;
                        signals.push(id.clone());
                    }
                }
            }
            _ => return Err(Error::new("unknown_command", "command", "未知命令")),
        }
        if matches!(name, "compress/submit" | "execute" | "retry")
            && let Some(ids) = response["task_ids"].as_array()
        {
            let entries = queries::submission_metadata(&tx, ids)?;
            response["metadata_pending"] =
                json!(entries.iter().any(|e| e["metadata_pending"] == true));
            response["metadata"] = json!(entries);
        }
        tx.execute(
            "INSERT INTO request_receipts VALUES(?1,?2,?3)",
            params![
                text(body, "request_id")?,
                queries::request_digest(name, body),
                response.to_string()
            ],
        )?;
        db::bump(&tx)?;
        tx.commit()?;
        if let Some(paused) = pause_request
            && let Some(active) = self.active.as_mut()
        {
            active.manual_pause = paused;
            active.pause.set(paused);
        }
        if !signals.is_empty() {
            publisher::fault("cancel_committed");
        }
        for job in self.active.iter().chain(&self.suspended) {
            if signals.contains(&job.id) {
                job.cancel.store(true, Ordering::SeqCst);
            }
        }
        if name == "shutdown" {
            self.service.stopping.store(true, Ordering::SeqCst);
            self.service
                .events
                .lifecycle("stopping", self.health.clone());
        }
        if let Some(id) = reconcile_id {
            self.recover(Some(&id))?;
        }
        self.notify()?;
        Ok(response)
    }
    fn internal(&mut self, message: Internal) -> Result<Value> {
        match message {
            Internal::Analyzed { analysis_id, facts } => {
                let tx = self.db.transaction()?;
                tx.execute("UPDATE analysis SET status='succeeded',media_json=?1,source_fingerprint=?2,facts_schema=?3,analyzer_version=?4,facts_digest=?5 WHERE id=?6 AND status='running'",params![facts.to_string(),facts["source_stamp"].to_string(),facts["schema_version"].as_i64(),facts["analyzer_version"].as_str(),facts["facts_digest"].as_str(),analysis_id])?;
                db::bump(&tx)?;
                tx.commit()?;
                self.notify()?;
            }
            Internal::Planned {
                attempt_id,
                task_id,
                plan,
                temp,
            } => {
                let tx = self.db.transaction()?;
                tx.execute("UPDATE processing_task SET plan_json=?1,plan_digest=?2,preset_json=?3 WHERE id=?4",params![serde_json::to_string(&*plan)?,plan.plan_digest,serde_json::to_string(&plan.selection)?,task_id])?;
                tx.execute(
                    "UPDATE execution_attempt SET temp_path=?1,cleanup_state='pending' WHERE id=?2",
                    params![temp.to_string_lossy(), attempt_id],
                )?;
                db::bump(&tx)?;
                tx.commit()?;
                self.notify()?;
            }
            Internal::Temp {
                id,
                identity,
                workspace,
                workspace_identity,
            } => {
                let tx = self.db.transaction()?;
                tx.execute("UPDATE execution_attempt SET temp_identity_json=?1,cleanup_state='pending',workspace_path=?3,workspace_identity_json=?4 WHERE id=?2 AND status='running'",params![identity.to_string(),id,workspace,workspace_identity.to_string()])?;
                let canceled: bool = tx.query_row(
                    "SELECT cancel_requested_at IS NOT NULL FROM execution_attempt WHERE id=?1",
                    [&id],
                    |r| r.get(0),
                )?;
                tx.commit()?;
                if canceled {
                    return Err(Error::new("canceled", "execute", "任务已取消"));
                }
            }
            Internal::Phase { id } => {
                let tx = self.db.transaction()?;
                if tx.execute("UPDATE execution_attempt SET status='validating' WHERE id=?1 AND status='running'",[id])?>0{db::bump(&tx)?;}
                tx.commit()?;
                self.notify()?;
            }
            Internal::Validation { id, report } => {
                let tx = self.db.transaction()?;
                tx.execute("UPDATE execution_attempt SET status='validating',validation_json=?1 WHERE id=?2 AND status IN ('running','validating')",params![report.to_string(),id])?;
                db::bump(&tx)?;
                tx.commit()?;
                self.notify()?;
            }
            Internal::Publishing {
                id,
                path,
                size,
                hash,
                identity,
            } => {
                let tx = self.db.transaction()?;
                let(status,canceled):(String,bool)=tx.query_row("SELECT status,cancel_requested_at IS NOT NULL FROM execution_attempt WHERE id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?)))?;
                if status != "publishing" && (status != "validating" || canceled) {
                    return Err(Error::new(
                        "canceled",
                        "publishing",
                        "发布前任务已取消或失效",
                    ));
                }
                tx.execute("INSERT INTO output_artifact(id,attempt_id,final_path,status,size_bytes,sha256,file_identity_json) VALUES(?1,?2,?3,'publishing',?4,?5,?6) ON CONFLICT(attempt_id) DO UPDATE SET final_path=excluded.final_path",params![crate::uid(),id,path,size as i64,hash,identity.to_string()])?;
                tx.execute(
                    "UPDATE execution_attempt SET status='publishing' WHERE id=?1",
                    [&id],
                )?;
                db::bump(&tx)?;
                tx.commit()?;
                self.notify()?;
            }
            Internal::Finish { id, kind, result } => {
                let tx = self.db.transaction()?;
                let table = if kind == "analyze" {
                    "analysis"
                } else {
                    "execution_attempt"
                };
                let (old, cancel): (String, bool) = tx.query_row(
                    &format!(
                        "SELECT status,cancel_requested_at IS NOT NULL FROM {table} WHERE id=?1"
                    ),
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let mut status = if result.is_ok() {
                    "succeeded"
                } else {
                    "failed"
                };
                let mut error = result.as_ref().err().cloned();
                if cancel && old != "publishing" {
                    status = "canceled";
                    error = Some(Error::new("canceled", "operation", "任务已取消"));
                } else if result.is_err() && old == "publishing" {
                    status = "reconciling";
                }
                if kind == "analyze" {
                    let facts = if status == "succeeded" {
                        result.as_ref().ok()
                    } else {
                        None
                    };
                    tx.execute("UPDATE analysis SET status=?1,media_json=?2,error_json=?3,source_fingerprint=?4,facts_schema=?5,analyzer_version=?6,facts_digest=?7 WHERE id=?8",params![status,facts.map(Value::to_string),error.as_ref().map(|e|json!(e).to_string()),facts.map(|f|f["source_stamp"].to_string()).unwrap_or("null".into()),facts.and_then(|f|f["schema_version"].as_i64()),facts.and_then(|f|f["analyzer_version"].as_str()),facts.and_then(|f|f["facts_digest"].as_str()),id])?;
                } else {
                    tx.execute("UPDATE analysis SET status=?1,error_json=?2 WHERE status='running' AND submission_json IS NOT NULL AND id=(SELECT t.analysis_id FROM processing_task t JOIN execution_attempt e ON e.task_id=t.id WHERE e.id=?3)",params![status,error.as_ref().map(|e|json!(e).to_string()),id])?;
                    tx.execute("UPDATE execution_attempt SET status=?1,error_json=?2,finished_at=CASE WHEN ?1='reconciling' THEN NULL ELSE unixepoch() END WHERE id=?3",params![status,error.as_ref().map(|e|json!(e).to_string()),id])?;
                    tx.execute(
                        "UPDATE output_artifact SET status=?1 WHERE attempt_id=?2",
                        params![
                            if status == "succeeded" {
                                "succeeded"
                            } else if status == "reconciling" {
                                "publishing"
                            } else {
                                "failed"
                            },
                            id
                        ],
                    )?;
                }
                db::bump(&tx)?;
                tx.commit()?;
                publisher::fault("terminal_committed");
                if self.suspended.as_ref().is_some_and(|job| job.id == id) {
                    self.suspended = None;
                } else {
                    self.active = None;
                }
                self.service.events.clear(&id);
                if kind != "analyze" && status != "reconciling" {
                    self.cleaning.insert(id);
                }
                self.notify()?;
                return Ok(json!({"status":status}));
            }
            Internal::Cleanup { id, error } => {
                self.cleaning.remove(&id);
                self.db.execute(
                    "UPDATE execution_attempt SET cleanup_state=?1 WHERE id=?2",
                    params![if error.is_some() { "error" } else { "done" }, id],
                )?;
                if let Some(error) = error {
                    eprintln!("cleanup {id}: {error}");
                }
            }
            Internal::Recovered(outcomes) => {
                let tx = self.db.transaction()?;
                for r in outcomes {
                    let status = r["status"].as_str().unwrap();
                    tx.execute("UPDATE execution_attempt SET status=?1,error_json=?2,finished_at=CASE WHEN ?1='reconciling' THEN NULL ELSE unixepoch() END WHERE id=?3 AND status IN ('running','validating','publishing','reconciling')",params![status,if r["error"].is_null(){None}else{Some(r["error"].to_string())},r["id"].as_str()])?;
                    tx.execute(
                        "UPDATE output_artifact SET status=?1 WHERE attempt_id=?2",
                        params![
                            if status == "succeeded" {
                                "succeeded"
                            } else if status == "reconciling" {
                                "publishing"
                            } else {
                                "failed"
                            },
                            r["id"].as_str()
                        ],
                    )?;
                }
                db::bump(&tx)?;
                tx.commit()?;
                self.recovering = false;
                let ready = self.health["available"] == true;
                self.service.ready.store(ready, Ordering::SeqCst);
                self.service.events.lifecycle(
                    if self.service.stopping.load(Ordering::SeqCst) {
                        "stopping"
                    } else if ready {
                        "ready"
                    } else {
                        "degraded"
                    },
                    self.health.clone(),
                );
                self.notify()?;
                let mut cleanup = db::rows(
                    &self.db,
                    "SELECT id,temp_path,temp_identity_json,workspace_path,workspace_identity_json FROM execution_attempt WHERE status IN ('succeeded','failed','canceled','interrupted') AND temp_path IS NOT NULL AND cleanup_state!='done'",
                    [],
                )?;
                cleanup.retain(|row| self.cleaning.insert(row["id"].as_str().unwrap().to_owned()));
                let service = self.service.clone();
                thread::spawn(move || {
                    for row in cleanup {
                        let Some(path) = row["temp_path"].as_str() else {
                            continue;
                        };
                        let id = row["id"].as_str().unwrap();
                        let error = storage::cleanup(
                            id,
                            std::path::Path::new(path),
                            &row["temp_identity_json"],
                        )
                        .err();
                        let workspace_error = row["workspace_path"].as_str().and_then(|p| {
                            storage::cleanup_workspace(
                                id,
                                std::path::Path::new(p),
                                &row["workspace_identity_json"],
                            )
                            .err()
                        });
                        let error = error.or(workspace_error);
                        let _ = service.internal(Internal::Cleanup {
                            id: id.into(),
                            error,
                        });
                    }
                });
            }
        }
        Ok(json!({"accepted":true}))
    }
    fn dispatch(&mut self) -> Result<()> {
        if let Some(active) = self.active.as_ref() {
            if self.suspended.is_some() {
                return Ok(());
            }
            if self.preempt_head.is_none()
                || self.preempt_head == active.preempt_group
                || active.cancel.load(Ordering::SeqCst)
            {
                active.pause.set(active.manual_pause);
                return Ok(());
            }
            if pausable_task(&self.db, &self.service.events, active)?.is_none() {
                return Ok(());
            }
            active.pause.set(true);
            if !active.pause.confirmed() {
                return Ok(());
            }
            self.service.events.suspend();
            self.suspended = self.active.take();
        }
        if self.suspended.as_ref().is_some_and(|job| {
            self.preempt_head.is_none() || job.preempt_group == self.preempt_head
        }) && let Some(original) = self.suspended.take()
        {
            self.service.events.restore();
            original.pause.set(original.manual_pause);
            self.active = Some(original);
            self.notify()?;
            return Ok(());
        }
        self.schedule()
    }
    fn schedule(&mut self) -> Result<()> {
        let paused: bool = self
            .db
            .query_row("SELECT paused FROM worker_state", [], |r| r.get(0))?;
        if paused {
            return Ok(());
        }
        let next = queries::next_queued(&self.db)?;
        let Some((kind, id)) = next else {
            return Ok(());
        };
        let job = if kind == "analyze" {
            queries::analysis(&self.db, &id)?
        } else {
            db::rows(&self.db,"SELECT e.*,t.plan_json,t.intent_json,t.output_directory,t.analysis_id,a.submission_json,a.analysis_profile,a.media_json,s.canonical_path AS input FROM execution_attempt e JOIN processing_task t ON t.id=e.task_id JOIN analysis a ON a.id=t.analysis_id JOIN media_source s ON s.id=a.source_id WHERE e.id=?1",[&id])?.remove(0)
        };
        let cached = if kind == "analyze"
            && !matches!(
                job["analysis_profile"].as_str(),
                Some("advice" | "advice_ai")
            ) {
            db::rows(&self.db,"SELECT a.media_json FROM analysis a JOIN media_source s ON s.id=a.source_id WHERE s.canonical_path=?1 AND a.status='succeeded' AND a.facts_schema=?2 AND a.analysis_profile=?3 ORDER BY a.queue_order DESC LIMIT 1",params![job["input"].as_str(),fll_contracts::FACTS_VERSION,job["analysis_profile"].as_str()])?.pop().map(|v|v["media_json"].clone())
        } else {
            None
        };
        let deferred =
            kind == "execute" && job["plan_json"].is_null() && !job["submission_json"].is_null();
        let temp = if kind == "execute" && !deferred {
            let plan: ExecutionPlan = serde_json::from_value(job["plan_json"].clone())?;
            Some(output_temp(&job, &id, &plan)?)
        } else {
            None
        };
        let tx = self.db.transaction()?;
        if kind == "analyze" {
            tx.execute(
                "UPDATE analysis SET status='running' WHERE id=?1 AND status='queued'",
                [&id],
            )?;
        } else {
            if deferred {
                tx.execute("UPDATE analysis SET status='running',error_json=NULL,cancel_requested_at=NULL WHERE id=?1",[text(&job,"analysis_id")?])?;
            }
            tx.execute("UPDATE execution_attempt SET status='running',temp_path=?1,cleanup_state=CASE WHEN ?1 IS NULL THEN 'done' ELSE 'pending' END,started_at=unixepoch(),workspace_path=?3 WHERE id=?2 AND status='queued'",params![temp.as_ref().and_then(|p|p.to_str()),id,if kind=="execute"{Some(self.service.config.database.parent().unwrap().join("work").join(&id).to_string_lossy().into_owned())}else{None}])?;
        }
        db::bump(&tx)?;
        tx.commit()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(host::PauseControl::default());
        self.active = Some(ActiveJob {
            id: id.clone(),
            cancel: cancel.clone(),
            pause: pause.clone(),
            manual_pause: false,
            preempt_group: self.preempt_head.clone(),
        });
        self.notify()?;
        let service = self.service.clone();
        thread::spawn(move || execute_job(service, kind, id, job, cached, temp, cancel, pause));
        Ok(())
    }
}
fn pausable_task(db: &Connection, events: &Events, active: &ActiveJob) -> Result<Option<String>> {
    let snapshot = events.snapshot();
    let event = &snapshot["active"]["event"];
    if event["operation_id"] != active.id
        || !matches!(event["state"].as_str(), Some("running" | "paused"))
        || (event["processed_time_us"].is_null() && !active.pause.requested())
    {
        return Ok(None);
    }
    Ok(db.query_row("SELECT t.id FROM execution_attempt e JOIN processing_task t ON t.id=e.task_id
        WHERE e.id=?1 AND e.status='running' AND e.cancel_requested_at IS NULL
        AND json_extract(t.intent_json,'$.operation')='compress' AND json_extract(t.plan_json,'$.parameters.video.encoder')='libx264'",
        [&active.id],|r|r.get(0)).optional()?)
}
pub fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| Error::new("invalid_request", "request", format!("缺少有效 {key}")))
}
fn enqueue(db: &Connection, task: &str) -> Result<String> {
    let id = crate::uid();
    let order = db::order(db)?;
    db.execute("INSERT INTO execution_attempt(id,task_id,attempt_number,queue_order,status) SELECT ?1,?2,COALESCE(MAX(attempt_number),0)+1,?3,'queued' FROM execution_attempt WHERE task_id=?2",params![id,task,order])?;
    Ok(id)
}
fn output_temp(job: &Value, id: &str, plan: &ExecutionPlan) -> Result<PathBuf> {
    let extension = &plan.output.extension;
    if extension.is_empty() || !extension.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(Error::new("invalid_output", "execute", "输出扩展名无效"));
    }
    Ok(PathBuf::from(text(job, "output_directory")?)
        .join(format!(".framelean-{id}.partial.{extension}")))
}

fn plan_submission(
    service: &Service,
    id: &str,
    job: &mut Value,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let analyze = FllCommand::Analyze {
        input: text(job, "input")?.to_owned(),
        cached: None,
        profile: text(job, "analysis_profile")?.into(),
    };
    let run = |operation| {
        host::run(
            &service.config.engine,
            &service.config.library,
            &service.config.runtime.join("logs"),
            &FllRequest {
                schema_version: JSON_VERSION,
                operation_id: crate::uid(),
                operation,
            },
            cancel,
            None,
            None,
            |pid, event| service.events.progress(id, pid, json!(event)),
        )
    };
    let facts = run(analyze)?;
    service.internal(Internal::Analyzed {
        analysis_id: text(job, "analysis_id")?.into(),
        facts: facts.clone(),
    })?;
    let media: MediaFacts = serde_json::from_value(facts.clone())?;
    let intent: fll_contracts::Intent = serde_json::from_value(job["intent_json"].clone())?;
    let options = run(FllCommand::Options {
        media: media.clone(),
        intent: intent.clone(),
    })?;
    let request = &job["submission_json"];
    crate::gateway::source_observation(job, &media)?;
    let selection = crate::select_option(
        &options,
        request["preset"].as_str(),
        request["format"].as_str(),
    )?;
    let set: fll_contracts::PlanSet = serde_json::from_value(run(FllCommand::Plan {
        media,
        intent,
        selection: serde_json::from_value(selection)?,
    })?)?;
    let [plan]: [ExecutionPlan; 1] = set
        .plans
        .try_into()
        .map_err(|_| Error::new("plan_required", "planning", "压缩任务需要一个输出方案"))?;
    let path = output_temp(job, id, &plan)?;
    job["plan_json"] = json!(plan);
    job["media_json"] = facts;
    service.internal(Internal::Planned {
        attempt_id: id.to_owned(),
        task_id: text(job, "task_id")?.into(),
        plan: Box::new(plan),
        temp: path.clone(),
    })?;
    Ok(path)
}
#[allow(clippy::too_many_arguments)]
fn execute_job(
    service: Arc<Service>,
    kind: String,
    id: String,
    mut job: Value,
    cached: Option<Value>,
    mut temp: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    pause: Arc<host::PauseControl>,
) {
    let mut identity = Value::Null;
    let workspace = service
        .config
        .database
        .parent()
        .unwrap()
        .join("work")
        .join(&id);
    let mut workspace_identity = Value::Null;
    let result = (|| -> Result<Value> {
        let input = text(&job, "input")?.to_owned();
        if kind == "execute" && job["plan_json"].is_null() {
            temp = Some(plan_submission(&service, &id, &mut job, &cancel)?);
        }
        let operation = if kind == "analyze" {
            FllCommand::Analyze {
                input: input.clone(),
                cached: cached.and_then(|v| serde_json::from_value(v).ok()),
                profile: job["analysis_profile"].as_str().unwrap_or("basic").into(),
            }
        } else {
            let path = temp.as_ref().unwrap();
            storage::directory(path.parent().unwrap())?;
            let file = OpenOptions::new().write(true).create_new(true).open(path)?;
            identity = storage::identity(&file)?;
            drop(file);
            std::fs::create_dir_all(workspace.parent().unwrap())?;
            std::fs::create_dir(&workspace)?;
            workspace_identity = storage::directory_identity(&workspace)?;
            service.internal(Internal::Temp {
                id: id.clone(),
                identity: identity.clone(),
                workspace: workspace.to_string_lossy().into_owned(),
                workspace_identity: workspace_identity.clone(),
            })?;
            let plan: ExecutionPlan = serde_json::from_value(job["plan_json"].clone())?;
            if !plan.metadata_warnings.is_empty() {
                service
                    .events
                    .metadata_warnings(&job["task_id"], &id, &plan.metadata_warnings);
                for warning in &plan.metadata_warnings {
                    eprintln!("任务 {} 元数据提示：{}", job["task_id"], warning.message);
                }
            }
            let work_required = plan
                .resource_hint
                .workspace_bytes
                .saturating_add(16 * 1024 * 1024);
            let output_required = plan
                .resource_hint
                .output_bytes
                .unwrap_or(0)
                .saturating_add(16 * 1024 * 1024);
            if publisher::test_fault("workspace_full")
                || fs2::available_space(&workspace)? < work_required
                || fs2::available_space(path.parent().unwrap())?
                    < output_required.saturating_add(
                        if workspace_identity["volume"] == identity["volume"] {
                            plan.resource_hint.workspace_bytes
                        } else {
                            0
                        },
                    )
            {
                return Err(Error::new(
                    "disk_space",
                    "preflight",
                    "工作卷或输出卷可用空间不足，请释放空间后重试",
                )
                .retryable());
            }

            FllCommand::Execute {
                input: input.clone(),
                temp: path.to_string_lossy().into_owned(),
                workspace: workspace.to_string_lossy().into_owned(),
                media: serde_json::from_value::<MediaFacts>(job["media_json"].clone())?,
                plan: Box::new(plan),
                grant: ResourceGrant::default(),
            }
        };
        let mut validating = false;
        let result = host::run(
            &service.config.engine,
            &service.config.library,
            &service.config.runtime.join("logs"),
            &FllRequest {
                schema_version: JSON_VERSION,
                operation_id: id.clone(),
                operation,
            },
            &cancel,
            None,
            Some(&pause),
            |pid, event| {
                service.events.progress(&id, pid, json!(event));
                if event.state == "validating" && !validating {
                    validating = true;
                    let _ = service.internal(Internal::Phase { id: id.clone() });
                    publisher::fault("validating");
                }
            },
        )?;
        if let Some(path) = &temp {
            service.internal(Internal::Validation {
                id: id.clone(),
                report: result["validation"].clone(),
            })?;
            publisher::fault("validating");
            publisher::publish(
                &service,
                &id,
                path,
                &input,
                &serde_json::from_value(job["plan_json"].clone())?,
                &cancel,
            )
        } else {
            Ok(result)
        }
    })();
    let kind_is_execute = kind == "execute";
    let finished = service.internal(Internal::Finish {
        id: id.clone(),
        kind,
        result,
    });
    if let Ok(response) = finished
        && response["status"] != "reconciling"
        && kind_is_execute
    {
        let error = temp
            .as_ref()
            .and_then(|path| storage::cleanup(&id, path, &identity).err())
            .or(storage::cleanup_workspace(&id, &workspace, &workspace_identity).err());
        let _ = service.internal(Internal::Cleanup { id, error });
    }
}
