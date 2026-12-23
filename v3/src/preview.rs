use crate::{contract::*, db, evidence, mastery, objects, views};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
fn base(c: &Connection, root: &Path, activity: &str) -> Result<String> {
    let meta: (String, String, i64, i64) = c.query_row(
        "SELECT uuid,epoch,policy_version,fact_seq FROM instance",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let act: (i64, String, String) = c.query_row(
        "SELECT version,rules_sha,phase FROM activities WHERE id=?1",
        [activity],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut stmt = c.prepare(
        "SELECT id,version,body_sha,rules_sha FROM drafts WHERE activity_id=?1 ORDER BY id",
    )?;
    let drafts = stmt
        .query_map([activity], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut stmt =
        c.prepare("SELECT note_path FROM concepts WHERE note_path IS NOT NULL ORDER BY note_path")?;
    let paths = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let files = paths
        .into_iter()
        .map(|p| {
            let h = match std::fs::read(crate::views::safe_path(root, &p)?) {
                Ok(b) => Some(objects::sha(&b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            Ok((p, h))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(objects::sha(&serde_json::to_vec(&(
        meta, act, drafts, files,
    ))?))
}
fn plan_base(c: &Connection, root: &Path, plan: &ClosePlan) -> Result<String> {
    let mut files = Vec::new();
    for concept in &plan.concepts {
        if let Some(path) = &concept.note_path {
            if path.contains("..")
                || path.contains('\\')
                || !path.starts_with("knowledge/")
                || !path.ends_with(".md")
            {
                return Err(Error::InvalidInput("invalid note path".into()));
            }
            let hash = match std::fs::read(crate::views::safe_path(root, path)?) {
                Ok(bytes) => Some(objects::sha(&bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            files.push((path, hash));
        }
    }
    Ok(objects::sha(&serde_json::to_vec(&(
        base(c, root, &plan.activity_id)?,
        task_info(c, &plan.activity_id)?,
        files,
    ))?))
}
fn task_info(c: &Connection, id: &str) -> Result<(String, String, i64)> {
    Ok(c.query_row("SELECT t.title,t.progress,t.version FROM tasks t JOIN activities a ON t.id=a.task_id WHERE a.id=?",[id],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?)
}
fn summary(c: &Connection, plan: &ClosePlan) -> Result<String> {
    let (title, progress, _) = task_info(c, &plan.activity_id)?;
    let next = json_enum(&plan.task_progress.unwrap_or(TaskProgress::Done));
    let cell = |s: &str| s.replace(['\r', '\n'], " ").replace('|', "\\|");
    let name = |id: &str| -> Result<String> {
        if let Some(v) = plan.concepts.iter().find(|v| v.id == id) {
            return Ok(cell(&v.canonical));
        }
        Ok(cell(
            &c.query_row("SELECT canonical FROM concepts WHERE id=?", [id], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .unwrap_or_else(|| id.to_owned()),
        ))
    };
    let mut text = format!(
        "活动 {} 将关闭。任务「{}」进度 {progress} -> {next}。\n\n",
        cell(&plan.activity_id),
        cell(&title)
    );
    if plan.concepts.is_empty() && plan.aliases.is_empty() && plan.assessments.is_empty() {
        text.push_str("本次关闭不新增概念、别名或正式评估。讲课笔记、诊断基线和跟进活动通常如此；正式概念条目在正式评估或后续 concept_scan 时补充。\n\n");
    }
    let mut followups = c.prepare("SELECT status,summary FROM teaching_followups WHERE source_activity_id=?1 OR resolved_activity_id=?1 ORDER BY created_ms,id")?;
    let rows = followups
        .query_map([&plan.activity_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !rows.is_empty() {
        text.push_str("教学跟进（只读）：\n");
    }
    for (status, summary) in rows {
        text.push_str(&format!("- [{}] {}\n", cell(&status), cell(&summary)));
    }
    for v in &plan.concepts {
        text.push_str(&format!("- 新建概念：{}\n", cell(&v.canonical)));
    }
    for v in &plan.aliases {
        text.push_str(&format!(
            "- 新增别名：{} → {}\n",
            cell(&v.display),
            name(&v.concept_id)?
        ));
    }
    let mut groups = std::collections::BTreeMap::new();
    for a in &plan.assessments {
        let id = &a.concept_id;
        if !groups.contains_key(id) {
            groups.insert(id, (mastery::events(c, id)?, Vec::new()));
        }
        let event = c.query_row(
            "SELECT a.seq,a.study_day,a.independence,a.hints,a.seenness,
                    a.missing_reason IS NULL,q.fingerprint,q.variation
             FROM attempts a JOIN questions q ON q.id=a.question_id WHERE a.id=?",
            [&a.attempt_id],
            |r| {
                Ok(mastery::MasteryEvent {
                    seq: r.get(0)?,
                    concept_id: id.clone(),
                    study_day: r.get(1)?,
                    result: a.result,
                    needs_retest: a.needs_retest,
                    independence: r.get(2)?,
                    hints: r.get(3)?,
                    seenness: r.get(4)?,
                    original_supported: r.get(5)?,
                    fingerprint: r.get(6)?,
                    variation: r.get(7)?,
                    review_kind: None,
                    review_target: None,
                })
            },
        )?;
        groups.get_mut(id).unwrap().1.push((a, event));
    }
    if !groups.is_empty() {
        text.push_str("\n| 概念名 | 结果 | 首答条件（独立性 / 提示 / 是否见过） | 错因与复测 | 提交后预计掌握状态 |\n| --- | --- | --- | --- | --- |\n");
    }
    let state = |events: &[mastery::MasteryEvent]| {
        let value = mastery::derive_mastery_state(events, &mastery::Policy::default());
        views::state_label(&json_enum(&value.state)).to_owned()
    };
    for (id, (mut events, added)) in groups {
        let before = state(&events);
        events.extend(added.iter().map(|(_, e)| e.clone()));
        let after = state(&events);
        for (a, e) in added {
            let result = match a.result {
                AssessmentResult::Correct => "正确",
                AssessmentResult::Partial => "部分正确",
                AssessmentResult::Incorrect => "错误",
                AssessmentResult::Unable => "无法作答",
                AssessmentResult::Unknown => "未知",
            };
            let hints = e.hints.map_or("未知".into(), |n| n.to_string());
            let cause = a.cause.as_ref().map(json_enum).unwrap_or("无".into());
            let retest = if a.needs_retest {
                "需复测"
            } else {
                "不复测"
            };
            let tip = if e.seenness == "unknown" {
                "（提示：seenness=unknown 不计入独立掌握）"
            } else {
                ""
            };
            text.push_str(&format!("| {} | {result} | {} / {hints} / {} | {cause}，{retest} | {before} → {after}{tip} |\n",name(id)?,e.independence,e.seenness));
        }
    }
    Ok(text)
}
pub fn prepare_close(c: &mut Connection, root: &Path, input: &ClosePlan) -> Result<Preview> {
    let _lifecycle = crate::windows::for_connection(c)?;
    crate::mcp::guard(c)?;
    let initial_base = base(c, root, &input.activity_id)?;
    let mut plan = input.clone();
    for concept in &mut plan.concepts {
        if concept.id.is_empty() {
            concept.id = db::id();
        }
    }
    let mut stmt = c.prepare(
        "SELECT body_sha FROM drafts WHERE activity_id=?1 AND kind='proposal' ORDER BY id",
    )?;
    let hashes = stmt
        .query_map([&plan.activity_id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    for h in hashes {
        let p: ClosePlan = serde_json::from_slice(&objects::read(root, &h)?)?;
        if input.task_progress.is_none() && p.task_progress.is_some() {
            if plan.task_progress.is_some() && plan.task_progress != p.task_progress {
                return Err(Error::InvalidInput(
                    "多个提案任务进度冲突，请在 close 指定 task_progress".into(),
                ));
            }
            plan.task_progress = p.task_progress;
        }
        plan.concepts.extend(p.concepts);
        plan.aliases.extend(p.aliases);
        plan.assessments.extend(p.assessments);
    }
    validate_close(c, &plan)?;
    let bytes = serde_json::to_vec(&plan)?;
    let expected_base = plan_base(c, root, &plan)?;
    let rendered = format!(
        "# 活动收尾确认\n\n{}\n\n以下是完整变更（包含全部新概念、笔记路径、别名和逐概念评估）：\n\n```json\n{}\n```\n",
        summary(c, &plan)?,
        serde_json::to_string_pretty(&plan)?
    );
    let psha = objects::put_bytes(root, &bytes)?;
    let rsha = objects::put_bytes(root, rendered.as_bytes())?;
    db::with_write_tx(c, |tx| {
        crate::mcp::guard(tx)?;
        let phase: String = tx.query_row(
            "SELECT phase FROM activities WHERE id=?1",
            [&plan.activity_id],
            |r| r.get(0),
        )?;
        if phase == "closed" || phase == "cancelled" {
            return Err(Error::Conflict("activity already closed".into()));
        }
        let b = base(tx, root, &plan.activity_id)?;
        if b != initial_base {
            return Err(Error::BaseHashMismatch);
        }
        let b = plan_base(tx, root, &plan)?;
        if b != expected_base {
            return Err(Error::BaseHashMismatch);
        }
        let p = Preview {
            preview_id: db::id(),
            rendered: rendered.clone(),
            rendered_digest: rsha.clone(),
            base_hash: b,
            expires_ms: db::now() + 1_800_000,
        };
        objects::register(tx, &psha, bytes.len(), "plan")?;
        objects::register(tx, &rsha, rendered.len(), "rendered")?;
        tx.execute(
            "INSERT INTO previews(id,binding_hash,base_hash,plan_sha,rendered_sha,expires_ms,consumed_ms) VALUES(?1,?2,?3,?4,?5,?6,NULL)",
            params![
                p.preview_id,
                plan.activity_id,
                p.base_hash,
                psha,
                rsha,
                p.expires_ms
            ],
        )?;
        Ok(p)
    })
}
fn confirm_preview_inner(
    c: &mut Connection,
    root: &Path,
    id: &str,
    digest: &str,
    key: &str,
    source: ConfirmationSource,
    committed: &mut bool,
) -> Result<OperationReceipt> {
    let _lifecycle = crate::windows::for_connection(c)?;
    let request_hash = objects::sha(&serde_json::to_vec(&(id, digest, source))?);
    if let Some(receipt) = replay(c, root, key, &request_hash)? {
        return Ok(receipt);
    }
    let binding: String =
        c.query_row("SELECT preview_kind FROM previews WHERE id=?1", [id], |r| {
            r.get(0)
        })?;
    if binding == "material_attach" {
        return crate::acquisition::confirm_with_outcome(
            c, root, id, digest, key, source, committed,
        );
    }
    if binding == "note" || binding == "concept_scan" {
        let mut receipt =
            crate::views::confirm_with_outcome(c, root, id, digest, key, source, committed)?;
        receipt.warnings = crate::views::post_commit(root);
        crate::views::save_delivery(c, &receipt)?;
        return Ok(receipt);
    }
    if binding != "close" {
        return crate::review::confirm_with_outcome(c, root, id, digest, key, source, committed);
    }
    if key.trim().is_empty() {
        return Err(Error::InvalidInput("empty operation key".into()));
    }
    let mut published = Vec::new();
    let result = db::with_write_tx(c, |tx| {
        *committed = false;
        let before_policy = crate::mastery::all(tx)?;
        if let Some((pid, sha)) = tx
            .query_row(
                "SELECT request_hash,receipt_sha FROM operations WHERE operation_key=?1",
                [key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            if pid != request_hash {
                return Err(Error::IdempotencyConflict);
            }
            return Ok(serde_json::from_slice(&objects::read(root, &sha)?)?);
        }
        let (activity,b,psha,rhash,expires,consumed):(String,String,String,String,i64,Option<i64>)=tx.query_row("SELECT binding_hash,base_hash,plan_sha,rendered_sha,expires_ms,consumed_ms FROM previews WHERE id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?.ok_or_else(||Error::NotFound(id.into()))?;
        if consumed.is_some() {
            return Err(Error::PreviewConsumed);
        }
        if expires <= db::now() {
            return Err(Error::PreviewExpired);
        }
        if rhash != digest {
            return Err(Error::DigestMismatch);
        }
        objects::read(root, &rhash)?;
        let plan: ClosePlan = serde_json::from_slice(&objects::read(root, &psha)?)?;
        validate_close(tx, &plan)?;
        if plan.activity_id != activity {
            return Err(Error::InvariantViolation("preview binding".into()));
        }
        if plan_base(tx, root, &plan)? != b {
            return Err(Error::BaseHashMismatch);
        }
        let seq: i64 = tx.query_row("SELECT fact_seq+1 FROM instance", [], |r| r.get(0))?;
        let receipt = OperationReceipt {
            operation_key: key.into(),
            preview_id: id.into(),
            fact_seq: seq,
            confirmation_source: source,
            warnings: Vec::new(),
        };
        let bytes = serde_json::to_vec(&receipt)?;
        let rsha = objects::sha(&bytes);
        for v in &plan.concepts {
            evidence::insert_concept(tx, v)?;
        }
        for v in &plan.aliases {
            tx.execute(
                "INSERT INTO aliases VALUES(?1,?2,?3)",
                params![evidence::normalize(&v.display), v.display, v.concept_id],
            )?;
        }
        let mut attempts = std::collections::BTreeSet::new();
        for a in &plan.assessments {
            let owner: String = tx.query_row(
                "SELECT activity_id FROM attempts WHERE id=?1",
                [&a.attempt_id],
                |r| r.get(0),
            )?;
            if owner != activity {
                return Err(Error::InvariantViolation(
                    "assessment outside activity".into(),
                ));
            }
            tx.execute(
                "INSERT INTO concept_assessments VALUES(?1,1,?2,?3,?4,?5,?6)",
                params![
                    a.attempt_id,
                    a.concept_id,
                    json_enum(&a.result),
                    a.cause.as_ref().map(json_enum),
                    a.needs_retest,
                    a.rationale
                ],
            )?;
            attempts.insert(&a.attempt_id);
        }
        for a in attempts {
            tx.execute("INSERT INTO grading_revisions VALUES(?1,1,'graded','activity close','original','confirmed full preview',?2,?3)",params![a,json_enum(&source),db::now()])?;
        }
        for a in &plan.assessments {
            tx.execute("INSERT INTO recall_events(item_id,activity_id,action,reason) SELECT id,?2,'complete','study evidence supersedes schedule' FROM review_items r WHERE concept_id=?1 AND EXISTS(SELECT 1 FROM recall_events e WHERE e.item_id=r.id AND e.action='schedule')",params![a.concept_id,activity])?;
        }
        tx.execute("UPDATE tasks SET progress=?2, version=version+1 WHERE id=(SELECT task_id FROM activities WHERE id=?1)",params![activity,json_enum(&plan.task_progress.unwrap_or(TaskProgress::Done))])?;
        crate::review::invalidate_policy_changes(tx, &before_policy, &activity)?;
        db::bump(tx)?;
        crate::review::sync(tx)?;
        tx.execute(
            "UPDATE activities SET phase='closed',closed_ms=?2,version=version+1 WHERE id=?1",
            params![activity, db::now()],
        )?;
        tx.execute(
            "UPDATE previews SET consumed_ms=?2 WHERE id=?1",
            params![id, db::now()],
        )?;
        objects::register(tx, &rsha, bytes.len(), "receipt")?;
        tx.execute(
            "INSERT INTO operations VALUES(?1,?2,?3,?4,?5)",
            params![key, request_hash, id, rsha, db::now()],
        )?;
        published.push(objects::put_bytes(root, &bytes)?);
        *committed = true;
        Ok(receipt.clone())
    });
    // 同时覆盖提交失败和写事务重试；仅删除最终未登记的本次回执对象。
    for sha in published {
        let owned: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM objects WHERE sha=?1)",
            [&sha],
            |r| r.get(0),
        )?;
        if !owned {
            std::fs::remove_file(root.join("objects").join(&sha[..2]).join(&sha))?;
        }
    }
    result.and_then(|mut receipt| {
        receipt.warnings = crate::views::post_commit(root);
        crate::views::save_delivery(c, &receipt)?;
        Ok(receipt)
    })
}

fn replay(c: &Connection, root: &Path, key: &str, hash: &str) -> Result<Option<OperationReceipt>> {
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT request_hash,receipt_sha FROM operations WHERE operation_key=?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((h, s)) if h == hash => Ok(Some(serde_json::from_slice(&objects::read(root, &s)?)?)),
        Some(_) => Err(Error::IdempotencyConflict),
        None => Ok(None),
    }
}

fn validate_close(c: &Connection, p: &ClosePlan) -> Result<()> {
    let kind: String = c.query_row(
        "SELECT kind FROM activities WHERE id=?1",
        [&p.activity_id],
        |r| r.get(0),
    )?;
    if kind != "study" {
        return Err(Error::InvalidInput("close requires study".into()));
    }
    for a in &p.assessments {
        validate_assessment(a)?;
        let owner: String = c.query_row(
            "SELECT activity_id FROM attempts WHERE id=?1",
            [&a.attempt_id],
            |r| r.get(0),
        )?;
        if owner != p.activity_id {
            return Err(Error::InvalidInput("assessment outside activity".into()));
        }
    }
    Ok(())
}

/// 数据库事实提交成功后，备份失败仅进入即时回执告警。
pub fn confirm_preview(
    c: &mut Connection,
    root: &Path,
    id: &str,
    digest: &str,
    key: &str,
    source: ConfirmationSource,
) -> Result<OperationReceipt> {
    let mut committed = false;
    let mut receipt = confirm_preview_inner(c, root, id, digest, key, source, &mut committed)?;
    if committed {
        crate::backup::post_confirm(root, &mut receipt);
    }
    Ok(receipt)
}
