use crate::{contract::*, db, mastery, objects};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "ObservationInput")]
pub struct Observation {
    #[serde(serialize_with = "crate::contract::serialize_optional_id")]
    pub id: String,
    pub activity_id: String,
    pub concept_id: Option<String>,
    pub kind: ObservationKind,
    pub evidence: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservationInput {
    #[serde(default)]
    pub id: Option<String>,
    pub activity_id: String,
    pub concept_id: Option<String>,
    pub kind: ObservationKind,
    pub evidence: String,
}
impl TryFrom<ObservationInput> for Observation {
    type Error = String;
    fn try_from(v: ObservationInput) -> std::result::Result<Self, String> {
        if let Some(id) = &v.id {
            validate_id(id).map_err(|e| e.to_string())?;
        }
        Ok(Self {
            id: v.id.unwrap_or_default(),
            activity_id: v.activity_id,
            concept_id: v.concept_id,
            kind: v.kind,
            evidence: v.evidence,
        })
    }
}

pub fn record_observation(c: &mut Connection, o: &Observation) -> Result<()> {
    record_observation_with_key(c, o, None).map(|_| ())
}
pub fn record_observation_with_key(
    c: &mut Connection,
    o: &Observation,
    key: Option<&str>,
) -> Result<serde_json::Value> {
    db::record_tx(c, key, &("record_observation", o), |tx| {
        let mut o = o.clone();
        if o.id.is_empty() {
            o.id = db::id();
        }
        validate_id(&o.id)?;
        tx.execute(
            "INSERT INTO observations VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                o.id,
                o.activity_id,
                o.concept_id,
                json_enum(&o.kind),
                o.evidence,
                db::now()
            ],
        )?;
        db::bump(tx)?;
        Ok(serde_json::json!({"observation_id":o.id}))
    })
}
pub fn list_observations(c: &Connection, concept: Option<&str>) -> Result<serde_json::Value> {
    let _lock = crate::windows::for_connection(c)?;
    let mut s=c.prepare("SELECT id,activity_id,concept_id,kind,evidence,at_ms FROM observations WHERE (?1 IS NULL OR concept_id=?1) ORDER BY at_ms DESC,id LIMIT 50")?;
    let rows=s.query_map([concept],|r|Ok(serde_json::json!({"id":r.get::<_,String>(0)?,"activity_id":r.get::<_,String>(1)?,"concept_id":r.get::<_,Option<String>>(2)?,"kind":r.get::<_,String>(3)?,"evidence":r.get::<_,String>(4)?,"at_ms":r.get::<_,i64>(5)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    Ok(serde_json::json!(rows))
}
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewPlan {
    pub activity_id: String,
    pub item_id: String,
    pub assessments: Vec<ConceptAssessment>,
    pub outcome: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegradePlan {
    pub attempt_id: String,
    pub status: RegradeStatus,
    pub reason: String,
    pub assessments: Vec<ConceptAssessment>,
}
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchedulePlan {
    pub mode: String,
    pub activity_id: String,
    pub item_id: String,
    pub due_day: i64,
    pub reason: String,
}
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", content = "plan", rename_all = "snake_case")]
pub enum Plan {
    SubjectRules(SubjectRulesPlan),
    Review(ReviewPlan),
    Regrade(RegradePlan),
    Schedule(SchedulePlan),
}
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubjectRulesPlan {
    pub subject_id: String,
    pub rules: String,
    pub reason: String,
}
fn subject_rules_base(c: &Connection, id: &str) -> Result<String> {
    let (version, sha): (i64, String) = c
        .query_row(
            "SELECT version,rules_sha FROM subjects WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound(id.into()))?;
    Ok(objects::sha(&serde_json::to_vec(&(
        base(c)?,
        id,
        version,
        sha,
    ))?))
}
pub fn prepare_subject_rules(
    c: &mut Connection,
    root: &Path,
    input: &SubjectRulesPlan,
) -> Result<Preview> {
    let _lock = crate::windows::shared(root)?;
    crate::mcp::guard(c)?;
    if [&input.subject_id, &input.rules, &input.reason]
        .iter()
        .any(|s| s.trim().is_empty())
    {
        return Err(Error::InvalidInput(
            "subject_id, rules and reason required".into(),
        ));
    }
    let snapshot = db::ReadSnapshot::new(c)?;
    let matches = {
        let mut statement = c.prepare(
            "SELECT id,slug,title,rules_sha,version FROM subjects WHERE id=?1 OR slug=?1",
        )?;
        statement
            .query_map([input.subject_id.trim()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    if matches.len() > 1 {
        return Err(Error::InvalidInput("ambiguous subject identifier".into()));
    }
    let (id, slug, title, old_sha, version) = matches
        .into_iter()
        .next()
        .ok_or_else(|| Error::NotFound(input.subject_id.clone()))?;
    let old = String::from_utf8(objects::read(root, &old_sha)?)
        .map_err(|e| Error::InvalidInput(e.to_string()))?;
    let new_sha = objects::sha(input.rules.as_bytes());
    let b = subject_rules_base(c, &id)?;
    let rendered = format!(
        "# 主题规则快照更新完整预览\n\n主题：{title} / {slug} / {id}\n版本：{version} -> {}\n变更理由：{}\n生效边界：仅作用于后续新活动，不改写既有历史活动冻结快照。\n旧规则 SHA：{old_sha}\n新规则 SHA：{new_sha} {}\n\n## 变更前规则全文\n\n{old}\n\n## 变更后规则全文\n\n{}",
        version + 1,
        input.reason,
        if old_sha == new_sha {
            "（无文本差异）"
        } else {
            ""
        },
        input.rules
    );
    drop(snapshot);
    let mut plan = input.clone();
    plan.subject_id = id.clone();
    let bytes = serde_json::to_vec(&Plan::SubjectRules(plan))?;
    db::with_write_tx(c, |tx| {
        crate::mcp::guard(tx)?;
        if subject_rules_base(tx, &id)? != b {
            return Err(Error::BaseHashMismatch);
        }
        let ps = objects::put_bytes(root, &bytes)?;
        let rs = objects::put_bytes(root, rendered.as_bytes())?;
        objects::register(tx, &ps, bytes.len(), "plan")?;
        objects::register(tx, &rs, rendered.len(), "rendered")?;
        let p = Preview {
            preview_id: db::id(),
            rendered: rendered.clone(),
            rendered_digest: rs.clone(),
            base_hash: b.clone(),
            expires_ms: db::now() + 1_800_000,
        };
        tx.execute("INSERT INTO previews(id,binding_hash,base_hash,plan_sha,rendered_sha,expires_ms,preview_kind) VALUES(?1,?2,?3,?4,?5,?6,'schedule')",params![p.preview_id,id,b,ps,rs,p.expires_ms])?;
        Ok(p)
    })
}
fn base(c: &Connection) -> Result<String> {
    let m: (String, String, i64, i64) = c.query_row(
        "SELECT uuid,epoch,fact_seq,policy_version FROM instance",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    Ok(objects::sha(&serde_json::to_vec(&m)?))
}
pub fn prepare_review(c: &mut Connection, root: &Path, p: &ReviewPlan) -> Result<Preview> {
    prepare(c, root, &Plan::Review(p.clone()))
}
pub fn prepare_regrade(c: &mut Connection, root: &Path, p: &RegradePlan) -> Result<Preview> {
    prepare(c, root, &Plan::Regrade(p.clone()))
}
pub fn prepare_schedule(c: &mut Connection, root: &Path, p: &SchedulePlan) -> Result<Preview> {
    prepare(c, root, &Plan::Schedule(p.clone()))
}
fn prepare(c: &mut Connection, root: &Path, plan: &Plan) -> Result<Preview> {
    let _lock = crate::windows::shared(root)?;
    validate(c, plan)?;
    let b = base(c)?;
    let bytes = serde_json::to_vec(plan)?;
    let mut rendered = format!("# 完整变更确认\n\n{}", serde_json::to_string_pretty(plan)?);
    if let Plan::Schedule(p) = plan {
        let task: String = c.query_row(
            "SELECT task_id FROM activities WHERE id=?1",
            [&p.activity_id],
            |r| r.get(0),
        )?;
        rendered.push_str(&format!(
            "\n\n操作类型：{}\n目标任务：{}\n目标复习项：{}",
            p.mode, task, p.item_id
        ));
    }
    let ps = objects::put_bytes(root, &bytes)?;
    let rs = objects::put_bytes(root, rendered.as_bytes())?;
    db::with_write_tx(c, |tx| {
        if base(tx)? != b {
            return Err(Error::BaseHashMismatch);
        };
        objects::register(tx, &ps, bytes.len(), "plan")?;
        objects::register(tx, &rs, rendered.len(), "rendered")?;
        let p = Preview {
            preview_id: db::id(),
            rendered: rendered.clone(),
            rendered_digest: rs.clone(),
            base_hash: b.clone(),
            expires_ms: db::now() + 1_800_000,
        };
        tx.execute(
            "INSERT INTO previews(id,binding_hash,base_hash,plan_sha,rendered_sha,expires_ms,consumed_ms) VALUES(?1,?3,?2,?3,?4,?5,NULL)",
            params![p.preview_id, b, ps, rs, p.expires_ms],
        )?;
        tx.execute(
            "UPDATE previews SET preview_kind=?2 WHERE id=?1",
            params![
                p.preview_id,
                match plan {
                    Plan::Review(_) => "review",
                    Plan::Regrade(_) => "regrade",
                    Plan::Schedule(_) | Plan::SubjectRules(_) => "schedule",
                }
            ],
        )?;
        Ok(p)
    })
}
fn validate(c: &Connection, p: &Plan) -> Result<()> {
    match p {
        Plan::SubjectRules(_) => crate::mcp::guard(c)?,
        Plan::Review(p) => {
            let (kind, target, task): (String, Option<String>, Option<String>) = c.query_row(
                "SELECT kind,concept_id,task_id FROM review_items WHERE id=?1",
                [&p.item_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let (ak,at):(String,String)=c.query_row("SELECT kind,task_id FROM activities WHERE id=?1 AND phase NOT IN ('closed','cancelled')",[&p.activity_id],|r|Ok((r.get(0)?,r.get(1)?)))?;
            if (ak != kind && !(ak == "retest" && kind == "concept_retest"))
                || task.is_some_and(|t| t != at)
            {
                return Err(Error::InvalidInput("review activity binding".into()));
            }
            if kind == "task_recall"
                && !matches!(p.outcome.as_deref(), Some("retained" | "recall_gap"))
            {
                return Err(Error::InvalidInput("recall outcome".into()));
            }
            for a in &p.assessments {
                validate_assessment(a)?;
                if kind == "task_recall"
                    && p.outcome.as_deref() == Some("retained")
                    && (a.needs_retest || a.result != AssessmentResult::Correct)
                {
                    return Err(Error::InvalidInput(
                        "retained requires correct without debt".into(),
                    ));
                }

                let (owner,item,fp,qid):(String,Option<String>,String,String)=c.query_row("SELECT a.activity_id,q.item_id,q.fingerprint,q.id FROM attempts a JOIN questions q ON q.id=a.question_id WHERE a.id=?1",[&a.attempt_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
                if owner != p.activity_id
                    || (item.as_deref() != Some(&p.item_id)
                        && !(kind == "task_recall" && item.is_none()))
                    || (kind == "concept_retest" && target.as_deref() != Some(&a.concept_id))
                {
                    return Err(Error::InvalidInput("assessment binding".into()));
                }
                if kind == "concept_retest" {
                    let duplicate:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM used_questions u JOIN questions q ON q.id=u.id LEFT JOIN attempts a ON a.question_id=q.id WHERE u.fingerprint=?1 AND u.id<>?2 AND (u.item_id=?3 OR EXISTS(SELECT 1 FROM concept_assessments ca WHERE ca.attempt_id=a.id AND ca.concept_id=?4)))",params![fp,qid,p.item_id,a.concept_id],|r|r.get(0))?;
                    if duplicate {
                        return Err(Error::Conflict("duplicate question fingerprint".into()));
                    }
                }
                if kind == "task_recall"
                    && p.outcome.as_deref() == Some("recall_gap")
                    && !(a.cause == Some(ErrorCause::RecallGap) && a.needs_retest)
                {
                    return Err(Error::InvalidInput("recall gap assessment required".into()));
                }
            }
            if p.assessments.is_empty()
                && (kind == "concept_retest" || p.outcome.as_deref() == Some("recall_gap"))
            {
                return Err(Error::InvalidInput("empty assessments".into()));
            }
        }
        Plan::Regrade(p) => {
            let (activity,item): (String,Option<String>) = c.query_row("SELECT a.activity_id,q.item_id FROM attempts a JOIN questions q ON q.id=a.question_id WHERE a.id=?1", [&p.attempt_id], |r|Ok((r.get(0)?,r.get(1)?)))?;
            crate::evidence::validate_binding(c, &activity, item.as_deref())?;
            let graded: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM grading_revisions WHERE attempt_id=?1)",
                [&p.attempt_id],
                |r| r.get(0),
            )?;
            if !graded {
                return Err(Error::InvalidInput("regrade requires initial grade".into()));
            }
            for a in &p.assessments {
                validate_assessment(a)?;
                if let Some(item) = &item {
                    let target: Option<String> = c.query_row(
                        "SELECT concept_id FROM review_items WHERE id=?1",
                        [item],
                        |r| r.get(0),
                    )?;
                    if target.is_some_and(|t| t != a.concept_id) {
                        return Err(Error::InvalidInput("regrade review target".into()));
                    }
                }
            }

            if p.reason.trim().is_empty()
                || (p.status == RegradeStatus::Graded) != !p.assessments.is_empty()
                || p.assessments.iter().any(|a| a.attempt_id != p.attempt_id)
            {
                return Err(Error::InvalidInput("regrade".into()));
            }
        }
        Plan::Schedule(p) => {
            validate_id(&p.item_id)?;
            let task: String = c.query_row(
                "SELECT task_id FROM activities WHERE id=?1",
                [&p.activity_id],
                |r| r.get(0),
            )?;
            let owner: Option<Option<String>> = c
                .query_row(
                    "SELECT task_id FROM review_items WHERE id=?1",
                    [&p.item_id],
                    |r| r.get(0),
                )
                .optional()?;
            match p.mode.as_str() {
                "reschedule" if owner.is_some() => (),
                "create_task_recall" if owner.is_none() => {
                    let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM review_items WHERE kind='task_recall' AND task_id=?1)", [&task], |r| r.get(0))?;
                    if exists {
                        return Err(Error::Conflict("task recall already exists".into()));
                    }
                }
                _ => {
                    return Err(Error::InvalidInput(
                        "explicit schedule mode and existing reschedule target required".into(),
                    ));
                }
            }
            if owner.flatten().is_some_and(|t| t != task) {
                return Err(Error::InvalidInput("schedule task binding".into()));
            }
            if p.reason.trim().is_empty() {
                return Err(Error::InvalidInput("schedule reason".into()));
            }
        }
    };
    Ok(())
}
fn grade(
    c: &Connection,
    attempt: &str,
    status: &str,
    reason: &str,
    rows: &[ConceptAssessment],
    activity_kind: &str,
    source: ConfirmationSource,
) -> Result<()> {
    let mut affected = std::collections::BTreeSet::new();
    let mut statement = c.prepare("SELECT ca.concept_id FROM concept_assessments ca JOIN latest_grade g USING(attempt_id,rev) WHERE ca.attempt_id=?1")?;
    for id in statement.query_map([attempt], |r| r.get::<_, String>(0))? {
        affected.insert(id?);
    }
    affected.extend(rows.iter().map(|r| r.concept_id.clone()));
    let rev: i64 = c.query_row(
        "SELECT coalesce(max(rev),0)+1 FROM grading_revisions WHERE attempt_id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    for a in rows {
        c.execute(
            "INSERT INTO concept_assessments VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                attempt,
                rev,
                a.concept_id,
                json_enum(&a.result),
                a.cause.as_ref().map(json_enum),
                a.needs_retest,
                a.rationale
            ],
        )?;
    }
    c.execute("INSERT INTO grading_revisions VALUES(?1,?2,?3,?4,'original','confirmed full preview',?5,?6)",params![attempt,rev,status,reason,json_enum(&source),db::now()])?;
    for concept in affected {
        if activity_kind == "task_recall" {
            continue;
        }
        c.execute("INSERT INTO recall_events(item_id,activity_id,action,reason) SELECT id,(SELECT activity_id FROM attempts WHERE id=?2),'complete','grading supersedes schedule' FROM review_items WHERE concept_id=?1", params![concept,attempt])?;
    }

    Ok(())
}
pub fn sync(c: &Connection) -> Result<()> {
    let seq: i64 = c.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
    for (id, m) in mastery::all(c)? {
        let existing: Option<String> = c
            .query_row(
                "SELECT id FROM review_items WHERE concept_id=?1",
                [&id],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_none() && m.due_day.is_none() {
            continue;
        }
        c.execute("INSERT INTO review_items VALUES(?1,'concept_retest',?2,NULL,?3,?4,?5) ON CONFLICT(concept_id) WHERE concept_id IS NOT NULL DO UPDATE SET due_day=excluded.due_day,step=excluded.step,computed_seq=excluded.computed_seq",params![existing.unwrap_or_else(db::id),id,m.due_day,m.passes,seq])?;
    }
    c.execute("UPDATE review_items SET due_day=(SELECT e.due_day FROM recall_events e WHERE e.item_id=review_items.id ORDER BY e.seq DESC LIMIT 1) WHERE EXISTS(SELECT 1 FROM recall_events e WHERE e.item_id=review_items.id AND e.action='schedule' AND e.seq=(SELECT max(h.seq) FROM recall_events h WHERE h.item_id=e.item_id))",[])?;
    c.execute("UPDATE review_items SET due_day=NULL WHERE kind='task_recall' AND (SELECT action FROM recall_events WHERE item_id=review_items.id ORDER BY seq DESC LIMIT 1) IN ('complete','cancel')", [])?;
    Ok(())
}
pub fn confirm(
    c: &mut Connection,
    root: &Path,
    id: &str,
    digest: &str,
    key: &str,
    source: ConfirmationSource,
) -> Result<OperationReceipt> {
    confirm_with_outcome(c, root, id, digest, key, source, &mut false)
}
pub(crate) fn confirm_with_outcome(
    c: &mut Connection,
    root: &Path,
    id: &str,
    digest: &str,
    key: &str,
    source: ConfirmationSource,
    committed: &mut bool,
) -> Result<OperationReceipt> {
    let _lock = crate::windows::shared(root)?;
    if key.trim().is_empty() {
        return Err(Error::InvalidInput("empty operation key".into()));
    }
    let request_hash = objects::sha(&serde_json::to_vec(&(id, digest, source))?);
    if let Some(receipt) = replay(c, root, key, &request_hash)? {
        return Ok(receipt);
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
        let (b,ps,rs,expires,used):(String,String,String,i64,Option<i64>)=tx.query_row("SELECT base_hash,plan_sha,rendered_sha,expires_ms,consumed_ms FROM previews WHERE id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
        if used.is_some() {
            return Err(Error::PreviewConsumed);
        }
        if expires <= db::now() {
            return Err(Error::PreviewExpired);
        }
        if rs != digest {
            return Err(Error::DigestMismatch);
        }
        objects::read(root, &rs)?;
        let p: Plan = serde_json::from_slice(&objects::read(root, &ps)?)?;
        let current = match &p {
            Plan::SubjectRules(p) => subject_rules_base(tx, &p.subject_id)?,
            _ => base(tx)?,
        };
        if b != current {
            return Err(Error::BaseHashMismatch);
        }
        validate(tx, &p)?;
        let next: i64 = tx.query_row("SELECT fact_seq+1 FROM instance", [], |r| r.get(0))?;
        let prepared = OperationReceipt {
            operation_key: key.into(),
            preview_id: id.into(),
            fact_seq: next,
            confirmation_source: source,
            warnings: Vec::new(),
        };
        let receipt_bytes = serde_json::to_vec(&prepared)?;
        let receipt_sha = objects::sha(&receipt_bytes);

        match p.clone() {
            Plan::SubjectRules(p) => {
                crate::mcp::guard(tx)?;
                let bytes = p.rules.as_bytes();
                let sha = objects::sha(bytes);
                objects::register(tx, &sha, bytes.len(), "rules")?;
                tx.execute("UPDATE subjects SET rules_sha=?2,version=version+1 WHERE id=?1",params![p.subject_id,sha])?;
            }
            Plan::Regrade(p) => grade(
                tx,
                &p.attempt_id,
                &json_enum(&p.status),
                &p.reason,
                &p.assessments,
                &tx.query_row("SELECT x.kind FROM activities x JOIN attempts a ON a.activity_id=x.id WHERE a.id=?1", [&p.attempt_id], |r| r.get::<_, String>(0))?,
                source,
            )?,
            Plan::Review(p) => {
                let mut grouped =
                    std::collections::BTreeMap::<String, Vec<ConceptAssessment>>::new();
                for a in p.assessments {
                    grouped.entry(a.attempt_id.clone()).or_default().push(a)
                }
                for (a, rows) in grouped {
                    let kind: String = tx.query_row("SELECT kind FROM activities WHERE id=?1", [&p.activity_id], |r| r.get(0))?;
                    grade(tx, &a, "graded", "review", &rows, &kind, source)?;
                }
                {
                    let outcome = p.outcome.unwrap_or_else(|| "concept_retest".into());
                    tx.execute("INSERT INTO recall_events(item_id,activity_id,action,reason) VALUES(?1,?2,'complete',?3)",params![p.item_id,p.activity_id,outcome])?;
                }
                tx.execute("UPDATE activities SET phase='closed',closed_ms=?2,version=version+1 WHERE id=?1",params![p.activity_id,db::now()])?;
            }
            Plan::Schedule(_) => {}
        }
        db::bump(tx)?;
        crate::review::invalidate_policy_changes(
            tx,
            &before_policy,
            &match &p {
                Plan::SubjectRules(_) => String::new(),
                Plan::Review(p) => p.activity_id.clone(),
                Plan::Schedule(p) => p.activity_id.clone(),
                Plan::Regrade(p) => tx.query_row(
                    "SELECT activity_id FROM attempts WHERE id=?1",
                    [&p.attempt_id],
                    |r| r.get::<_, String>(0),
                )?,
            },
        )?;
        sync(tx)?;
        let p: Plan = serde_json::from_slice(&objects::read(root, &ps)?)?;
        if let Plan::Schedule(p) = &p {
            tx.execute("INSERT INTO review_items SELECT ?1,'task_recall',NULL,task_id,NULL,0,?3 FROM activities WHERE id=?2 AND NOT EXISTS(SELECT 1 FROM review_items WHERE id=?1)", params![p.item_id,p.activity_id,actual_seq(tx)?])?;
            tx.execute("INSERT INTO recall_events(item_id,activity_id,action,due_day,reason) VALUES(?1,?2,'schedule',?3,?4)",params![p.item_id,p.activity_id,p.due_day,p.reason])?;
            tx.execute(
                "UPDATE review_items SET due_day=?2 WHERE id=?1",
                params![p.item_id, p.due_day],
            )?;
        }
        let actual: i64 = tx.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
        if actual != next {
            return Err(Error::BaseHashMismatch);
        }
        let receipt = prepared.clone();
        let sha = &receipt_sha;
        objects::register(tx, sha, receipt_bytes.len(), "receipt")?;
        tx.execute(
            "UPDATE previews SET consumed_ms=?2 WHERE id=?1",
            params![id, db::now()],
        )?;
        tx.execute(
            "INSERT INTO operations VALUES(?1,?2,?3,?4,?5)",
            params![key, request_hash, id, sha, db::now()],
        )?;
        // 所有 SQL 校验和登记成功后才发布规则正文。共享文本不参与写锁外清理，
        // 避免误删并发写入者正在复用的 CAS 对象；published 仅跟踪唯一回执。
        if let Plan::SubjectRules(p) = &p {
            objects::put_bytes(root, p.rules.as_bytes())?;
        }
        published.push(objects::put_bytes(root, &receipt_bytes)?);
        *committed = true;
        Ok(receipt)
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
pub fn list_review_queue(
    c: &Connection,
    subject: Option<&str>,
    day: i64,
) -> Result<serde_json::Value> {
    let _lock = crate::windows::for_connection(c)?;
    let _snapshot = db::ReadSnapshot::new(c)?;
    let mut s=c.prepare("SELECT id,kind,concept_id,task_id,due_day,step FROM review_items r WHERE due_day IS NOT NULL AND (?1 IS NULL OR EXISTS(SELECT 1 FROM tasks t WHERE t.id=r.task_id AND t.subject_id=?1) OR EXISTS(SELECT 1 FROM concept_assessments ca JOIN attempts a ON a.id=ca.attempt_id JOIN activities x ON x.id=a.activity_id JOIN tasks t ON t.id=x.task_id WHERE ca.concept_id=r.concept_id AND t.subject_id=?1)) ORDER BY due_day,id")?;
    let rows = s
        .query_map([subject], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let (mut concepts, mut tasks) = (vec![], vec![]);
    for (id, kind, concept, task, due, step) in rows {
        let state = concept
            .as_ref()
            .map(|id| mastery::for_concept(c, id))
            .transpose()?;
        let row = serde_json::json!({"id":id,"kind":kind,"concept_id":concept,"task_id":task,"due_day":due,"effective_due_day":due,"policy_due_day":state.as_ref().and_then(|m|m.due_day),"step":step,"timing":if due<day{"overdue"}else if due==day{"due"}else{"upcoming"},"mastery_state":state.map(|m|m.state)});
        if kind == "concept_retest" {
            concepts.push(row)
        } else {
            tasks.push(row)
        }
    }
    Ok(serde_json::json!({"concept_retest":concepts,"task_recall":tasks}))
}
pub fn show_preview(c: &Connection, root: &Path, id: &str) -> Result<serde_json::Value> {
    let (b, r, e, u): (String, String, i64, Option<i64>) = c.query_row(
        "SELECT base_hash,rendered_sha,expires_ms,consumed_ms FROM previews WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    Ok(
        serde_json::json!({"preview_id":id,"base_hash":b,"rendered_digest":r,"rendered":String::from_utf8_lossy(&objects::read(root,&r)?),"expires_ms":e,"consumed_ms":u}),
    )
}
pub fn show_operation(c: &Connection, root: &Path, key: &str) -> Result<serde_json::Value> {
    let Some(sha): Option<String> = c
        .query_row(
            "SELECT receipt_sha FROM operations WHERE operation_key=?1",
            [key],
            |r| r.get(0),
        )
        .optional()?
    else {
        return Ok(serde_json::json!({"found":false,"operation_key":key}));
    };
    let mut receipt: serde_json::Value = serde_json::from_slice(&objects::read(root, &sha)?)?;
    let status: Option<String> = c
        .query_row(
            "SELECT status FROM operation_delivery WHERE operation_key=?1",
            [key],
            |r| r.get(0),
        )
        .optional()?;
    receipt["delivery"] = status
        .map(|s| serde_json::from_str::<serde_json::Value>(&s))
        .transpose()?
        .unwrap_or(serde_json::Value::Null);
    let mut statement=c.prepare("SELECT n.rel_path,n.generation,n.desired_sha,n.applied_sha,n.conflict,b.generation,b.desired_sha FROM operation_notes b JOIN managed_notes n ON n.path_key=b.path_key WHERE b.operation_key=?1")?;
    let notes=statement.query_map([key],|r|{let generation:i64=r.get(1)?;let desired:String=r.get(2)?;let applied:Option<String>=r.get(3)?;let conflict:Option<String>=r.get(4)?;let committed:i64=r.get(5)?;Ok(serde_json::json!({"path":r.get::<_,String>(0)?,"committed_sha":r.get::<_,String>(6)?,"status":if generation!=committed {"superseded"} else if conflict.is_some(){"conflict"} else if applied.as_ref()==Some(&desired){"delivered"}else{"pending"},"conflict":conflict}))})?.collect::<std::result::Result<Vec<_>,_>>()?;
    receipt["note_delivery"] = serde_json::json!(notes);
    Ok(receipt)
}
fn temps(root: &Path) -> Result<Vec<std::path::PathBuf>> {
    db::reject_reparse(&root.join("objects"))?;
    let mut out = vec![];
    for entry in std::fs::read_dir(root.join("objects"))? {
        let entry = entry?;
        db::reject_reparse(&entry.path())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !entry.file_type()?.is_dir()
            || reparse(&entry.path())?
            || name.len() != 2
            || !name.bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        for file in std::fs::read_dir(entry.path())? {
            let file = file?;
            let name = file.file_name();
            let name = name.to_string_lossy();
            if file.file_type()?.is_file()
                && name
                    .strip_prefix(".la-tmp-")
                    .and_then(|s| s.strip_suffix(".tmp"))
                    .is_some_and(|s| {
                        uuid::Uuid::parse_str(s)
                            .is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == s)
                    })
            {
                out.push(file.path());
            }
        }
    }
    Ok(out)
}

fn diagnose(c: &Connection, root: &Path) -> Result<serde_json::Value> {
    diagnose_with(c, root, || Ok(()))
}
fn diagnose_with(
    c: &Connection,
    root: &Path,
    hook: impl FnOnce() -> Result<()>,
) -> Result<serde_json::Value> {
    let _snapshot = db::ReadSnapshot::new(c)?;
    let integrity: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    hook()?;
    let foreign_keys: i64 =
        c.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })?;
    let mut s = c.prepare("SELECT sha FROM objects")?;
    let hashes = s
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let missing: Vec<_> = hashes
        .into_iter()
        .filter(|h| objects::read(root, h).is_err())
        .collect();
    let mut drift = vec![];
    for (id, mut m) in mastery::all(c)? {
        let scheduled:Option<Option<i64>>=c.query_row("SELECT e.due_day FROM recall_events e JOIN review_items r ON r.id=e.item_id WHERE r.concept_id=?1 AND e.action='schedule' AND e.seq=(SELECT max(seq) FROM recall_events WHERE item_id=e.item_id)",[&id],|r|r.get(0)).optional()?;
        if let Some(day) = scheduled {
            m.due_day = day;
        }
        let row: Option<(Option<i64>, i64)> = c
            .query_row(
                "SELECT due_day,step FROM review_items WHERE concept_id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if row.as_ref().is_some_and(|r| r != &(m.due_day, m.passes))
            || (row.is_none() && m.due_day.is_some())
        {
            drift.push(id)
        }
    }
    let mut recalls = c.prepare("SELECT r.id FROM review_items r JOIN recall_events e ON e.item_id=r.id AND e.seq=(SELECT max(seq) FROM recall_events WHERE item_id=r.id) WHERE r.kind='task_recall' AND r.due_day IS NOT CASE WHEN e.action='schedule' THEN e.due_day ELSE NULL END")?;
    drift.extend(
        recalls
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?,
    );
    let temporary = temps(root)?;
    let unknown = unknown_objects(root, &temporary)?;
    let expired: i64 = c.query_row(
        "SELECT count(*) FROM previews WHERE consumed_ms IS NULL AND expires_ms<=?1",
        [db::now()],
        |r| r.get(0),
    )?;
    let mut pending: i64 = c.query_row(
        "SELECT (SELECT count(*) FROM projection_work WHERE requested>applied OR requested<(SELECT fact_seq FROM instance)) + NOT EXISTS(SELECT 1 FROM projection_work WHERE kind='views')",
        [],
        |r| r.get(0),
    )?;
    if !root.join("_knowledge_views/manifest.json").exists() && pending == 0 {
        pending = 1;
    }
    let notes = crate::views::pending_notes(c)?;
    Ok(
        serde_json::json!({"ok":notes.as_array().is_some_and(Vec::is_empty)&&integrity=="ok"&&foreign_keys==0&&missing.is_empty()&&drift.is_empty()&&temporary.is_empty(),"integrity_check":integrity,"foreign_key_errors":foreign_keys,"missing_objects":missing,"review_drift":drift,"temporary_files":temporary,"unowned_object_entries":unknown,"expired_previews":expired,"pending_projections":pending,"managed_notes":notes}),
    )
}
pub fn doctor(root: &Path) -> Result<serde_json::Value> {
    let _lock = crate::windows::shared(root)?;
    let c = db::connect(root)?;
    diagnose(&c, root)
}
pub fn repair(root: &Path) -> Result<serde_json::Value> {
    let _lock = crate::windows::lock(
        root,
        "lifecycle",
        true,
        std::time::Duration::from_millis(1500),
    )?;
    let mut c = db::connect(root)?;
    let before = diagnose(&c, root)?;
    let files = temps(root)?;
    for p in &files {
        std::fs::remove_file(p)?;
    }
    db::with_write_tx(&mut c, |tx| {
        sync(tx)?;
        let seq: i64 = tx.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
        tx.execute("INSERT INTO projection_work VALUES('views',?1,-1,NULL) ON CONFLICT(kind) DO UPDATE SET requested=max(requested,excluded.requested),last_error='repair requested'",[seq])?;
        Ok(())
    })?;
    let warnings = crate::views::post_commit(root);
    Ok(
        serde_json::json!({"warnings":warnings,"before":before,"removed_temporary_files":files,"after":diagnose(&c,root)?}),
    )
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

fn actual_seq(c: &Connection) -> Result<i64> {
    Ok(c.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?)
}

pub fn invalidate_policy_changes(
    c: &Connection,
    before: &[(String, mastery::Mastery)],
    activity: &str,
) -> Result<()> {
    for (concept, after) in mastery::all(c)? {
        if before
            .iter()
            .find(|(id, _)| id == &concept)
            .is_some_and(|(_, old)| old != &after)
        {
            c.execute("INSERT INTO recall_events(item_id,activity_id,action,reason) SELECT id,?2,'complete','policy changed' FROM review_items WHERE concept_id=?1", params![concept,activity])?;
        }
    }
    Ok(())
}

fn unknown_objects(root: &Path, owned: &[std::path::PathBuf]) -> Result<Vec<std::path::PathBuf>> {
    let mut warnings = vec![];
    for entry in std::fs::read_dir(root.join("objects"))? {
        let entry = entry?;
        db::reject_reparse(&entry.path())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !entry.file_type()?.is_dir()
            || reparse(&entry.path())?
            || name.len() != 2
            || !name.bytes().all(|b| b.is_ascii_hexdigit())
        {
            warnings.push(entry.path());
            continue;
        }
        for file in std::fs::read_dir(entry.path())? {
            let file = file?;
            let name = file.file_name();
            let name = name.to_string_lossy();
            if !owned.contains(&file.path())
                && (!file.file_type()?.is_file()
                    || name.len() != 64
                    || !name.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                warnings.push(file.path());
            }
        }
    }
    Ok(warnings)
}
fn reparse(path: &Path) -> Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(metadata.file_attributes() & 0x400 != 0)
    }
    #[cfg(not(windows))]
    {
        Ok(metadata.file_type().is_symlink())
    }
}

#[cfg(test)]
mod snapshot_tests {
    #[test]
    fn diagnose_uses_one_committed_snapshot() {
        let t = tempfile::tempdir().unwrap();
        let c = crate::db::init_instance(t.path(), "UTC").unwrap();
        crate::views::rebuild_views(t.path()).unwrap();
        let other = crate::db::connect(t.path()).unwrap();
        let result = super::diagnose_with(&c, t.path(), || crate::db::bump(&other)).unwrap();
        assert_eq!(result["pending_projections"], 0);
        assert_eq!(
            super::diagnose(&c, t.path()).unwrap()["pending_projections"],
            1
        );
    }
}

#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum FollowupAction {
    Open {
        id: Option<String>,
        activity_id: String,
        source_observation_id: Option<String>,
        concept_id: Option<String>,
        summary: String,
        suggested_check: Option<String>,
    },
    Resolve {
        followup_id: String,
        resolution_note: String,
        resolved_activity_id: Option<String>,
    },
    Dismiss {
        followup_id: String,
        resolution_note: String,
        resolved_activity_id: Option<String>,
    },
}
fn activity_subject(c: &Connection, id: &str) -> Result<String> {
    c.query_row(
        "SELECT t.subject_id FROM activities a JOIN tasks t ON t.id=a.task_id WHERE a.id=?",
        [id],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound(id.into()))
}
pub fn record_followup(
    c: &mut Connection,
    payload: &FollowupAction,
    key: Option<&str>,
) -> Result<serde_json::Value> {
    db::record_tx(c, key, &("record_followup", payload), |tx| {
        let (id, status, subject) = match payload {
            FollowupAction::Open {
                id,
                activity_id,
                source_observation_id,
                concept_id,
                summary,
                suggested_check,
            } => {
                let id = id.clone().unwrap_or_else(db::id);
                validate_id(&id)?;
                if summary.trim().is_empty() {
                    return Err(Error::InvalidInput("empty followup summary".into()));
                }
                let subject = activity_subject(tx, activity_id)?;
                if let Some(o) = source_observation_id {
                    let a: Option<String> = tx
                        .query_row(
                            "SELECT activity_id FROM observations WHERE id=?",
                            [o],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if a.as_deref() != Some(activity_id.as_str()) {
                        return Err(Error::InvalidInput(
                            "observation must belong to source activity".into(),
                        ));
                    }
                }
                if let Some(cid) = concept_id {
                    if !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM concepts WHERE id=?)",
                        [cid],
                        |r| r.get::<_, bool>(0),
                    )? {
                        return Err(Error::NotFound(cid.clone()));
                    }
                }
                tx.execute("INSERT INTO teaching_followups(id,subject_id,source_activity_id,source_observation_id,concept_id,summary,suggested_check,status,created_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,'open',?8)",params![id,subject,activity_id,source_observation_id,concept_id,summary.trim(),suggested_check.as_deref().unwrap_or(""),db::now()])?;
                (id, "open", subject)
            }
            FollowupAction::Resolve {
                followup_id,
                resolution_note,
                resolved_activity_id,
            }
            | FollowupAction::Dismiss {
                followup_id,
                resolution_note,
                resolved_activity_id,
            } => {
                if resolution_note.trim().is_empty() {
                    return Err(Error::InvalidInput("empty resolution note".into()));
                }
                let (subject, status): (String, String) = tx
                    .query_row(
                        "SELECT subject_id,status FROM teaching_followups WHERE id=?",
                        [followup_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
                    .ok_or_else(|| Error::NotFound(followup_id.clone()))?;
                if status != "open" {
                    return Err(Error::Conflict("followup already closed".into()));
                }
                if let Some(a) = resolved_activity_id {
                    if activity_subject(tx, a)? != subject {
                        return Err(Error::InvalidInput(
                            "resolution activity subject mismatch".into(),
                        ));
                    }
                }
                let status = if matches!(payload, FollowupAction::Resolve { .. }) {
                    "resolved"
                } else {
                    "dismissed"
                };
                tx.execute("UPDATE teaching_followups SET status=?2,resolution_note=?3,resolved_activity_id=?4,resolved_ms=?5 WHERE id=?1",params![followup_id,status,resolution_note.trim(),resolved_activity_id,db::now()])?;
                (followup_id.clone(), status, subject)
            }
        };
        db::bump(tx)?;
        Ok(serde_json::json!({"followup_id":id,"status":status,"subject_id":subject}))
    })
}
pub fn list_open_followups(c: &Connection, subject_id: Option<&str>) -> Result<serde_json::Value> {
    let _lock = crate::windows::for_connection(c)?;
    let _snapshot = db::ReadSnapshot::new(c)?;
    let mut s=c.prepare("SELECT f.id,f.subject_id,s.title,f.source_activity_id,t.id,t.title,f.source_observation_id,f.concept_id,f.summary,f.suggested_check,f.status,f.created_ms FROM teaching_followups f JOIN subjects s ON s.id=f.subject_id JOIN activities a ON a.id=f.source_activity_id JOIN tasks t ON t.id=a.task_id WHERE f.status='open' AND (?1 IS NULL OR f.subject_id=?1) ORDER BY f.created_ms ASC,f.id ASC LIMIT 50")?;
    let rows=s.query_map([subject_id],|r|{let created:i64=r.get(11)?;Ok(serde_json::json!({"id":r.get::<_,String>(0)?,"subject_id":r.get::<_,String>(1)?,"subject_title":r.get::<_,String>(2)?,"source_activity_id":r.get::<_,String>(3)?,"source_task_id":r.get::<_,String>(4)?,"source_task_title":r.get::<_,String>(5)?,"source_observation_id":r.get::<_,Option<String>>(6)?,"concept_id":r.get::<_,Option<String>>(7)?,"summary":r.get::<_,String>(8)?,"suggested_check":r.get::<_,String>(9)?,"status":r.get::<_,String>(10)?,"created_ms":created,"age_days":(db::now()-created).max(0)/86_400_000} ))})?.collect::<std::result::Result<Vec<_>,_>>()?;
    Ok(serde_json::json!(rows))
}
