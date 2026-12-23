use learning_assistant::review::{self, Observation, RegradePlan, ReviewPlan};
use learning_assistant::{contract::*, db, evidence as e, mastery, preview as p};
use std::{path::Path, process::Command};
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
    c.execute(
        "UPDATE activities SET phase='review' WHERE phase='collect'",
        [],
    )
    .unwrap();
    c
}
fn commit(c: &mut rusqlite::Connection, root: &Path, v: Preview, key: &str) {
    p::confirm_preview(
        c,
        root,
        &v.preview_id,
        &v.rendered_digest,
        key,
        ConfirmationSource::CliLocal,
    )
    .unwrap();
}
fn debt(c: &mut rusqlite::Connection, root: &Path) {
    let v = prepare_close(c, root, &plan("CS61A", &["C5"])).unwrap();
    commit(c, root, v, "debt");
}
fn retest(
    c: &mut rusqlite::Connection,
    id: &str,
    day: i64,
    prompt: Option<&str>,
    assisted: bool,
) -> String {
    let item: String = c
        .query_row(
            "SELECT id FROM review_items WHERE concept_id='C5'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut a = activity(id);
    a.task_id = "CS61A".into();
    a.kind = "concept_retest".into();
    e::create_activity(c, &a).unwrap();
    let mut ans = answer(id);
    ans.question.item_id = Some(item.clone());
    ans.question.variation = Some("换场景验证".into());
    if let Some(p) = prompt {
        ans.question.prompt = p.into()
    }
    if assisted {
        ans.independence = Independence::Assisted;
        ans.hints = Some(1)
    }
    e::record_first_answer(c, &ans).unwrap();
    // 隔离夹具模拟历史日期，生产入口永不回写首答。
    c.execute_batch("DROP TRIGGER immutable_attempts_UPDATE")
        .unwrap();
    c.execute(
        "UPDATE attempts SET study_day=?2 WHERE id=?1",
        rusqlite::params![id, day],
    )
    .unwrap();
    c.execute_batch("CREATE TRIGGER immutable_attempts_UPDATE BEFORE UPDATE ON attempts BEGIN SELECT RAISE(ABORT,'append only'); END;").unwrap();
    item
}
#[test]
fn sample_b_full_cycle_slips_and_revisions() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let day = db::study_day(&c).unwrap();
    debt(&mut c, root);
    for (id, d, help, step, due) in [
        ("early", day, false, 0, day + 1),
        ("help", day + 1, true, 0, day + 1),
        ("pass1", day + 1, false, 1, day + 8),
        ("pass2", day + 8, false, 0, 0),
    ] {
        let item = retest(&mut c, id, d, None, help);
        let v = review::prepare_review(
            &mut c,
            root,
            &ReviewPlan {
                activity_id: id.into(),
                item_id: item,
                assessments: vec![assessment(id, "C5", false)],
                outcome: None,
            },
        )
        .unwrap();
        commit(&mut c, root, v, id);
        let m = mastery::for_concept(&c, "C5").unwrap();
        assert_eq!(m.passes, step);
        assert_eq!(m.due_day, if due == 0 { None } else { Some(due) });
    }
    assert_eq!(
        mastery::for_concept(&c, "C5").unwrap().state,
        MasteryState::Mastered
    );
    for (status, rows, state) in [
        ("voided", vec![], MasteryState::NeedsRetest),
        ("disputed", vec![], MasteryState::NeedsRetest),
        (
            "active",
            vec![assessment("pass2", "C5", false)],
            MasteryState::Mastered,
        ),
    ] {
        let v = review::prepare_regrade(
            &mut c,
            root,
            &RegradePlan {
                attempt_id: "pass2".into(),
                status: serde_json::from_value(serde_json::json!(status)).unwrap(),
                reason: "复核原件".into(),
                assessments: rows,
            },
        )
        .unwrap();
        commit(&mut c, root, v, status);
        assert_eq!(mastery::for_concept(&c, "C5").unwrap().state, state);
        if status == "voided" {
            assert_eq!(
                c.query_row(
                    "SELECT count(*) FROM used_questions WHERE id='pass2'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            )
        }
    }
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM grading_revisions WHERE attempt_id='pass2'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        4
    );
}
#[test]
fn duplicates_observations_repair_and_lock_order() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    debt(&mut c, root);
    let day = db::study_day(&c).unwrap();
    let item = retest(&mut c, "duplicate", day + 1, Some("question CS61A"), false);
    assert!(
        review::prepare_review(
            &mut c,
            root,
            &ReviewPlan {
                activity_id: "duplicate".into(),
                item_id: item,
                assessments: vec![assessment("duplicate", "C5", false)],
                outcome: None
            }
        )
        .is_err()
    );
    for kind in ["baseline", "overload", "milestone"] {
        review::record_observation(
            &mut c,
            &Observation {
                id: kind.into(),
                activity_id: "duplicate".into(),
                concept_id: Some("C5".into()),
                kind: serde_json::from_value(serde_json::json!(kind)).unwrap(),
                evidence: "可核验观察及脚手架深度".into(),
            },
        )
        .unwrap();
    }
    assert_eq!(
        e::show_concept(&c, "C5").unwrap()["observations"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    std::fs::create_dir_all(root.join("objects/ab")).unwrap();
    std::fs::write(
        root.join("objects/ab/.la-tmp-00000000-0000-4000-8000-000000000000.tmp"),
        b"partial",
    )
    .unwrap();
    c.execute("DELETE FROM review_items WHERE concept_id='C5'", [])
        .unwrap_err(); // 冻题外键阻止误删，改为注入水位漂移。
    c.execute(
        "UPDATE review_items SET step=99,due_day=0 WHERE concept_id='C5'",
        [],
    )
    .unwrap();
    assert_eq!(review::doctor(root).unwrap()["ok"], false);
    review::repair(root).unwrap();
    assert_eq!(review::doctor(root).unwrap()["ok"], true);
    assert_all_object_files_registered(&c, root);
    let l = learning_assistant::windows::lock(root, "lifecycle", true, std::time::Duration::ZERO)
        .unwrap();
    let other = root.to_path_buf();
    assert!(
        std::thread::spawn(move || learning_assistant::windows::lock(
            &other,
            "lifecycle",
            false,
            std::time::Duration::ZERO
        )
        .is_err())
        .join()
        .unwrap()
    );
    drop(l);
    db::with_write_tx(&mut c, |_| {
        assert!(
            learning_assistant::windows::lock(root, "views", true, std::time::Duration::ZERO)
                .is_err()
        );
        Ok(())
    })
    .unwrap();
}
#[test]
fn real_process_confirmation_race() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let v = prepare_close(&mut c, root, &plan("CS61A", &["C5"])).unwrap();
    let spawn = |key: &str| {
        Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
            .arg("--root")
            .arg(root)
            .args([
                "--json",
                "confirm",
                "--source",
                "ai_relay",
                "--preview-id",
                &v.preview_id,
                "--digest",
                &v.rendered_digest,
                "--operation-key",
                key,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = spawn("race-a");
    let b = spawn("race-b");
    let a = a.wait_with_output().unwrap();
    let b = b.wait_with_output().unwrap();
    assert_ne!(a.status.success(), b.status.success());
    let bad = if a.status.success() { b } else { a };
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(
        err.contains("preview_consumed") || err.contains("base_hash_mismatch"),
        "{err}"
    );
    assert_eq!(
        c.query_row("SELECT count(*) FROM operations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(review::doctor(root).unwrap()["integrity_check"], "ok");
}
#[test]
fn task_recall_and_schedule_boundaries() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    debt(&mut c, root);
    let day = db::study_day(&c).unwrap();
    let item = retest(&mut c, "pass", day + 1, None, false);
    let v = review::prepare_review(
        &mut c,
        root,
        &ReviewPlan {
            activity_id: "pass".into(),
            item_id: item,
            assessments: vec![assessment("pass", "C5", false)],
            outcome: None,
        },
    )
    .unwrap();
    commit(&mut c, root, v, "pass");
    let v = review::prepare_schedule(
        &mut c,
        root,
        &review::SchedulePlan {
            mode: "create_task_recall".into(),
            activity_id: "CS61A".into(),
            item_id: "recall".into(),
            due_day: day,
            reason: "安排任务短检索".into(),
        },
    )
    .unwrap();
    commit(&mut c, root, v, "create-recall");
    let concept_item: String = c
        .query_row(
            "SELECT id FROM review_items WHERE concept_id='C5'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let postponed = day + 100;
    let v = review::prepare_schedule(
        &mut c,
        root,
        &review::SchedulePlan {
            mode: "reschedule".into(),
            activity_id: "CS61A".into(),
            item_id: concept_item,
            due_day: postponed,
            reason: "explicit delay".into(),
        },
    )
    .unwrap();
    commit(&mut c, root, v, "concept-delay");
    for (id, outcome) in [("retained", "retained"), ("gap", "recall_gap")] {
        let mut a = activity(id);
        a.task_id = "CS61A".into();
        a.kind = "task_recall".into();
        e::create_activity(&mut c, &a).unwrap();
        let mut ans = answer(id);
        ans.question.item_id = Some("recall".into());
        e::record_first_answer(&mut c, &ans).unwrap();
        let mut grade = assessment(id, "C5", outcome == "recall_gap");
        if outcome == "recall_gap" {
            grade.cause = Some(ErrorCause::RecallGap)
        }
        let v = review::prepare_review(
            &mut c,
            root,
            &ReviewPlan {
                activity_id: id.into(),
                item_id: "recall".into(),
                assessments: vec![grade],
                outcome: Some(outcome.into()),
            },
        )
        .unwrap();
        commit(&mut c, root, v, id);
        let m = mastery::for_concept(&c, "C5").unwrap();
        if outcome == "retained" {
            assert_eq!(m.passes, 1);
            assert_eq!(m.due_day, Some(day + 8));
            for _ in 0..2 {
                let q = review::list_review_queue(&c, None, day).unwrap();
                let row = q["concept_retest"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["concept_id"] == "C5")
                    .unwrap();
                assert_eq!(row["effective_due_day"], postponed);
                review::repair(root).unwrap();
            }
        } else {
            assert_eq!(m.passes, 0);
            assert_eq!(m.state, MasteryState::NeedsRetest)
        }
    }
    let v = review::prepare_schedule(
        &mut c,
        root,
        &review::SchedulePlan {
            mode: "reschedule".into(),
            activity_id: "gap".into(),
            item_id: "recall".into(),
            due_day: day + 30,
            reason: "明确顺延".into(),
        },
    )
    .unwrap();
    commit(&mut c, root, v, "schedule");
    review::repair(root).unwrap();
    assert_eq!(
        c.query_row(
            "SELECT due_day FROM review_items WHERE id='recall'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        day + 30
    );
}
#[test]
fn sample_c_cross_subjects_and_slip() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    for (i, kind) in [
        SubjectKind::Course,
        SubjectKind::Book,
        SubjectKind::ProblemSet,
        SubjectKind::Topic,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("cross{i}");
        let mut sub = subject(&id);
        sub.kind = kind;
        e::create_subject(&mut c, root, &sub).unwrap();
        e::create_task(&mut c, &task(&id)).unwrap();
        e::create_activity(&mut c, &activity(&id)).unwrap();
        e::record_first_answer(&mut c, &answer(&id)).unwrap();
        c.execute_batch("DROP TRIGGER immutable_attempts_UPDATE")
            .unwrap();
        c.execute(
            "UPDATE attempts SET study_day=?2 WHERE id=?1",
            rusqlite::params![id, if i == 0 { 0 } else { 2 }],
        )
        .unwrap();
        c.execute_batch("CREATE TRIGGER immutable_attempts_UPDATE BEFORE UPDATE ON attempts BEGIN SELECT RAISE(ABORT,'append only'); END;").unwrap();
        let v = prepare_close(&mut c, root, &plan(&id, &["C5"])).unwrap();
        commit(&mut c, root, v, &id);
    }
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM review_items WHERE concept_id='C5'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(mastery::for_concept(&c, "C5").unwrap().due_day, Some(3));
    assert_eq!(
        e::show_concept(&c, "C5").unwrap()["evidence"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let mut slip = assessment("CS61A", "C1", true);
    slip.cause = Some(ErrorCause::Slip);
    slip.needs_retest = false;
    let v = prepare_close(
        &mut c,
        root,
        &ClosePlan {
            task_progress: None,
            activity_id: "CS61A".into(),
            concepts: vec![],
            aliases: vec![],
            assessments: vec![slip],
        },
    )
    .unwrap();
    commit(&mut c, root, v, "slip");
    assert_eq!(
        mastery::for_concept(&c, "C1").unwrap().state,
        MasteryState::Unassessed
    );
}
#[test]
fn independent_real_process_flows() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let _c = setup(root);
    let spawn = |activity: &str, key: &str| {
        let root = root.to_path_buf();
        let activity = activity.to_owned();
        let key = key.to_owned();
        std::thread::spawn(move || {
            for _ in 0..6 {
                let body = serde_json::to_vec(&plan(
                    &activity,
                    &[if activity == "CS61A" { "C1" } else { "C2" }],
                ))
                .unwrap();
                let mut child = Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
                    .arg("--root")
                    .arg(&root)
                    .args(["--json", "prepare", "close"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                {
                    use std::io::Write;
                    child.stdin.take().unwrap().write_all(&body).unwrap();
                }
                let o = child.wait_with_output().unwrap();
                if !o.status.success() {
                    continue;
                }
                let v: Preview = serde_json::from_slice(&o.stdout).unwrap();
                let o = Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
                    .arg("--root")
                    .arg(&root)
                    .args([
                        "--json",
                        "confirm",
                        "--source",
                        "ai_relay",
                        "--preview-id",
                        &v.preview_id,
                        "--digest",
                        &v.rendered_digest,
                        "--operation-key",
                        &key,
                    ])
                    .output()
                    .unwrap();
                if o.status.success() {
                    return;
                }
                assert!(String::from_utf8_lossy(&o.stderr).contains("base_hash_mismatch"));
            }
            panic!("bounded optimistic flow retries exhausted")
        })
    };
    let a = spawn("CS61A", "independent-a");
    let b = spawn("CS61B", "independent-b");
    a.join().unwrap();
    b.join().unwrap();
    let c = db::connect(root).unwrap();
    assert_eq!(
        c.query_row("SELECT count(*) FROM operations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(review::doctor(root).unwrap()["ok"], true);
    assert_all_object_files_registered(&c, root);
}

#[test]
fn release_repeated_connect_write_and_relock() {
    let t = tempfile::tempdir().unwrap();
    drop(db::init_instance(t.path(), "UTC").unwrap());
    for n in 0..8 {
        let mut c = db::connect(t.path()).unwrap();
        e::create_subject(&mut c, t.path(), &subject(&format!("s{n}"))).unwrap();
        db::with_write_tx(&mut c, |tx| db::bump(tx)).unwrap();
        drop(c);
        let guard = learning_assistant::windows::lock(
            t.path(),
            "lifecycle",
            true,
            std::time::Duration::from_millis(500),
        )
        .unwrap();
        drop(guard);
    }
}

#[test]
fn s2b_binding_policy_alias_and_preview_dispatch() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let mut a = activity("slice2");
    a.task_id = "CS61A".into();
    e::create_activity(&mut c, &a).unwrap();
    e::record_first_answer(&mut c, &answer("slice2")).unwrap();
    let v = prepare_close(&mut c, root, &plan("slice2", &["C1"])).unwrap();
    commit(&mut c, root, v, "readable-id");
    c.execute("INSERT INTO aliases VALUES('alias','alias','C1')", [])
        .unwrap();
    assert!(
        c.execute(
            "INSERT OR REPLACE INTO aliases VALUES('alias','alias','C2')",
            []
        )
        .is_err()
    );
    let mut override_plan = plan("CS61A", &["C5"]);
    override_plan.assessments[0].needs_retest = false;
    override_plan.assessments[0].rationale = " \t".into();
    assert!(prepare_close(&mut c, root, &override_plan).is_err());
    assert!(
        review::prepare_regrade(
            &mut c,
            root,
            &RegradePlan {
                attempt_id: "CS61A".into(),
                status: RegradeStatus::Graded,
                reason: "reason".into(),
                assessments: vec![assessment("CS61A", "C1", false)]
            }
        )
        .is_err()
    );
    let mut recall = activity("recall-unbound");
    recall.task_id = "CS61A".into();
    recall.kind = "task_recall".into();
    e::create_activity(&mut c, &recall).unwrap();
    e::record_first_answer(&mut c, &answer("recall-unbound")).unwrap();
    assert!(prepare_close(&mut c, root, &plan("recall-unbound", &["C1"])).is_err());
    let mut invalid = activity("");
    invalid.task_id = "CS61A".into();
    assert!(e::create_activity(&mut c, &invalid).is_err());
    let parsed: Activity = serde_json::from_value(
        serde_json::json!({"task_id":"CS61A","kind":"study","phase":"collect"}),
    )
    .unwrap();
    assert_eq!(
        uuid::Uuid::parse_str(&parsed.id).unwrap().get_version_num(),
        4
    );
}

#[test]
fn s2b_keyed_writes_and_confirmation_replay() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let ev = AnswerEvent {
        attempt_id: "CS61A".into(),
        kind: "correction".into(),
        body: "fixed".into(),
        basis: "learner".into(),
    };
    e::record_answer_event_with_key(&mut c, &ev, Some("event-key")).unwrap();
    e::record_answer_event_with_key(&mut c, &ev, Some("event-key")).unwrap();
    assert_eq!(
        c.query_row("SELECT count(*) FROM answer_events", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let mut different = ev.clone();
    different.body = "different".into();
    assert!(matches!(
        e::record_answer_event_with_key(&mut c, &different, Some("event-key")),
        Err(Error::IdempotencyConflict)
    ));
    assert_eq!(
        review::show_operation(&c, root, "event-key").unwrap()["operation_key"],
        "event-key"
    );
    let pp = plan("CS61A", &["C1"]);
    let id = e::stage_proposal_with_key(&mut c, root, &pp, Some("proposal-key")).unwrap();
    assert_eq!(
        id,
        e::stage_proposal_with_key(&mut c, root, &pp, Some("proposal-key")).unwrap()
    );
    let v = prepare_close(&mut c, root, &plan("CS61B", &["C2"])).unwrap();
    let receipt = p::confirm_preview(
        &mut c,
        root,
        &v.preview_id,
        &v.rendered_digest,
        "confirmed",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    let before: i64 = c
        .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        receipt,
        p::confirm_preview(
            &mut c,
            root,
            &v.preview_id,
            &v.rendered_digest,
            "confirmed",
            ConfirmationSource::AiRelay
        )
        .unwrap()
    );
    assert!(matches!(
        p::confirm_preview(
            &mut c,
            root,
            &v.preview_id,
            "wrong",
            "confirmed",
            ConfirmationSource::AiRelay
        ),
        Err(Error::IdempotencyConflict)
    ));
    assert!(matches!(
        p::confirm_preview(
            &mut c,
            root,
            &v.preview_id,
            &v.rendered_digest,
            "confirmed",
            ConfirmationSource::CliLocal
        ),
        Err(Error::IdempotencyConflict)
    ));
    assert_eq!(
        before,
        c.query_row("SELECT count(*) FROM objects", [], |r| r.get::<_, i64>(0))
            .unwrap()
    );
    // Slice 4：确认后自动投递视图，成功投递后水位追平。
    assert_eq!(review::doctor(root).unwrap()["pending_projections"], 0);
}

#[test]
fn s2b_schedule_survives_unrelated_close_and_safe_repair() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    debt(&mut c, root);
    let item: String = c
        .query_row(
            "SELECT id FROM review_items WHERE concept_id='C5'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let day = db::study_day(&c).unwrap() + 20;
    let v = review::prepare_schedule(
        &mut c,
        root,
        &review::SchedulePlan {
            mode: "reschedule".into(),
            activity_id: "CS61A".into(),
            item_id: item.clone(),
            due_day: day,
            reason: "explicit".into(),
        },
    )
    .unwrap();
    commit(&mut c, root, v, "schedule-c5");
    let v = prepare_close(&mut c, root, &plan("CS61B", &["C1"])).unwrap();
    commit(&mut c, root, v, "unrelated");
    assert_eq!(
        c.query_row(
            "SELECT due_day FROM review_items WHERE id=?1",
            [&item],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        day
    );
    std::fs::create_dir_all(root.join("objects/import")).unwrap();
    std::fs::write(root.join("objects/import/.manual.tmp"), b"private").unwrap();
    review::repair(root).unwrap();
    assert!(root.join("objects/import/.manual.tmp").exists());
    assert_eq!(
        c.query_row(
            "SELECT due_day FROM review_items WHERE id=?1",
            [&item],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        day
    );
    let cloud = root.join("OneDrive/new-instance");
    assert!(db::init_instance(&cloud, "UTC").is_err());
    assert!(!cloud.exists());
    assert!(db::init_instance(root, "UTC").is_err());
    drop(db::connect(root).unwrap());
}

#[test]
fn s2b_cli_confirmation_displays_full_preview_and_requires_acceptance() {
    use std::io::Write;
    use std::process::Stdio;
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let v = prepare_close(&mut c, root, &plan("CS61A", &["C1"])).unwrap();
    let run = |source: Option<&str>, word: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_learning-assistant"));
        cmd.arg("--root").arg(root).args([
            "confirm",
            "--preview-id",
            &v.preview_id,
            "--digest",
            &v.rendered_digest,
            "--operation-key",
            "interactive",
        ]);
        if let Some(source) = source {
            cmd.args(["--source", source]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(word.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(!run(None, "").status.success());
    assert!(!run(Some("cli_local"), "NO\n").status.success());
    let output = run(Some("cli_local"), "YES\n");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--source ai_relay"));
    assert_eq!(
        review::show_operation(&c, root, "interactive").unwrap()["found"],
        false
    );
}

#[test]
fn s2b_first_and_observation_receipts() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let mut activity = activity("new");
    activity.task_id = "CS61A".into();
    e::create_activity(&mut c, &activity).unwrap();
    let a = answer("new");
    e::record_first_answer_with_key(&mut c, &a, Some("first")).unwrap();
    e::record_first_answer_with_key(&mut c, &a, Some("first")).unwrap();
    let mut altered = a.clone();
    altered.initial_text = "changed".into();
    assert!(matches!(
        e::record_first_answer_with_key(&mut c, &altered, Some("first")),
        Err(Error::IdempotencyConflict)
    ));
    let o = Observation {
        id: "observed".into(),
        activity_id: "new".into(),
        concept_id: None,
        kind: ObservationKind::Baseline,
        evidence: "original".into(),
    };
    review::record_observation_with_key(&mut c, &o, Some("observe")).unwrap();
    review::record_observation_with_key(&mut c, &o, Some("observe")).unwrap();
    let mut altered = o.clone();
    altered.evidence = "changed".into();
    assert!(matches!(
        review::record_observation_with_key(&mut c, &altered, Some("observe")),
        Err(Error::IdempotencyConflict)
    ));
    assert_eq!(
        review::show_operation(&c, root, "first").unwrap()["operation_key"],
        "first"
    );
}

#[test]
fn s2b_recall_drift_and_atomic_initialization() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let v = review::prepare_schedule(
        &mut c,
        root,
        &review::SchedulePlan {
            mode: "create_task_recall".into(),
            activity_id: "CS61A".into(),
            item_id: "short".into(),
            due_day: 7,
            reason: "task recall".into(),
        },
    )
    .unwrap();
    commit(&mut c, root, v, "short-create");
    c.execute("INSERT INTO recall_events(item_id,activity_id,action,reason) VALUES('short','CS61A','cancel','cancelled')",[]).unwrap();
    assert!(
        review::doctor(root).unwrap()["review_drift"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "short")
    );
    review::repair(root).unwrap();
    assert_eq!(
        c.query_row(
            "SELECT due_day FROM review_items WHERE id='short'",
            [],
            |r| r.get::<_, Option<i64>>(0)
        )
        .unwrap(),
        None
    );
    let unknown = root.join("objects/import/.manual.tmp");
    std::fs::create_dir_all(unknown.parent().unwrap()).unwrap();
    std::fs::write(&unknown, b"keep").unwrap();
    assert!(
        !review::doctor(root).unwrap()["unowned_object_entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    review::repair(root).unwrap();
    assert!(unknown.exists());
    let fresh = root.join("fresh");
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let root = fresh.clone();
            std::thread::spawn(move || db::init_instance(&root, "UTC").is_ok())
        })
        .collect();
    assert_eq!(
        handles
            .into_iter()
            .filter(|h| h.thread().id() != std::thread::current().id())
            .map(|h| h.join().unwrap() as usize)
            .sum::<usize>(),
        1
    );
    let ready = db::connect(&fresh).unwrap();
    assert_eq!(
        ready
            .query_row("SELECT count(*) FROM instance", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(
        !std::fs::read_dir(fresh.join("db")).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".init-"))
    );
}

#[test]
fn s2b_activity_cannot_impersonate_retest() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    debt(&mut c, root);
    let item: String = c
        .query_row(
            "SELECT id FROM review_items WHERE concept_id='C5'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut study = activity("fake-study");
    study.task_id = "CS61A".into();
    e::create_activity(&mut c, &study).unwrap();
    let mut a = answer("fake-study");
    a.question.item_id = Some(item.clone());
    assert!(e::record_first_answer(&mut c, &a).is_err());
    let mut retest = activity("missing-item");
    retest.task_id = "CS61A".into();
    retest.kind = "retest".into();
    e::create_activity(&mut c, &retest).unwrap();
    assert!(e::record_first_answer(&mut c, &answer("missing-item")).is_err());
    let mut a = answer("missing-item");
    a.question.item_id = Some(item.clone());
    a.question.variation = Some("new context".into());
    e::record_first_answer(&mut c, &a).unwrap();
    assert!(
        review::prepare_review(
            &mut c,
            root,
            &ReviewPlan {
                activity_id: "fake-study".into(),
                item_id: item.clone(),
                assessments: vec![assessment("missing-item", "C5", false)],
                outcome: None
            }
        )
        .is_err()
    );
    let v = review::prepare_review(
        &mut c,
        root,
        &ReviewPlan {
            activity_id: "missing-item".into(),
            item_id: item,
            assessments: vec![assessment("missing-item", "C5", false)],
            outcome: None,
        },
    )
    .unwrap();
    commit(&mut c, root, v, "typed-review");
    assert!(
        review::prepare_regrade(
            &mut c,
            root,
            &RegradePlan {
                attempt_id: "missing-item".into(),
                status: RegradeStatus::Graded,
                reason: "wrong target".into(),
                assessments: vec![assessment("missing-item", "C1", false)]
            }
        )
        .is_err()
    );
}

#[test]
fn s2c_absent_identity_replay_and_explicit_schedule() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let mut a = activity("fresh");
    a.task_id = "CS61A".into();
    e::create_activity(&mut c, &a).unwrap();
    let mut value = serde_json::to_value(answer("fresh")).unwrap();
    value.as_object_mut().unwrap().remove("id");
    value["question"].as_object_mut().unwrap().remove("id");
    let first = e::record_first_answer_with_key(
        &mut c,
        &serde_json::from_value(value.clone()).unwrap(),
        Some("auto-first"),
    )
    .unwrap();
    let replay = e::record_first_answer_with_key(
        &mut c,
        &serde_json::from_value(value).unwrap(),
        Some("auto-first"),
    )
    .unwrap();
    assert_eq!(first, replay);
    for key in ["attempt_id", "question_id"] {
        assert_eq!(
            uuid::Uuid::parse_str(first[key].as_str().unwrap())
                .unwrap()
                .get_version_num(),
            4
        );
    }
    assert_eq!(
        review::show_operation(&c, root, "auto-first").unwrap()["result_json"],
        first
    );
    let obs = serde_json::json!({"activity_id":"fresh","concept_id":null,"kind":"baseline","evidence":"raw"});
    let one = review::record_observation_with_key(
        &mut c,
        &serde_json::from_value(obs.clone()).unwrap(),
        Some("auto-obs"),
    )
    .unwrap();
    assert_eq!(
        one,
        review::record_observation_with_key(
            &mut c,
            &serde_json::from_value(obs).unwrap(),
            Some("auto-obs")
        )
        .unwrap()
    );
    let mut plan = review::SchedulePlan {
        mode: "reschedule".into(),
        activity_id: "fresh".into(),
        item_id: "typo".into(),
        due_day: 10,
        reason: "delay".into(),
    };
    assert!(review::prepare_schedule(&mut c, root, &plan).is_err());
    plan.mode = "create_task_recall".into();
    let v = review::prepare_schedule(&mut c, root, &plan).unwrap();
    assert!(v.rendered.contains("create_task_recall"));
    commit(&mut c, root, v, "create-explicit");
    plan.item_id = "another".into();
    assert!(review::prepare_schedule(&mut c, root, &plan).is_err());
    let count:i64=c.query_row("SELECT count(*) FROM review_items WHERE computed_seq<>(SELECT fact_seq FROM instance) AND kind='concept_retest'",[],|r|r.get(0)).unwrap();
    assert_eq!(count, 0);
}

#[test]
fn s2c_proposal_identity_and_close_sequence() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let raw = serde_json::json!({"activity_id":"CS61A","concepts":[{"canonical":"new proposed concept","note_path":null}],"aliases":[],"assessments":[]});
    let first = e::stage_proposal_with_key(
        &mut c,
        root,
        &serde_json::from_value(raw.clone()).unwrap(),
        Some("auto-proposal"),
    )
    .unwrap();
    assert_eq!(
        first,
        e::stage_proposal_with_key(
            &mut c,
            root,
            &serde_json::from_value(raw).unwrap(),
            Some("auto-proposal")
        )
        .unwrap()
    );
    assert_eq!(
        uuid::Uuid::parse_str(first["concept_ids"][0].as_str().unwrap())
            .unwrap()
            .get_version_num(),
        4
    );
    let v = prepare_close(&mut c, root, &plan("CS61A", &["C5"])).unwrap();
    commit(&mut c, root, v, "seq-close");
    let count:i64=c.query_row("SELECT count(*) FROM review_items WHERE computed_seq=(SELECT fact_seq FROM instance) AND kind='concept_retest'",[],|r|r.get(0)).unwrap();
    assert_eq!(count, 1);
    let before = review::list_review_queue(&c, None, 10).unwrap();
    review::repair(root).unwrap();
    assert_eq!(before, review::list_review_queue(&c, None, 10).unwrap());
}

#[test]
#[cfg(windows)]
fn s2c_reparse_points_are_rejected_before_access() {
    for relative in [
        "objects".to_owned(),
        format!(
            "objects/{}",
            &learning_assistant::objects::sha(b"probe")[..2]
        ),
        "db/learning.sqlite3".to_owned(),
        "locks/lifecycle.lock".to_owned(),
    ] {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("instance");
        drop(db::init_instance(&root, "UTC").unwrap());
        let outside = t.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let sentinel = outside.join(format!(".la-tmp-{}.tmp", db::id()));
        std::fs::write(&sentinel, b"keep").unwrap();
        let target = root.join(relative.replace('/', "\\"));
        if target.exists() {
            std::fs::rename(&target, root.join("saved-original")).unwrap();
        }
        let output = Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&target)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(learning_assistant::db::reject_reparse(&target).is_err());
        if relative.starts_with("objects/") {
            assert!(learning_assistant::objects::put_bytes(&root, b"probe").is_err());
            assert!(review::repair(&root).is_err());
        } else {
            assert!(db::connect(&root).is_err());
            assert!(review::repair(&root).is_err());
        }
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
        std::fs::remove_dir(&target).unwrap();
    }
}

fn assert_all_object_files_registered(c: &rusqlite::Connection, root: &std::path::Path) {
    for shard in std::fs::read_dir(root.join("objects")).unwrap() {
        for file in std::fs::read_dir(shard.unwrap().path()).unwrap() {
            let name = file.unwrap().file_name().to_string_lossy().to_string();
            assert_eq!(
                c.query_row("SELECT count(*) FROM objects WHERE sha=?1", [name], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
                1
            );
        }
    }
}

#[test]
fn s2c_same_key_confirmation_has_no_orphan_receipts() {
    for close in [true, false] {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let mut c = setup(root);
        let v = if close {
            prepare_close(&mut c, root, &plan("CS61A", &["C5"])).unwrap()
        } else {
            review::prepare_schedule(
                &mut c,
                root,
                &review::SchedulePlan {
                    mode: "create_task_recall".into(),
                    activity_id: "CS61A".into(),
                    item_id: "recall".into(),
                    due_day: 7,
                    reason: "explicit".into(),
                },
            )
            .unwrap()
        };
        let children: Vec<_> = (0..6)
            .map(|_| {
                Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
                    .arg("--root")
                    .arg(root)
                    .args([
                        "--json",
                        "confirm",
                        "--source",
                        "ai_relay",
                        "--preview-id",
                        &v.preview_id,
                        "--digest",
                        &v.rendered_digest,
                        "--operation-key",
                        "same-key",
                    ])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let mut receipts = Vec::new();
        for child in children {
            let o = child.wait_with_output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            receipts.push(serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap());
        }
        assert!(receipts.iter().all(|r| r == &receipts[0]));
        assert_all_object_files_registered(&c, root);
        assert!(
            p::confirm_preview(
                &mut c,
                root,
                &v.preview_id,
                "bad digest",
                "failed-key",
                ConfirmationSource::AiRelay
            )
            .is_err()
        );
        assert_all_object_files_registered(&c, root);
    }
}

fn prepare_close(c: &mut rusqlite::Connection, root: &Path, plan: &ClosePlan) -> Result<Preview> {
    c.execute(
        "UPDATE activities SET phase='review' WHERE phase='collect'",
        [],
    )?;
    p::prepare_close(c, root, plan)
}
