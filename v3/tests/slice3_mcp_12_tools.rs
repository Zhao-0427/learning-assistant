use learning_assistant::{contract::*, db, evidence};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
};
const SKILL: &str = include_str!("../../skills/learning-assistant/SKILL.md");
const SPEC: &str = include_str!("../../docs/specs/2026-12-18-v3-rust-architecture-spec.md");

// 只读取现行速查表，忽略说明段落、历史对照表和行的排序。
fn rows<'a>(doc: &'a str, header: &str) -> impl Iterator<Item = &'a str> {
    let mut lines = doc.lines();
    assert!(lines.any(|l| l.starts_with(header)), "缺少表头 {header}");
    lines.skip(1).take_while(|l| l.starts_with('|'))
}

fn documented_tools<'a>(doc: &'a str, header: &str) -> Vec<&'a str> {
    let mut tools: Vec<_> = rows(doc, header)
        .map(|row| {
            row.split('|')
                .nth(2)
                .expect("缺少工具列")
                .trim()
                .trim_matches('`')
        })
        .collect();
    tools.sort_unstable();
    tools
}

#[test]
fn documented_cli_matches_public_commands() {
    use clap::CommandFactory;
    let mut actual = Vec::new();
    for cmd in learning_assistant::cli::Cli::command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
    {
        let name = cmd.get_name();
        if cmd.get_subcommands().next().is_none() {
            actual.push(name.to_owned());
        }
        for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
            actual.push(format!("{name} {}", sub.get_name()));
        }
    }
    // 第一列每段行内代码表示一条命令，可用 / 并列二级动作。
    let mut listed = Vec::new();
    for row in rows(SPEC, "| CLI 子命令 |") {
        let cell = row.split('|').nth(1).unwrap();
        for code in cell.split('`').skip(1).step_by(2) {
            let mut words = code.split_whitespace();
            let name = words.next().unwrap();
            match words.next() {
                Some(actions) if !actions.starts_with('-') => {
                    for action in actions.split('/') {
                        listed.push(format!("{name} {action}"));
                    }
                }
                _ => listed.push(name.to_owned()),
            }
        }
    }
    listed.sort();
    actual.sort();
    assert_eq!(listed, actual, "v3 规格 CLI 表与公开命令不符");
}

// 从主技能的教学流程取出原始示例，只替换占位符，不替它补字段或调整嵌套。
fn baseline_json(skill: &str) -> anyhow::Result<&str> {
    use anyhow::{Context, ensure};
    let flow = skill
        .split_once("## 核心教学闭环")
        .context("缺少教学流程")?
        .1;
    let (before, after) = flow
        .split_once("record(action=\"observe\"")
        .context("缺少诊断步骤")?;
    ensure!(
        before.contains("session(action=\"start\""),
        "先建立活动，再记录诊断"
    );
    let (diagnosis, _) = after
        .split_once("session(action=\"freeze\"")
        .context("诊断后应有冻题步骤")?;
    ensure!(
        !before.contains("session(action=\"freeze\""),
        "先诊断再冻题"
    );
    let (example, _) = diagnosis
        .split_once("```json")
        .context("缺少诊断 JSON")?
        .1
        .split_once("```")
        .context("诊断示例缺少结束标记")?;
    Ok(example)
}

fn baseline_example(skill: &str, activity: &str) -> anyhow::Result<Value> {
    use anyhow::{Context, ensure};
    let mut args: Value = serde_json::from_str(baseline_json(skill)?)?;
    ensure!(
        args["action"] == "observe" && args["payload"]["kind"] == "baseline",
        "诊断应使用 observe 和 payload.kind=baseline"
    );
    for (pointer, replacement) in [
        ("/payload/activity_id", activity),
        ("/payload/evidence", "合成摸底作答，未提示"),
        ("/operation_key", "doc-baseline"),
    ] {
        let field = args
            .pointer_mut(pointer)
            .with_context(|| format!("诊断示例缺少 {pointer}"))?;
        let text = field.as_str().context("应使用字符串占位符")?;
        ensure!(
            text.starts_with('<') && text.ends_with('>'),
            "{pointer} 应使用占位符"
        );
        *field = json!(replacement);
    }
    Ok(args)
}

#[test]
fn reject_stale_baseline_instructions() {
    let early = SKILL.replace("session(action=\"start\"", "record(action=\"observe\"");
    assert!(
        baseline_example(&early, "a")
            .unwrap_err()
            .to_string()
            .contains("先建立活动")
    );
    let original = baseline_json(SKILL).unwrap();
    let mut flat: Value = serde_json::from_str(original).unwrap();
    flat["kind"] = flat["payload"]["kind"].take();
    assert!(baseline_example(&SKILL.replace(original, &flat.to_string()), "a").is_err());
}

fn isolated_instance() -> std::io::Result<tempfile::TempDir> {
    // 本地导入会拒绝包含 .. 的路径，直接从仓库根目录构造隔离路径。
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("v3 应位于仓库内")
        .join(".runtime");
    std::fs::create_dir_all(&base)?;
    tempfile::Builder::new().prefix("slice3-").tempdir_in(base)
}

