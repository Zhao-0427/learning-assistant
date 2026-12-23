use crate::{contract::*, db, objects};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
pub fn normalize(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
pub fn create_subject(c: &mut Connection, root: &Path, s: &Subject) -> Result<()> {
    validate_id(&s.id)?;
    let _lifecycle = crate::windows::for_connection(c)?;
    let rules = objects::put_bytes(root, b"policy v1")?;
    db::with_write_tx(c, |tx| {
        objects::register(tx, &rules, 9, "rules")?;
        tx.execute(
            "INSERT INTO subjects VALUES(?1,?2,?3,?4,?5,1)",
            params![s.id, json_enum(&s.kind), s.title, s.slug, rules],
        )?;
        db::bump(tx)
    })
}
pub fn create_task(c: &mut Connection, t: &Task) -> Result<()> {
    validate_id(&t.id)?;
    let _lifecycle = crate::windows::for_connection(c)?;
    db::with_write_tx(c, |tx| {
        tx.execute(
            "INSERT INTO tasks VALUES(?1,?2,?3,?4,'pending',1)",
            params![t.id, t.subject_id, t.local_key, t.title],
        )?;
        db::bump(tx)
    })
}
pub fn create_activity(c: &mut Connection, a: &Activity) -> Result<()> {
    validate_id(&a.id)?;
    let _lifecycle = crate::windows::for_connection(c)?;
    db::with_write_tx(c, |tx| {
        tx.execute("INSERT INTO activities(id,task_id,kind,phase,rules_sha,started_ms,version) SELECT ?1,?2,?3,?4,s.rules_sha,?5,1 FROM tasks t JOIN subjects s ON s.id=t.subject_id WHERE t.id=?2",params![a.id,a.task_id,a.kind,a.phase,db::now()])?;
        if tx.changes() == 0 {
            return Err(Error::NotFound(a.task_id.clone()));
        }
        db::bump(tx)
    })
}
pub fn path_key(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches("./")
        .to_lowercase()
}
pub fn insert_concept(c: &Connection, v: &Concept) -> Result<()> {
    validate_id(&v.id)?;
    if v.note_path.as_ref().is_some_and(|s| {
        s.contains("..") || s.contains('\\') || !s.starts_with("knowledge/") || !s.ends_with(".md")
    }) {
        return Err(Error::InvalidInput("invalid note path".into()));
    }
    c.execute(
        "INSERT INTO concepts VALUES(?1,?2,?3,?4,?5,1)",
        params![
            v.id,
            v.canonical,
            normalize(&v.canonical),
            v.note_path,
            v.note_path.as_ref().map(|s| path_key(s))
        ],
    )?;
    Ok(())
}
pub fn create_concept(c: &mut Connection, v: &Concept) -> Result<()> {
    let mut v = v.clone();
    if v.id.is_empty() {
        v.id = db::id();
    }
    let _lifecycle = crate::windows::for_connection(c)?;
    db::with_write_tx(c, |tx| {
        insert_concept(tx, &v)?;
        db::bump(tx)
    })
}
pub fn record_first_answer(c: &mut Connection, a: &Attempt) -> Result<()> {
    record_first_answer_with_key(c, a, None).map(|_| ())
}
pub fn record_first_answer_with_key(
    c: &mut Connection,
    a: &Attempt,
    key: Option<&str>,
) -> Result<serde_json::Value> {
    let _lifecycle = crate::windows::for_connection(c)?;
    db::record_tx(c, key, &("record_first_answer", a), |tx| {
        let mut a = a.clone();
        if a.id.is_empty() {
            a.id = db::id();
        }
        let frozen: Option<String> = tx
            .query_row(
                "SELECT questions FROM sessions WHERE activity_id=?1",
                [&a.activity_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(frozen) = frozen {
            let questions: Vec<Question> = serde_json::from_str(&frozen)?;
            let q = questions
                .iter()
                .find(|q| {
                    q.prompt == a.question.prompt
                        && q.rubric == a.question.rubric
                        && q.item_id == a.question.item_id
                        && q.variation == a.question.variation
                        && (a.question.id.is_empty() || a.question.id == q.id)
                })
                .ok_or_else(|| Error::Conflict("answer must match a frozen question".into()))?;
            a.question.id = q.id.clone();
        }
        if a.question.id.is_empty() {
            a.question.id = db::id();
        }
        validate_id(&a.id)?;
        validate_id(&a.question.id)?;
        let phase: String = tx.query_row(
            "SELECT phase FROM activities WHERE id=?1",
            [&a.activity_id],
            |r| r.get(0),
        )?;
        if phase != "collect" {
            return Err(Error::Conflict(
                "first answer requires collect phase".into(),
            ));
        }
        validate_binding(tx, &a.activity_id, a.question.item_id.as_deref())?;
        tx.execute(
            "INSERT INTO questions VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                a.question.id,
                a.activity_id,
                a.question.item_id,
                a.question.prompt,
                a.question.rubric,
                objects::sha(a.question.prompt.as_bytes()),
                a.question.variation,
                db::now()
            ],
        )?;
        tx.execute("INSERT INTO attempts(id,activity_id,question_id,answered_ms,study_day,initial_text,independence,seenness,hints,help_detail) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![a.id,a.activity_id,a.question.id,db::now(),db::study_day(tx)?,a.initial_text,json_enum(&a.independence),json_enum(&a.seenness),a.hints,a.help_detail])?;
        db::bump(tx)?;
        Ok(serde_json::json!({"attempt_id":a.id,"question_id":a.question.id}))
    })
}
pub fn record_answer_event(c: &mut Connection, e: &AnswerEvent) -> Result<()> {
    record_answer_event_with_key(c, e, None).map(|_| ())
}
pub fn record_answer_event_with_key(
    c: &mut Connection,
    e: &AnswerEvent,
    key: Option<&str>,
) -> Result<serde_json::Value> {
    let _lifecycle = crate::windows::for_connection(c)?;
    db::record_tx(c, key, &("record_answer_event", e), |tx| {
        tx.execute("INSERT INTO answer_events(attempt_id,n,kind,body,basis,at_ms) SELECT ?1,coalesce(max(n),0)+1,?2,?3,?4,?5 FROM answer_events WHERE attempt_id=?1",params![e.attempt_id,e.kind,e.body,e.basis,db::now()])?;
        let n: i64 = tx.query_row(
            "SELECT max(n) FROM answer_events WHERE attempt_id=?1",
            [&e.attempt_id],
            |r| r.get(0),
        )?;
        db::bump(tx)?;
        Ok(serde_json::json!({"event_id":db::id(),"event_ref":{"attempt_id":e.attempt_id,"n":n}}))
    })
}
pub fn stage_proposal(c: &mut Connection, root: &Path, p: &ClosePlan) -> Result<String> {
    Ok(stage_proposal_with_key(c, root, p, None)?["proposal_id"]
        .as_str()
        .unwrap()
        .to_owned())
}
pub fn stage_proposal_with_key(
    c: &mut Connection,
    root: &Path,
    p: &ClosePlan,
    key: Option<&str>,
) -> Result<serde_json::Value> {
    let _lifecycle = crate::windows::for_connection(c)?;
    db::record_tx(c, key, &("stage_proposal", p), |tx| {
        let mut p = p.clone();
        for concept in &mut p.concepts {
            if concept.id.is_empty() {
                concept.id = db::id();
            }
        }
        let bytes = serde_json::to_vec(&p)?;
        let sha = objects::put_bytes(root, &bytes)?;
        let id = db::id();
        objects::register(tx, &sha, bytes.len(), "proposal")?;
        tx.execute(
            "INSERT INTO drafts SELECT ?1,id,'proposal',1,?2,rules_sha FROM activities WHERE id=?3",
            params![id, sha, p.activity_id],
        )?;
        if tx.changes() == 0 {
            return Err(Error::NotFound(p.activity_id.clone()));
        }
        db::bump(tx)?;
        Ok(
            serde_json::json!({"proposal_id":id,"concept_ids":p.concepts.iter().map(|c| &c.id).collect::<Vec<_>>()}),
        )
    })
}
pub fn list(c: &Connection, table: &str) -> Result<serde_json::Value> {
    let _lifecycle = crate::windows::for_connection(c)?;
    let sql = match table {
        "subjects" => "SELECT id,kind,title,slug FROM subjects ORDER BY id",
        "tasks" => "SELECT id,subject_id,local_key,title,progress FROM tasks ORDER BY id",
        "activities" => "SELECT id,task_id,kind,phase FROM activities ORDER BY id",
        "concepts" => "SELECT id,canonical,note_path FROM concepts ORDER BY id",
        _ => return Err(Error::InvalidInput(table.into())),
    };
    let mut stmt = c.prepare(sql)?;
    let names = stmt
        .column_names()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    let rows = stmt.query_map([], |r| {
        let mut m = serde_json::Map::new();
        for (i, k) in names.iter().enumerate() {
            let v: Option<String> = r.get(i)?;
            m.insert(
                k.clone(),
                v.map(serde_json::Value::String).unwrap_or_default(),
            );
        }
        Ok(serde_json::Value::Object(m))
    })?;
    Ok(serde_json::Value::Array(
        rows.collect::<std::result::Result<_, _>>()?,
    ))
}
pub fn show_concept(c: &Connection, id: &str) -> Result<serde_json::Value> {
    let _snapshot = db::ReadSnapshot::new(c)?;
    let _lifecycle = crate::windows::for_connection(c)?;
    let concept = list(c, "concepts")?
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .cloned()
        .ok_or_else(|| Error::NotFound(id.into()))?;
    let mut s=c.prepare("SELECT s.id,s.title,t.id,a.id,e.attempt_id,e.result,e.rationale,x.initial_text,x.independence,x.hints,x.seenness,e.rev,g.disposition,e.cause FROM concept_assessments e JOIN grading_revisions g USING(attempt_id,rev) JOIN attempts x ON x.id=e.attempt_id JOIN activities a ON a.id=x.activity_id JOIN tasks t ON t.id=a.task_id JOIN subjects s ON s.id=t.subject_id WHERE e.concept_id=?1 ORDER BY x.seq,e.rev")?;
    let chain=s.query_map([id],|r|Ok(serde_json::json!({"subject_id":r.get::<_,String>(0)?,"subject":r.get::<_,String>(1)?,"task_id":r.get::<_,String>(2)?,"activity_id":r.get::<_,String>(3)?,"attempt_id":r.get::<_,String>(4)?,"result":r.get::<_,String>(5)?,"rationale":r.get::<_,String>(6)?,"first_answer":r.get::<_,Option<String>>(7)?,"independence":r.get::<_,String>(8)?,"hints":r.get::<_,Option<i64>>(9)?,"seenness":r.get::<_,String>(10)?,"revision":r.get::<_,i64>(11)?,"disposition":r.get::<_,String>(12)?,"cause":r.get::<_,Option<String>>(13)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    let mut stmt=c.prepare("SELECT e.attempt_id,e.n,e.kind,e.body,e.basis FROM answer_events e WHERE EXISTS(SELECT 1 FROM concept_assessments ca WHERE ca.attempt_id=e.attempt_id AND ca.concept_id=?1) ORDER BY e.attempt_id,e.n")?;
    let answer_events=stmt.query_map([id],|r|Ok(serde_json::json!({"attempt_id":r.get::<_,String>(0)?,"n":r.get::<_,i64>(1)?,"kind":r.get::<_,String>(2)?,"body":r.get::<_,Option<String>>(3)?,"basis":r.get::<_,String>(4)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    let mut revisions=c.prepare("SELECT g.attempt_id,g.rev,g.disposition,g.reason,g.recorded_ms FROM grading_revisions g WHERE EXISTS(SELECT 1 FROM concept_assessments ca WHERE ca.attempt_id=g.attempt_id AND ca.concept_id=?1) ORDER BY g.attempt_id,g.rev")?;
    let revisions=revisions.query_map([id],|r|Ok(serde_json::json!({"attempt_id":r.get::<_,String>(0)?,"revision_no":r.get::<_,i64>(1)?,"status":r.get::<_,String>(2)?,"reason":r.get::<_,String>(3)?,"recorded_ms":r.get::<_,i64>(4)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    Ok(
        serde_json::json!({"grading_revisions":revisions,"concept":concept,"mastery":crate::mastery::for_concept(c,id)?,"evidence":chain,"answer_events":answer_events,"observations":crate::review::list_observations(c,Some(id))?}),
    )
}

pub fn validate_binding(c: &Connection, activity: &str, item: Option<&str>) -> Result<()> {
    let (kind, task): (String, String) = c.query_row(
        "SELECT kind,task_id FROM activities WHERE id=?1",
        [activity],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if item.is_some() && kind == "study" {
        return Err(Error::InvalidInput("activity review binding: study activity must omit question.item_id (item_id is only for concept_retest/task_recall)".into()));
    }
    let valid = match item {
        Some(item) => c
            .query_row(
                "SELECT kind,task_id FROM review_items WHERE id=?1",
                [item],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .map(|(k, t)| {
                (matches!(kind.as_str(), "retest" | "concept_retest") && k == "concept_retest"
                    || kind == "task_recall" && k == "task_recall")
                    && t.is_none_or(|t| t == task)
            })
            .unwrap_or(false),
        None => kind == "study" || kind == "task_recall",
    };
    if !valid {
        return Err(Error::InvalidInput("activity review binding: item_id must match an active review item for this activity kind/task".into()));
    }
    Ok(())
}
