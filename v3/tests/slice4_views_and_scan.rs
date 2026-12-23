use learning_assistant::review::{self, ReviewPlan};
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

fn cli(root: &Path, args: &[&str]) -> serde_json::Value {
    let o = Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
        .args(["--root", root.to_str().unwrap(), "--json"])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}
#[test]
fn collect_blocks_scan() {
    let t = tempfile::tempdir().unwrap();
    let _c = setup(t.path());
    assert!(
        matches!(learning_assistant::views::prepare_concepts_scan(t.path(),"knowledge"),Err(Error::InvalidInput(message)) if message.contains("SpoilerBlocked"))
    );
}

#[test]
fn nondestructive_scan_and_real_cli() {
    use learning_assistant::{objects, views};
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
    e::create_concept(
        &mut c,
        &Concept {
            id: "existing".into(),
            canonical: "Induction".into(),
            note_path: None,
        },
    )
    .unwrap();
    std::fs::create_dir_all(root.join("knowledge/嵌套")).unwrap();
    let notes = [
        (
            "knowledge/中文.md",
            "---\ntitle: 递归\naliases: [recursion, 递归函数]\n---\n原始内容\n",
        ),
        (
            "knowledge/嵌套/english.md",
            "# Induction\nOriginal bytes\r\n",
        ),
        ("knowledge/plain.md", "no heading\n"),
    ];
    for (p, b) in notes {
        std::fs::write(root.join(p), b).unwrap();
    }
    let v = cli(root, &["concepts", "scan"]);
    assert_eq!(v["has_changes"], true);
    let preview: Preview = serde_json::from_value(v["preview"].clone()).unwrap();
    commit(&mut c, root, preview, "scan");
    for (p, b) in notes {
        assert_eq!(
            objects::sha(&std::fs::read(root.join(p)).unwrap()),
            objects::sha(b.as_bytes())
        );
    }
    assert!(
        mastery::all(&c)
            .unwrap()
            .iter()
            .all(|(_, m)| m.state == MasteryState::Unassessed)
    );
    assert_eq!(cli(root, &["concepts", "scan"])["has_changes"], false);
    assert_eq!(cli(root, &["notes", "list"]).as_array().unwrap().len(), 3);
    assert_eq!(
        cli(root, &["notes", "read", "knowledge/中文.md"])["content"],
        notes[0].1
    );
    // 同名笔记明确报告冲突，不覆盖已有绑定。
    std::fs::write(root.join("knowledge/collision.md"), "# recursion\n").unwrap();
    assert!(
        !views::prepare_concepts_scan(root, "knowledge").unwrap()["conflicts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(views::prepare_concepts_scan(root, "../knowledge").is_err());
}
#[test]
fn managed_notes_conflicts_and_repair() {
    use learning_assistant::{
        objects,
        views::{self, NoteInput},
    };
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
    for (n, text) in [("new", "# original\n"), ("update", "# updated\n")] {
        let v = views::prepare_note_update(
            &mut c,
            root,
            &NoteInput {
                path: "knowledge/a.md".into(),
                content: text.into(),
            },
        )
        .unwrap();
        assert!(v.rendered.contains(text));
        commit(&mut c, root, v, n);
        assert_eq!(
            std::fs::read_to_string(root.join("knowledge/a.md")).unwrap(),
            text
        );
    }
    let v = views::prepare_note_update(
        &mut c,
        root,
        &NoteInput {
            path: "knowledge/a.md".into(),
            content: "machine".into(),
        },
    )
    .unwrap();
    std::fs::write(root.join("knowledge/a.md"), "用户手工修改\r\n").unwrap();
    let receipt = p::confirm_preview(
        &mut c,
        root,
        &v.preview_id,
        &v.rendered_digest,
        "conflict",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert!(!receipt.warnings.is_empty());
    assert_eq!(
        std::fs::read(root.join("knowledge/a.md")).unwrap(),
        "用户手工修改\r\n".as_bytes()
    );
    assert_eq!(
        review::doctor(root).unwrap()["managed_notes"][0]["conflict"],
        "external modification: user bytes preserved"
    );
    let v = views::prepare_note_update(
        &mut c,
        root,
        &NoteInput {
            path: "courses/b.md".into(),
            content: "pending".into(),
        },
    )
    .unwrap();
    // 模拟提交后、投递前退出进程；repair 应补投。
    views::confirm(
        &mut c,
        root,
        &v.preview_id,
        &v.rendered_digest,
        "pending",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    review::repair(root).unwrap();
    assert_eq!(
        objects::sha(&std::fs::read(root.join("courses/b.md")).unwrap()),
        objects::sha(b"pending")
    );
    for path in [
        "../escape.md",
        "_knowledge_views/bad.md",
        "knowledge/../escape.md",
        "/absolute.md",
    ] {
        assert!(
            views::prepare_note_update(
                &mut c,
                root,
                &NoteInput {
                    path: path.into(),
                    content: "bad".into()
                }
            )
            .is_err()
        );
    }
    let late = learning_assistant::views::prepare_note_update(
        &mut c,
        root,
        &NoteInput {
            path: "courses/late.md".into(),
            content: "machine desired".into(),
        },
    )
    .unwrap();
    views::confirm(
        &mut c,
        root,
        &late.preview_id,
        &late.rendered_digest,
        "late",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    std::fs::write(root.join("courses/late.md"), "external during pending").unwrap();
    review::repair(root).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("courses/late.md")).unwrap(),
        "external during pending"
    );
    std::fs::remove_dir_all(root.join("_knowledge_views")).unwrap();
    assert_eq!(review::doctor(root).unwrap()["pending_projections"], 1);
    review::repair(root).unwrap();
    assert_eq!(review::doctor(root).unwrap()["pending_projections"], 0);
}
fn check_views(root: &Path, c: &rusqlite::Connection) {
    use learning_assistant::objects;
    let all = mastery::all(c).unwrap();
    assert_eq!(
        cli(root, &["status"])["concepts"],
        serde_json::to_value(&all).unwrap()
    );
    let dashboard = std::fs::read_to_string(root.join("_knowledge_views/_Dashboard.md")).unwrap();
    for (id, m) in &all {
        let card = std::fs::read_to_string(root.join(format!(
            "_knowledge_views/concepts/{}.md",
            objects::sha(id.as_bytes())
        )))
        .unwrap();
        assert!(card.contains(&format!("mastery_state: \"{}\"", json_enum(&m.state))));
        assert!(card.contains(&format!("has_pending_retest: {}", m.due_day.is_some())));
        assert!(dashboard.contains(id));
        if let Some(d) = m.due_day {
            assert!(
                card.contains(
                    &chrono::NaiveDate::from_num_days_from_ce_opt(d as i32)
                        .unwrap()
                        .to_string()
                )
            );
        }
        assert!(!card.contains("private"));
    }
    let base: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("_knowledge_views/学习复盘看板.base")).unwrap(),
    )
    .unwrap();
    assert_eq!(base["views"].as_array().unwrap().len(), 4);
    assert!(base["properties"]["note.target_note"].is_object());
    for v in base["views"].as_array().unwrap() {
        assert!(
            !v["order"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("file.name"))
        );
    }
}
#[test]
fn all_concepts_cards_and_retest_lifecycle() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    let day = db::study_day(&c).unwrap();
    let v = prepare_close(
        &mut c,
        root,
        &plan("CS61A", &["C1", "C2", "C3", "C4", "C5"]),
    )
    .unwrap();
    commit(&mut c, root, v, "initial");
    check_views(root, &c);
    let v = prepare_close(&mut c, root, &plan("CS61B", &["C1"])).unwrap();
    commit(&mut c, root, v, "cross-course");
    check_views(root, &c);
    for (id, d) in [("pass1", day + 1), ("pass2", day + 8)] {
        let item = retest(&mut c, id, d, None, false);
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
        check_views(root, &c);
    }
    assert_eq!(
        mastery::for_concept(&c, "C5").unwrap().state,
        MasteryState::Mastered
    );
    std::fs::remove_dir_all(root.join("_knowledge_views")).unwrap();
    cli(root, &["views", "rebuild"]);
    check_views(root, &c);
    assert_eq!(review::doctor(root).unwrap()["pending_projections"], 0);
}
#[cfg(windows)]
#[test]
fn reparse_notes_are_rejected() {
    use learning_assistant::views;
    let t = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    db::init_instance(t.path(), "UTC").unwrap();
    let junction = t.path().join("knowledge/junction");
    let o = Command::new("cmd")
        .args([
            "/c",
            "mklink",
            "/J",
            &junction.to_string_lossy().replace('/', "\\"),
            outside.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(views::prepare_concepts_scan(t.path(), "knowledge").is_err());
    assert!(views::read_note(t.path(), "knowledge/junction/a.md").is_err());
    let c = db::connect(t.path()).unwrap();
    assert!(learning_assistant::qmd::search(t.path(), &c, "needle", false).is_err());

    // 仅移除 junction 本身，绝不递归操作其目标。
    std::fs::remove_dir(junction).unwrap();
}

#[test]
fn committed_facts_survive_view_io_failure() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = setup(root);
    std::fs::remove_dir(root.join("_knowledge_views")).unwrap();
    std::fs::write(root.join("_knowledge_views"), "blocking file").unwrap();
    let v = prepare_close(&mut c, root, &plan("CS61A", &["C5"])).unwrap();
    let receipt = p::confirm_preview(
        &mut c,
        root,
        &v.preview_id,
        &v.rendered_digest,
        "io-failure",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert!(!receipt.warnings.is_empty());
    assert_eq!(
        mastery::for_concept(&c, "C5").unwrap().state,
        MasteryState::NeedsRetest
    );
    std::fs::remove_file(root.join("_knowledge_views")).unwrap();
    review::repair(root).unwrap();
    check_views(root, &c);
}

fn prepare_close(c: &mut rusqlite::Connection, root: &Path, plan: &ClosePlan) -> Result<Preview> {
    c.execute(
        "UPDATE activities SET phase='review' WHERE phase='collect'",
        [],
    )?;
    p::prepare_close(c, root, plan)
}

#[test]
fn scan_ignores_fences_blank_notes_and_renders_readable_dashboard() {
    use learning_assistant::{objects, views};
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
    e::create_subject(&mut c, root, &subject("dashboard")).unwrap();
    e::create_task(&mut c, &task("dashboard")).unwrap();
    for (name, text) in [
        (
            "python",
            "---\naliases: []\n# YAML 内不是标题\n---\n```python\n# a == [[1, 3], 2]\n```\n",
        ),
        (
            "tilde",
            "   ~~~~python\n# typed == ['a']\n~~~\n# 短围栏仍在代码内\n   ~~~~  \n",
        ),
        (
            "heading",
            "```\n# 代码\n~~~\n``` trailing\n# 仍在代码内\n````\n#    \n#   正文标题  \n",
        ),
        ("indented", "    ```\n# 四空格不是围栏\n"),
        ("empty", ""),
        ("未命名", " \r\n\t "),
    ] {
        std::fs::write(root.join(format!("knowledge/{name}.md")), text).unwrap();
    }
    let v = views::prepare_concepts_scan(root, "knowledge").unwrap();
    let preview: Preview = serde_json::from_value(v["preview"].clone()).unwrap();
    commit(&mut c, root, preview, "scan-fences");
    let concepts = c
        .prepare("SELECT id,canonical FROM concepts ORDER BY canonical")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let names: Vec<_> = concepts.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(names, ["python", "tilde", "四空格不是围栏", "正文标题"]);
    let dashboard = std::fs::read_to_string(root.join("_knowledge_views/_Dashboard.md")).unwrap();
    let (front, body) = dashboard
        .strip_prefix("---\n")
        .unwrap()
        .split_once("---\n")
        .unwrap();
    assert!(front.contains("readonly_derived: true\n"));
    assert!(front.contains("generation: "));
    assert!(!body.contains("generation:"));
    assert!(!body.contains("unassessed"));
    let collapsed = body
        .split_once("> [!info]- 未评估（4）— 点击展开历史知识锚点\n>\n")
        .unwrap()
        .1;
    assert!(!body.contains("<details>") && !body.contains("<summary>"));
    let rows = collapsed;
    assert!(body.contains("## 课程任务进度（进行中/待办：1）"));
    assert!(body.contains("| dashboard | homework | 待办 |"));
    assert!(!body.contains("> [!success]-"));
    assert!(rows.starts_with("> - ["));
    assert!(!rows.contains("> | 概念 |"));
    assert!(rows.lines().all(|row| row.starts_with("> - [")));
    for (id, name) in concepts {
        let rel = format!("concepts/{}.md", objects::sha(id.as_bytes()));
        assert!(rows.contains(&format!("> - [{name}]({rel})")));
        let card = std::fs::read_to_string(root.join("_knowledge_views").join(rel)).unwrap();
        let (front, body) = card
            .strip_prefix("---\n")
            .unwrap()
            .split_once("---\n")
            .unwrap();
        assert!(front.contains("mastery_state: \"unassessed\""));
        assert!(body.contains("只读派生状态：未评估"));
    }
    assert_eq!(
        views::prepare_concepts_scan(root, "knowledge").unwrap()["has_changes"],
        false
    );
    e::create_activity(&mut c, &activity("dashboard")).unwrap();
    e::record_first_answer(&mut c, &answer("dashboard")).unwrap();
    let mut close = plan("dashboard", &[]);
    close.task_progress = Some(TaskProgress::Done);
    let preview = prepare_close(&mut c, root, &close).unwrap();
    commit(&mut c, root, preview, "dashboard-done");
    let dashboard = std::fs::read_to_string(root.join("_knowledge_views/_Dashboard.md")).unwrap();
    let (main, completed) = dashboard
        .split_once("> [!success]- 已完成/归档任务（1）— 点击展开\n>\n")
        .unwrap();
    assert!(!main.contains("## 课程任务进度"));
    assert!(!main.contains("| dashboard | homework |"));
    assert!(completed.starts_with("> - [dashboard] homework（已完成）\n"));
    assert!(completed.contains("> [!info]- 未评估（4）— 点击展开历史知识锚点"));
}
#[test]
fn note_and_observation_provenance_without_assessments() -> anyhow::Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let c = db::init_instance(root, "Asia/Shanghai")?;
    let hash = learning_assistant::objects::put(&c, root, b"rules", "draft")?;
    c.execute_batch(&format!("INSERT INTO subjects VALUES('s','course','Course','s','{hash}',1); INSERT INTO tasks VALUES('t','s','k','Task','pending',1); INSERT INTO activities VALUES('a','t','study','closed',NULL,'{hash}',1,2,1); INSERT INTO concepts VALUES('c','Stack','stack','knowledge/stack.md','knowledge/stack.md',1); INSERT INTO aliases VALUES('pile','Pile','c'); INSERT INTO observations VALUES('o','a','c','milestone','evidence',1);"))?;
    std::fs::create_dir_all(root.join("courses/c"))?;
    std::fs::write(
        root.join("courses/c/n.md"),
        "# Lecture\n[[Pile|Alias]] [target](../../knowledge/stack.md)",
    )?;
    learning_assistant::views::rebuild_views(root)?;
    let path = root.join(format!(
        "_knowledge_views/concepts/{}.md",
        learning_assistant::objects::sha(b"c")
    ));
    let card = std::fs::read_to_string(path)?;
    assert!(card.contains("课程笔记：[[courses/c/n.md]]（Lecture）"));
    assert!(card.contains("观察记录：Course / Task（milestone）"));
    Ok(())
}
