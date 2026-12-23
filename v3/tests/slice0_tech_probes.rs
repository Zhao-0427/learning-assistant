//! Slice 0：全部使用临时合成数据，禁止连接正式实例。
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    io::Cursor,
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn sqlite_strict_fts_backup_wal() -> anyhow::Result<()> {
    use rusqlite::{Connection, backup::Backup};
    let started = Instant::now();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.db");
    let db = Connection::open(&path)?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=250;
        CREATE TABLE parent(id INTEGER PRIMARY KEY, value INTEGER NOT NULL) STRICT;
        CREATE TABLE child(parent_id INTEGER REFERENCES parent(id)) STRICT;
        INSERT INTO parent VALUES(1, 42);")?;
    assert_eq!(
        db.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?,
        "wal"
    );
    assert_eq!(
        db.query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0))?,
        2
    );
    assert_eq!(
        db.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))?,
        250
    );
    assert!(
        db.execute("INSERT INTO parent VALUES(2, 'invalid')", [])
            .is_err()
    );
    assert!(db.execute("INSERT INTO child VALUES(999)", []).is_err());
    db.execute_batch(
        "CREATE VIRTUAL TABLE english USING fts5(body);
        INSERT INTO english VALUES('balanced trees and recursion');
        CREATE VIRTUAL TABLE chinese USING fts5(body, tokenize='trigram');
        INSERT INTO chinese VALUES('红黑树左旋平衡与递归不变量');",
    )?;
    for (table, term, expected) in [
        ("english", "trees", 1),
        ("english", "unrelated", 0),
        ("chinese", "左旋平衡", 1),
        ("chinese", "无关词汇", 0),
    ] {
        let n: i64 = db.query_row(
            &format!("SELECT count(*) FROM {table} WHERE {table} MATCH ?"),
            [term],
            |r| r.get(0),
        )?;
        assert_eq!(n, expected);
    }
    // 屏障保证读事务持有快照时，另一连接真实执行写入。
    let reader = Connection::open(&path)?;
    reader.busy_timeout(Duration::from_millis(250))?;
    reader.execute_batch("BEGIN")?;
    let before: i64 = reader.query_row("SELECT count(*) FROM parent", [], |r| r.get(0))?;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let b = barrier.clone();
    let writer = std::thread::spawn(move || -> rusqlite::Result<()> {
        b.wait();
        for id in 2..=201 {
            db.execute("INSERT INTO parent VALUES(?1, ?1)", [id])?;
        }
        Ok(())
    });
    barrier.wait();
    for _ in 0..300 {
        let count: i64 = reader.query_row("SELECT count(*) FROM parent", [], |r| r.get(0))?;
        assert_eq!(count, before);
    }
    writer.join().expect("writer panic")?;
    reader.execute_batch("COMMIT")?;
    assert_eq!(
        reader.query_row("SELECT count(*) FROM parent", [], |r| r.get::<_, i64>(0))?,
        201
    );
    let backup_path = dir.path().join("backup.db");
    let mut destination = Connection::open(&backup_path)?;
    Backup::new(&reader, &mut destination)?.run_to_completion(
        16,
        Duration::from_millis(1),
        None,
    )?;
    drop(destination);
    drop(reader);
    // 原库移走，证明备份不依赖原文件。
    std::fs::rename(&path, dir.path().join("original-moved.db"))?;
    let backup = Connection::open(&backup_path)?;
    assert_eq!(
        backup.query_row("SELECT count(*), sum(value) FROM parent", [], |r| Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?
        )))?,
        (201, 20342)
    );
    assert_eq!(
        backup.query_row("SELECT body FROM chinese", [], |r| r.get::<_, String>(0))?,
        "红黑树左旋平衡与递归不变量"
    );
    assert_eq!(
        backup.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    eprintln!(
        "SQLite: 200 writes / 300 snapshot reads, elapsed {:?}",
        started.elapsed()
    );
    Ok(())
}

