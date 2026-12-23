#![cfg(windows)]
use learning_assistant::{db, objects, qmd};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
const EXE: &str = env!("CARGO_BIN_EXE_learning-assistant");
fn cli(root: &Path, args: &[&str]) -> Value {
    let out = Command::new(EXE)
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn search(root: &Path, q: &str) -> Value {
    cli(root, &["search", "--semantic", "--query", q])
}
#[test]
fn utf16_window() {
    let s = format!("文\r\n📘目标{}📘尾", "汉".repeat(4501));
    for pos in [3, 4] {
        let v = qmd::window(&s, pos).unwrap();
        let text = v["text"].as_str().unwrap();
        assert!(text.starts_with("📘目标"));
        assert_eq!(text.encode_utf16().count(), 3600);
        assert_eq!(v["start_line"], 2);
        assert_eq!(v["complete"], false);
    }
    assert_eq!(
        qmd::window(&s, 5).unwrap()["text"]
            .as_str()
            .unwrap()
            .chars()
            .next(),
        Some('目')
    );
    assert!(qmd::window(&s, u64::MAX).is_none());
}
fn denied_raw(port: &str, req: &str) {
    let start = Instant::now();
    let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let _ = s.write_all(req.as_bytes());
    let mut buf = [0u8; 256];
    let n = s.read(&mut buf).unwrap();
    let out = String::from_utf8_lossy(&buf[..n]);
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "expected fast 403, took {:?}",
        start.elapsed()
    );
}
fn denied(port: &str, key: &str) {
    denied_raw(
        port,
        &format!(
            "POST /v1/embeddings HTTP/1.1\r\nAuthorization: Bearer {key}\r\nContent-Length: 0\r\n\r\n"
        ),
    );
}
fn mcp_timeout(root: &Path) {
    let mut child = Command::new(EXE)
        .arg("mcp")
        .arg("--root")
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    line.clear();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    let c = db::connect(root).unwrap();
    let seq = || {
        c.query_row("SELECT fact_seq FROM instance", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let old = seq();
    let mut call = |name: &str, args: Value| {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert!(
            v.get("error").is_none() && v["result"]["isError"] != true,
            "{v}"
        );
        serde_json::from_str::<Value>(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    call(
        "session",
        json!({"action":"start","task_id":"t","activity_id":"lesson"}),
    );
    call(
        "record",
        json!({"action":"observe","payload":{"activity_id":"lesson","kind":"baseline","evidence":"diagnosis"}}),
    );
    let q = json!({"id":"lesson-q","prompt":"why","rubric":"answer"});
    call(
        "session",
        json!({"action":"freeze","activity_id":"lesson","questions":[q]}),
    );
    call(
        "session",
        json!({"action":"phase","activity_id":"lesson","phase":"collect"}),
    );
    call(
        "record",
        json!({"action":"first","payload":{"activity_id":"lesson","question":q,"initial_text":"answer","independence":"unassisted","seenness":"unseen","hints":0}}),
    );
    call(
        "session",
        json!({"action":"phase","activity_id":"lesson","phase":"review"}),
    );
    assert!(seq() > old);
    let query = json!({"mode":"search","semantic":true,"query":"nothing"});
    assert_eq!(call("context", query.clone())["semantic_status"], "ok");
    c.execute_batch("UPDATE material_versions SET access='revoked'")
        .unwrap();
    assert_eq!(call("context", query)["semantic_status"], "degraded");
    c.execute_batch("UPDATE material_versions SET access='allowed'")
        .unwrap();
    let start = Instant::now();
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"context","arguments":{"mode":"search","semantic":true,"query":"hang"}}})).unwrap();
    let active = root.join(".qmd/active");
    while !active.exists() && start.elapsed() < Duration::from_secs(2) {
        sleep(Duration::from_millis(10))
    }
    let info: Value = serde_json::from_slice(&fs::read(active).unwrap()).unwrap();
    denied(info[0].as_str().unwrap(), info[1].as_str().unwrap());
    denied(info[0].as_str().unwrap(), "bad");
    // P1-2 回归：未授权 PID 仅发 64 MiB Content-Length 请求头不发 body 时毫秒级 403
    denied_raw(
        info[0].as_str().unwrap(),
        "POST /v1/embeddings HTTP/1.1\r\nContent-Length: 67108864\r\n\r\n",
    );
    output.read_line(&mut line).unwrap();
    assert!(
        line.contains("degraded") && start.elapsed() < Duration::from_secs(3),
        "{line}"
    );
    drop(input);
    assert!(child.wait().unwrap().success());
}
fn exited(pid: u32) {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::*};
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            assert_eq!(WaitForSingleObject(h, 4000), 0);
            CloseHandle(h);
        }
    }
}
#[test]
fn lifecycle_security_and_revocation() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let c = db::init_instance(root, "Asia/Shanghai")?;
    let hash = objects::put(&c, root, b"secret", "draft")?;
    c.execute_batch(&format!("BEGIN;
 INSERT INTO subjects VALUES('s','course','subject','s','{hash}',1);
 INSERT INTO tasks VALUES('t','s','k','secret','done',1);
 INSERT INTO activities VALUES('a','t','study','closed',NULL,'{hash}',1,2,1);
 INSERT INTO activities VALUES('b','t','study','reading',NULL,'{hash}',1,NULL,1);
 INSERT INTO materials VALUES('m','s','local','secret');
 INSERT INTO material_versions VALUES('m',1,'{hash}','text/plain','{hash}',1,'allowed');
 INSERT INTO task_materials VALUES('t','m',1,'all');
 INSERT INTO completed_ranges VALUES('a','t','m',1,'all','栈
LIFO
conceptual','{hash}',1);
 INSERT INTO completed_ranges VALUES('a','t','m',1,'all','secret','{hash}',0);
 INSERT INTO completed_ranges VALUES('b','t','m',1,'all','secret','{hash}',1);
 INSERT INTO drafts VALUES('d','b','process',1,'{hash}','{hash}');
 INSERT INTO concepts VALUES('c','栈','stack',NULL,NULL,1);
 INSERT INTO aliases VALUES('lifo','LIFO','c');
 INSERT INTO questions VALUES('q','a',NULL,'secret','secret','{hash}',NULL,1);
 INSERT INTO attempts(id,activity_id,question_id,answered_ms,study_day,initial_text,independence,seenness) VALUES('x','a','q',1,1,'secret','unknown','unknown');
 INSERT INTO concept_assessments VALUES('x',1,'c','incorrect','conceptual',1,'secret');
 INSERT INTO grading_revisions VALUES('x',1,'graded','secret','original','secret','teacher',1);
 COMMIT;"))?;
    assert_eq!(search(root, "nothing")["semantic_status"], "disabled");
    let node = Command::new("node")
        .args(["-p", "require('fs').realpathSync(process.execPath)"])
        .output()?;
    let stub = root.join("fake.exe");
    assert!(
        Command::new("rustc")
            .args(["tests/fixtures/llama.rs", "-o"])
            .arg(&stub)
            .status()?
            .success()
    );
    let module = root.join("fake.mjs");
    fs::write(&module, include_str!("fixtures/qmd.mjs"))?;
    let model = root.join("model");
    fs::write(&model, "model")?;
    let mut cfg = json!({"enabled":true,"node_bin":String::from_utf8(node.stdout)?.trim(),"qmd_module_path":module,"llama_server_bin":stub,"model_path":model,"model_sha256":hash,"model_revision":"test","idle_timeout_ms":1200,"query_timeout_ms":1500,"refresh_timeout_ms":8000});
    let input = root.join("input.json");
    let configure = |v: &Value| {
        fs::write(&input, v.to_string()).unwrap();
        cli(
            root,
            &["qmd", "configure", "--input-json", input.to_str().unwrap()],
        );
    };
    configure(&cfg);
    let result = Command::new(EXE)
        .args(["internal", "model-host", "--root"])
        .arg(root)
        .output()?;
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("digest_mismatch"),
        "{result:?}"
    );
    assert!(!root.join("argv").exists());
    cfg["model_sha256"] = json!(objects::sha(b"model"));
    configure(&cfg);
    assert_eq!(search(root, "lifo")["semantic_status"], "lexical_hit");
    let obj = root.join("objects").join(&hash[..2]).join(&hash);
    fs::write(&obj, "broken")?;
    assert_eq!(search(root, "nothing")["semantic_status"], "scan_gap");
    fs::write(&obj, "secret")?;
    assert!(!root.join("argv").exists());
    let excluded = [
        ("courses/answers.md", ""),
        ("courses/drafts/wip.md", ""),
        ("knowledge/answers/test.md", ""),
        ("courses/Solutions/test.md", ""),
        ("knowledge/x.draft.md", ""),
        ("knowledge/x-draft.md", ""),
        ("courses/wip.md", "---\ndraft: true\n---\n"),
        ("knowledge/private.md", "---\nQMD_EXCLUDE: TRUE\n---\n"),
    ];
    for (rel, header) in excluded {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap())?;
        fs::write(p, format!("{header}private-sentinel"))?;
    }
    assert_eq!(
        search(root, "private-sentinel")["notes"]
            .as_array()
            .unwrap()
            .len(),
        excluded.len()
    );
    let refreshed = cli(root, &["qmd", "refresh"]);
    let manifest = fs::read_to_string(root.join(".qmd/allowlist.json"))?;
    for (rel, _) in excluded {
        assert!(!manifest.contains(rel));
    }
    for file in fs::read_dir(root.join(".qmd/corpus"))? {
        assert!(!fs::read_to_string(file?.path())?.contains("private-sentinel"));
    }
    assert_eq!(refreshed["indexed_docs"], 1);
    assert!(fs::write(&model, "replace").is_err());
    let pid = refreshed["host_pid"].as_u64().unwrap() as u32;
    let argv = fs::read_to_string(root.join("argv"))?;
    let args = argv.lines().collect::<Vec<_>>();
    assert_eq!(
        &args[1..13],
        [
            "-m",
            model.to_str().unwrap(),
            "--embeddings",
            "-c",
            "4096",
            "-b",
            "4096",
            "-ub",
            "4096",
            "--host",
            "127.0.0.1",
            "--port"
        ]
    );
    let doctor = cli(root, &["qmd", "doctor"]);
    assert_eq!(doctor["host"]["host_pid"], pid);
    assert_eq!(doctor["index_ok"], true);
    let query = || search(root, "nothing");
    let v = query();
    assert_eq!(
        v["semantic_candidates"][0]["text"], "栈\nLIFO\nconceptual",
        "{v}"
    );
    // P2-7 回归：盘符/目录大小写不同的 root 路径仍可命中语义候选而不被静默丢弃
    let alt_root = std::path::PathBuf::from(root.to_string_lossy().to_uppercase());
    let alt_v = search(&alt_root, "nothing");
    assert_eq!(alt_v["semantic_status"], "ok", "{alt_v}");
    assert_eq!(
        alt_v["semantic_candidates"][0]["text"], "栈\nLIFO\nconceptual",
        "{alt_v}"
    );
    // P2-3 回归：.qmd/corpus/ 遗留临时文件不会永久阻断后续 qmd refresh
    let leftover = root
        .join(".qmd/corpus")
        .join(format!("{}.{}", "a".repeat(64), db::id()));
    fs::write(&leftover, b"stale temp")?;
    let refreshed_again = cli(root, &["qmd", "refresh"]);
    assert_eq!(refreshed_again["indexed_docs"], 1);
    assert!(!leftover.exists());
    assert!(!v.to_string().contains("secret"));
    assert_eq!(
        v["semantic_candidates"][0]["sources"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let index = root.join(".qmd/index.sqlite");
    fs::write(&index, "bad")?;
    assert_eq!(cli(root, &["qmd", "doctor"])["index_ok"], false);
    fs::write(&index, "fake")?;
    c.execute_batch("UPDATE material_versions SET access='revoked'")?;
    assert_eq!(query()["semantic_candidates"], json!([]));
    c.execute_batch("UPDATE material_versions SET access='allowed'")?;
    let allow = root.join(".qmd/allowlist.json");
    let bytes = fs::read(&allow)?;
    let path = fs::read_dir(root.join(".qmd/corpus"))?
        .next()
        .unwrap()?
        .path();
    let original = fs::read(&path)?;
    fs::write(&path, "secret")?;
    assert_eq!(query()["semantic_candidates"], json!([]));
    fs::write(&path, original)?;
    for (k, v) in [
        ("documents", json!({})),
        ("model_revision", json!("foreign")),
        ("generation", json!(999)),
    ] {
        let mut list: Value = serde_json::from_slice(&bytes)?;
        list[k] = v;
        fs::write(&allow, list.to_string())?;
        assert_eq!(query()["semantic_candidates"], json!([]));
        fs::write(&allow, &bytes)?;
    }
    mcp_timeout(root);
    c.execute_batch("INSERT INTO grading_revisions VALUES('x',2,'voided','withdraw','original','','teacher',2);")?;
    assert_eq!(query()["semantic_candidates"], json!([]));
    exited(pid);
    exited(args[0].parse()?);
    c.execute_batch("UPDATE activities SET phase='collect' WHERE id='b'")?;
    assert_eq!(query()["semantic_status"], "collect_blocked");
    assert!(cli(root, &["qmd", "doctor"])["host"].is_null());
    Ok(())
}

#[test]
fn restored_instance_has_isolated_model_host() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("orig");
    let c = db::init_instance(&root, "Asia/Shanghai")?;
    let hash = objects::put(&c, &root, b"secret", "draft")?;
    c.execute_batch(&format!(
        "BEGIN;
 INSERT INTO subjects VALUES('s','course','subject','s','{hash}',1);
 INSERT INTO tasks VALUES('t','s','k','t','done',1);
 INSERT INTO activities VALUES('a','t','study','closed',NULL,'{hash}',1,2,1);
 INSERT INTO materials VALUES('m','s','local','m');
 INSERT INTO material_versions VALUES('m',1,'{hash}','text/plain','{hash}',1,'allowed');
 INSERT INTO task_materials VALUES('t','m',1,'all');
 INSERT INTO completed_ranges VALUES('a','t','m',1,'all','栈 LIFO','{hash}',1);
 INSERT INTO concepts VALUES('c','栈','stack',NULL,NULL,1);
 COMMIT;"
    ))?;
    let node = Command::new("node")
        .args(["-p", "require('fs').realpathSync(process.execPath)"])
        .output()?;
    let stub = temp.path().join("fake_iso.exe");
    assert!(
        Command::new("rustc")
            .args(["tests/fixtures/llama.rs", "-o"])
            .arg(&stub)
            .status()?
            .success()
    );
    let module = temp.path().join("fake_iso.mjs");
    fs::write(&module, include_str!("fixtures/qmd.mjs"))?;
    let model = temp.path().join("model_iso");
    fs::write(&model, "model")?;
    let cfg = json!({
        "enabled": true,
        "node_bin": String::from_utf8(node.stdout)?.trim(),
        "qmd_module_path": module,
        "llama_server_bin": stub,
        "model_path": model,
        "model_sha256": objects::sha(b"model"),
        "model_revision": "test",
        "idle_timeout_ms": 2500,
        "query_timeout_ms": 1500,
        "refresh_timeout_ms": 8000
    });
    let input = temp.path().join("cfg_iso.json");
    fs::write(&input, cfg.to_string())?;
    cli(
        &root,
        &["qmd", "configure", "--input-json", input.to_str().unwrap()],
    );

    let orig_refresh = cli(&root, &["qmd", "refresh"]);
    let orig_pid = orig_refresh["host_pid"].as_u64().unwrap() as u32;
    let orig_allow_before = fs::read(root.join(".qmd/allowlist.json"))?;

    // 备份并隔离恢复（保留相同 uuid，生成新 epoch 与不同 root），写入相同 qmd.json
    learning_assistant::backup::backup_tick(&root, false, false)?;
    let restored = temp.path().join("restored");
    learning_assistant::backup::backup_restore(&root.join("backups/local"), &restored)?;
    fs::create_dir_all(restored.join("config"))?;
    fs::copy(
        root.join("config/qmd.json"),
        restored.join("config/qmd.json"),
    )?;
    // 确认原实例 host 仍存活，再刷新恢复实例
    assert_eq!(cli(&root, &["qmd", "doctor"])["host"]["host_pid"], orig_pid);
    let restored_refresh = cli(&restored, &["qmd", "refresh"]);
    let restored_pid = restored_refresh["host_pid"].as_u64().unwrap() as u32;
    assert_ne!(
        restored_pid, orig_pid,
        "restored instance must spawn its own isolated model-host"
    );
    assert!(restored.join(".qmd/allowlist.json").is_file());
    assert_eq!(
        fs::read(root.join(".qmd/allowlist.json"))?,
        orig_allow_before
    );
    assert_eq!(cli(&root, &["qmd", "doctor"])["host"]["host_pid"], orig_pid);
    assert_eq!(
        cli(&restored, &["qmd", "doctor"])["host"]["host_pid"],
        restored_pid
    );
    exited(orig_pid);
    exited(restored_pid);
    Ok(())
}

#[test]
fn cold_backend_waits_for_health_before_first_query() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let c = db::init_instance(root, "Asia/Shanghai")?;
    let hash = objects::put(&c, root, b"fixture", "draft")?;
    c.execute_batch(&format!(
        "BEGIN;
 INSERT INTO subjects VALUES('s','course','subject','s','{hash}',1);
 INSERT INTO tasks VALUES('t','s','k','t','done',1);
 INSERT INTO activities VALUES('a','t','study','closed',NULL,'{hash}',1,2,1);
 INSERT INTO materials VALUES('m','s','local','m');
 INSERT INTO material_versions VALUES('m',1,'{hash}','text/plain','{hash}',1,'allowed');
 INSERT INTO task_materials VALUES('t','m',1,'all');
 INSERT INTO completed_ranges VALUES('a','t','m',1,'all','冷启知识锚点','{hash}',1);
 COMMIT;"
    ))?;
    let node = Command::new("node")
        .args(["-p", "require('fs').realpathSync(process.execPath)"])
        .output()?;
    assert!(node.status.success());
    let stub = root.join("fake.exe");
    assert!(
        Command::new("rustc")
            .args(["tests/fixtures/llama.rs", "-o"])
            .arg(&stub)
            .status()?
            .success()
    );
    let module = root.join("fake.mjs");
    fs::write(&module, include_str!("fixtures/qmd.mjs"))?;
    let model = root.join("model");
    fs::write(&model, "model")?;
    let cfg = json!({"enabled":true,"node_bin":String::from_utf8(node.stdout)?.trim(),"qmd_module_path":module,"llama_server_bin":stub,"model_path":model,"model_sha256":objects::sha(b"model"),"model_revision":"test","idle_timeout_ms":1200,"query_timeout_ms":1500,"refresh_timeout_ms":8000});
    let input = root.join("input.json");
    fs::write(&input, cfg.to_string())?;
    cli(
        root,
        &["qmd", "configure", "--input-json", input.to_str().unwrap()],
    );
    fs::create_dir_all(root.join("courses/c"))?;
    fs::create_dir_all(root.join("knowledge"))?;
    fs::write(root.join("courses/c/lecture.md"), "# Lecture\n笔记独有词")?;
    fs::write(
        root.join("knowledge/long.md"),
        format!("# Long\n{}", "汉".repeat(4500)),
    )?;
    // 先建立既有索引并等待宿主退出，随后验证冷启后端的首次查询。
    let refreshed = cli(root, &["qmd", "refresh"]);
    exited(refreshed["host_pid"].as_u64().unwrap() as u32);
    fs::remove_file(root.join("health_requests"))?;
    fs::write(root.join("health_503_count"), "2")?;
    let first = search(root, "nothing");
    assert_eq!(first["semantic_status"], "ok", "{first}");
    assert!(
        first["semantic_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["text"] == "冷启知识锚点")
    );
    assert_eq!(fs::read_to_string(root.join("health_requests"))?, "3");
    assert!(!root.join("premature_embeddings").exists());
    let candidates = first["semantic_candidates"].as_array().unwrap();
    assert!(candidates.iter().any(|v| {
        v["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["note_kind"] == "course_note")
    }));
    let long = candidates
        .iter()
        .find(|v| {
            v["sources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["note_path"] == "knowledge/long.md")
        })
        .unwrap();
    assert_eq!(long["text"].as_str().unwrap().encode_utf16().count(), 3600);
    assert_eq!(search(root, "笔记独有词")["semantic_status"], "lexical_hit");
    fs::write(root.join("courses/c/lecture.md"), "# Lecture\n外部修改")?;
    assert_eq!(search(root, "nothing")["semantic_status"], "degraded");
    let argv = fs::read_to_string(root.join("argv"))?;
    exited(argv.lines().next().unwrap().parse()?);
    Ok(())
}
