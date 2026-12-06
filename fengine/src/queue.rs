use crate::{Error, Result, coordinator::text, repository};
use rusqlite::{Connection, Transaction, params};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) fn revision(c: &Connection) -> Result<i64> {
    Ok(c.query_row(
        "SELECT queue_revision FROM worker_state WHERE id=1",
        [],
        |r| r.get(0),
    )?)
}

fn waiting(c: &Connection) -> Result<Vec<Value>> {
    repository::rows(
        c,
        "SELECT e.task_id,e.id AS attempt_id,s.canonical_path AS input,e.promoted_order,e.slot_offset,
        COALESCE(e.dispatch_order,e.queue_order) AS slot FROM execution_attempt e
        JOIN processing_task t ON t.id=e.task_id JOIN analysis a ON a.id=t.analysis_id
        JOIN media_source s ON s.id=a.source_id WHERE e.status='queued'
        ORDER BY e.promoted_order DESC,slot,e.slot_offset",
        [],
    )
}

pub(crate) fn list(c: &Connection) -> Result<Value> {
    let items: Vec<_> = waiting(c)?
        .into_iter()
        .map(|r| {
            json!({
                "task_id":r["task_id"], "attempt_id":r["attempt_id"], "input":r["input"]
            })
        })
        .collect();
    Ok(json!({"queue_revision": revision(c)?, "items":items}))
}

pub(crate) fn check_revision(tx: &Transaction, name: &str, body: &Value) -> Result<()> {
    if name == "queue/reorder" || body.get("revision").is_some() {
        let expected = body["revision"].as_u64().ok_or_else(|| {
            Error::new("invalid_revision", "queue", "需要 queue list 返回的版本号")
        })?;
        if expected != revision(tx)? as u64 {
            return Err(Error::new(
                "queue_changed",
                "queue",
                "等待队列已变化，请重新运行 queue list 后调整",
            ));
        }
    }
    Ok(())
}

pub(crate) fn edit(tx: &Transaction, name: &str, body: &Value) -> Result<()> {
    check_revision(tx, name, body)?;
    let rows = waiting(tx)?;
    let original: Vec<&str> = rows
        .iter()
        .map(|r| r["task_id"].as_str().unwrap())
        .collect();
    let mut ordered = original.clone();
    if name == "queue/reorder" {
        let invalid = || {
            Error::new(
                "invalid_order",
                "queue",
                "请完整列出所有等待任务，每个任务 ID 只出现一次",
            )
        };
        ordered = body["task_ids"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|v| v.as_str().ok_or_else(invalid))
            .collect::<Result<_>>()?;
        if original.len() != ordered.len()
            || original.iter().collect::<HashSet<_>>() != ordered.iter().collect::<HashSet<_>>()
        {
            return Err(invalid());
        }
    } else {
        let id = text(body, "task_id")?;
        let index = ordered
            .iter()
            .position(|&v| v == id)
            .ok_or_else(|| Error::new("task_not_queued", "queue", "要移动的任务已不在等待队列"))?;
        ordered.remove(index);
        let index = match text(body, "position")? {
            "up" => index.saturating_sub(1),
            "down" => (index + 1).min(ordered.len()),
            "first" => 0,
            "last" => ordered.len(),
            "at" => {
                body["at"]
                    .as_u64()
                    .filter(|n| (1..=original.len() as u64).contains(n))
                    .ok_or_else(|| {
                        Error::new(
                            "invalid_position",
                            "queue",
                            "位置须在 1 到当前等待任务数之间",
                        )
                    })? as usize
                    - 1
            }
            direction @ ("before" | "after") => {
                let anchor = text(body, "anchor")?;
                if anchor == id {
                    return Err(Error::new(
                        "invalid_position",
                        "queue",
                        "参照任务不能是移动任务自身",
                    ));
                }
                ordered.iter().position(|&v| v == anchor).ok_or_else(|| {
                    Error::new("task_not_queued", "queue", "参照任务已不在等待队列")
                })? + usize::from(direction == "after")
            }
            _ => return Err(Error::new("invalid_position", "queue", "未知的插入位置")),
        };
        ordered.insert(index, id);
    }
    // 交换等待执行项占用的调度位置，分析任务保持原位，历史分页仍使用原始入队序号。
    let mut update=tx.prepare("UPDATE execution_attempt SET promoted_order=?1,dispatch_order=?2,slot_offset=?4 WHERE task_id=?3 AND status='queued'")?;
    for ((previous, id), slot) in original.iter().zip(ordered).zip(&rows) {
        if *previous != id {
            update.execute(params![
                slot["promoted_order"].as_i64(),
                slot["slot"].as_i64(),
                id,
                slot["slot_offset"].as_i64()
            ])?;
        }
    }
    Ok(())
}

pub(crate) fn insert_batch(tx: &Transaction, attempts: &[String], placement: &Value) -> Result<()> {
    if placement == "last" {
        return Ok(());
    }
    if placement == "next" {
        let priority = repository::order(tx)?;
        for id in attempts {
            tx.execute(
                "UPDATE execution_attempt SET promoted_order=?1 WHERE id=?2",
                params![priority, id],
            )?;
        }
    } else {
        let anchor = text(placement, "before")?;
        use rusqlite::OptionalExtension;
        let (priority,slot,offset):(i64,i64,i64) = tx.query_row(
            "SELECT promoted_order,COALESCE(dispatch_order,queue_order),slot_offset FROM execution_attempt WHERE task_id=?1 AND status='queued'",
            [anchor], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)) ).optional()?.ok_or_else(||Error::new("task_not_queued","queue","参照任务已不在等待队列，急件未提交"))?;
        tx.execute("UPDATE execution_attempt SET slot_offset=slot_offset+?1 WHERE status='queued' AND promoted_order=?2 AND COALESCE(dispatch_order,queue_order)=?3 AND slot_offset>=?4", params![attempts.len() as i64,priority,slot,offset])?;
        for (i, id) in attempts.iter().enumerate() {
            tx.execute("UPDATE execution_attempt SET promoted_order=?1,dispatch_order=?2,slot_offset=?3 WHERE id=?4",params![priority,slot,offset+i as i64,id])?;
        }
    }
    Ok(())
}