#[tokio::test]
async fn mcp_real_stdio() -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let exe = std::env::current_exe()?.parent().unwrap().parent().unwrap().join("examples").join(if cfg!(windows) { "mcp_probe_server.exe" } else { "mcp_probe_server" });
        anyhow::ensure!(exe.is_file(), "先 cargo build --offline --example mcp_probe_server");
        let mut child = tokio::process::Command::new(exe).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn()?;
        let mut input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let drain = tokio::spawn(async move { let mut s = BufReader::new(stderr).lines(); let mut out = String::new(); while let Some(line) = s.next_line().await? { out.push_str(&line); } Ok::<_, std::io::Error>(out) });
        let mut lines = BufReader::new(stdout).lines();
        let requests = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"slice0","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"probe","arguments":{"message":"probe text"}}})];
        let mut seen = 0;
        for request in requests {
            input.write_all(format!("{request}\n").as_bytes()).await?;
            input.flush().await?;
            if request.get("id").is_none() { continue; }
            let line = lines.next_line().await?.ok_or_else(|| anyhow::anyhow!("unexpected EOF"))?;
            let response: Value = serde_json::from_str(&line)?;
            assert_eq!(response["jsonrpc"], "2.0");
            assert_eq!(response["id"], request["id"]);
            assert!(response.get("error").is_none(), "{response}");
            seen += 1;
            if request["id"] == 2 {
                let schema = &response["result"]["tools"][0]["inputSchema"];
                assert_eq!(schema["properties"]["message"]["type"], "string");
                assert!(schema["required"].as_array().unwrap().contains(&json!("message")));
            }
            if request["id"] == 3 {
                let content = response["result"]["content"].as_array().unwrap();
                assert_eq!(content[0]["text"], "probe text");
                assert_eq!(content[1]["mimeType"], "image/png");
                let png = STANDARD.decode(content[1]["data"].as_str().unwrap())?;
                let pixels = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.to_rgba8();
                assert_eq!(pixels.dimensions(), (2, 3));
                assert!(pixels.pixels().all(|p| p.0 == [12, 34, 56, 255]));
            }
        }
        drop(input);
        while let Some(line) = lines.next_line().await? {
            let value: Value = serde_json::from_str(&line)?;
            assert_eq!(value["jsonrpc"], "2.0");
            assert!(value.get("method").is_some() || value.get("id").is_some());
        }
        assert!(child.wait().await?.success());
        assert!(drain.await??.contains("处理 probe 调用"));
        eprintln!("MCP: {seen} JSON-RPC responses, 2x3 PNG exact pixels, stderr log verified");
        Ok::<_, anyhow::Error>(())
    }).await??;
    Ok(())
}

#[test]
#[ignore = "requires LA_TEST_PDFIUM_DLL; run with --ignored"]
fn pdfium_native_text_and_png() -> anyhow::Result<()> {
    use pdfium_render::prelude::*;
    let dir = tempfile::tempdir()?;
    let source = std::env::var_os("LA_TEST_PDFIUM_DLL")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("set LA_TEST_PDFIUM_DLL to a Pdfium shared library"))?;
    let dll = dir.path().join("pdfium.dll");
    std::fs::copy(source, &dll)?;
    let pdfium = Pdfium::new(Pdfium::bind_to_library(&dll)?);
    let text = "Learning Assistant v3 Pdfium Probe";
    let stream = format!("BT /F1 18 Tf 30 140 Td ({text}) Tj ET");
    let objects = ["<< /Type /Catalog /Pages 2 0 R >>".to_owned(), "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(), "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(), format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len())];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0];
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    let path = dir.path().join("probe.pdf");
    std::fs::write(&path, pdf)?;
    let doc = pdfium.load_pdf_from_file(&path, None)?;
    assert_eq!(doc.pages().len(), 1);
    let page = doc.pages().get(0)?;
    assert!(page.text()?.all().contains(text));
    let bitmap = page
        .render_with_config(&PdfRenderConfig::new().set_target_width(800))?
        .as_image()?;
    let mut png = Cursor::new(Vec::new());
    bitmap.write_to(&mut png, image::ImageFormat::Png)?;
    let decoded =
        image::load_from_memory_with_format(png.get_ref(), image::ImageFormat::Png)?.to_rgb8();
    assert_eq!(decoded.dimensions(), (800, 400));
    let dark = decoded
        .pixels()
        .filter(|p| p.0.iter().any(|c| *c < 200))
        .count();
    assert!(dark > 100);
    eprintln!(
        "Pdfium: text extracted, PNG {} bytes, 800x400, {dark} non-white pixels",
        png.get_ref().len()
    );
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn node_job_object_lifecycle() -> anyhow::Result<()> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{JobObjects::*, Threading::WaitForSingleObject},
    };
    struct Job(HANDLE);
    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("echo.cjs");
    std::fs::write(
        &script,
        "require('readline').createInterface({input:process.stdin}).on('line',line=>console.log(JSON.stringify({echo:JSON.parse(line)}))); setInterval(()=>{},1000);",
    )?;
    let mut child = tokio::process::Command::new("node")
        .arg(&script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    unsafe {
        let job = Job(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
        anyhow::ensure!(
            !job.0.is_null(),
            "CreateJobObjectW: {}",
            std::io::Error::last_os_error()
        );
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        anyhow::ensure!(
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as _,
                std::mem::size_of_val(&info) as u32
            ) != 0,
            "SetInformationJobObject: {}",
            std::io::Error::last_os_error()
        );
        let process = child.raw_handle().unwrap() as HANDLE;
        anyhow::ensure!(
            AssignProcessToJobObject(job.0, process) != 0,
            "AssignProcessToJobObject: {}",
            std::io::Error::last_os_error()
        );
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let payload = json!({"message":"临时 JSON 回显", "n":42});
        input.write_all(format!("{payload}\n").as_bytes()).await?;
        input.flush().await?;
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await??
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line)?,
            json!({"echo":payload})
        );
        assert_eq!(WaitForSingleObject(process, 100), WAIT_TIMEOUT);
        let start = Instant::now();
        drop(job);
        assert_eq!(WaitForSingleObject(process, 5000), WAIT_OBJECT_0);
        let status = tokio::time::timeout(Duration::from_secs(1), child.wait()).await??;
        // JobObject 关闭导致的终止可能返回退出码 0；以原生句柄已结束为判据。
        eprintln!(
            "Node JobObject: JSON roundtrip, alive before close, killed in {:?}, {status}",
            start.elapsed()
        );
    }
    Ok(())
}