struct Client {
    child: Child,
    input: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    id: u64,
}
impl Client {
    async fn open(root: &Path) -> Self {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
            .args(["mcp", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut x = Self {
            child,
            input,
            lines,
            id: 0,
        };
        x.rpc("initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"slice3","version":"1"}})).await;
        x.input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        x
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.input
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        self.input.flush().await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(15), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("EOF");
        let v: Value = serde_json::from_str(&line).expect("stdout JSON only");
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], id);
        v
    }
    async fn raw(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":args}))
            .await
    }
    async fn call(&mut self, name: &str, args: Value) -> Value {
        let v = self.raw(name, args).await;
        assert!(v.get("error").is_none(), "{v}");
        assert_ne!(v["result"]["isError"], true, "{v}");
        serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    async fn blocked(&mut self, name: &str, args: Value) {
        let v = self.raw(name, args).await;
        assert!(v.to_string().contains("SpoilerBlocked"), "{v}");
    }
    async fn finish(mut self) {
        drop(self.input);
        while let Some(line) = self.lines.next_line().await.unwrap() {
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["jsonrpc"], "2.0");
        }
        assert!(self.child.wait().await.unwrap().success());
    }
}
#[tokio::test]
async fn lecture_followup_l11_to_l12_stdio() -> anyhow::Result<()> {
    let dir = isolated_instance()?;
    let root = dir.path();
    let mut c = db::init_instance(root, "Asia/Shanghai")?;
    evidence::create_subject(
        &mut c,
        root,
        &Subject {
            id: "s".into(),
            kind: SubjectKind::Course,
            title: "课程".into(),
            slug: "course".into(),
        },
    )?;
    for id in ["L11", "L12"] {
        evidence::create_task(
            &mut c,
            &Task {
                id: id.into(),
                subject_id: "s".into(),
                local_key: id.into(),
                title: id.into(),
            },
        )?;
    }
    let mut a = Client::open(root).await;
    let home = json!({"view":"home","subject":"s"});
    let before = a.call("overview", home.clone()).await;
    assert!(learning_assistant::mastery::all(&c)?.is_empty());
    a.call(
        "session",
        json!({"action":"start","task_id":"L11","activity_id":"a11"}),
    )
    .await;
    a.call(
        "session",
        json!({"action":"phase","activity_id":"a11","phase":"reading"}),
    )
    .await;
    std::fs::create_dir_all(root.join("courses/course/notes"))?;
    std::fs::write(root.join("courses/course/notes/L11.md"), "# L11\n[[Stack]]")?;
    std::fs::write(root.join("knowledge/Stack.md"), "# Stack")?;
    let opened = a.call("record",json!({"action":"followup","payload":{"op":"open","activity_id":"a11","summary":"解释栈顶变化"}})).await;
    let p = a
        .call(
            "prepare",
            json!({"kind":"close","payload":{"activity_id":"a11"}}),
        )
        .await;
    let rendered = p["rendered"].as_str().unwrap();
    assert!(
        rendered.contains("本次关闭不新增概念、别名或正式评估")
            && rendered.contains("解释栈顶变化"),
        "{rendered}"
    );
    a.call("confirm",json!({"preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],"operation_key":"close-l11","confirmation_source":"ai_relay"})).await;
    a.call(
        "session",
        json!({"action":"start","task_id":"L12","activity_id":"a12"}),
    )
    .await;
    assert_eq!(
        a.call("overview", home.clone()).await["open_followups"][0]["id"],
        opened["followup_id"]
    );
    let hits = a
        .call("context", json!({"mode":"search","query":"L11"}))
        .await;
    let notes = hits["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n["path"] == "courses/course/notes/L11.md" && n["links"] == json!(["Stack"]))
    );
    assert!(notes.iter().any(|n| n["path"] == "knowledge/Stack.md"
        && n["backlinks"] == json!(["courses/course/notes/L11.md"])));
    a.call("record",json!({"action":"followup","payload":{"op":"resolve","followup_id":opened["followup_id"],"resolution_note":"已讨论","resolved_activity_id":"a12"}})).await;
    let after = a.call("overview", home).await;
    assert_eq!(after["open_followups"], json!([]));
    assert_eq!(after["review_queue"], before["review_queue"]);
    assert!(learning_assistant::mastery::all(&c)?.is_empty());
    a.finish().await;
    Ok(())
}

#[tokio::test]
async fn real_stdio_12_tools_full_cycle() -> anyhow::Result<()> {
    let dir = isolated_instance()?;
    let root = dir.path();
    let mut c = db::init_instance(root, "Asia/Shanghai")?;
    evidence::create_subject(
        &mut c,
        root,
        &Subject {
            id: "s".into(),
            kind: SubjectKind::Course,
            title: "课程".into(),
            slug: "course".into(),
        },
    )?;
    evidence::create_task(
        &mut c,
        &Task {
            id: "t".into(),
            subject_id: "s".into(),
            local_key: "one".into(),
            title: "任务".into(),
        },
    )?;
    std::fs::create_dir_all(root.join("knowledge"))?;
    std::fs::write(root.join("knowledge/rubric.md"), "参考答案")?;
    let mut a = Client::open(root).await;
    c.execute(
        "INSERT INTO concepts(id,canonical,name_key,version) VALUES('z','旁支','other',1)",
        [],
    )?;
    let tools = a.rpc("tools/list", json!({})).await;
    eprintln!(
        "tools/list result bytes: {}",
        serde_json::to_vec(&tools["result"]).unwrap().len()
    );
    assert!(
        a.call("guide", json!({"topic":"rules"}))
            .await
            .to_string()
            .contains("简体中文")
    );
    let list = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(list.len(), 12);
    let mut names = list
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        vec![
            "acquisition",
            "confirm",
            "context",
            "documents",
            "guide",
            "history",
            "inspect",
            "overview",
            "preflight",
            "prepare",
            "record",
            "session"
        ]
    );
    assert_eq!(
        documented_tools(SKILL, "| 层级 | 工具 |"),
        names,
        "主技能工具表与 tools/list 不符"
    );
    assert_eq!(
        documented_tools(SPEC, "| 层级 | MCP 工具 |"),
        names,
        "v3 规格工具表与 tools/list 不符"
    );
    for t in list {
        assert!(t["inputSchema"].is_object());
        if !matches!(t["name"].as_str().unwrap(), "preflight" | "confirm") {
            assert!(t["inputSchema"].to_string().contains("\"enum\""), "{t}");
        }
        assert!(
            t["inputSchema"].get("properties").is_some() || t["inputSchema"].get("oneOf").is_some()
        );
    }
    eprintln!(
        "SLICE3_TOOLS_LIST_JSON_BYTES={}",
        serde_json::to_vec(&tools)?.len()
    );
    a.call("guide", json!({"topic":"entry"})).await;
    a.call("overview", json!({"view":"home"})).await;
    let bad = a
        .raw("guide", json!({"topic":"entry","unknown":true}))
        .await;
    assert!(bad.get("error").is_some() || bad["result"]["isError"] == true);
    let activity = a
        .call(
            "session",
            json!({"action":"start","task_id":"t","activity_id":"a"}),
        )
        .await;
    a.call("record",json!({"action":"followup","payload":{"op":"open","activity_id":"a","summary":"masked summary","suggested_check":"masked suggestion"}})).await;
    let args = baseline_example(SKILL, activity["id"].as_str().unwrap())?;
    let receipt = a.call("record", args).await;
    assert!(receipt["observation_id"].is_string(), "{receipt}");
    for phase in ["freeze", "collect"] {
        let denied = a
            .raw(
                "session",
                json!({"action":"phase","activity_id":"a","phase":phase}),
            )
            .await;
        assert_eq!(denied["result"]["isError"], true);
    }
    let seq: i64 = c.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
    let missing=a.raw("record",json!({"action":"process","activity_id":"absent","text":"x","operation_key":"missing-process"})).await;
    assert_eq!(missing["result"]["isError"], true);
    assert_eq!(
        c.query_row("SELECT fact_seq FROM instance", [], |r| r.get::<_, i64>(0))?,
        seq
    );
    a.call(
        "record",
        json!({"action":"process","activity_id":"a","text":"x","operation_key":"valid-process"}),
    )
    .await;
    assert_eq!(
        c.query_row("SELECT fact_seq FROM instance", [], |r| r.get::<_, i64>(0))?,
        seq + 1
    );
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM operations WHERE operation_key='missing-process'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    for args in [
        json!({"view":"concepts","subject":"s"}),
        json!({"view":"scope","subject":"s"}),
        json!({"view":"home","filter":"pending"}),
    ] {
        assert_eq!(a.raw("overview", args).await["result"]["isError"], true);
    }
    assert_eq!(
        a.raw("inspect", json!({"kind":"source","id":"missing"}))
            .await["result"]["isError"],
        true
    );
    let rejected = a.raw("session", json!({"action":"freeze","activity_id":"a","questions":[{"prompt":"why","rubric":"answer","variation":null,"item_id":"invalid"}]})).await;
    assert!(rejected.to_string().contains("activity review binding"));
    assert!(rejected.to_string().contains("study"));
    assert_eq!(
        c.query_row("SELECT phase FROM activities WHERE id='a'", [], |r| r
            .get::<_, String>(0))?,
        "intake"
    );
    assert_eq!(
        c.query_row(
            "SELECT questions FROM sessions WHERE activity_id='a'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "[]"
    );
    let q = json!({"prompt":"why","rubric":"answer","variation":null,"item_id":null});
    a.call(
        "session",
        json!({"action":"freeze","activity_id":"a","questions":[q.clone()]}),
    )
    .await;
    a.call(
        "session",
        json!({"action":"phase","activity_id":"a","phase":"collect"}),
    )
    .await;
    let mut b = Client::open(root).await;
    for paused in [false, true] {
        if paused {
            a.call("session", json!({"action":"pause","activity_id":"a"}))
                .await;
        }
        let home = b.call("overview", json!({"view":"home"})).await;
        assert_eq!(home["open_followups"], json!([]));
        assert!(!home.to_string().contains("masked"));
    }
    for action in ["pause", "freeze"] {
        assert_eq!(
            a.raw(
                "session",
                json!({"action":action,"activity_id":"a","questions":[q.clone()]})
            )
            .await["result"]["isError"],
            true
        );
    }
    b.blocked("history", json!({"action":"find","query":"x"}))
        .await;
    for semantic in [false, true] {
        if semantic {
            let v = b
                .call(
                    "context",
                    json!({"mode":"search","query":"Answer","semantic":true}),
                )
                .await;
            assert_eq!(v["notes"], json!([]));
            assert_eq!(v["semantic_status"], "collect_blocked");
        } else {
            b.blocked(
                "context",
                json!({"mode":"search","query":"Answer","semantic":false}),
            )
            .await;
        }
    }

    a.call("session", json!({"action":"resume","activity_id":"a"}))
        .await;
    std::fs::write(root.join("knowledge/answers.md"), "Answer: 42")?;
    std::fs::write(root.join("knowledge/答案是42.md"), "42")?;
    for action in ["read", "check", "list"] {
        b.blocked(
            "documents",
            json!({"kind":"note","action":action,"ref":"knowledge/answers.md"}),
        )
        .await;
    }
    b.blocked("documents", json!({"kind":"material","action":"list"}))
        .await;
    b.blocked(
        "prepare",
        json!({"kind":"close","payload":{"activity_id":"a"}}),
    )
    .await;
    assert!(
        learning_assistant::preview::prepare_close(
            &mut c,
            root,
            &ClosePlan {
                task_progress: None,
                activity_id: "a".into(),
                concepts: vec![],
                aliases: vec![],
                assessments: vec![]
            }
        )
        .is_err()
    );
    assert!(learning_assistant::views::list_notes(root, "knowledge").is_err());
    let cli = cli_json(root, &["prepare", "close"], json!({"activity_id":"a"}));
    assert!(!cli.status.success());
    assert!(String::from_utf8_lossy(&cli.stderr).contains("SpoilerBlocked"));
    for path in ["knowledge/answers.md", "knowledge/答案是42.md"] {
        let cli = std::process::Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
            .arg("--root")
            .arg(root)
            .args(["notes", "read", path])
            .output()?;
        assert!(!cli.status.success());
        assert!(String::from_utf8_lossy(&cli.stderr).contains("SpoilerBlocked"));
    }

    b.blocked(
        "documents",
        json!({"kind":"note","action":"read","ref":"knowledge/rubric.md"}),
    )
    .await;
    b.blocked("history", json!({"action":"find","query":"why"}))
        .await;
    b.blocked("context", json!({"mode":"search","query":"why"}))
        .await;
    b.blocked("inspect", json!({"kind":"concept","id":"c"}))
        .await;
    let cli = std::process::Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
        .args(["--root"])
        .arg(root)
        .args(["notes", "read", "knowledge/rubric.md"])
        .output()?;
    assert!(!cli.status.success());
    assert!(String::from_utf8_lossy(&cli.stderr).contains("SpoilerBlocked"));
    let first = json!({"action":"first","operation_key":"first","payload":{"id":"attempt","activity_id":"a","question":q,"initial_text":"my answer","independence":"unassisted","seenness":"unseen","hints":0,"help_detail":null}});
    let receipt = a.call("record", first.clone()).await;
    assert_eq!(receipt, a.call("record", first).await);

    let duplicate = json!({"action":"first","operation_key":"second","payload":{"id":"second","activity_id":"a","question":q,"initial_text":"another answer","independence":"unassisted","seenness":"unseen","hints":0,"help_detail":null}});
    assert_eq!(
        a.raw("record", duplicate.clone()).await["result"]["isError"],
        true
    );
    let duplicate: Attempt = serde_json::from_value(duplicate["payload"].clone())?;
    assert!(evidence::record_first_answer(&mut c, &duplicate).is_err());
    let cli = cli_json(
        root,
        &["record", "first"],
        serde_json::to_value(&duplicate)?,
    );
    assert!(!cli.status.success());
    let mut unfrozen = duplicate.clone();
    unfrozen.question.id = "other".into();
    unfrozen.question.prompt = "unfrozen".into();
    assert!(evidence::record_first_answer(&mut c, &unfrozen).is_err());
    a.call("record",json!({"action":"event","payload":{"attempt_id":"attempt","kind":"correction","body":"fixed","basis":"original"}})).await;
    a.call("record",json!({"action":"propose","payload":{"activity_id":"a","concepts":[{"id":"c","canonical":"核心概念","note_path":null}],"aliases":[{"concept_id":"c","display":"别名"}]}})).await;
    a.call("record",json!({"action":"observe","payload":{"activity_id":"a","concept_id":null,"kind":"baseline","evidence":"原始摸底"}})).await;
    a.call(
        "record",
        json!({"action":"process","activity_id":"a","text":"学习过程"}),
    )
    .await;
    a.call(
        "session",
        json!({"action":"phase","activity_id":"a","phase":"review"}),
    )
    .await;
    let home = b.call("overview", json!({"view":"home"})).await;
    assert_eq!(home["open_followups"][0]["summary"], "masked summary");
    b.call(
        "documents",
        json!({"kind":"note","action":"read","ref":"knowledge/rubric.md"}),
    )
    .await;
    b.call("history", json!({"action":"find","query":"why"}))
        .await;
    let p=a.call("prepare",json!({"kind":"close","payload":{"activity_id":"a","assessments":[{"attempt_id":"attempt","concept_id":"c","result":"incorrect","cause":"conceptual","needs_retest":true,"rationale":"初答有误"}]}})).await;
    for phrase in [
        "pending -> done",
        "核心概念",
        "别名",
        "未评估 → 待复测",
        "初答有误",
    ] {
        assert!(p["rendered"].as_str().unwrap().contains(phrase));
    }
    let denied=a.raw("confirm",json!({"preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],"operation_key":"bad","confirmation_source":"cli_local"})).await;
    assert!(denied.to_string().contains("forbids cli_local"));
    let r=a.call("confirm",json!({"preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],"operation_key":"close","confirmation_source":"ai_relay"})).await;
    assert!(r["fact_seq"].as_i64().unwrap() > 0);
    a.call("inspect", json!({"kind":"operation","key":"close"}))
        .await;
    a.call("inspect", json!({"kind":"concept","id":"c"})).await;
    a.call("history", json!({"action":"read","concept_id":"c"}))
        .await;
    let concepts = a.call("overview", json!({"view":"concepts"})).await;
    assert_eq!(concepts[0]["canonical"], "核心概念");
    assert_eq!(concepts.as_array().unwrap().len(), 2);
    assert_eq!(json!([concepts[0]]), r["affected_concepts"]);
    assert!(r.get("concepts").is_none());
    let home = a.call("overview", json!({"view":"home"})).await;
    assert_eq!(home["active_concepts"], r["affected_concepts"]);
    assert_eq!(home["concept_summary"]["unassessed"], 1);
    assert_eq!(home["concept_summary"]["total"], 2);
    assert_eq!(home["concept_summary"]["needs_retest"], 1);
    assert_eq!(home["tasks"][0]["progress"], "done");
    assert!(home.get("concepts").is_none());
    let search = a
        .call("context", json!({"mode":"search","query":"概念  核心"}))
        .await;
    assert_eq!(search["results"][0]["id"], "c");
    c.execute_batch("INSERT INTO lexical VALUES('Original','Baseline'); INSERT INTO lexical VALUES('Original','Other');")?;
    let hits = a
        .call(
            "context",
            json!({"mode":"search","query":"basELine   ORIGINAL"}),
        )
        .await;
    assert_eq!(hits["lexical"].as_array().unwrap().len(), 1);
    let hits = a
        .call(
            "context",
            json!({"mode":"search","query":"basELine   原始"}),
        )
        .await;
    assert_eq!(hits["observations"].as_array().unwrap().len(), 1);
    assert_eq!(hits["lexical"], json!([]));
    assert_eq!(
        a.call("inspect", json!({"kind":"operation","key":"absent"}))
            .await,
        json!({"found":false,"operation_key":"absent"})
    );
    assert!(root.join("_knowledge_views").exists());
    let cards = std::fs::read_dir(root.join("_knowledge_views/concepts"))?
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(cards.len(), concepts.as_array().unwrap().len());
    for entry in concepts.as_array().unwrap() {
        let id = entry["id"].as_str().unwrap();
        let m = &entry["mastery"];
        let card = cards
            .iter()
            .find(|s| s.contains(&format!("concept_id: \"{id}\"")))
            .expect("every concept has derived card");
        assert!(
            card.contains(&format!("mastery_state: {}", m["state"])),
            "{card} vs {m}"
        );
    }
    let p = a
        .call(
            "prepare",
            json!({"kind":"note","payload":{"path":"knowledge/managed.md","content":"受管笔记"}}),
        )
        .await;
    let note=a.call("confirm",json!({"preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],"operation_key":"note","confirmation_source":"ai_relay"})).await;
    assert_eq!(note["affected_concepts"], json!([]));
    assert!(
        a.call(
            "documents",
            json!({"kind":"note","action":"read","ref":"knowledge/managed.md"})
        )
        .await
        .to_string()
        .contains("受管笔记")
    );
    c.execute(
        "INSERT INTO materials VALUES('source','s','file:local','离线资料')",
        [],
    )?;
    let external = isolated_instance()?;
    let local = external.path().join("import.txt");
    std::fs::write(&local, "Course local import")?;
    let plan=a.call("preflight",json!({"source_id":"source","source_type":"local_import","selection":[local.to_str().unwrap()],"limits":{"max_bytes":1000,"max_items":1}})).await;
    let j = a
        .call(
            "acquisition",
            json!({"action":"start","plan_digest":plan["plan_digest"]}),
        )
        .await;
    let mut final_job = Value::Null;
    for _ in 0..100 {
        let job = a
            .call(
                "acquisition",
                json!({"action":"check","job_id":j["job_id"]}),
            )
            .await;
        if job["state"] == "succeeded" || job["state"] == "failed" {
            final_job = job;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(final_job["state"], "succeeded", "{final_job}");
    assert_eq!(final_job["candidates"].as_array().unwrap().len(), 1);
    a.finish().await;
    b.finish().await;
    Ok(())
}

fn cli_json(root: &Path, args: &[&str], body: Value) -> std::process::Output {
    use std::io::Write;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
        .arg("--root")
        .arg(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&body).unwrap())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[tokio::test]
async fn guides_subject_filters_and_activity_kinds() -> anyhow::Result<()> {
    let dir = isolated_instance()?;
    let root = dir.path();
    let mut c = db::init_instance(root, "Asia/Shanghai")?;
    for (id, slug, task) in [("s1", "course-one", "t1"), ("s2", "course-two", "t2")] {
        evidence::create_subject(
            &mut c,
            root,
            &Subject {
                id: id.into(),
                kind: SubjectKind::Course,
                title: id.into(),
                slug: slug.into(),
            },
        )?;
        evidence::create_task(
            &mut c,
            &Task {
                id: task.into(),
                subject_id: id.into(),
                local_key: task.into(),
                title: task.into(),
            },
        )?;
    }
    let mut a = Client::open(root).await;
    let mut guides = std::collections::BTreeSet::new();
    for topic in ["entry", "rules", "record", "review", "mcp"] {
        let g = a.call("guide", json!({"topic":topic})).await;
        assert_eq!(g["topic"], topic);
        assert!(!g["guide"].as_str().unwrap().is_empty());
        if matches!(topic, "entry" | "rules" | "record") {
            for term in [
                "seenness=unseen",
                "Lecture",
                "Lab/HW",
                "markdown_image",
                "rendered_path",
                "缩进",
            ] {
                assert!(g["guide"].as_str().unwrap().contains(term));
            }
        }
        guides.insert(g["guide"].as_str().unwrap().to_owned());
    }
    assert_eq!(guides.len(), 5);
    for subject in ["s1", "course-one"] {
        let g = a
            .call("guide", json!({"topic":"rules","subject":subject}))
            .await;
        assert_eq!(g["subject"]["id"], "s1");
        assert_eq!(g["subject_rules"], "policy v1");
    }
    for tool in ["guide", "overview"] {
        let bad = a
            .raw(
                tool,
                json!({"topic":"entry","view":"subjects","subject":"missing"}),
            )
            .await;
        // Use each exact schema to distinguish lookup errors from deserialization errors.
        assert!(bad.get("error").is_some() || bad["result"]["isError"] == true);
        let args = if tool == "guide" {
            json!({"topic":"entry","subject":"missing"})
        } else {
            json!({"view":"subjects","subject":"missing"})
        };
        assert!(a.raw(tool, args).await.to_string().contains("not_found"));
    }
    assert_eq!(
        a.raw("guide", json!({"topic":"other"})).await["result"]["isError"],
        true
    );
    assert_eq!(
        a.call("overview", json!({"view":"subjects"}))
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        a.call("overview", json!({"view":"home"})).await["subjects"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for (task, id, kind) in [("t1", "a1", "concept_retest"), ("t2", "a2", "task_recall")] {
        assert_eq!(
            a.call(
                "session",
                json!({"action":"start","task_id":task,"activity_id":id,"kind":kind})
            )
            .await["kind"],
            kind
        );
    }
    let followup = json!({"action":"followup","operation_key":"mcp-followup","payload":{"op":"open","activity_id":"a1","summary":"Explain this again"}});
    let opened = a.call("record", followup.clone()).await;
    assert_eq!(opened, a.call("record", followup).await);
    for subject in [None, Some("s1")] {
        let home = a
            .call("overview", json!({"view":"home","subject":subject}))
            .await;
        assert_eq!(home["open_followups"][0]["id"], opened["followup_id"]);
    }
    assert_eq!(
        a.call("context", json!({"mode":"context","activity_id":"a1"}))
            .await["open_followups"][0]["summary"],
        "Explain this again"
    );
    a.call("record",json!({"action":"followup","payload":{"op":"dismiss","followup_id":opened["followup_id"],"resolution_note":"No longer needed","resolved_activity_id":"a1"}})).await;
    assert_eq!(
        a.call("overview", json!({"view":"home"})).await["open_followups"],
        json!([])
    );
    c.execute("INSERT INTO review_items(id,kind,task_id,due_day,step,computed_seq) VALUES('recall1','task_recall','t1',1,0,0),('recall2','task_recall','t2',1,0,0)",[])?;
    for subject in ["s1", "course-one"] {
        for (view, id) in [("subjects", "s1"), ("tasks", "t1"), ("activity", "a1")] {
            let v = a
                .call("overview", json!({"view":view,"subject":subject}))
                .await;
            assert_eq!(v.as_array().unwrap().len(), 1);
            assert_eq!(v[0]["id"], id);
        }
        let home = a
            .call("overview", json!({"view":"home","subject":subject}))
            .await;
        assert_eq!(home["subjects"][0]["id"], "s1");
        assert_eq!(home["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(home["concepts_scope"], "global");
        assert_eq!(
            home["review_queue"]["task_recall"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(home["review_queue"]["task_recall"][0]["task_id"], "t1");
    }
    let bad = a
        .raw(
            "session",
            json!({"action":"start","task_id":"t1","kind":"bad"}),
        )
        .await;
    assert!(bad.get("error").is_some() || bad["result"]["isError"] == true);
    for action in ["read", "pause", "resume", "freeze", "phase"] {
        assert_eq!(
            a.raw(
                "session",
                json!({"action":action,"activity_id":"a1","kind":"study"})
            )
            .await["result"]["isError"],
            true
        );
    }
    c.execute(
        "INSERT INTO concepts(id,canonical,name_key,version) VALUES('c1','Concept','concept',1)",
        [],
    )?;
    c.execute("INSERT INTO review_items(id,kind,concept_id,due_day,step,computed_seq) VALUES('r1','concept_retest','c1',1,0,0)",[])?;
    let q = json!({"prompt":"variant","rubric":"rubric","item_id":"r1","variation":"new variant"});
    a.call(
        "session",
        json!({"action":"freeze","activity_id":"a1","questions":[q.clone()]}),
    )
    .await;
    a.call(
        "session",
        json!({"action":"phase","activity_id":"a1","phase":"collect"}),
    )
    .await;
    a.call("record",json!({"action":"first","payload":{"id":"answer1","activity_id":"a1","question":q,"initial_text":"answer","independence":"unassisted","seenness":"unseen","hints":0,"help_detail":null}})).await;
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM attempts WHERE activity_id='a1'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    a.finish().await;
    Ok(())
}

#[tokio::test]
async fn reading_and_subject_rules_snapshot_cycle() -> anyhow::Result<()> {
    use learning_assistant::{objects, review};
    let dir = isolated_instance()?;
    let root = dir.path();
    let mut c = db::init_instance(root, "Asia/Shanghai")?;
    evidence::create_subject(
        &mut c,
        root,
        &Subject {
            id: "s".into(),
            kind: SubjectKind::Course,
            title: "课程".into(),
            slug: "course".into(),
        },
    )?;
    evidence::create_task(
        &mut c,
        &Task {
            id: "t".into(),
            subject_id: "s".into(),
            local_key: "lecture".into(),
            title: "Lecture".into(),
        },
    )?;
    let old: (String, i64) = c.query_row(
        "SELECT rules_sha,version FROM subjects WHERE id='s'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut a = Client::open(root).await;
    a.call(
        "session",
        json!({"action":"start","task_id":"t","activity_id":"before"}),
    )
    .await;
    for topic in ["entry", "rules"] {
        let g = a.call("guide", json!({"topic":topic})).await;
        let text = g["guide"].as_str().unwrap();
        for term in [
            "reading",
            "AI 备课",
            "学习者自行看视频/读教材",
            "不重做预检",
        ] {
            assert!(text.contains(term), "{text}");
        }
    }
    for phase in ["collect", "freeze"] {
        assert_eq!(
            a.raw(
                "session",
                json!({"action":"phase","activity_id":"before","phase":phase})
            )
            .await["result"]["isError"],
            true
        );
    }
    a.call(
        "session",
        json!({"action":"phase","activity_id":"before","phase":"reading"}),
    )
    .await;
    a.call("session", json!({"action":"pause","activity_id":"before"}))
        .await;
    a.call("session", json!({"action":"resume","activity_id":"before"}))
        .await;
    assert_eq!(
        c.query_row("SELECT phase FROM activities WHERE id='before'", [], |r| {
            r.get::<_, String>(0)
        })?,
        "reading"
    );
    assert_eq!(
        a.raw(
            "session",
            json!({"action":"phase","activity_id":"before","phase":"collect"})
        )
        .await["result"]["isError"],
        true
    );
    for phase in ["review", "reading"] {
        a.call(
            "session",
            json!({"action":"phase","activity_id":"before","phase":phase}),
        )
        .await;
    }
    a.call("session",json!({"action":"freeze","activity_id":"before","questions":[{"prompt":"诊断","rubric":"答案","variation":null,"item_id":null}]})).await;
    a.call(
        "session",
        json!({"action":"phase","activity_id":"before","phase":"collect"}),
    )
    .await;
    for phase in ["reading", "intake"] {
        assert_eq!(
            a.raw(
                "session",
                json!({"action":"phase","activity_id":"before","phase":phase})
            )
            .await["result"]["isError"],
            true
        );
    }
    let objects_before = object_files(root)?;
    let payload =
        json!({"subject_id":"course","rules":"新规则全文\n末尾不可截断", "reason":"更新教学流程"});
    assert_eq!(
        a.raw("prepare", json!({"kind":"subject_rules","payload":payload}))
            .await["result"]["isError"],
        true
    );
    assert_eq!(object_files(root)?, objects_before, "collect 拒绝不得落盘");
    a.call(
        "session",
        json!({"action":"phase","activity_id":"before","phase":"review"}),
    )
    .await;
    let p = a
        .call("prepare", json!({"kind":"subject_rules","payload":payload}))
        .await;
    let text = p["rendered"].as_str().unwrap();
    assert!(text.contains("# 主题规则快照更新完整预览"));
    assert!(text.contains("## 变更前规则全文"));
    assert!(text.contains(&String::from_utf8(objects::read(root, &old.0)?)?));
    assert!(text.ends_with(payload["rules"].as_str().unwrap()));
    let confirm = json!({"preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],"operation_key":"rules-update","confirmation_source":"ai_relay"});
    let receipt = a.call("confirm", confirm.clone()).await;
    assert_eq!(receipt["operation_key"], "rules-update");
    let replay = a.call("confirm", confirm).await;
    assert_eq!(receipt["fact_seq"], replay["fact_seq"]);
    let current: (String, i64) = c.query_row(
        "SELECT rules_sha,version FROM subjects WHERE id='s'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(current.1, old.1 + 1);
    assert_eq!(
        current.0,
        objects::sha(payload["rules"].as_str().unwrap().as_bytes())
    );
    assert_eq!(
        a.call("guide", json!({"topic":"rules","subject":"course"}))
            .await["subject_rules"],
        payload["rules"]
    );
    a.call(
        "session",
        json!({"action":"start","task_id":"t","activity_id":"after"}),
    )
    .await;
    for (id, sha) in [("before", &old.0), ("after", &current.0)] {
        assert_eq!(
            c.query_row("SELECT rules_sha FROM activities WHERE id=?1", [id], |r| {
                r.get::<_, String>(0)
            })?,
            *sha
        );
    }
    // CLI 真实生成同一领域预览；subject 版本独立变化也必须使预览失效。
    let input = root.join("rules-input.json");
    std::fs::write(&input, serde_json::to_vec(&payload)?)?;
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
        .arg("--root")
        .arg(root)
        .args(["prepare", "subject-rules", "--input-json"])
        .arg(&input)
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cli: Value = serde_json::from_slice(&out.stdout)?;
    let stale = review::prepare_subject_rules(
        &mut c,
        root,
        &review::SubjectRulesPlan {
            subject_id: "s".into(),
            rules: "another".into(),
            reason: "test".into(),
        },
    )?;
    let objects_before = object_files(root)?;
    c.execute("UPDATE subjects SET version=version+1 WHERE id='s'", [])?;
    assert!(matches!(
        review::confirm(
            &mut c,
            root,
            &stale.preview_id,
            &stale.rendered_digest,
            "stale",
            ConfirmationSource::AiRelay
        ),
        Err(Error::BaseHashMismatch)
    ));
    assert_eq!(object_files(root)?, objects_before, "过期确认不得落盘");
    assert!(cli.to_string().contains("preview_id"));
    a.finish().await;
    Ok(())
}

#[test]
fn subject_rules_validation_and_failed_cas_cleanup() -> anyhow::Result<()> {
    use learning_assistant::{objects, review};
    let dir = isolated_instance()?;
    let root = dir.path();
    let mut c = db::init_instance(root, "Asia/Shanghai")?;
    evidence::create_subject(
        &mut c,
        root,
        &Subject {
            id: "s".into(),
            kind: SubjectKind::Course,
            title: "课程".into(),
            slug: "course".into(),
        },
    )?;
    let mut plan = review::SubjectRulesPlan {
        subject_id: "course".into(),
        rules: "规则".into(),
        reason: "原因".into(),
    };
    for field in 0..3 {
        let mut p = plan.clone();
        match field {
            0 => p.subject_id = " ".into(),
            1 => p.rules = " ".into(),
            _ => p.reason = " ".into(),
        }
        assert!(matches!(
            review::prepare_subject_rules(&mut c, root, &p),
            Err(Error::InvalidInput(_))
        ));
    }
    plan.subject_id = "missing".into();
    assert!(matches!(
        review::prepare_subject_rules(&mut c, root, &plan),
        Err(Error::NotFound(_))
    ));
    plan.subject_id = "course".into();
    c.execute_batch("CREATE TRIGGER fail_rules BEFORE UPDATE OF rules_sha ON subjects BEGIN SELECT RAISE(ABORT,'test rollback'); END;")?;
    for existing in [false, true] {
        plan.rules = format!("rollback {existing}");
        let sha = objects::sha(plan.rules.as_bytes());
        let path = root.join("objects").join(&sha[..2]).join(&sha);
        if existing {
            objects::put_bytes(root, plan.rules.as_bytes())?;
        }
        let p = review::prepare_subject_rules(&mut c, root, &plan)?;
        assert!(
            review::confirm(
                &mut c,
                root,
                &p.preview_id,
                &p.rendered_digest,
                &format!("fail-{existing}"),
                ConfirmationSource::AiRelay
            )
            .is_err()
        );
        assert_eq!(path.exists(), existing, "仅清理本次新落盘对象");
        assert_eq!(
            c.query_row("SELECT count(*) FROM objects WHERE sha=?1", [&sha], |r| r
                .get::<_, i64>(
                0
            ))?,
            0
        );
    }
    c.execute_batch("DROP TRIGGER fail_rules;")?;
    let old: String = c.query_row("SELECT rules_sha FROM subjects WHERE id='s'", [], |r| {
        r.get(0)
    })?;
    plan.rules = String::from_utf8(objects::read(root, &old)?)?;
    // 初始规则可能为空；同文本更新使用一份已登记的非空规则。
    if plan.rules.trim().is_empty() {
        plan.rules = "registered rules".into();
    }
    for n in 0..2 {
        let p = review::prepare_subject_rules(&mut c, root, &plan)?;
        if n == 1 {
            assert!(p.rendered.contains("无文本差异"));
        }
        review::confirm(
            &mut c,
            root,
            &p.preview_id,
            &p.rendered_digest,
            &format!("same-{n}"),
            ConfirmationSource::AiRelay,
        )?;
    }
    Ok(())
}

// 直接比较 CAS 文件集合，既检查新增孤立对象，也检查已有对象是否遭误删。
fn object_files(root: &Path) -> anyhow::Result<std::collections::BTreeSet<std::path::PathBuf>> {
    let mut files = std::collections::BTreeSet::new();
    for dir in std::fs::read_dir(root.join("objects"))? {
        let dir = dir?;
        if dir.file_type()?.is_dir() {
            for file in std::fs::read_dir(dir.path())? {
                files.insert(file?.path());
            }
        }
    }
    Ok(files)
}

#[tokio::test]
async fn subject_rules_rejects_ambiguous_id_slug_without_objects() -> anyhow::Result<()> {
    let dir = isolated_instance()?;
    let root = dir.path();
    let mut c = db::init_instance(root, "Asia/Shanghai")?;
    for (id, slug) in [("s1", "collision"), ("collision", "other-course")] {
        evidence::create_subject(
            &mut c,
            root,
            &Subject {
                id: id.into(),
                slug: slug.into(),
                title: id.into(),
                kind: SubjectKind::Course,
            },
        )?;
    }
    let before: Vec<(String, String, i64)> = {
        let mut stmt = c.prepare("SELECT id,rules_sha,version FROM subjects ORDER BY id")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    let files = object_files(root)?;
    let mut client = Client::open(root).await;
    let rejected = client
        .raw(
            "prepare",
            json!({"kind":"subject_rules","payload":{
                "subject_id":"collision", "rules":"不得应用", "reason":"歧义回归"
            }}),
        )
        .await;
    assert_eq!(rejected["result"]["isError"], true);
    assert!(
        rejected
            .to_string()
            .contains("ambiguous subject identifier")
    );
    let after: Vec<(String, String, i64)> = {
        let mut stmt = c.prepare("SELECT id,rules_sha,version FROM subjects ORDER BY id")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    assert_eq!(before, after);
    assert_eq!(object_files(root)?, files);
    client.finish().await;
    Ok(())
}
