use learning_assistant::{contract::*, db, evidence as e, mastery, preview as p};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
fn subject(id: &str) -> Subject {
    Subject {
        id: id.into(),
        kind: SubjectKind::Course,
        title: id.into(),
        slug: id.into(),
    }
}
fn task(id: &str) -> Task {
    Task {
        id: id.into(),
        subject_id: id.into(),
        local_key: "hw".into(),
        title: "homework".into(),
    }
}
fn activity(id: &str) -> Activity {
    Activity {
        id: id.into(),
        task_id: id.into(),
        kind: "study".into(),
        phase: "collect".into(),
    }
}
fn answer(id: &str) -> Attempt {
    Attempt {
        id: id.into(),
        activity_id: id.into(),
        question: Question {
            id: id.into(),
            prompt: format!("question {id}"),
            rubric: "private".into(),
            variation: None,
            item_id: None,
        },
        initial_text: "my first answer".into(),
        independence: Independence::Unassisted,
        seenness: Seenness::Unseen,
        hints: Some(0),
        help_detail: None,
    }
}
fn concept(id: &str) -> Concept {
    Concept {
        id: id.into(),
        canonical: id.into(),
        note_path: None,
    }
}
fn assessment(a: &str, c: &str, bad: bool) -> ConceptAssessment {
    ConceptAssessment {
        attempt_id: a.into(),
        concept_id: c.into(),
        result: if bad {
            AssessmentResult::Incorrect
        } else {
            AssessmentResult::Correct
        },
        cause: bad.then_some(ErrorCause::Procedural),
        needs_retest: bad,
        rationale: "original evidence".into(),
    }
}
fn plan(a: &str, cs: &[&str]) -> ClosePlan {
    ClosePlan {
        task_progress: None,
        activity_id: a.into(),
        concepts: vec![],
        aliases: vec![],
        assessments: cs.iter().map(|c| assessment(a, c, *c == "C5")).collect(),
    }
}
fn setup(root: &Path) -> rusqlite::Connection {
    let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
    for id in ["CS61A", "CS61B"] {
        e::create_subject(&mut c, root, &subject(id)).unwrap();
        e::create_task(&mut c, &task(id)).unwrap();
        e::create_activity(&mut c, &activity(id)).unwrap();
        e::record_first_answer(&mut c, &answer(id)).unwrap();
    }
    for id in ["C1", "C2", "C3", "C4", "C5"] {
        e::create_concept(&mut c, &concept(id)).unwrap();
    }
    c
}
#[test]
fn sample_a_library_and_invariants() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut c = setup(root);
    let old = prepare_close(&mut c, root, &plan("CS61A", &["C4"])).unwrap();
    p::confirm_preview(
        &mut c,
        root,
        &old.preview_id,
        &old.rendered_digest,
        "old",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    let pp = prepare_close(
        &mut c,
        root,
        &plan("CS61B", &["C1", "C2", "C3", "C4", "C5"]),
    )
    .unwrap();
    for id in ["C1", "C2", "C3", "C4", "C5"] {
        assert!(pp.rendered.contains(id));
    }
    assert!(matches!(
        p::confirm_preview(
            &mut c,
            root,
            &pp.preview_id,
            "bad",
            "key",
            ConfirmationSource::CliLocal
        ),
        Err(Error::DigestMismatch)
    ));
    assert_eq!(
        mastery::for_concept(&c, "C5").unwrap().state,
        MasteryState::Unassessed
    );
    let receipt = p::confirm_preview(
        &mut c,
        root,
        &pp.preview_id,
        &pp.rendered_digest,
        "key",
        ConfirmationSource::CliLocal,
    )
    .unwrap();
    assert_eq!(
        receipt,
        p::confirm_preview(
            &mut c,
            root,
            &pp.preview_id,
            &pp.rendered_digest,
            "key",
            ConfirmationSource::CliLocal
        )
        .unwrap()
    );
    assert_eq!(
        receipt.fact_seq,
        c.query_row("SELECT fact_seq FROM instance", [], |r| r.get::<_, i64>(0))
            .unwrap()
    );
    assert!(matches!(
        p::confirm_preview(
            &mut c,
            root,
            &old.preview_id,
            &old.rendered_digest,
            "key",
            ConfirmationSource::CliLocal
        ),
        Err(Error::IdempotencyConflict)
    ));
    assert!(matches!(
        p::confirm_preview(
            &mut c,
            root,
            &pp.preview_id,
            &pp.rendered_digest,
            "other",
            ConfirmationSource::CliLocal
        ),
        Err(Error::PreviewConsumed)
    ));
    for id in ["C1", "C2", "C3", "C4"] {
        assert_eq!(
            mastery::for_concept(&c, id).unwrap().state,
            MasteryState::Mastered
        );
    }
    let m = mastery::for_concept(&c, "C5").unwrap();
    assert_eq!(m.state, MasteryState::NeedsRetest);
    assert_eq!(m.due_day, Some(db::study_day(&c).unwrap() + 1));
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM review_items WHERE due_day IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let chain = e::show_concept(&c, "C4").unwrap();
    assert_eq!(chain["evidence"].as_array().unwrap().len(), 2);
    for table in [
        "attempts",
        "answer_events",
        "concept_assessments",
        "grading_revisions",
    ] {
        if table == "answer_events" {
            e::record_answer_event(
                &mut c,
                &AnswerEvent {
                    attempt_id: "CS61B".into(),
                    kind: "clarification".into(),
                    body: "later".into(),
                    basis: "learner".into(),
                },
            )
            .unwrap();
        }
        assert!(c.execute(&format!("DELETE FROM {table}"), []).is_err());
        let col = match table {
            "attempts" => "initial_text",
            "answer_events" => "body",
            "concept_assessments" => "rationale",
            _ => "reason",
        };
        assert!(
            c.execute(&format!("UPDATE {table} SET {col}='tampered'"), [])
                .is_err()
        );
    }
    assert!(
        c.execute("INSERT INTO aliases VALUES('c1','C1','C2')", [])
            .is_err()
    );
    c.execute("INSERT INTO aliases VALUES('alias','alias','C2')", [])
        .unwrap();
    assert!(e::create_concept(&mut c, &concept("ALIAS")).is_err());
    assert!(
        c.execute(
            "INSERT INTO grading_revisions VALUES('CS61B',2,'graded','','original','','',0)",
            []
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<Concept>(
            json!({"id":"x","canonical":"x","note_path":null,"surprise":1})
        )
        .is_err()
    );
    assert!(db::init_instance(root, "UTC").is_err());
}
#[test]
fn preview_expiry_drift_and_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut c = setup(root);
    let pp = prepare_close(&mut c, root, &plan("CS61B", &["C1"])).unwrap();
    c.execute("UPDATE previews SET expires_ms=0", []).unwrap();
    assert!(matches!(
        p::confirm_preview(
            &mut c,
            root,
            &pp.preview_id,
            &pp.rendered_digest,
            "exp",
            ConfirmationSource::AiRelay
        ),
        Err(Error::PreviewExpired)
    ));
    let pp = prepare_close(&mut c, root, &plan("CS61B", &["C1"])).unwrap();
    e::create_concept(&mut c, &concept("new")).unwrap();
    assert!(matches!(
        p::confirm_preview(
            &mut c,
            root,
            &pp.preview_id,
            &pp.rendered_digest,
            "drift",
            ConfirmationSource::AiRelay
        ),
        Err(Error::BaseHashMismatch)
    ));
    let mut bad = plan("CS61B", &["absent"]);
    bad.concepts.push(concept("rolled back"));
    let pp = prepare_close(&mut c, root, &bad).unwrap();
    assert!(
        p::confirm_preview(
            &mut c,
            root,
            &pp.preview_id,
            &pp.rendered_digest,
            "bad",
            ConfirmationSource::AiRelay
        )
        .is_err()
    );
    assert!(e::show_concept(&c, "rolled back").is_err());
    assert_eq!(
        c.query_row("SELECT count(*) FROM concept_assessments", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
fn cli(root: &Path, args: &[&str], input: Option<Value>) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
        .arg("--root")
        .arg(root)
        .arg("--json")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(i) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(serde_json::to_string(&i).unwrap().as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
#[test]
fn sample_a_real_cli() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    cli(root, &["init", "--timezone", "UTC"], None);
    for id in ["CS61A", "CS61B"] {
        cli(
            root,
            &["subject", "create"],
            Some(serde_json::to_value(subject(id)).unwrap()),
        );
        cli(
            root,
            &["task", "create"],
            Some(serde_json::to_value(task(id)).unwrap()),
        );
        cli(
            root,
            &["activity", "create"],
            Some(serde_json::to_value(activity(id)).unwrap()),
        );
        cli(
            root,
            &["record", "first"],
            Some(serde_json::to_value(answer(id)).unwrap()),
        );
    }
    for id in ["C1", "C2", "C3", "C4", "C5"] {
        cli(
            root,
            &["concept", "create"],
            Some(serde_json::to_value(concept(id)).unwrap()),
        );
    }
    db::connect(root)
        .unwrap()
        .execute(
            "UPDATE activities SET phase='review' WHERE phase='collect'",
            [],
        )
        .unwrap();
    for (act, cs) in [
        ("CS61A", vec!["C4"]),
        ("CS61B", vec!["C1", "C2", "C3", "C4", "C5"]),
    ] {
        let pp = cli(
            root,
            &["prepare", "close"],
            Some(serde_json::to_value(plan(act, &cs)).unwrap()),
        );
        assert!(!pp["rendered"].as_str().unwrap().is_empty());
        cli(
            root,
            &[
                "confirm",
                "--preview-id",
                pp["preview_id"].as_str().unwrap(),
                "--digest",
                pp["rendered_digest"].as_str().unwrap(),
                "--operation-key",
                act,
                "--source",
                "ai_relay",
            ],
            None,
        );
    }
    let status = cli(root, &["status"], None);
    assert_eq!(status["pending_retests"].as_array().unwrap().len(), 1);
    for id in ["C1", "C2", "C3", "C4"] {
        let s = cli(root, &["show", "concept", id], None);
        assert_eq!(s["mastery"]["state"], "mastered");
        if id == "C4" {
            assert_eq!(s["evidence"].as_array().unwrap().len(), 2);
        }
    }
    let c = db::connect(root).unwrap();
    assert_eq!(
        mastery::for_concept(&c, "C5").unwrap().due_day,
        Some(db::study_day(&c).unwrap() + 1)
    );
}
#[test]
fn mastery_policy_boundaries_and_objects() {
    use mastery::{MasteryEvent, Policy, derive_mastery_state as derive};
    let event = MasteryEvent {
        seq: 1,
        concept_id: "c".into(),
        study_day: 0,
        result: AssessmentResult::Incorrect,
        needs_retest: true,
        independence: "unassisted".into(),
        hints: Some(0),
        seenness: "unseen".into(),
        original_supported: true,
        fingerprint: "gap".into(),
        variation: None,
        review_kind: None,
        review_target: None,
    };
    let policy = Policy::default();
    let mut rows = vec![event.clone()];
    assert_eq!(derive(&rows, &policy).due_day, Some(1));
    let mut pass = event.clone();
    pass.seq = 2;
    pass.result = AssessmentResult::Correct;
    pass.needs_retest = false;
    pass.study_day = 1;
    pass.fingerprint = "pass1".into();
    pass.variation = Some("new context".into());
    pass.review_kind = Some("concept_retest".into());
    pass.review_target = Some("c".into());
    rows.push(pass.clone());
    assert_eq!(derive(&rows, &policy).passes, 1);
    assert_eq!(derive(&rows, &policy).due_day, Some(8));
    pass.seq = 3;
    pass.study_day = 2;
    pass.fingerprint = "early".into();
    rows.push(pass.clone());
    assert_eq!(derive(&rows, &policy).passes, 1);
    pass.seq = 4;
    pass.study_day = 8;
    pass.fingerprint = "recall".into();
    pass.review_kind = Some("task_recall".into());
    rows.push(pass.clone());
    assert_eq!(derive(&rows, &policy).passes, 1);
    pass.seq = 5;
    pass.fingerprint = "pass2".into();
    pass.review_kind = Some("concept_retest".into());
    rows.push(pass);
    assert_eq!(derive(&rows, &policy).state, MasteryState::Mastered);
    let mut slip = event.clone();
    slip.seq = 6;
    slip.needs_retest = false;
    rows.push(slip.clone());
    assert_eq!(derive(&rows, &policy).state, MasteryState::Mastered);
    assert_eq!(derive(&[slip], &policy).state, MasteryState::Unassessed);
    let mut gap = event.clone();
    gap.seq = 7;
    rows.push(gap);
    assert_eq!(derive(&rows, &policy).state, MasteryState::Regressed);
    let mut helped = event;
    helped.result = AssessmentResult::Correct;
    helped.needs_retest = false;
    helped.independence = "assisted".into();
    assert_eq!(derive(&[helped], &policy).state, MasteryState::AssistedOnly);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let c = db::init_instance(root, "UTC").unwrap();
    let hash = learning_assistant::objects::put(&c, root, b"original", "test").unwrap();
    assert_eq!(
        learning_assistant::objects::read(root, &hash).unwrap(),
        b"original"
    );
    std::fs::write(
        root.join("objects").join(&hash[..2]).join(&hash),
        b"tampered",
    )
    .unwrap();
    assert!(learning_assistant::objects::read(root, &hash).is_err());
    assert!(learning_assistant::objects::put(&c, root, b"original", "test").is_err());
    assert!(db::local_path(Path::new("\\\\host\\share")).is_err());
}
#[test]
fn staged_concepts_aliases_and_voided_replay() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut c = setup(root);
    let mut proposal = plan("CS61B", &["fresh"]);
    proposal.concepts.push(concept("fresh"));
    proposal.aliases.push(ConceptAlias {
        concept_id: "fresh".into(),
        display: " Different NAME ".into(),
    });
    e::stage_proposal(&mut c, root, &proposal).unwrap();
    let pp = prepare_close(&mut c, root, &plan("CS61B", &[])).unwrap();
    assert!(pp.rendered.contains("Different NAME"));
    p::confirm_preview(
        &mut c,
        root,
        &pp.preview_id,
        &pp.rendered_digest,
        "staged",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert_eq!(
        mastery::for_concept(&c, "fresh").unwrap().state,
        MasteryState::Mastered
    );
    c.execute("INSERT INTO grading_revisions VALUES('CS61B',2,'voided','withdraw','original','audit','test',0)",[]).unwrap();
    assert_eq!(
        mastery::for_concept(&c, "fresh").unwrap().state,
        MasteryState::Unassessed
    );
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM used_questions WHERE id='CS61B'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}
#[test]
fn constraint_failures_are_not_retried() {
    let t = tempfile::tempdir().unwrap();
    let mut c = db::init_instance(t.path(), "UTC").unwrap();
    let mut calls = 0;
    let result = db::with_write_tx(&mut c, |tx| {
        calls += 1;
        tx.execute("UPDATE instance SET fact_seq=-1", [])?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(calls, 1);
}
#[test]
fn busy_retry_and_concurrent_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut c = setup(root);
    let pp = prepare_close(&mut c, root, &plan("CS61B", &["C1"])).unwrap();
    let blocker = db::connect(root).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut tries = 0;
    let result = db::with_write_tx(&mut c, |_| {
        tries += 1;
        Ok(())
    });
    assert!(
        matches!(result,Err(Error::Sql(rusqlite::Error::SqliteFailure(ref code,_))) if code.code==rusqlite::ErrorCode::DatabaseBusy)
    );
    assert_eq!(tries, 0);
    blocker.execute_batch("ROLLBACK").unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut workers = vec![];
    for key in ["one", "two"] {
        let root = root.to_path_buf();
        let barrier = barrier.clone();
        let pp = pp.clone();
        workers.push(std::thread::spawn(move || {
            let mut c = db::connect(&root).unwrap();
            barrier.wait();
            p::confirm_preview(
                &mut c,
                &root,
                &pp.preview_id,
                &pp.rendered_digest,
                key,
                ConfirmationSource::CliLocal,
            )
        }));
    }
    let results = workers
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(Error::PreviewConsumed)))
            .count(),
        1
    );
    assert_eq!(
        c.query_row("SELECT count(*) FROM operations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

fn prepare_close(c: &mut rusqlite::Connection, root: &Path, plan: &ClosePlan) -> Result<Preview> {
    c.execute(
        "UPDATE activities SET phase='review' WHERE phase='collect'",
        [],
    )?;
    p::prepare_close(c, root, plan)
}

#[test]
fn close_checks_assessment_and_applies_only_confirmed_progress() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut c = setup(root);
    let mut p = plan("CS61A", &["C1"]);
    for result in [
        AssessmentResult::Correct,
        AssessmentResult::Unknown,
        AssessmentResult::Incorrect,
        AssessmentResult::Unable,
        AssessmentResult::Partial,
    ] {
        p.assessments[0].result = result;
        p.assessments[0].needs_retest = true;
        assert!(matches!(
            prepare_close(&mut c, root, &p),
            Err(Error::InvalidInput(_))
        ));
    }
    p.assessments[0] = assessment("CS61A", "C1", false);
    p.task_progress = Some(TaskProgress::Partial);
    let v = prepare_close(&mut c, root, &p).unwrap();
    assert!(v.rendered.contains("pending -> partial") && v.rendered.contains("未评估 → 已掌握"));
    let task = |c: &rusqlite::Connection| {
        c.query_row(
            "SELECT progress,version FROM tasks WHERE id='CS61A'",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(task(&c), ("pending".into(), 1));
    p::confirm_preview(
        &mut c,
        root,
        &v.preview_id,
        &v.rendered_digest,
        "partial",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert_eq!(task(&c), ("partial".into(), 2));
}
