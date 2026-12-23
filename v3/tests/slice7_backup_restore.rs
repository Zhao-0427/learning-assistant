use learning_assistant::review;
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
fn close(c: &mut rusqlite::Connection, root: &Path) {
    c.execute(
        "UPDATE activities SET phase='review' WHERE phase='collect'",
        [],
    )
    .unwrap();
    let v = p::prepare_close(c, root, &plan("CS61A", &["C1", "C5"])).unwrap();
    let r = p::confirm_preview(
        c,
        root,
        &v.preview_id,
        &v.rendered_digest,
        "close",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
}
fn cli(root: &Path, args: &[&str]) -> serde_json::Value {
    let o = Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
        .arg("--root")
        .arg(root)
        .arg("--json")
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}
#[test]
fn local_hook_dedup_crash_and_corruption() {
    use learning_assistant::{backup as b, objects};
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let mut c = setup(&root);
    std::fs::create_dir_all(root.join("knowledge/.qmd")).unwrap();
    std::fs::write(root.join("knowledge/.qmd/cache"), b"excluded").unwrap();
    std::fs::write(root.join("_knowledge_views/manual"), b"excluded").unwrap();
    std::fs::write(root.join("knowledge/user.txt"), b"user note").unwrap();
    close(&mut c, &root);
    let start = std::time::Instant::now();
    assert_eq!(
        b::backup_tick(&root, true, true).unwrap()["status"],
        "unchanged"
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    let base = root.join("backups/local");
    let l: serde_json::Value =
        serde_json::from_slice(&std::fs::read(base.join("latest.json")).unwrap()).unwrap();
    let point = base.join("points").join(l["point_id"].as_str().unwrap());
    let m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(point.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        m["fact_seq"].as_i64().unwrap(),
        c.query_row("SELECT fact_seq FROM instance", [], |r| r.get::<_, i64>(0))
            .unwrap()
    );
    assert!(
        m["notes"]
            .as_object()
            .unwrap()
            .keys()
            .all(|s| !s.contains(".qmd") && !s.contains("_knowledge_views"))
    );
    std::fs::create_dir_all(base.join("points/crashed")).unwrap();
    std::fs::write(base.join("points/crashed/learning.sqlite3.tmp"), b"half").unwrap();
    b::backup_verify(&root, None, false).unwrap();
    b::backup_verify(&root, None, true).unwrap();
    let restored = t.path().join("restored");
    let r = b::backup_restore(&base, &restored).unwrap();
    assert_ne!(r["old_epoch"], r["new_epoch"]);
    assert_eq!(r["doctor"]["ok"], true);
    let sha = m["objects"].as_object().unwrap().keys().next().unwrap();
    let obj = base.join("objects").join(&sha[..2]).join(sha);
    let mut bytes = std::fs::read(&obj).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&obj, &bytes).unwrap();
    assert_ne!(objects::sha(&bytes), *sha);
    b::backup_verify(&root, None, false).unwrap();
    let err = b::backup_verify(&root, None, true).unwrap_err().to_string();
    assert!(err.contains("SHA-256") && err.contains(sha));
    let target = t.path().join("damaged");
    assert!(b::backup_restore(&base, &target).is_err());
    assert!(!target.exists());
}
#[test]
fn incremental_chain_restore_and_cli() {
    use learning_assistant::{backup as b, objects};
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let mut c = setup(&root);
    std::fs::write(root.join("knowledge/handwritten.txt"), b"original note").unwrap();
    close(&mut c, &root);
    let ext = t.path().join("external");
    assert_eq!(b::probe_destination(&ext)["status"], "missing");
    assert_eq!(
        b::probe_destination(Path::new("Z:/nonexistent-slice7-device/backup"))["status"],
        "offline"
    );
    let first = b::backup_export(&root, &ext).unwrap();
    assert_eq!(first["status"], "exported");
    let first_set = first["new_objects"].as_array().unwrap();
    let scan = learning_assistant::views::prepare_concepts_scan(&root, "knowledge").unwrap();
    let _ = scan;
    let bytes = b"new immutable evidence";
    let sha = objects::put(&c, &root, bytes, "receipt").unwrap();
    std::fs::write(root.join("courses/user.txt"), b"second note").unwrap();
    let v = p::prepare_close(&mut c, &root, &plan("CS61B", &["C2"])).unwrap();
    p::confirm_preview(
        &mut c,
        &root,
        &v.preview_id,
        &v.rendered_digest,
        "second-close",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    let v = learning_assistant::views::prepare_note_update(
        &mut c,
        &root,
        &learning_assistant::views::NoteInput {
            path: "knowledge/managed.md".into(),
            content: "# managed knowledge".into(),
        },
    )
    .unwrap();
    p::confirm_preview(
        &mut c,
        &root,
        &v.preview_id,
        &v.rendered_digest,
        "managed-note",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    let preview = learning_assistant::views::prepare_note_update(
        &mut c,
        &root,
        &learning_assistant::views::NoteInput {
            path: "knowledge/pending.md".into(),
            content: "unconsumed preview".into(),
        },
    )
    .unwrap();
    let second = b::backup_export(&root, &ext).unwrap();
    let second_set = second["new_objects"].as_array().unwrap();
    assert!(second_set.contains(&serde_json::json!(sha)));
    assert!(second_set.iter().all(|s| !first_set.contains(s)));
    b::backup_verify(&root, Some(&ext), false).unwrap();
    b::backup_audit(&root, Some(&ext)).unwrap();
    let file = ext.join(second["file"].as_str().unwrap());
    let mut zip = zip::ZipArchive::new(std::fs::File::open(file).unwrap()).unwrap();
    let mut found = vec![];
    for n in 0..zip.len() {
        let f = zip.by_index(n).unwrap();
        let name = f.name().unwrap();
        if name.starts_with("objects/") {
            found.push(name.rsplit('/').next().unwrap().to_string());
        }
    }
    assert_eq!(found.len(), second_set.len());
    assert!(
        found
            .iter()
            .all(|s| second_set.contains(&serde_json::json!(s)))
    );
    let nonempty = t.path().join("nonempty");
    std::fs::create_dir(&nonempty).unwrap();
    std::fs::write(nonempty.join("keep"), b"keep").unwrap();
    assert!(b::backup_restore(&ext, &nonempty).is_err());
    let new = t.path().join("new");
    let r = b::backup_restore(&ext, &new).unwrap();
    assert_ne!(r["old_epoch"], r["new_epoch"]);
    assert_eq!(
        std::fs::read(new.join("knowledge/handwritten.txt")).unwrap(),
        b"original note"
    );
    assert!(new.join("_knowledge_views/_Dashboard.md").is_file());
    let mut nc = db::connect(&new).unwrap();
    assert_eq!(
        serde_json::to_value(mastery::all(&c).unwrap()).unwrap(),
        serde_json::to_value(mastery::all(&nc).unwrap()).unwrap()
    );
    assert_eq!(
        review::list_review_queue(&c, None, db::study_day(&c).unwrap()).unwrap(),
        review::list_review_queue(&nc, None, db::study_day(&nc).unwrap()).unwrap()
    );
    assert!(
        p::confirm_preview(
            &mut nc,
            &new,
            &preview.preview_id,
            &preview.rendered_digest,
            "old",
            ConfirmationSource::AiRelay
        )
        .is_err()
    );
    assert_eq!(
        cli(&root, &["backup", "tick", "--local", "--if-changed"])["status"],
        "unchanged"
    );
    assert_eq!(cli(&root, &["backup", "verify"])["status"], "ok");
    assert_eq!(cli(&root, &["backup", "audit"])["status"], "ok");
    let ext2 = t.path().join("cli-ext");
    assert_eq!(
        cli(
            &root,
            &["backup", "export", "--dest", ext2.to_str().unwrap()]
        )["status"],
        "exported"
    );
    let new2 = t.path().join("cli-restored");
    assert_eq!(
        cli(
            &root,
            &[
                "backup",
                "restore",
                "--from",
                ext2.to_str().unwrap(),
                "--to",
                new2.to_str().unwrap()
            ]
        )["status"],
        "restored"
    );
    assert_eq!(cli(&new2, &["doctor"])["ok"], true);
    std::fs::write(ext.join("index.json"), b"broken").unwrap();
    assert_eq!(b::probe_destination(&ext)["status"], "corrupt");
    assert_eq!(b::backup_export(&root, &ext).unwrap()["status"], "corrupt");
}

#[test]
fn busy_archive_is_immediate_and_confirm_survives() {
    use learning_assistant::{backup as b, windows};
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let mut c = setup(&root);
    c.execute("UPDATE activities SET phase='review'", [])
        .unwrap();
    let v = p::prepare_close(&mut c, &root, &plan("CS61A", &["C1", "C5"])).unwrap();
    let (ready, wait) = std::sync::mpsc::channel();
    let (release, done) = std::sync::mpsc::channel();
    let r = root.clone();
    let worker = std::thread::spawn(move || {
        let _l = windows::shared(&r).unwrap();
        let _a = windows::lock(&r, "archive", true, std::time::Duration::ZERO).unwrap();
        ready.send(()).unwrap();
        done.recv().unwrap();
    });
    wait.recv().unwrap();
    let start = std::time::Instant::now();
    assert_eq!(
        b::backup_tick(&root, true, true).unwrap()["status"],
        "skipped_busy"
    );
    assert!(start.elapsed() < std::time::Duration::from_millis(100));
    let receipt = p::confirm_preview(
        &mut c,
        &root,
        &v.preview_id,
        &v.rendered_digest,
        "busy-close",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert!(receipt.warnings.iter().any(|w| w.contains("skipped_busy")));
    assert_eq!(
        receipt.fact_seq,
        c.query_row("SELECT fact_seq FROM instance", [], |r| r.get::<_, i64>(0))
            .unwrap()
    );
    release.send(()).unwrap();
    worker.join().unwrap();
    b::backup_tick(&root, true, true).unwrap();
    for target in [
        t.path().join("OneDrive/restore"),
        std::path::PathBuf::from("//server/share/restore"),
    ] {
        assert!(b::backup_restore(&root.join("backups/local"), &target).is_err());
    }
}

#[test]
fn restore_succeeds_with_managed_note_conflict_warning() {
    use learning_assistant::{backup as b, views};
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let mut c = setup(&root);
    close(&mut c, &root);
    // 1. 首次投递受管笔记
    let v1 = views::prepare_note_update(
        &mut c,
        &root,
        &views::NoteInput {
            path: "knowledge/managed_conflict.md".into(),
            content: "# v1".into(),
        },
    )
    .unwrap();
    p::confirm_preview(
        &mut c,
        &root,
        &v1.preview_id,
        &v1.rendered_digest,
        "note-v1",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    // 2. 准备 v2 预览后、确认投递前用户在外部手动修改该受管笔记，制造遗留外部修改冲突
    let v2 = views::prepare_note_update(
        &mut c,
        &root,
        &views::NoteInput {
            path: "knowledge/managed_conflict.md".into(),
            content: "# v2 should not overwrite user".into(),
        },
    )
    .unwrap();
    let user_bytes = b"user edited bytes that must be preserved verbatim\n";
    std::fs::write(root.join("knowledge/managed_conflict.md"), user_bytes).unwrap();
    let r2 = p::confirm_preview(
        &mut c,
        &root,
        &v2.preview_id,
        &v2.rendered_digest,
        "note-v2",
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert!(!r2.warnings.is_empty());
    assert_eq!(
        std::fs::read(root.join("knowledge/managed_conflict.md")).unwrap(),
        user_bytes
    );

    // 3. 本地备份 + 外部导出均正常通过，恢复到新空目录必须成功且保留用户字节并在 warnings 中报告冲突
    let ext = t.path().join("ext");
    assert_eq!(b::backup_export(&root, &ext).unwrap()["status"], "exported");
    for (label, src) in [("local", root.join("backups/local")), ("ext", ext)] {
        let target = t.path().join(format!("restored-{label}"));
        let res = b::backup_restore(&src, &target).unwrap();
        assert_eq!(res["status"], "restored");
        assert!(target.is_dir());
        assert_eq!(
            std::fs::read(target.join("knowledge/managed_conflict.md")).unwrap(),
            user_bytes
        );
        let warnings = res["warnings"].as_array().unwrap();
        assert!(
            warnings.iter().any(|w| w
                .as_str()
                .is_some_and(|s| s.contains("managed_conflict.md"))),
            "expected managed_note conflict warning, got {res}"
        );
    }
}

#[test]
fn zip_bomb_rejected_by_verify_and_restore() {
    use learning_assistant::{backup as b, objects};
    use std::io::Write;
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let _c = setup(&root);
    let bomb_dir = t.path().join("bomb_ext");
    std::fs::create_dir_all(&bomb_dir).unwrap();
    let zip_path = bomb_dir.join("point-1-bomb.zip");
    {
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opt = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("knowledge/bomb.txt", opt).unwrap();
        // 129 MiB 零字节经 Deflate 高压缩后仅 ~130 KiB，流式写入零 OOM
        let chunk = [0u8; 65536];
        for _ in 0..(129 * 16) {
            zip.write_all(&chunk).unwrap();
        }
        zip.finish().unwrap();
    }
    let zip_sha = objects::sha(&std::fs::read(&zip_path).unwrap());
    let index = serde_json::json!({
        "version": 1,
        "points": [{
            "seq": 1,
            "file": "point-1-bomb.zip",
            "sha": zip_sha,
            "parent": null,
            "objects": []
        }]
    });
    std::fs::write(
        bomb_dir.join("index.json"),
        serde_json::to_vec_pretty(&index).unwrap(),
    )
    .unwrap();

    let err_verify = b::backup_verify(&root, Some(&bomb_dir), false)
        .unwrap_err()
        .to_string();
    assert!(
        err_verify.contains("ZIP size budget exceeded"),
        "{err_verify}"
    );
    let target = t.path().join("bomb_restored");
    let err_restore = b::backup_restore(&bomb_dir, &target)
        .unwrap_err()
        .to_string();
    assert!(
        err_restore.contains("ZIP size budget exceeded"),
        "{err_restore}"
    );
    assert!(!target.exists());
}

#[test]
fn export_recovers_from_unpublished_zip_leftover_and_checks_reparse_first() {
    use learning_assistant::backup as b;
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let mut c = setup(&root);
    close(&mut c, &root);
    let ext = t.path().join("ext");
    assert_eq!(b::backup_export(&root, &ext).unwrap()["status"], "exported");

    // 制造新本地备份点，并模拟上次崩溃在 ext 留下未发布到 index.json 的同名 .zip 残留
    std::fs::write(root.join("knowledge/extra.txt"), b"extra").unwrap();
    let tick = b::backup_tick(&root, false, true).unwrap();
    assert_eq!(tick["status"], "created");
    let point_id = tick["point_id"].as_str().unwrap();
    let leftover_name = format!("point-2-{point_id}.zip");
    std::fs::write(ext.join(&leftover_name), b"partial crashed zip").unwrap();

    let exported = b::backup_export(&root, &ext).unwrap();
    assert_eq!(exported["status"], "exported");
    assert_eq!(exported["file"], leftover_name);
    b::backup_audit(&root, Some(&ext)).unwrap();
    // 确认无任何 .zip.tmp 残留
    for e in std::fs::read_dir(&ext).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().to_string();
        assert!(!name.ends_with(".zip.tmp"), "leaked tmp file: {name}");
    }

    #[cfg(windows)]
    {
        let real_dir = t.path().join("real_target");
        std::fs::create_dir_all(&real_dir).unwrap();
        let junction = t.path().join("ext_junction");
        let out = Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&real_dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let nested = junction.join("should_not_be_created");
        assert!(b::backup_export(&root, &nested).is_err());
        assert!(!real_dir.join("should_not_be_created").exists());
        std::fs::remove_dir(&junction).unwrap();
    }
}

#[test]
fn backup_tick_detects_candidate_without_fact_seq_bump() {
    use learning_assistant::{acquisition as a, backup as b};
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let mut c = setup(&root);
    close(&mut c, &root);
    assert_eq!(
        b::backup_tick(&root, false, true).unwrap()["status"],
        "unchanged"
    );
    // 插入候选资料与 CAS 对象，不递增 fact_seq
    c.execute(
        "INSERT INTO materials VALUES('mat-src','CS61A','course:mat','Material source')",
        [],
    )
    .unwrap();
    let plan = a::Plan {
        items: None,
        source_id: "mat-src".into(),
        source_type: "local_import".into(),
        selection: vec![root.join("cand.txt").to_string_lossy().into()],
        max_bytes: 4096,
        timeout_seconds: 5,
        subtitle_language: None,
    };
    a::candidate(&mut c, &root, &plan, None, b"new candidate content").unwrap();
    assert_eq!(
        b::backup_tick(&root, false, true).unwrap()["status"],
        "created"
    );
    assert_eq!(
        b::backup_tick(&root, false, true).unwrap()["status"],
        "unchanged"
    );
}

#[test]
fn teaching_followups_lifecycle_and_isolated_v5_upgrade() {
    use learning_assistant::{
        backup as b,
        review::{FollowupAction as F, list_open_followups, record_followup},
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root # % 中文");
    let mut c = setup(&root);
    let before = mastery::all(&c).unwrap();
    let open = F::Open {
        id: None,
        activity_id: "CS61A".into(),
        source_observation_id: None,
        concept_id: Some("C1".into()),
        summary: "check explanation".into(),
        suggested_check: None,
    };
    let r = record_followup(&mut c, &open, Some("followup-open")).unwrap();
    assert_eq!(
        r,
        record_followup(&mut c, &open, Some("followup-open")).unwrap()
    );
    let mut changed = open.clone();
    if let F::Open { summary, .. } = &mut changed {
        *summary = "changed".into();
    }
    assert!(matches!(
        record_followup(&mut c, &changed, Some("followup-open")),
        Err(Error::IdempotencyConflict)
    ));
    assert_eq!(
        list_open_followups(&c, None)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(list_open_followups(&c, Some("CS61B")).unwrap(), json!([]));
    let id = r["followup_id"].as_str().unwrap().to_string();
    let bad = F::Resolve {
        followup_id: id.clone(),
        resolution_note: "done".into(),
        resolved_activity_id: Some("CS61B".into()),
    };
    assert!(record_followup(&mut c, &bad, None).is_err());
    let resolve = F::Resolve {
        followup_id: id,
        resolution_note: "done".into(),
        resolved_activity_id: Some("CS61A".into()),
    };
    record_followup(&mut c, &resolve, None).unwrap();
    assert!(matches!(
        record_followup(&mut c, &resolve, None),
        Err(Error::Conflict(_))
    ));
    assert_eq!(list_open_followups(&c, None).unwrap(), json!([]));
    assert_eq!(before, mastery::all(&c).unwrap());
    assert_eq!(
        c.query_row("SELECT count(*) FROM review_items", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let again = record_followup(&mut c, &open, None).unwrap();
    c.execute("UPDATE activities SET phase='review'", [])
        .unwrap();
    let preview = p::prepare_close(&mut c, &root, &plan("CS61A", &[])).unwrap();
    assert!(preview.rendered.contains("不新增概念、别名或正式评估"));
    assert!(preview.rendered.contains("[resolved] check explanation"));
    assert!(preview.rendered.contains("[open] check explanation"));
    let resolution = F::Resolve {
        followup_id: again["followup_id"].as_str().unwrap().into(),
        resolution_note: "checked".into(),
        resolved_activity_id: Some("CS61A".into()),
    };
    record_followup(&mut c, &resolution, None).unwrap();
    let invalid = F::Open {
        id: None,
        activity_id: "CS61A".into(),
        source_observation_id: Some("missing".into()),
        concept_id: None,
        summary: "invalid".into(),
        suggested_check: None,
    };
    assert!(record_followup(&mut c, &invalid, None).is_err());
    c.execute("INSERT INTO observations(id,activity_id,kind,evidence,at_ms) VALUES('other-observation','CS61B','confusion','evidence',0)",[]).unwrap();
    let cross_observation = F::Open {
        id: None,
        activity_id: "CS61A".into(),
        source_observation_id: Some("other-observation".into()),
        concept_id: None,
        summary: "cross binding".into(),
        suggested_check: None,
    };
    assert!(record_followup(&mut c, &cross_observation, None).is_err());
    // Build a historical v5 fixture, then refresh its content-addressed manifest.
    b::backup_tick(&root, true, false).unwrap();
    let base = root.join("backups/local");
    let mut latest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(base.join("latest.json")).unwrap()).unwrap();
    let point = base
        .join("points")
        .join(latest["point_id"].as_str().unwrap());
    let database = point.join("learning.sqlite3");
    {
        let old = rusqlite::Connection::open(&database).unwrap();
        old.execute_batch("DROP TABLE teaching_followups; PRAGMA user_version=5;")
            .unwrap();
    }
    let bytes = std::fs::read(&database).unwrap();
    let mp = point.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&mp).unwrap()).unwrap();
    manifest["database"] = json!({"sha":format!("{:x}",Sha256::digest(&bytes)),"size":bytes.len()});
    std::fs::write(&mp, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    latest["manifest_sha"] = json!(format!("{:x}", Sha256::digest(std::fs::read(&mp).unwrap())));
    std::fs::write(
        base.join("latest.json"),
        serde_json::to_vec(&latest).unwrap(),
    )
    .unwrap();
    for nested in [
        base.join("new"),
        root.join("new"),
        root.join("courses/new"),
        t.path().join("ROOT # % 中文/new/../new"),
    ] {
        assert!(matches!(
            b::backup_restore_with_options(&base, &nested, true),
            Err(Error::InvalidInput(_))
        ));
        assert!(!nested.exists());
    }
    for ancestor in [&base, &root, &t.path().to_path_buf()] {
        assert!(matches!(
            b::backup_restore(&base, ancestor),
            Err(Error::InvalidInput(_))
        ));
    }
    for companion in ["learning.sqlite3-wal", "learning.sqlite3-shm"] {
        let extra = point.join(companion);
        std::fs::write(&extra, b"sentinel").unwrap();
        assert!(b::backup_restore_with_options(&base, &t.path().join("unsafe"), true).is_err());
        assert_eq!(std::fs::read(&extra).unwrap(), b"sentinel");
        std::fs::remove_file(extra).unwrap();
    }
    let empty = t.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    assert!(matches!(
        b::backup_restore(&base, &empty),
        Err(Error::InvalidInput(_))
    ));
    assert!(std::fs::read_dir(&empty).unwrap().next().is_none());
    let sentinel = empty.join("foreign");
    std::fs::write(&sentinel, b"keep").unwrap();
    assert!(b::backup_restore(&base, &empty).is_err());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
    let archive = t.path().join("archive # % 中文");
    let export = b::backup_export(&root, &archive).unwrap();
    assert!(archive.join("index.json").is_file());
    assert!(export["file"].as_str().unwrap().starts_with("point-1-"));
    let from_zip = t.path().join("zip-restored");
    std::fs::create_dir(&from_zip).unwrap();
    let result = b::backup_restore_with_options(&archive, &from_zip, true).unwrap();
    assert_eq!(result["upgraded_from_schema"], 5);
    assert_eq!(result["doctor"]["ok"], true);
    let direct = t.path().join("direct");
    std::fs::create_dir_all(direct.join("db")).unwrap();
    std::fs::copy(&database, direct.join("db/learning.sqlite3")).unwrap();
    assert!(db::connect(&direct).is_err());
    let target = t.path().join("restored");
    assert!(b::backup_restore(&base, &target).is_err());
    assert!(!target.exists());
    let result = b::backup_restore_with_options(&base, &target, true).unwrap();
    assert_eq!(result["schema_version"], 6);
    assert_eq!(result["upgraded_from_schema"], 5);
    assert_eq!(result["doctor"]["ok"], true);
    let mut upgraded = db::connect(&target).unwrap();
    db::connect(&from_zip).unwrap();
    let upgraded_open = record_followup(&mut upgraded, &open, None).unwrap();
    record_followup(
        &mut upgraded,
        &F::Resolve {
            followup_id: upgraded_open["followup_id"].as_str().unwrap().into(),
            resolution_note: "verified".into(),
            resolved_activity_id: Some("CS61A".into()),
        },
        None,
    )
    .unwrap();
    assert_eq!(std::fs::read(&database).unwrap(), bytes);
    let cli_target = t.path().join("cli-restored");
    cli(
        &root,
        &[
            "backup",
            "restore",
            "--from",
            base.to_str().unwrap(),
            "--to",
            cli_target.to_str().unwrap(),
            "--upgrade",
        ],
    );
}
