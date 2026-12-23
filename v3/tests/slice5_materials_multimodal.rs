use base64::Engine;
use learning_assistant::{
    acquisition as a, contract::*, db, documents as d, evidence, objects, preview,
};
use serde_json::{Value, json};
use std::{io::Cursor, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
};
fn isolated_dir() -> std::io::Result<tempfile::TempDir> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(".runtime");
    std::fs::create_dir_all(&base)?;
    tempfile::Builder::new().prefix("slice5-").tempdir_in(base)
}

// 所有外网地址仅用于离线计划；下载/转正使用实例外本地夹具。
#[tokio::test]
async fn acquisition_contract_l12_stdio_recovery() -> anyhow::Result<()> {
    let dir = isolated_dir()?;
    let root = dir.path();
    let mut c = setup_empty(root);
    let mut client = Client::open(root).await;
    let tools = client.rpc("tools/list", json!({})).await;
    let tools_list = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_list.len(), 12);
    let schema =
        |name: &str| tools_list.iter().find(|t| t["name"] == name).unwrap()["inputSchema"].clone();
    let prepare = schema("prepare");
    let branches = prepare["oneOf"].as_array().unwrap();
    let check_selector = |object: &Value| {
        for field in ["subject", "task_key"] {
            let prop = &object["properties"][field];
            assert_eq!(prop["type"], "string", "{prop}");
            assert_eq!(prop["minLength"], 1);
            assert_eq!(prop["pattern"], r"\S");
            assert!(prop.get("default").is_none());
            assert!(
                !object["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(field))
            );
        }
    };
    check_selector(&schema("documents"));
    for kind in ["material_sources", "material_attach"] {
        let payload = &branches
            .iter()
            .find(|b| b["properties"]["kind"]["const"] == kind)
            .unwrap()["properties"]["payload"];
        assert!(payload.get("$ref").is_none(), "{payload}");
        assert!(!payload.to_string().contains("$ref"), "{payload}");
        if kind == "material_attach" {
            let shapes = payload["anyOf"].as_array().unwrap();
            assert_eq!(shapes.len(), 2);
            for shape in shapes {
                check_selector(shape.pointer("/properties/items/items").unwrap_or(shape));
            }
        }
    }
    let pre = schema("preflight");
    assert_eq!(pre["properties"]["items"]["maxItems"], 50);
    assert_eq!(
        pre["properties"]["items"]["items"]["required"],
        json!(["source_id", "source_type", "target"])
    );
    assert!(
        pre["properties"]["items"]["items"]["properties"]["source_type"]
            .get("default")
            .is_none()
    );
    assert_eq!(pre["properties"]["selection"]["maxItems"], 1);
    for kind in [
        "http_html",
        "http_pdf",
        "http_text",
        "local_import",
        "yt_dlp_subtitle",
    ] {
        assert!(pre["properties"]["source_type"].to_string().contains(kind));
        assert!(pre["properties"]["items"].to_string().contains(kind));
    }
    let has_empty = |v: &Value| v["enum"].as_array().unwrap().contains(&json!(""));
    assert!(has_empty(&pre["properties"]["source_type"]));
    assert!(!has_empty(
        &pre["properties"]["items"]["items"]["properties"]["source_type"]
    ));
    assert_eq!(pre["oneOf"][0]["properties"]["source_type"]["minLength"], 1);
    assert_eq!(pre["oneOf"][1]["properties"]["source_type"]["maxLength"], 0);
    let entry = client.call("guide", json!({"topic":"entry"})).await;
    assert_eq!(
        entry["acquisition_contract"]["interface_version"],
        "materials-v1"
    );
    assert!(entry["acquisition_contract"].get("examples").is_none());
    let guide = client.call("guide", json!({"topic":"mcp"})).await;
    assert_eq!(
        guide["acquisition_contract"]["interface_version"],
        "materials-v1"
    );
    assert!(guide["acquisition_contract"]["examples"]["material_sources"]["payload"].is_object());
    let slides =
        "https://docs.google.com/presentation/d/1lATeasfntvZpIxbHzpPjJ4KViGiuPS0tSE8l0L69rQo/edit";
    let video = "https://www.youtube.com/watch?v=7_SSoA87w3Q";
    let lookup =
        |subject: &str, uri: &str| json!({"kind":"source","subject":subject,"source_uri":uri});
    assert_eq!(
        client.call("inspect", lookup("course", slides)).await,
        json!([])
    );
    let missing = client.raw("inspect", json!({"kind":"source"})).await;
    assert!(missing.to_string().contains("source_uri"), "{missing}");
    assert!(missing.to_string().contains("material_sources"));
    let limits = json!({"max_bytes":20971520,"max_items":2});
    let mut single = json!({"source_id":"docs.google.com","source_type":"web","selection":["lecture-12-slides","lecture-12-video"],"limits":limits});
    let bad = client.raw("preflight", single.clone()).await;
    assert!(bad.to_string().contains("preflight.selection"), "{bad}");
    single["selection"] = json!([slides]);
    for value in [json!("web"), json!(""), Value::Null] {
        single["source_type"] = value;
        let bad = client.raw("preflight", single.clone()).await;
        assert!(bad.to_string().contains("preflight.single"), "{bad}");
        assert!(bad.to_string().contains("yt_dlp_subtitle"));
        let message = bad["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(message.matches("guide(").count(), 1);
        assert_eq!(message.matches("invalid_input:").count(), 1);
        assert!(!bad.to_string().contains("来源记录不存在"));
    }
    single.as_object_mut().unwrap().remove("source_type");
    assert!(
        client
            .raw("preflight", single.clone())
            .await
            .to_string()
            .contains("source_type")
    );
    single["source_type"] = json!("http_pdf");
    let bad = client.raw("preflight", single.clone()).await;
    assert!(
        bad.to_string().contains("source_id: 来源记录不存在"),
        "{bad}"
    );
    assert!(bad.to_string().contains("material_sources"));
    let confirm = |p: &Value, key: &str| json!({"preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],"operation_key":key,"confirmation_source":"ai_relay"});
    let registration = client.call("prepare", json!({"kind":"material_sources","payload":{"subject_id":"s","sources":[{"source_uri":slides,"title":"L12 Slides"},{"source_uri":video,"title":"L12 Subtitle"}]}})).await;
    assert_eq!(client.call("inspect", lookup("s", slides)).await, json!([]));
    let mut forbidden = confirm(&registration, "forbidden-register");
    forbidden["confirmation_source"] = json!("cli_local");
    assert!(
        client
            .raw("confirm", forbidden)
            .await
            .to_string()
            .contains("MCP forbids cli_local")
    );
    client
        .call("confirm", confirm(&registration, "register-l12"))
        .await;
    let rows = client.call("inspect", lookup("s", slides)).await;
    let slides_id = rows[0]["id"].clone();
    assert!(rows[0]["latest_allowed_revision"].is_null());
    let video_id = client.call("inspect", lookup("course", video)).await[0]["id"].clone();
    evidence::create_subject(
        &mut c,
        root,
        &Subject {
            id: "other".into(),
            kind: SubjectKind::Course,
            title: "Other".into(),
            slug: "s".into(),
        },
    )?;
    let other = client.call("prepare", json!({"kind":"material_sources","payload":{"subject_id":"other","sources":[{"source_uri":slides,"title":"Other slides"}]}})).await;
    client
        .call("confirm", confirm(&other, "register-other"))
        .await;
    let other_rows = client.call("inspect", lookup("other", slides)).await;
    assert_eq!(other_rows.as_array().unwrap().len(), 1);
    assert_ne!(other_rows[0]["id"], slides_id);
    // s 同时是第一门课的 ID 和第二门课的 slug。两课均已登记相同 URL。
    let ambiguous = client.raw("inspect", lookup("s", slides)).await;
    assert!(
        ambiguous
            .to_string()
            .contains("ambiguous subject identifier")
    );
    assert_eq!(
        client
            .call("inspect", lookup("course", slides))
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let no_subject = client
        .raw("inspect", json!({"kind":"source","source_uri":slides}))
        .await;
    assert!(no_subject.to_string().contains("必须同时传 subject"));
    let detail = client
        .call("inspect", json!({"kind":"source","id":slides_id}))
        .await;
    assert_eq!(detail["subject_id"], "s");
    let mut batch = json!({"items":[{"source_id":slides_id,"source_type":"http_pdf","target":slides},{"source_id":video_id,"source_type":"yt_dlp_subtitle","target":video,"subtitle_language":"en-US,en"}],"limits":{"max_bytes":41943040,"max_items":2},"timeout_seconds":240});
    let success = client.call("preflight", batch.clone()).await;
    assert!(success["plan_digest"].is_string());
    assert_eq!(success, client.call("preflight", batch.clone()).await);
    let mut legacy = batch.clone();
    legacy["source_type"] = json!("");
    legacy["source_id"] = json!("");
    legacy["selection"] = json!([]);
    assert_eq!(success, client.call("preflight", legacy).await);
    for field in ["source_type", "source_id", "target"] {
        let mut missing = batch.clone();
        missing["items"][1].as_object_mut().unwrap().remove(field);
        let error = client.raw("preflight", missing).await;
        assert!(error.to_string().contains("items[1]"), "{error}");
        assert!(error.to_string().contains(field), "{error}");
        assert!(error.to_string().contains("guide"), "{error}");
    }
    for query in [
        json!({"kind":"source","id":slides_id,"subject":"s"}),
        json!({"kind":"jobs","subject":"s"}),
    ] {
        assert!(
            client
                .raw("inspect", query)
                .await
                .to_string()
                .contains("互斥")
        );
    }
    let mut mixed = batch.clone();
    mixed["selection"] = json!([slides]);
    assert!(
        client
            .raw("preflight", mixed)
            .await
            .to_string()
            .contains("preflight.mode")
    );
    batch["limits"]["max_items"] = json!(1);
    assert!(
        client
            .raw("preflight", batch.clone())
            .await
            .to_string()
            .contains("limits.max_items")
    );
    batch["limits"]["max_items"] = json!(2);
    batch["items"][1]["source_type"] = json!("web");
    let error = client.raw("preflight", batch.clone()).await;
    assert!(error.to_string().contains("items[1]"));
    assert!(error.to_string().contains("yt_dlp_subtitle"));
    batch["items"][1]["source_type"] = json!("yt_dlp_subtitle");
    batch["items"][1]["source_id"] = json!("www.youtube.com");
    let error = client.raw("preflight", batch.clone()).await;
    assert!(error.to_string().contains("items[1]"));
    assert!(error.to_string().contains("来源记录不存在"));
    batch["items"][1]["source_id"] = video_id;
    batch["items"][1]["target"] = json!("https://www.youtube.com/watch?v=wrong");
    let error = client.raw("preflight", batch.clone()).await;
    assert!(error.to_string().contains("items[1]"));
    assert!(error.to_string().contains("target does not match"));
    batch["items"][1]["target"] = json!("https://www.youtube.com/watch?v=secret&token=sensitive");
    assert!(
        !client
            .raw("preflight", batch)
            .await
            .to_string()
            .contains("sensitive")
    );
    // 旧的单条成功路径与持久化计划可继续使用；不启动外网下载。
    single["source_id"] = slides_id.clone();
    single["limits"]["max_items"] = json!(1);
    let old = client.call("preflight", single).await;
    let body: String = c.query_row(
        "SELECT body FROM acquisition_plans WHERE digest=?1",
        [old["plan_digest"].as_str().unwrap()],
        |r| r.get(0),
    )?;
    let _: a::Plan = serde_json::from_str(&body)?;
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM acquisition_jobs", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    // 本地夹具通过真实 MCP 采集、完整预览、确认和关联；跨主题关联仍拒绝。
    let files = isolated_dir()?;
    let local = files.path().join("notes.txt");
    std::fs::write(&local, "L12 isolated fixture")?;
    let local_plan = client.call("preflight", json!({"source_id":slides_id,"source_type":"local_import","selection":[local],"limits":{"max_bytes":1000,"max_items":1}})).await;
    let started = client
        .call(
            "acquisition",
            json!({"action":"start","plan_digest":local_plan["plan_digest"]}),
        )
        .await;
    let done = await_job(&c, started["id"].as_str().unwrap()).await;
    let checked = client
        .call("inspect", json!({"kind":"jobs","id":started["id"]}))
        .await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(checked["succeeded_count"], 1);
    let candidate = done["candidates"][0]["candidate_id"].clone();
    evidence::create_task(
        &mut c,
        &Task {
            id: "other-task".into(),
            subject_id: "other".into(),
            local_key: "l12".into(),
            title: "Other".into(),
        },
    )?;
    for (id, task, help) in [
        (candidate.clone(), "other-task", "overview("),
        (candidate.clone(), "unknown", "overview("),
        (json!("unknown"), "t", "acquisition("),
    ] {
        let error = client
            .raw(
                "prepare",
                json!({"kind":"material_attach","payload":{"candidate_id":id,"task_id":task}}),
            )
            .await;
        let message = error["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            message.starts_with("not_found: attachment items[0]"),
            "{message}"
        );
        assert!(message.contains(help), "{message}");
    }
    c.execute(
        "UPDATE tasks SET title='FA25 Lecture 12',local_key='011-fa25-lecture-12' WHERE id='t'",
        [],
    )?;
    evidence::create_task(
        &mut c,
        &Task {
            id: "similar".into(),
            subject_id: "s".into(),
            local_key: "012-fa25-lecture-12-extra".into(),
            title: "FA25 Lecture 12 extra".into(),
        },
    )?;
    c.execute(
        "UPDATE tasks SET local_key='011-fa25-lecture-12' WHERE id='other-task'",
        [],
    )?;
    for query in [
        json!({"view":"tasks","subject":"course","filter":"Lecture 12"}),
        json!({"view":"tasks","filter":"fa25 lecture 12"}),
    ] {
        let found = client.call("overview", query).await;
        assert_eq!(found.as_array().unwrap().len(), 2);
        assert_eq!(found[0]["subject_id"], "s");
    }
    for filter in ["%", "_"] {
        assert!(
            client
                .call("overview", json!({"view":"tasks","filter":filter}))
                .await
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    for args in [
        json!({"subject":null,"task_key":null}),
        json!({"subject":"course"}),
        json!({"task_key":"011-fa25-lecture-12"}),
        json!({"subject":"course","task_key":""}),
        json!({"subject":"course","task_key":"wrong"}),
        json!({"subject":"course","task_key":"011-fa25-lecture-12","ref":"t"}),
    ] {
        let mut args = args;
        args["kind"] = json!("material");
        args["action"] = json!("list");
        assert_eq!(
            client.raw("documents", args).await["result"]["isError"],
            true
        );
    }
    for fields in [
        json!({"subject":null,"task_key":null}),
        json!({"subject":"s","task_key":"011-fa25-lecture-12"}),
        json!({"subject":"course"}),
        json!({"subject":"other","task_key":"011-fa25-lecture-12"}),
        json!({"subject":"course","task_key":"011-fa25-lecture-12","task_id":"t"}),
    ] {
        let mut fields = fields;
        fields["candidate_id"] = candidate.clone();
        assert_eq!(
            client
                .raw(
                    "prepare",
                    json!({"kind":"material_attach","payload":fields})
                )
                .await["result"]["isError"],
            true
        );
    }
    let selector =
        json!({"candidate_id":candidate,"subject":"course","task_key":"011-fa25-lecture-12"});
    // 已转正的课程级候选随后补挂任务，不能重新采集或新增版本。
    let course_only = client
        .call(
            "prepare",
            json!({"kind":"material_attach","payload":{"candidate_id":candidate}}),
        )
        .await;
    client
        .call("confirm", confirm(&course_only, "course-only"))
        .await;
    let duplicate=client.raw("prepare",json!({"kind":"material_attach","payload":{"items":[selector,{"candidate_id":candidate,"task_id":"t"}]}})).await;
    assert!(duplicate.to_string().contains("duplicate attachment"));
    let drift = client
        .call(
            "prepare",
            json!({"kind":"material_attach","payload":selector}),
        )
        .await;
    c.execute("UPDATE tasks SET local_key='changed' WHERE id='t'", [])?;
    assert_eq!(
        client.raw("confirm", confirm(&drift, "drift")).await["result"]["isError"],
        true
    );
    c.execute(
        "UPDATE tasks SET local_key='011-fa25-lecture-12' WHERE id='similar'",
        [],
    )?;
    assert!(
        client
            .raw("confirm", confirm(&drift, "drift-rebound"))
            .await
            .to_string()
            .contains("base_hash_mismatch")
    );
    c.execute(
        "UPDATE tasks SET local_key='012-fa25-lecture-12-extra' WHERE id='similar'",
        [],
    )?;
    c.execute(
        "UPDATE tasks SET local_key='011-fa25-lecture-12' WHERE id='t'",
        [],
    )?;
    let attach = client
        .call(
            "prepare",
            json!({"kind":"material_attach","payload":selector}),
        )
        .await;
    let details: Value = serde_json::from_str(
        attach["rendered"]
            .as_str()
            .unwrap()
            .split_once('\n')
            .unwrap()
            .1,
    )?;
    let item = &details["items"][0];
    assert_eq!(item["task"]["id"], "t");
    assert_eq!(item["action"], "reuse_existing_rev");
    assert_eq!(item["subject_id"], "s");
    assert_eq!(item["original_sha"], checked["candidates"][0]["sha"]);
    assert!(item.get("text_sha").is_some());
    assert!(
        client
            .call(
                "documents",
                json!({"kind":"material","action":"list","ref":"t"})
            )
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
    client
        .call("confirm", confirm(&attach, "attach-fixture"))
        .await;
    assert_eq!(
        client
            .call(
                "documents",
                json!({"kind":"material","action":"list","ref":"t"})
            )
            .await[0]["id"],
        slides_id
    );
    assert_eq!(
        client.call("inspect", lookup("course", slides)).await[0]["latest_allowed_revision"],
        1
    );
    let similar = json!({"kind":"material","action":"list","ref":"similar"});
    assert_eq!(client.call("documents", similar.clone()).await, json!([]));
    let reused = client
        .call(
            "prepare",
            json!({"kind":"material_attach","payload":{"items":[
                {"candidate_id":candidate,"task_id":"t"},
                {"candidate_id":candidate,"subject":"course","task_key":"012-fa25-lecture-12-extra"}
            ]}}),
        )
        .await;
    assert!(
        reused["rendered"]
            .as_str()
            .unwrap()
            .contains("reuse_existing_rev")
    );
    client.call("confirm", confirm(&reused, "relink-key")).await;
    let linked = client.call("documents", similar).await;
    assert_eq!(linked.as_array().unwrap().len(), 1);
    assert_eq!(linked[0]["id"], slides_id);
    assert_eq!(
        client.call("inspect", lookup("course", slides)).await[0]["latest_allowed_revision"],
        1
    );
    assert_eq!(
        client
            .call(
                "documents",
                json!({"kind":"material","action":"list","ref":"other-task"})
            )
            .await,
        json!([])
    );
    assert_eq!(client.call("documents",json!({"kind":"material","action":"list","subject":"course","task_key":"011-fa25-lecture-12"})).await[0]["id"],slides_id);
    let check = client
        .call("documents", json!({"kind":"material","action":"check"}))
        .await;
    assert_eq!(check[0]["status"], "ready", "{check}");
    client
        .call(
            "session",
            json!({"action":"start","activity_id":"blocked","task_id":"t"}),
        )
        .await;
    client.call("session",json!({"action":"freeze","activity_id":"blocked","questions":[{"prompt":"Q","rubric":"R"}]})).await;
    client
        .call(
            "session",
            json!({"action":"phase","activity_id":"blocked","phase":"collect"}),
        )
        .await;
    for paused in [false, true] {
        if paused {
            client
                .call("session", json!({"action":"pause","activity_id":"blocked"}))
                .await;
        }
        client.blocked("inspect", lookup("s", slides)).await;
        client
            .blocked("inspect", json!({"kind":"source","id":slides_id}))
            .await;
        client.blocked("prepare",json!({"kind":"material_sources","payload":{"subject_id":"s","sources":[{"source_uri":slides,"title":"Slides"}]}})).await;
        client.call("guide", json!({"topic":"mcp"})).await;
    }
    client.finish().await;
    Ok(())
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
            .env("LA_PDFIUM_DLL", root.join("pdfium.dll"))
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
    #[allow(dead_code)]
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
fn pdf() -> Vec<u8> {
    let stream = "BT /F1 18 Tf 30 140 Td (Slice Five Course Mathematics) Tj ET";
    let objs=["<< /Type /Catalog /Pages 2 0 R >>".to_owned(),"<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".into(),"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(),"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),format!("<< /Length {} >>\nstream\n{stream}\nendstream",stream.len()),"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into()];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![];
    for (i, obj) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{obj}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(b"xref\n0 7\n0000000000 65535 f \n");
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes());
    out
}
fn setup_empty(root: &Path) -> rusqlite::Connection {
    let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
    evidence::create_subject(
        &mut c,
        root,
        &Subject {
            id: "s".into(),
            kind: SubjectKind::Course,
            title: "Course".into(),
            slug: "course".into(),
        },
    )
    .unwrap();
    evidence::create_task(
        &mut c,
        &Task {
            id: "t".into(),
            subject_id: "s".into(),
            local_key: "l".into(),
            title: "lesson".into(),
        },
    )
    .unwrap();
    c
}

fn setup(root: &Path) -> rusqlite::Connection {
    let c = setup_empty(root);
    c.execute(
        "INSERT INTO materials VALUES('source','s','course:source','Course source')",
        [],
    )
    .unwrap();
    c
}
fn bind_fixture(c: &rusqlite::Connection, p: &mut a::Plan) {
    p.source_id = objects::sha(p.selection[0].as_bytes());
    c.execute(
        "INSERT OR IGNORE INTO materials VALUES(?1,'s',?2,'Course source')",
        rusqlite::params![p.source_id, p.selection[0]],
    )
    .unwrap();
}
async fn await_job(c: &rusqlite::Connection, id: &str) -> Value {
    for _ in 0..300 {
        let v = a::job(c, id).unwrap();
        if ["succeeded", "failed", "cancelled"].contains(&v["state"].as_str().unwrap()) {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("job timeout")
}
fn promote(c: &mut rusqlite::Connection, root: &Path, id: &str, key: &str) -> String {
    let p = a::prepare(
        c,
        root,
        &a::MaterialAttach {
            subject: None,
            task_key: None,
            candidate_id: id.into(),
            task_id: None,
        },
    )
    .unwrap();
    assert!(p.rendered.contains("original_sha"));
    let first = preview::confirm_preview(
        c,
        root,
        &p.preview_id,
        &p.rendered_digest,
        key,
        ConfirmationSource::AiRelay,
    )
    .unwrap();
    assert_eq!(
        first,
        preview::confirm_preview(
            c,
            root,
            &p.preview_id,
            &p.rendered_digest,
            key,
            ConfirmationSource::AiRelay
        )
        .unwrap()
    );
    c.query_row("SELECT m.id FROM materials m JOIN acquisition_candidates v ON v.source_uri=m.source_uri WHERE v.id=?1",[id],|r|r.get(0)).unwrap()
}
async fn register_and_attach_from_empty_material_catalog() {
    let dir = isolated_dir().unwrap();
    let root = dir.path();
    let mut c = setup_empty(root);
    let mut client = Client::open(root).await;
    let source_uri = "https://example.com/lesson.html";
    let sources = json!({"subject_id":"s","sources":[{"source_uri":source_uri,"title":"Lesson"}]});
    let args = json!({"kind":"material_sources","payload":sources});
    let source_preview = client.call("prepare", args.clone()).await;
    let stale = client.call("prepare", args).await;
    assert_eq!(d::list(&c).unwrap(), json!([]));
    let confirm = |p: &Value, key: &str| {
        json!({
            "preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],
            "operation_key":key,"confirmation_source":"ai_relay",
        })
    };
    let source_args = confirm(&source_preview, "register-source");
    let receipt = client.call("confirm", source_args.clone()).await;
    assert_eq!(receipt, client.call("confirm", source_args).await);
    let stale_result = client
        .raw("confirm", confirm(&stale, "register-stale"))
        .await;
    assert!(
        stale_result.to_string().contains("base_hash_mismatch"),
        "{stale_result}"
    );
    let source_id = d::list(&c).unwrap()[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(d::list_task_materials(&c, "t").unwrap(), json!([]));

    let plan = a::Plan {
        items: None,
        source_id: source_id.clone(),
        source_type: "http_html".into(),
        selection: vec![source_uri.into()],
        max_bytes: 65536,
        timeout_seconds: 10,
        subtitle_language: None,
    };
    a::preflight(&mut c, &plan, a::Policy::default()).unwrap();
    let candidate = a::candidate(
        &mut c,
        root,
        &plan,
        None,
        b"<html><body>Lesson</body></html>",
    )
    .unwrap();
    let attach = client
        .call(
            "prepare",
            json!({
                "kind":"material_attach",
                "payload":{"candidate_id":candidate["candidate_id"],"task_id":"t"},
            }),
        )
        .await;
    assert!(attach["rendered"].as_str().unwrap().contains("local_key"));
    let invalid = client
        .raw(
            "prepare",
            json!({
                "kind":"material_attach",
                "payload":{"candidate_id":candidate["candidate_id"],"task_id":"unknown-task"},
            }),
        )
        .await;
    assert!(invalid.to_string().contains("not_found"), "{invalid}");
    client
        .call("confirm", confirm(&attach, "attach-to-task"))
        .await;
    let list = client
        .call(
            "documents",
            json!({"kind":"material","action":"list","ref":"t"}),
        )
        .await;
    assert_eq!(list[0]["id"], source_id);
    assert_eq!(list[0]["revision"], 1);
    assert_eq!(list[0]["locator"], "all");
    client.finish().await;
}

#[test]
#[ignore = "requires LA_TEST_PDFIUM_DLL; run with --ignored"]
fn complete_isolated_multimodal_workflow() -> anyhow::Result<()> {
    let dir = isolated_dir()?;
    let root = dir.path();
    let source = std::env::var_os("LA_TEST_PDFIUM_DLL")
        .ok_or_else(|| anyhow::anyhow!("set LA_TEST_PDFIUM_DLL to a Pdfium shared library"))?;
    std::fs::copy(source, root.join("pdfium.dll"))?;
    // 此集成流程显式选跑；在创建运行时前配置 PDFium。
    unsafe {
        std::env::set_var("LA_PDFIUM_DLL", root.join("pdfium.dll"));
    }
    let mut c = setup(root);
    let pdf = pdf();
    assert_eq!(d::validate(&pdf)?.page_count, Some(2));
    assert!(d::validate(b"%PDF-corrupt").is_err());
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        32,
        24,
        image::Rgb([12, 30, 80]),
    ));
    let mut png = Cursor::new(vec![]);
    img.write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();
    let mut jpg = Cursor::new(vec![]);
    img.write_to(&mut jpg, image::ImageFormat::Jpeg)?;
    let jpg = jpg.into_inner();
    assert_eq!(d::validate(&png)?.width, Some(32));
    assert_eq!(d::validate(&jpg)?.mime, "image/jpeg");
    assert!(d::validate(&png[..40]).is_err());
    evidence::create_activity(
        &mut c,
        &Activity {
            id: "act".into(),
            task_id: "t".into(),
            kind: "study".into(),
            phase: "collect".into(),
        },
    )?;
    evidence::record_first_answer(
        &mut c,
        &Attempt {
            id: "answer".into(),
            activity_id: "act".into(),
            question: Question {
                id: "q".into(),
                prompt: "solve".into(),
                rubric: "secret".into(),
                variation: None,
                item_id: None,
            },
            initial_text: "first".into(),
            independence: Independence::Unassisted,
            seenness: Seenness::Unseen,
            hints: Some(0),
            help_detail: None,
        },
    )?;
    for (name, bytes) in [
        ("answer.png", png.clone()),
        ("answer.pdf", pdf.clone()),
        ("answer.jpg", jpg.clone()),
    ] {
        let path = root.join(name);
        std::fs::write(&path, bytes)?;
        let input = d::Attachment {
            attempt_id: "answer".into(),
            path: path.to_string_lossy().into(),
        };
        let receipt = d::attach_submission_file(&mut c, root, &input, Some(name))?;
        assert_eq!(
            receipt,
            d::attach_submission_file(&mut c, root, &input, Some(name))?
        );
        assert!(objects::read(root, receipt["sha"].as_str().unwrap()).is_ok());
    }
    assert_eq!(
        c.query_row(
            "SELECT width FROM submission_files WHERE ordinal=0",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        32
    );
    assert_eq!(
        c.query_row(
            "SELECT page_count FROM submission_files WHERE ordinal=1",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    assert!(d::read_local(&root.join("../bad")).is_err());
    assert!(d::read_local(Path::new(r"\\localhost\share\bad")).is_err());
    #[cfg(windows)]
    {
        let outside = isolated_dir()?;
        let linked = outside.path().join("current");
        let output = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&linked)
            .arg(root)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(d::read_local(&linked.join("answer.png"))?, png);
        for target in [
            linked.join("answer.png"),
            linked.join("db/learning.sqlite3"),
            root.join("answer.png"),
        ] {
            let plan = serde_json::from_value(
                json!({"source_id":"source","selection":[target],"source_type":"local_import","max_bytes":1000,"timeout_seconds":5}),
            )?;
            assert!(
                a::preflight(&mut c, &plan, Default::default())
                    .unwrap_err()
                    .to_string()
                    .contains("instance path forbidden")
            );
        }
        assert!(d::safe_file(&linked.join("answer.png")).is_err());
        assert!(db::reject_reparse(&linked.join("tmp")).is_err());
        std::fs::remove_dir(linked)?;
        std::fs::create_dir_all(root.join("tmp"))?;
        let internal = root.join("tmp").join("current");
        let output = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&internal)
            .arg(root)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(d::read_local(&internal.join("answer.png")).is_err());
        std::fs::remove_dir(internal)?;
    }
    c.execute("UPDATE activities SET phase='review' WHERE id='act'", [])?;
    let attach = d::Attachment {
        attempt_id: "answer".into(),
        path: root.join("answer.png").to_string_lossy().into(),
    };
    assert!(d::attach_submission_file(&mut c, root, &attach, None).is_err());
    assert!(c.execute("INSERT INTO submission_files(attempt_id,ordinal,sha,mime,original_name) SELECT 'answer',4,sha,mime,'later' FROM submission_files LIMIT 1",[]).is_err());
    assert!(
        c.execute("UPDATE submission_files SET original_name='changed'", [])
            .is_err()
    );
    assert!(c.execute("DELETE FROM submission_files", []).is_err());
    c.execute("INSERT INTO grading_revisions VALUES('answer',1,'voided','withdrawn','original','original','human',0)",[])?;
    c.execute("UPDATE activities SET phase='collect' WHERE id='act'", [])?;
    assert!(d::attach_submission_file(&mut c, root, &attach, None).is_err());
    assert!(c.execute("INSERT INTO submission_files(attempt_id,ordinal,sha,mime,original_name) SELECT 'answer',5,sha,mime,'graded' FROM submission_files LIMIT 1",[]).is_err());
    c.execute("UPDATE activities SET phase='review' WHERE id='act'", [])?;
    // P2-6 回归：直接读取已挂载的 PNG 与 JPEG 作答原件
    let sub_png = d::read(
        &c,
        root,
        "submission",
        "answer:0",
        "image",
        None,
        1,
        1,
        1600,
    )?;
    assert_eq!(sub_png["mime"], "image/png");
    assert_eq!(sub_png["width"], 32);
    assert_eq!(sub_png["height"], 24);
    assert_eq!(
        base64::engine::general_purpose::STANDARD.decode(sub_png["data"].as_str().unwrap())?,
        png
    );
    let sub_jpg = d::read(
        &c,
        root,
        "submission",
        "answer:2",
        "image",
        None,
        1,
        1,
        1600,
    )?;
    for v in [&sub_jpg, &sub_png] {
        let path = Path::new(v["rendered_path"].as_str().unwrap());
        assert!(path.is_absolute() && path.starts_with(root.join(".cache/rendered")));
        assert_eq!(
            image::guess_format(&std::fs::read(path)?)?,
            image::ImageFormat::Png
        );
        assert!(
            v["markdown_image"]
                .as_str()
                .unwrap()
                .starts_with("![资料第1页](file:///")
        );
    }
    let report = learning_assistant::review::doctor(root)?;
    for key in ["temporary_files", "unowned_object_entries"] {
        assert_eq!(report[key], json!([]));
    }
    learning_assistant::backup::backup_tick(root, true, false)?;
    learning_assistant::backup::backup_verify(root, None, true)?;
    assert_eq!(sub_jpg["mime"], "image/jpeg");
    assert_eq!(sub_jpg["width"], 32);
    assert_eq!(sub_jpg["height"], 24);
    assert_eq!(
        base64::engine::general_purpose::STANDARD.decode(sub_jpg["data"].as_str().unwrap())?,
        jpg
    );
    // P1-6 回归：直接调用 acquisition::confirm() 的事务内幂等重放与异参冲突检查
    let direct_plan = a::Plan {
        items: None,
        source_id: "source".into(),
        source_type: "local_import".into(),
        selection: vec![root.join("direct.txt").to_string_lossy().into()],
        max_bytes: 4096,
        timeout_seconds: 5,
        subtitle_language: None,
    };
    let direct_cand = a::candidate(&mut c, root, &direct_plan, None, b"direct confirm payload")?;
    let direct_prev = a::prepare(
        &mut c,
        root,
        &a::MaterialAttach {
            subject: None,
            task_key: None,
            candidate_id: direct_cand["candidate_id"].as_str().unwrap().into(),
            task_id: None,
        },
    )?;
    let r1 = a::confirm(
        &mut c,
        root,
        &direct_prev.preview_id,
        &direct_prev.rendered_digest,
        "direct-acquire-key",
        ConfirmationSource::AiRelay,
    )?;
    let r2 = a::confirm(
        &mut c,
        root,
        &direct_prev.preview_id,
        &direct_prev.rendered_digest,
        "direct-acquire-key",
        ConfirmationSource::AiRelay,
    )?;
    assert_eq!(r1, r2);
    assert!(matches!(
        a::confirm(
            &mut c,
            root,
            &direct_prev.preview_id,
            "different-digest",
            "direct-acquire-key",
            ConfirmationSource::AiRelay,
        ),
        Err(Error::IdempotencyConflict)
    ));
    let stub_source = root.join("subtitle_stub.rs");
    let stub_bin = root.join("subtitle_stub.exe");
    std::fs::write(
        &stub_source,
        r##"use std::{time::Duration,process::Command,path::PathBuf};fn main(){let args:Vec<_>=std::env::args().collect();if args.get(1).is_some_and(|a|a=="child"){std::thread::sleep(Duration::from_secs(60));return;}assert!(args.windows(2).any(|w|w[0]=="--proxy"&&w[1].is_empty()),"missing --proxy empty arg: {args:?}");assert!(std::env::var_os("HTTP_PROXY").is_none()&&std::env::var_os("HTTPS_PROXY").is_none()&&std::env::var_os("ALL_PROXY").is_none(),"proxy env leaked");
let url=args.last().unwrap();
if args.iter().any(|a|a=="--flat-playlist"){
 assert!(args.iter().any(|a|a=="--dump-single-json"));
 if url.ends_with("/one"){println!("{}",r#"{"id":"foo","title":"one","webpage_url":"https://example.org/one"}"#);}
 else{println!("{}",r#"{"title":"test","entries":[{"id":"a","title":"First","url":"https://example.org/a"},{"id":"b","title":"Second","url":"https://example.org/b"}]}"#);}
 return;
}
let manual=args.iter().any(|a|a=="--write-subs");
assert_ne!(manual,args.iter().any(|a|a=="--write-auto-subs"));
let lang=&args.windows(2).find(|w|w[0]=="--sub-langs").unwrap()[1];
if url.ends_with("/rate"){eprintln!("HTTP Error 429: Too Many Requests");std::process::exit(7);}
if url.ends_with("/fail"){eprintln!("secret{}end of diagnostic","x".repeat(600));std::process::exit(8);}
if url.ends_with("/subtitle"){assert!(manual);assert_eq!(lang,"^en-US$");}
if url.ends_with("/selected-track"){assert!(args.windows(2).any(|w|w[0]=="--sub-langs"&&w[1]=="^en-US$"));assert!(args.windows(2).any(|w|w[0]=="--sub-format"&&w[1]=="vtt"));}let output=args.windows(2).find(|w|w[0]=="--output").unwrap()[1].clone();let dir=PathBuf::from(&output).parent().unwrap().to_path_buf();
if url.ends_with("/fallback")||url.ends_with("/priority"){
 let path=dir.join("calls");
 let prior=std::fs::read_to_string(&path).unwrap_or_default();
 let seq=format!("{}{}{}",prior,if manual{"M"}else{"A"},lang);
 std::fs::write(path,&seq).unwrap();
 if manual && (lang=="^en-US$"||url.ends_with("/fallback")){return;}
 assert_eq!(seq,if url.ends_with("/fallback"){"M^en-US$M^en$A^en-US$"}else{"M^en-US$M^en$"});
}
if args.last().unwrap().contains("hang"){let child=Command::new(std::env::current_exe().unwrap()).arg("child").spawn().unwrap();std::fs::write(dir.join("child.pid"),child.id().to_string()).unwrap();std::thread::sleep(Duration::from_secs(60));}else{std::fs::write(dir.join("lecture.en.vtt"),"WEBVTT\n\n00:00:01.000 --> 00:00:03.000\n<b>Induction lecture</b>\n").unwrap();}}"##,
    )?;
    let compile = std::process::Command::new("rustc")
        .arg(&stub_source)
        .arg("-o")
        .arg(&stub_bin)
        .output()?;
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    unsafe {
        std::env::set_var("LA_YTDLP_BIN", &stub_bin);
        std::env::set_var("HTTP_PROXY", "http://127.0.0.1:1");
        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:1");
        std::env::set_var("ALL_PROXY", "http://127.0.0.1:1");
    }
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(register_and_attach_from_empty_material_catalog());
    rt.block_on(async {
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();let pdf2=pdf.clone();
        let server=tokio::spawn(async move {loop {let (mut socket,_)=listener.accept().await.unwrap();let pdf=pdf2.clone();tokio::spawn(async move {let mut req=[0;2048];let n=socket.read(&mut req).await.unwrap();let req=String::from_utf8_lossy(&req[..n]);let body=if req.contains("/pdf"){pdf}else if req.contains("/large"){vec![b'x';8192]}else{format!("<html><head><title>Mathematics course</title><script>EVILSCRIPT</script></head><body><nav>NAVNOISE</nav><article><h1>Proof methods</h1><p>{}</p></article></body></html>","Course mathematics proof and induction. This lesson explains a useful theorem and the proof in detail. ".repeat(30)).into_bytes()};socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").await.unwrap();let _=socket.write_all(&body).await;});}});
        let policy=a::Policy::allow_loopback_for_test();
        let mut html_id=String::new();let mut pdf_id=String::new();
        for (kind,route) in [("http_html","html"),("http_pdf","pdf"),("http_html","large")] {
            let mut p=a::Plan{items:None,source_id:"source".into(),source_type:kind.into(),selection:vec![format!("http://{addr}/{route}")],max_bytes:if route=="large"{1024}else{16384},timeout_seconds:5,subtitle_language:None};
            assert!(a::preflight(&mut c,&p,a::Policy::default()).is_err());let mut bad=p.clone();bad.selection=vec!["file:///C:/secrets".into()];assert!(a::preflight(&mut c,&bad,policy).is_err());
            bind_fixture(&c,&mut p);
            let plan=a::preflight(&mut c,&p,policy).unwrap();assert_eq!(plan,a::preflight(&mut c,&p,policy).unwrap());
            let j=a::action(&mut c,root,"start",plan["plan_digest"].as_str(),None,policy).unwrap();let job=await_job(&c,j["id"].as_str().unwrap()).await;
            if route=="large" {
                assert_eq!(job["state"],"failed");assert!(job["error"].as_str().unwrap().contains("byte budget exceeded"));
                for retry in 1..=3 {let j=a::action(&mut c,root,"retry",None,job["id"].as_str(),policy).unwrap();let retried=await_job(&c,j["id"].as_str().unwrap()).await;assert_eq!(retried["state"],"failed");assert_eq!(retried["retries"],retry);}
                assert!(a::action(&mut c,root,"retry",None,job["id"].as_str(),policy).is_err());
                continue;
            }
            assert_eq!(job["state"],"succeeded", "{job}");let candidate=job["candidates"][0]["candidate_id"].as_str().unwrap();assert_eq!(c.query_row("SELECT count(*) FROM material_versions WHERE original_sha=(SELECT original_sha FROM acquisition_candidates WHERE id=?1)",[candidate],|r|r.get::<_,i64>(0)).unwrap(),0);
            let mid=promote(&mut c,root,candidate,route);if route=="html"{html_id=mid;}else{pdf_id=mid;}
        }
        assert_eq!(d::check(&c,root).unwrap()[0]["status"],"ready");
        let hash:String=c.query_row("SELECT original_sha FROM material_versions WHERE material_id=?1",[&html_id],|r|r.get(0)).unwrap();
        let path=root.join("objects").join(&hash[..2]).join(&hash);let original=std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();assert!(d::check(&c,root).unwrap().as_array().unwrap().iter().any(|v|v["status"]=="missing"));
        std::fs::write(&path,b"tampered").unwrap();assert!(d::check(&c,root).unwrap().as_array().unwrap().iter().any(|v|v["status"]=="corrupt"));std::fs::write(&path,original).unwrap();
        let html=d::read(&c,root,"material",&html_id,"text",None,1,1,800).unwrap();assert!(html.to_string().contains("Course mathematics"));assert!(!html.to_string().contains("EVILSCRIPT"));assert!(!html.to_string().contains("NAVNOISE"));
        let mut client=Client::open(root).await;
        let text=client.call("documents",json!({"kind":"material","action":"read","ref":pdf_id,"mode":"text","page_start":1,"page_end":2})).await;assert!(text["text"].as_str().unwrap().contains("Slice Five"));assert_eq!(text["page_count"],2);
        let image=client.raw("documents",json!({"kind":"material","action":"read","ref":pdf_id,"mode":"image","page":2})).await;let content=&image["result"]["content"][1];assert_eq!(content["type"],"image");let bytes=base64::engine::general_purpose::STANDARD.decode(content["data"].as_str().unwrap()).unwrap();let img=image::load_from_memory(&bytes).unwrap().to_rgb8();assert_eq!(img.dimensions(),(1600,800));assert!(img.pixels().any(|p|p.0.iter().any(|c|*c<100)));
        let pdf_meta:Value=serde_json::from_str(image["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(pdf_meta["rendered_path"].as_str().unwrap()).unwrap(),bytes);
        assert!(pdf_meta["markdown_image"].as_str().unwrap().contains("_p2_d1600.png)"));
        // P2-6 回归：MCP documents(kind="submission", mode="image") 透传 PNG 与 JPEG mime 且解码一致
        for (sub_ref, expected_mime, expected_bytes) in [("answer:0", "image/png", &png), ("answer:2", "image/jpeg", &jpg)] {
            let resp = client.raw("documents", json!({"kind":"submission","action":"read","ref":sub_ref,"mode":"image"})).await;
            assert!(resp.get("error").is_none(), "{resp}");
            assert_ne!(resp["result"]["isError"], true, "{resp}");
            let meta: Value = serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(meta["mime"], expected_mime);
            assert_eq!(meta["width"], 32);
            assert_eq!(meta["height"], 24);
            let block = &resp["result"]["content"][1];
            assert_eq!(block["type"], "image");
            assert_eq!(block["mimeType"], expected_mime);
            let decoded = base64::engine::general_purpose::STANDARD.decode(block["data"].as_str().unwrap()).unwrap();
            assert_eq!(decoded, *expected_bytes);
        }
        c.execute("UPDATE activities SET phase='collect' WHERE id='act'",[]).unwrap();
        for id in [&html_id,&pdf_id]{for mode in ["text","image"]{client.blocked("documents",json!({"kind":"material","action":"read","ref":id,"mode":mode})).await;let out=std::process::Command::new(env!("CARGO_BIN_EXE_learning-assistant")).args(["--root",root.to_str().unwrap(),"docs","read",id,"--mode",mode]).output().unwrap();assert!(!out.status.success());assert!(String::from_utf8_lossy(&out.stderr).contains("SpoilerBlocked"));}}
        c.execute("UPDATE activities SET phase='review' WHERE id='act'",[]).unwrap();client.call("documents",json!({"kind":"material","action":"read","ref":html_id})).await;client.finish().await;
        for mode in ["subtitle","hang-timeout","hang-cancel"] {
            let mut p=a::Plan{items:None,source_id:"source".into(),source_type:"yt_dlp_subtitle".into(),selection:vec![format!("http://{addr}/{mode}")],max_bytes:16384,timeout_seconds:if mode=="hang-timeout"{1}else{10},subtitle_language:None};
            bind_fixture(&c,&mut p);
            let plan=a::preflight(&mut c,&p,policy).unwrap();let j=a::action(&mut c,root,"start",plan["plan_digest"].as_str(),None,policy).unwrap();let id=j["id"].as_str().unwrap();
            if mode=="subtitle" {let done=await_job(&c,id).await;assert_eq!(done["state"],"succeeded","{done}");let mid=promote(&mut c,root,done["candidates"][0]["candidate_id"].as_str().unwrap(),"subtitle");let read=d::read(&c,root,"material",&mid,"text",None,1,1,800).unwrap();assert!(read.to_string().contains("Induction lecture"));assert!(!read.to_string().contains("<b>"));}
            else {
                let pidfile=root.join("tmp").join(format!("acquire-{id}-0")).join("child.pid");
                let mut pid=None;for _ in 0..150 {if let Ok(s)=std::fs::read_to_string(&pidfile){pid=Some(s.parse::<u32>().unwrap());break;}tokio::time::sleep(Duration::from_millis(10)).await;}let pid=pid.expect("stub child started");
                #[cfg(windows)] let handle=unsafe{windows_sys::Win32::System::Threading::OpenProcess(0x00100000,0,pid)};
                #[cfg(windows)] assert!(!handle.is_null());
                if mode=="hang-cancel" {
                    assert_eq!(a::job(&c,id).unwrap()["stale"],false);
                    assert!(a::action(&mut c,root,"retry",None,Some(id),policy).is_err());
                    a::action(&mut c,root,"cancel",None,Some(id),policy).unwrap();}
                let done=await_job(&c,id).await;assert_eq!(done["state"],if mode=="hang-cancel"{"cancelled"}else{"failed"});
                #[cfg(windows)] unsafe {assert_eq!(windows_sys::Win32::System::Threading::WaitForSingleObject(handle,5000),0,"child tree must terminate");windows_sys::Win32::Foundation::CloseHandle(handle);}
            }
        }
        let mut selected_track = a::Plan {items:None,
            source_id: "source".into(),
            source_type: "yt_dlp_subtitle".into(),
            selection: vec![format!("http://{addr}/selected-track")],
            max_bytes: 16384,
            timeout_seconds: 10,
            subtitle_language: Some("en-US".into()),
        };
        for bad in ["en.*","en,,zh","en,zh,fr,de,it,ru,es,en-US,ja"]{
            let mut p=selected_track.clone();p.subtitle_language=Some(bad.into());
            assert!(a::preflight(&mut c,&p,policy).is_err());
        }
        for route in ["priority","fallback","rate","fail"]{
            let mut p=selected_track.clone();p.subtitle_language=Some("en-US,en".into());
            p.selection=vec![format!("http://{addr}/{route}")];
            bind_fixture(&c,&mut p);
            let plan=a::preflight(&mut c,&p,policy).unwrap();
            let j=a::action(&mut c,root,"start",plan["plan_digest"].as_str(),None,policy).unwrap();
            let done=await_job(&c,j["id"].as_str().unwrap()).await;
            match route{
                "rate"=>assert!(done.to_string().contains("rate_limited_429 exit code 7"),"{done}"),
                "fail"=>{let err=done["error"].as_str().unwrap();assert!(err.contains("exit code 8")&&err.contains("end of diagnostic")&&!err.contains("secret"));},
                _=>assert_eq!(done["state"],"succeeded","{done}"),
            }
        }
        let playlist=a::expand_playlist(&format!("http://{addr}/list"),2,5,policy).unwrap();
        assert_eq!(playlist["count"],2);
        assert_eq!(playlist["entries"][1]["video_id"],"b");
        assert_eq!(playlist["entries"][1]["index"],2);
        assert_eq!(a::expand_playlist(&format!("http://{addr}/one"),2,5,policy).unwrap()["count"],1);
        assert!(a::expand_playlist(&format!("http://{addr}/list"),2,5,Default::default()).is_err());
        bind_fixture(&c,&mut selected_track);
        let batch=serde_json::from_value(json!({"items":[{"source_id":selected_track.source_id,"target":selected_track.selection[0],"source_type":"yt_dlp_subtitle","subtitle_language":selected_track.subtitle_language}],"max_bytes":16384,"timeout_seconds":300})).unwrap();
        let digest=a::preflight(&mut c,&batch,policy).unwrap();
        let started=a::action(&mut c,root,"start",digest["plan_digest"].as_str(),None,policy).unwrap();
        let result=await_job(&c,started["id"].as_str().unwrap()).await;
        assert_eq!(result["state"],"succeeded","{result}");
        let selected_digest = a::preflight(&mut c, &selected_track, policy).unwrap();
        let selected_job = a::action(&mut c, root, "start", selected_digest["plan_digest"].as_str(), None, policy).unwrap();
        let selected_done = await_job(&c, selected_job["id"].as_str().unwrap()).await;
        assert_eq!(selected_done["state"], "succeeded", "{selected_done}");
        let selected = &selected_done["candidates"][0];
        assert_eq!(selected["mime"], "text/vtt; charset=utf-8");
        let original = objects::read(root, selected["sha"].as_str().unwrap()).unwrap();
        assert!(original.starts_with(b"WEBVTT"));
        assert!(String::from_utf8(original).unwrap().contains(" --> "));
        // P2-5 回归：yt_dlp_subtitle 在默认策略下拒绝解析到回环地址的目标
        let mut ssrf_plan = a::Plan {items:None,
            source_id: "source".into(),
            source_type: "yt_dlp_subtitle".into(),
            selection: vec![format!("http://{addr}/ssrf-blocked")],
            max_bytes: 16384,
            timeout_seconds: 5,
            subtitle_language: None,
        };
        bind_fixture(&c,&mut ssrf_plan);
        let ssrf_digest = a::preflight(&mut c, &ssrf_plan, policy).unwrap();
        let ssrf_job = a::action(&mut c, root, "start", ssrf_digest["plan_digest"].as_str(), None, a::Policy::default()).unwrap();
        let ssrf_done = await_job(&c, ssrf_job["id"].as_str().unwrap()).await;
        assert_eq!(ssrf_done["state"], "failed", "{ssrf_done}");
        assert!(ssrf_done["error"].as_str().unwrap().contains("SSRF"), "{ssrf_done}");
        server.abort();
    });
    Ok(())
}

#[test]
fn google_links() {
    for (src, kind, target) in [
        (
            "docs.google.com/presentation/d/abc_1/edit?q=3",
            "http_pdf",
            "docs.google.com/presentation/d/abc_1/export/pdf",
        ),
        (
            "docs.google.com/document/d/x/preview",
            "http_text",
            "docs.google.com/document/d/x/export?format=txt",
        ),
        (
            "docs.google.com/document/d/x/",
            "http_html",
            "docs.google.com/document/d/x/export?format=html",
        ),
        (
            "docs.google.com/document/d/x/pub",
            "http_pdf",
            "docs.google.com/document/d/x/export?format=pdf",
        ),
        (
            "drive.google.com/file/d/foo/view",
            "http_pdf",
            "drive.google.com/uc?export=download&id=foo",
        ),
        (
            "drive.google.com/open?id=foo",
            "http_pdf",
            "drive.google.com/uc?export=download&id=foo",
        ),
        (
            "docs.google.com/document/d/x/export?format=html",
            "http_pdf",
            "docs.google.com/document/d/x/export?format=html",
        ),
    ] {
        let src = reqwest::Url::parse(&format!("https://{src}")).unwrap();
        let result = a::google_download_url(&src, kind);
        assert_eq!(result.as_str(), format!("https://{target}"));
        assert_eq!(a::google_download_url(&result, kind), result);
    }
}

#[tokio::test]
async fn bounded_redirects_and_text() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req = [0; 4096];
            let n = socket.read(&mut req).await.unwrap();
            let req = String::from_utf8_lossy(&req[..n]);
            let Some(route) = req.split_whitespace().nth(1) else {
                continue;
            };
            let (status, location, body) = match route {
                "/0" => (200, String::new(), "正文 hello"),
                "/loop" => (302, "http://127.0.0.1:1/".into(), ""),
                "/private" => (302, "http://192.168.1.1/".into(), ""),
                "/file" => (302, "file:///C:/secret".into(), ""),
                "/auth" => (302, "https://accounts.google.com/login".into(), ""),
                "/html" => (200, String::new(), "<html>login</html>"),
                "/fail" => (500, String::new(), "failure"),
                "/login" => (403, String::new(), "ServiceLogin"),
                "/virus" => (200, String::new(), "virus scan"),
                _ => {
                    let count = route[1..].parse::<usize>().unwrap();
                    (
                        [301, 302, 303, 307, 308][(count - 1) % 5],
                        format!("{}", count - 1),
                        "abc",
                    )
                }
            };
            let mime = if matches!(route, "/html" | "/virus") {
                "text/html; charset=utf-8"
            } else {
                "text/plain"
            };
            let response = format!(
                "HTTP/1.1 {status} test\r\nContent-Type: {mime}\r\nLocation: {location}\r\nConnection: close\r\n\r\n{body}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    let temp = isolated_dir()?;
    let root = temp.path();
    let mut c = setup(root);
    let policy = a::Policy::allow_loopback_for_test();
    let mut p = a::Plan {
        items: None,
        source_id: "source".into(),
        source_type: "http_text".into(),
        selection: vec![],
        max_bytes: d::MAX_FILE_BYTES as u64,
        timeout_seconds: 5,
        subtitle_language: None,
    };
    for n in 1..=5 {
        p.selection = vec![format!("http://{addr}/{n}")];
        assert_eq!(a::download(&p, policy).await?, "正文 hello".as_bytes());
    }
    assert!(
        a::preflight(&mut c, &p, policy)
            .unwrap_err()
            .to_string()
            .contains("target does not match")
    );
    let mismatch = serde_json::from_value(
        json!({"items":[{"source_id":"source","target":p.selection[0],"source_type":"http_text"}],"max_bytes":128,"timeout_seconds":5}),
    )?;
    assert!(
        a::preflight(&mut c, &mismatch, policy)
            .unwrap_err()
            .to_string()
            .contains("target does not match")
    );
    bind_fixture(&c, &mut p);
    let plan = a::preflight(&mut c, &p, policy)?;
    let j = a::action(
        &mut c,
        root,
        "start",
        plan["plan_digest"].as_str(),
        None,
        policy,
    )?;
    let done = await_job(&c, j["id"].as_str().unwrap()).await;
    let item = &done["candidates"][0];
    assert_eq!(item["mime"], "text/plain; charset=utf-8");
    let mid = promote(&mut c, root, item["candidate_id"].as_str().unwrap(), "text");
    assert_eq!(
        d::read(&c, root, "material", &mid, "text", Some([1, 4]), 1, 1, 800)?["text"],
        "文 h"
    );
    for data in [&[255u8][..], b"  "] {
        assert!(a::candidate(&mut c, root, &p, None, data).is_err());
    }
    p.max_bytes += 1;
    assert!(a::preflight(&mut c, &p, policy).is_err());
    p.max_bytes = 16;
    assert!(
        a::download(&p, policy)
            .await
            .unwrap_err()
            .to_string()
            .contains("byte budget")
    );
    p.max_bytes = 1024;
    for (route, code) in [
        ("auth", "auth_required"),
        ("html", "auth_required"),
        ("virus", "virus_scan"),
    ] {
        p.selection = vec![format!("http://{addr}/{route}")];
        assert!(
            a::download(&p, policy)
                .await
                .unwrap_err()
                .to_string()
                .contains(code)
        );
    }
    let external = isolated_dir()?;
    let path = external.path().join("large.txt");
    std::fs::write(&path, "four")?;
    p.selection = vec![format!("http://{addr}/fail")];
    bind_fixture(&c, &mut p);
    let batch = serde_json::from_value(json!({"items":[
        {"source_id":p.source_id,"target":p.selection[0],"source_type":"http_text"},
        {"source_id":"source","target":path,"source_type":"local_import"}
    ],"max_bytes":10,"timeout_seconds":300}))?;
    let digest = a::preflight(&mut c, &batch, policy)?;
    let started = a::action(
        &mut c,
        root,
        "start",
        digest["plan_digest"].as_str(),
        None,
        policy,
    )?;
    let failed = await_job(&c, started["id"].as_str().unwrap()).await;
    assert_eq!(failed["succeeded_count"], 0, "{failed}");
    assert!(
        failed.to_string().contains("byte budget exceeded"),
        "{failed}"
    );
    p.source_type = "http_pdf".into();
    for (route, expected) in [
        ("6", "too many redirects"),
        ("private", "SSRF"),
        ("loop", "SSRF"),
        ("file", "HTTP(S)"),
        ("login", "auth_required_use_gdrive_or_browser"),
        ("auth", "auth_required_use_gdrive_or_browser"),
        ("virus", "virus_scan_large_file_use_gdrive_or_browser"),
    ] {
        p.selection = vec![format!("http://{addr}/{route}")];
        let e = a::download(&p, policy).await.unwrap_err().to_string();
        assert!(e.contains(expected), "{route}: {e}");
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn batch_resume_by_index_and_reuse_versions() -> anyhow::Result<()> {
    let temp = isolated_dir()?;
    let root = temp.path();
    let mut c = setup_empty(root);
    let source = |uri: &str| {
        serde_json::from_value::<a::MaterialSources>(
            json!({"subject_id":"s","sources":[{"source_uri":uri,"title":"Notes"}]}),
        )
        .unwrap()
    };
    for uri in [
        "local://",
        "local://a//b",
        "local://../b",
        "local://a b",
        "local://a#b",
        "local://中文",
        "local://a\\b",
    ] {
        assert!(a::prepare_sources(&mut c, root, &source(uri)).is_err());
    }
    let uri = "local://course/notes";
    let preview = a::prepare_sources(&mut c, root, &source(uri))?;
    a::confirm(
        &mut c,
        root,
        &preview.preview_id,
        &preview.rendered_digest,
        "register",
        ConfirmationSource::AiRelay,
    )?;
    let source_id = d::list(&c)?[0]["id"].clone();
    let external = isolated_dir()?;
    let paths = ["a.txt", "b.txt", "c.txt"].map(|n| external.path().join(n));
    let mut items = vec![];
    for path in &paths {
        std::fs::write(path, "notes")?;
        items.push(json!({"source_id":source_id,"target":path,"source_type":"local_import"}));
    }
    let policy = a::Policy::default();
    let plan = |items: Vec<Value>, bytes: u64, timeout: u64| {
        serde_json::from_value::<a::Plan>(
            json!({"items":items,"max_bytes":bytes,"timeout_seconds":timeout}),
        )
        .unwrap()
    };
    for bad in [
        plan(vec![], 1, 1),
        plan(vec![items[0].clone(); 51], 1, 1),
        plan(items.clone(), 268435457, 1),
        plan(items.clone(), 1, 1801),
        plan(
            vec![
                json!({"source_id":source_id,"source_type":"http_pdf","target":"http://127.0.0.1/"}),
            ],
            1,
            1,
        ),
    ] {
        assert!(a::preflight(&mut c, &bad, policy).is_err());
    }
    let mut client = Client::open(root).await;
    let mut args =
        json!({"items":items,"limits":{"max_items":2,"max_bytes":15},"timeout_seconds":1800});
    assert_eq!(
        client.raw("preflight", args.clone()).await["result"]["isError"],
        true
    );
    args["limits"]["max_items"] = json!(3);
    let pre = client.call("preflight", args).await;
    std::fs::remove_file(&paths[1])?;
    let import = a::import(&mut c, root, &plan(items.clone(), 5, 1800))?;
    assert_eq!(import["succeeded_count"], 1);
    assert_eq!(import["failed_count"], 2);
    let started = a::action(
        &mut c,
        root,
        "start",
        pre["plan_digest"].as_str(),
        None,
        policy,
    )?;
    let id = started["id"].as_str().unwrap();
    let failed = await_job(&c, id).await;
    assert_eq!(failed["succeeded_count"], 2);
    let error: Value = serde_json::from_str(failed["error"].as_str().unwrap())?;
    assert_eq!(error["errors"][0]["index"], 1);
    std::fs::remove_file(&paths[0])?;
    std::fs::write(&paths[1], "notes")?;
    a::action(&mut c, root, "retry", None, Some(id), policy)?;
    let done = await_job(&c, id).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert!(done["error"].is_null());
    assert_eq!(done["succeeded_count"], 3);
    assert_eq!(done["candidates"][2], failed["candidates"][1]);
    let rows = done["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            assert_eq!(v["source_uri"], uri);
            json!({"candidate_id":v["candidate_id"],"task_id":"t"})
        })
        .collect::<Vec<_>>();
    for bad in [vec![], vec![rows[0].clone(); 2], vec![rows[0].clone(); 101]] {
        let request = serde_json::from_value(json!({"items":bad}))?;
        assert!(a::prepare_attach(&mut c, root, &request).is_err());
    }
    let args = json!({"kind":"material_attach","payload":{"items":rows}});
    let preview = client.call("prepare", args.clone()).await;
    let stale = client.call("prepare", args.clone()).await;
    assert_eq!(
        preview["rendered"]
            .as_str()
            .unwrap()
            .matches("reuse_existing_rev")
            .count(),
        2
    );
    let confirm = |p: &Value, k: &str| json!({"preview_id":p["preview_id"],"rendered_digest":p["rendered_digest"],"operation_key":k,"confirmation_source":"ai_relay"});
    client.call("confirm", confirm(&preview, "first")).await;
    assert!(
        client
            .raw("confirm", confirm(&stale, "stale"))
            .await
            .to_string()
            .contains("base_hash_mismatch")
    );
    let repeat = client.call("prepare", args).await;
    client.call("confirm", confirm(&repeat, "repeat")).await;
    assert_eq!(d::list_task_materials(&c, "t")?[0]["id"], source_id);
    assert_eq!(
        c.query_row("SELECT count(*) FROM material_versions", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    c.execute(
        "UPDATE acquisition_jobs SET state='running' WHERE id=?1",
        [id],
    )?;
    let lock = std::fs::File::options()
        .read(true)
        .write(true)
        .open(root.join(format!("locks/acq-job-{id}.lock")))?;
    lock.try_lock()?;
    assert_eq!(
        a::action(&mut c, root, "check", None, Some(id), policy)?["stale"],
        false
    );
    assert!(
        a::action(&mut c, root, "retry", None, Some(id), policy)
            .unwrap_err()
            .to_string()
            .contains("job is still running")
    );
    lock.unlock()?;
    assert_eq!(a::job(&c, id)?["stale"], true);
    a::action(&mut c, root, "retry", None, Some(id), policy)?;
    assert_eq!(await_job(&c, id).await["succeeded_count"], 3);
    c.execute(
        "INSERT INTO acquisition_jobs VALUES('orphan',?1,'running',0)",
        [pre["plan_digest"].as_str().unwrap()],
    )?;
    assert_eq!(
        a::action(&mut c, root, "cancel", None, Some("orphan"), policy)?["state"],
        "cancelled"
    );
    client.finish().await;
    Ok(())
}

#[test]
fn legacy_manifest_checks_hashes_paths_and_task_scope() -> anyhow::Result<()> {
    let temp = isolated_dir()?;
    let root = temp.path().join("instance");
    let mut c = setup_empty(&root);
    let legacy = temp.path().join("legacy");
    let task = legacy.join("lesson");
    std::fs::create_dir_all(&task)?;
    std::fs::create_dir(legacy.join("other"))?;
    std::fs::write(
        legacy.join("other/materials.json"),
        r#"{"task_id":"other"}"#,
    )?;
    let mut artifacts = vec![];
    for (name, data) in [
        ("notes.txt", "a"),
        ("重复.txt", "a"),
        ("附 件.txt", "b"),
        ("wrong.txt", "bad"),
    ] {
        std::fs::write(task.join(name), data)?;
        artifacts.push(json!({"name":name,"blob":objects::sha(if data=="bad"{b"x"}else{data.as_bytes()}),"role":"body"}));
    }
    artifacts.push(json!({"name":"missing"}));
    artifacts.push(json!({"name":"../other/materials.json"}));
    let manifest = json!({"task_id":"t","items":[{"item":{"title":"Lesson","locator":"https://example.com/lesson"},"artifacts":artifacts}]});
    let bytes = serde_json::to_vec(&manifest)?;
    std::fs::write(task.join("materials.json"), &bytes)?;
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_learning-assistant"))
            .arg("--root")
            .arg(&root)
            .args(["docs", "export-legacy-manifest", "--legacy-materials-dir"])
            .arg(&legacy)
            .args(["--subject-id", "s"])
            .args(args)
            .output()
            .unwrap()
    };
    let result = run(&[]);
    assert!(result.status.success(), "{:?}", result.stderr);
    let v: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(
        v["summary"],
        json!({"scanned_task_dirs":2,"matched_tasks":1,"unmatched_tasks":1,"valid_files":2,"skipped_duplicates":1,"issues_count":3})
    );
    assert!(
        v["import_entries"][1]["source_uri"]
            .as_str()
            .unwrap()
            .starts_with("local://")
    );
    assert_eq!(d::list(&c)?, json!([]));
    a::prepare_sources(
        &mut c,
        &root,
        &serde_json::from_value(v["material_sources_payload"].clone())?,
    )?;
    for filter in ["lesson", "t"] {
        let filtered: Value = serde_json::from_slice(&run(&["--task", filter]).stdout)?;
        assert_eq!(filtered["summary"]["scanned_task_dirs"], 1);
    }
    let out = task.join("forbidden.json");
    assert!(!run(&["--out", out.to_str().unwrap()]).status.success());
    assert!(!out.exists());
    assert_eq!(std::fs::read(task.join("materials.json"))?, bytes);
    let sha = objects::sha(b"original");
    let key = objects::sha(&serde_json::to_vec(&json!([
        "identity",
        "notes.txt",
        "body",
        "learning",
        sha
    ]))?);
    std::fs::write(task.join("renamed.txt"), "original")?;
    let mut mapped = json!({"task_id":"t","files":{"renamed.txt":{"version_id":"v","artifact_key":key,"blob":sha}},
        "items":[{"identity":"identity","id":"v","item":{"title":"Lesson"},"artifacts":[{"name":"notes.txt","role":"body","blob":sha}]}]});
    std::fs::write(task.join("materials.json"), serde_json::to_vec(&mapped)?)?;
    let dest = temp.path().join("result.json");
    assert!(run(&["--out", dest.to_str().unwrap()]).status.success());
    let output = std::fs::read(&dest)?;
    let result: Value = serde_json::from_slice(&output)?;
    assert_eq!(
        result["import_entries"][0]["local_path"],
        json!(task.join("renamed.txt"))
    );
    mapped["files"] = json!({});
    std::fs::write(task.join("materials.json"), serde_json::to_vec(&mapped)?)?;
    assert!(!run(&["--out", dest.to_str().unwrap()]).status.success());
    assert_eq!(std::fs::read(&dest)?, output);
    let missing: Value = serde_json::from_slice(&run(&[]).stdout)?;
    assert!(missing.to_string().contains("missing mapped artifact"));
    #[cfg(windows)]
    {
        let link = temp.path().join("redirect");
        let outside = isolated_dir()?;
        assert!(
            std::process::Command::new("cmd.exe")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(outside.path())
                .output()?
                .status
                .success()
        );
        assert!(
            !run(&["--out", link.join("escaped.json").to_str().unwrap()])
                .status
                .success()
        );
        assert!(!outside.path().join("escaped.json").exists());
        std::fs::remove_dir(link)?;
    }
    Ok(())
}

#[test]
fn numeric_cues_and_untrusted_tools() -> anyhow::Result<()> {
    let text=a::clean_subtitle(b"WEBVTT\r\n\r\nNOTE skip\r\nignore\r\n\r\n1\r\n00:00:01.000 --> 00:00:02.000\r\n<b>42</b>\r\n0\r\n")?;
    assert_eq!(text, b"00:00:01.000 --> 00:00:02.000\n42\n0\n");
    let temp = isolated_dir()?;
    let mut c = setup(temp.path());
    for uri in [
        "https://example.com/v",
        "https://youtube.com.example.com/v",
        "http://youtu.be/a",
    ] {
        let mut p: a::Plan = serde_json::from_value(
            json!({"source_id":"source","selection":[uri],"source_type":"yt_dlp_subtitle","max_bytes":1000,"timeout_seconds":5}),
        )?;
        bind_fixture(&c, &mut p);
        assert!(
            a::preflight(&mut c, &p, Default::default())
                .unwrap_err()
                .to_string()
                .contains("YouTube")
        );
        assert!(
            a::expand_playlist(uri, 1, 5, Default::default())
                .unwrap_err()
                .to_string()
                .contains("YouTube")
        );
    }
    Ok(())
}
