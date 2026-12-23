use super::*;
use std::{
    os::windows::io::{AsRawHandle, AsRawSocket},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Instant,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpSocket, TcpStream, windows::named_pipe::*},
    time::{sleep, timeout},
};
use windows_sys::Win32::{Networking::WinSock::*, System::Threading::*};
const LOCAL: &str = "127.0.0.1";
const BRIDGE: &str = include_str!("../../scripts/qmd_bridge.mjs");
struct Identity {
    pipe: String,
    port: u16,
    epoch: String,
    canonical_root: String,
}
fn canonical_root(root: &Path) -> Result<String> {
    Ok(db::local_path(root)?
        .canonicalize()?
        .to_string_lossy()
        .to_lowercase())
}
fn identity(root: &Path, c: &Connection) -> Result<Identity> {
    let (uuid, epoch): (String, String) =
        c.query_row("SELECT uuid, epoch FROM instance", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let canonical_root = canonical_root(root)?;
    let hash = sha(format!("{uuid}\0{epoch}\0{canonical_root}").as_bytes());
    Ok(Identity {
        pipe: format!(r"\\.\pipe\learning-assistant-v3-qmd-{}", &hash[..16]),
        port: 20000 + u16::from_str_radix(&hash[..4], 16).unwrap() % 26000,
        epoch,
        canonical_root,
    })
}
fn launch(root: &Path) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::CloseHandle;
    let exe = std::env::current_exe()?;
    let command = format!(
        r#""{}" internal model-host --root "{}""#,
        exe.display(),
        root.display().to_string().trim_end_matches('\\')
    );
    let flags = CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW;
    // 即使配置空标准流，Command 仍可能继承调用方的管道副本，使 output() 等到宿主退出。
    for extra in [CREATE_BREAKAWAY_FROM_JOB, 0] {
        let mut args: Vec<_> = command.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of_val(&si) as _;
            si.dwFlags = STARTF_USESTDHANDLES;
            let mut pi = std::mem::zeroed();
            if CreateProcessW(
                std::ptr::null(),
                args.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags | extra,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            ) != 0
            {
                CloseHandle(pi.hThread);
                return Ok(OwnedHandle::from_raw_handle(pi.hProcess));
            }
            let e = std::io::Error::last_os_error();
            if extra == 0 || e.raw_os_error() != Some(5) {
                return Err(e.into());
            }
        }
    }
    Err(invalid())
}
async fn connect(root: &Path, name: &str, start: bool) -> Result<NamedPipeClient> {
    let open = || ClientOptions::new().open(name);
    if let Ok(pipe) = open() {
        return Ok(pipe);
    }
    check(start)?;
    let _life = windows::shared(root)?;

    loop {
        match open() {
            Ok(pipe) => return Ok(pipe),
            Err(e) if e.raw_os_error() == Some(2) => {
                if let Ok(_launch) = windows::lock(root, "model-launch", true, Duration::ZERO) {
                    match open() {
                        Ok(pipe) => return Ok(pipe),
                        Err(e) if e.raw_os_error() == Some(2) => {
                            let p = launch(root)?;
                            loop {
                                sleep(Duration::from_millis(15)).await;
                                if let Ok(pipe) = open() {
                                    return Ok(pipe);
                                }
                                check(
                                    unsafe { WaitForSingleObject(p.as_raw_handle(), 0) }
                                        == windows_sys::Win32::Foundation::WAIT_TIMEOUT,
                                )?;
                            }
                        }
                        Err(_) => (),
                    }
                }
            }
            Err(e) if e.raw_os_error() == Some(231) => (),
            Err(e) => return Err(e.into()),
        }
        sleep(Duration::from_millis(15)).await;
    }
}
async fn read_line(stream: impl tokio::io::AsyncRead + Unpin) -> Result<Value> {
    let mut bytes = vec![];
    BufReader::new(stream.take(1 << 20))
        .read_until(b'\n', &mut bytes)
        .await?;
    check(bytes.last() == Some(&b'\n'))?;
    Ok(serde_json::from_slice(&bytes)?)
}
pub(super) fn rpc(root: &Path, c: &Connection, cfg: &Config, mut request: Value) -> Result<Value> {
    let root = db::local_path(root)?;
    let id = identity(&root, c)?;
    let name = id.pipe;
    let start = request["operation"] != "health";
    let ms = if !start {
        350
    } else if request["operation"] == "query" {
        cfg.query_timeout_ms
    } else {
        cfg.refresh_timeout_ms
    };
    request["config_hash"] = json!(sha(&serde_json::to_vec(cfg)?));
    request["epoch"] = json!(id.epoch);
    request["root"] = json!(id.canonical_root);
    // MCP 已在 Tokio 内；独立线程隔离同步 CLI 与异步调用者的 runtime 和文件锁。
    std::thread::spawn(move || -> Result<Value> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                timeout(Duration::from_millis(ms), async {
                    let mut pipe = connect(&root, &name, start).await?;
                    verify_server(&pipe)?;
                    pipe.write_all(format!("{request}\n").as_bytes()).await?;
                    let reply = read_line(&mut pipe).await?;
                    let _ = pipe.write_all(b"\n").await;
                    check(reply["ok"] == true && reply["action"] == request["operation"])?;
                    Ok(reply)
                })
                .await
                .map_err(|_| invalid())?
            })
    })
    .join()
    .map_err(|_| invalid())?
}
fn verify_server(pipe: &NamedPipeClient) -> Result<()> {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Pipes::GetNamedPipeServerProcessId};
    let mut pid = 0;
    let mut buf = vec![0u16; 32768];
    let mut n = buf.len() as u32;
    unsafe {
        check(GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) != 0)?;
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        check(!h.is_null())?;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n);
        CloseHandle(h);
        check(ok != 0)?;
    }
    check(
        Path::new(&String::from_utf16_lossy(&buf[..n as usize])).canonicalize()?
            == std::env::current_exe()?.canonicalize()?,
    )
}
fn bind(port: u16) -> Result<TcpListener> {
    let s = TcpSocket::new_v4()?;
    let one = 1i32;
    check(
        unsafe {
            setsockopt(
                s.as_raw_socket() as _,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&raw const one).cast(),
                4,
            )
        } == 0,
    )?;
    s.bind(([127, 0, 0, 1], port).into())?;
    Ok(s.listen(32)?)
}
fn secret() -> String {
    sha(format!("{}{}{}", db::id(), db::id(), db::id()).as_bytes())
}
struct Proxy {
    backend_key: String,
    key: String,
    node: AtomicU32,
    backend: u16,
    pid: u32,
}
async fn read_headers(s: &mut TcpStream) -> Result<(String, usize)> {
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        check(buf.len() < 16384)?;
        buf.push(s.read_u8().await?);
    }
    let h = String::from_utf8(buf).map_err(|_| invalid())?;
    let mut len = None;
    for line in h.lines().skip(1).filter(|l| !l.is_empty()) {
        let (k, v) = line.split_once(':').ok_or_else(invalid)?;
        check(!k.eq_ignore_ascii_case("transfer-encoding"))?;
        if k.eq_ignore_ascii_case("content-length") {
            check(len.is_none())?;
            len = Some(v.trim().parse::<usize>().map_err(|_| invalid())?);
        }
    }
    let n = len.ok_or_else(invalid)?;
    check(n <= 64 << 20)?;
    Ok((h, n))
}
async fn forward(s: &mut TcpStream, p: &Proxy) -> Result<Vec<u8>> {
    let pid = p.node.load(Ordering::Acquire);
    check(windows::tcp_owner(
        s.peer_addr()?.port(),
        s.local_addr()?.port(),
        pid,
        false,
    ))?;
    let (h, body_len) = read_headers(s).await?;
    check(h.starts_with("POST /v1/embeddings HTTP/1.1\r\n"))?;
    let mut auth = h
        .lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"));
    let token = auth.next().ok_or_else(invalid)?.1.trim().as_bytes();
    let expected = format!("Bearer {}", p.key);
    check(
        auth.next().is_none()
            && token.len() == expected.len()
            && token
                .iter()
                .zip(expected.bytes())
                .fold(0u8, |v, (a, b)| v | std::hint::black_box(a ^ b))
                == 0,
    )?;
    check(p.node.load(Ordering::Acquire) == pid)?;
    let mut body = vec![0; body_len];
    s.read_exact(&mut body).await?;

    let mut upstream = TcpStream::connect((LOCAL, p.backend)).await?;
    check(
        windows::tcp_owner(p.backend, upstream.local_addr()?.port(), p.pid, true)
            && p.node.load(Ordering::Acquire) == pid,
    )?;
    upstream.write_all(format!("POST /v1/embeddings HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",p.backend,p.backend_key,body.len()).as_bytes()).await?;
    upstream.write_all(&body).await?;
    let (h, data_len) = read_headers(&mut upstream).await?;
    check(h.starts_with("HTTP/1.1 200 "))?;
    let mut data = vec![0; data_len];
    upstream.read_exact(&mut data).await?;
    Ok(data)
}
async fn serve_proxy(listener: TcpListener, p: Arc<Proxy>) {
    let slots = Arc::new(tokio::sync::Semaphore::new(8));
    while let Ok((mut s, _)) = listener.accept().await {
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let p = p.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let (status, data) = match timeout(Duration::from_secs(60), forward(&mut s, &p)).await {
                Ok(Ok(data)) => ("200 OK", data),
                _ => ("403 Forbidden", vec![]),
            };
            let _=s.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",data.len()).as_bytes()).await;
            let _ = s.write_all(&data).await;
            let _ = s.shutdown().await;
        });
    }
}
struct Host {
    root: PathBuf,
    canonical_root: String,
    epoch: String,
    port: u16,
    cfg: Config,
    proxy: Arc<Proxy>,
}
impl Host {
    async fn bridge(&self, request: &Value) -> Result<Value> {
        let dir = self.root.join(".qmd");
        let mut node = tokio::process::Command::new(&self.cfg.node_bin);
        node.kill_on_drop(true)
            .creation_flags(CREATE_NO_WINDOW)
            .current_dir(&dir)
            .args(["--input-type=module", "--eval", BRIDGE])
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH")
            .env("QMD_API_KEY", &self.proxy.key)
            .env(
                "QMD_MODEL_ENDPOINT",
                format!("http://127.0.0.1:{}/v1", self.port),
            )
            .env("QMD_MODULE_PATH", &self.cfg.qmd_module_path)
            .env("QMD_INDEX_PATH", dir.join("index.sqlite"))
            .env("QMD_CORPUS_PATH", dir.join("corpus"))
            .env("QMD_MODEL_REVISION", &self.cfg.model_revision)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = node.spawn()?;
        self.proxy
            .node
            .store(child.id().ok_or_else(invalid)?, Ordering::Release);
        child
            .stdin
            .take()
            .ok_or_else(invalid)?
            .write_all(&serde_json::to_vec(request)?)
            .await?;
        let mut bytes = vec![];
        child
            .stdout
            .take()
            .ok_or_else(invalid)?
            .take(1 << 20)
            .read_to_end(&mut bytes)
            .await?;
        check(bytes.len() < 1 << 20 && child.wait().await?.success())?;
        let v: Value = serde_json::from_slice(&bytes)?;
        check(v["ok"] == true && v["action"] == request["operation"])?;
        Ok(v)
    }
    async fn operation(&self, req: &Value) -> Result<Value> {
        let root = &self.root;
        let _life = windows::shared(root)?;
        let refresh = req["operation"] == "refresh";
        let _role = windows::lock(root, "refresh", refresh, Duration::ZERO)?;
        let c = db::connect(root)?;
        let epoch: String = c.query_row("SELECT epoch FROM instance", [], |r| r.get(0))?;
        check(epoch == self.epoch && Config::read(root)? == self.cfg)?;
        let dir = safe(root, ".qmd")?;
        let corpus = safe(&dir, "corpus")?;
        let index = safe(&dir, "index.sqlite")?;
        for suffix in ["-shm", "-wal", "-journal"] {
            safe(&dir, &format!("index.sqlite{suffix}"))?;
        }
        if !refresh {
            check(
                req["operation"] == "query"
                    && req["query"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 8192),
            )?;
            manifest(root, &c, &self.cfg)?;
            return self.bridge(&json!({"operation":"query","collection":"completed","limit":3,"query":req["query"]})).await;
        }
        let (m, files) = projection(root, &c, &self.cfg)?;
        fs::create_dir_all(&corpus)?;
        let allow = safe(&dir, "allowlist.json")?;
        // 刷新失败时不允许用旧清单读取半更新的索引。
        let reusable = if allow.try_exists()? {
            let old = serde_json::from_slice::<Manifest>(&fs::read(&allow)?).ok();
            fs::remove_file(&allow)?;
            old.is_some_and(|o| {
                o.model_revision == m.model_revision && o.model_sha256 == m.model_sha256
            })
        } else {
            false
        };
        if !reusable {
            for suffix in ["", "-shm", "-wal", "-journal"] {
                let file = safe(&dir, &format!("index.sqlite{suffix}"))?;
                if file.try_exists()? {
                    fs::remove_file(file)?;
                }
            }
        }
        for f in fs::read_dir(&corpus)? {
            let f = f?;
            db::reject_reparse(&f.path())?;
            let name = f.file_name().into_string().map_err(|_| invalid())?;
            if f.file_type()?.is_file() && is_corpus_temp(&name) {
                fs::remove_file(f.path())?;
                continue;
            }
            check(
                name.len() == 67
                    && name.ends_with(".md")
                    && name.as_bytes()[..64].iter().all(u8::is_ascii_hexdigit)
                    && f.file_type()?.is_file(),
            )?;
            if !files.contains_key(&name) {
                fs::remove_file(f.path())?;
            }
        }
        for (name, body) in &files {
            let path = safe(&corpus, name)?;
            if fs::read(&path).ok().as_deref() != Some(body.as_bytes()) {
                publish_in(&dir, &path, body.as_bytes())?;
            }
        }
        let paths = files.keys().collect::<Vec<_>>();
        let v = self
            .bridge(&json!({"operation":"refresh","collection":"completed","paths":paths}))
            .await?;
        check(
            v["paths"] == json!(paths)
                && v["index_path"].as_str().map(Path::new) == Some(index.as_path())
                && v["skipped"] == 0
                && v["errors"] == 0
                && v["indexed_docs"] == files.len()
                && index.metadata()?.len() > 0,
        )?;
        check(m == projection(root, &c, &self.cfg)?.0 && Config::read(root)? == self.cfg)?;
        for (name, e) in &m.documents {
            verified(root, name, e)?;
        }
        let encoded = serde_json::to_vec_pretty(&m)?;
        publish(
            &safe(&dir, "receipt.json")?,
            &serde_json::to_vec(
                &json!({"index_sha256":file_digest(&index)?,"allowlist_sha256":sha(&encoded)}),
            )?,
        )?;
        publish(&allow, &encoded)?;
        Ok(v)
    }
    async fn respond(&self, req: Value) -> Result<Value> {
        check(
            req["config_hash"] == sha(&serde_json::to_vec(&self.cfg)?)
                && req["epoch"] == self.epoch
                && req["root"] == self.canonical_root,
        )?;
        let mut v = match req["operation"].as_str() {
            Some("health" | "shutdown") => json!({"ok":true,"action":req["operation"]}),
            Some("refresh" | "query") => {
                let ms = if req["operation"] == "query" {
                    self.cfg.query_timeout_ms
                } else {
                    self.cfg.refresh_timeout_ms
                };
                let result = timeout(Duration::from_millis(ms), self.operation(&req)).await;
                self.proxy.node.store(0, Ordering::Release);
                result.map_err(|_| invalid())??
            }
            _ => return Err(invalid()),
        };
        v["host_pid"] = json!(std::process::id());
        Ok(v)
    }
    async fn run(&self, name: &str, backend: &mut windows::JobProcess) -> Result<()> {
        let mut pipe = windows::private_pipe(name)?;
        let idle = Duration::from_millis(self.cfg.idle_timeout_ms);
        let mut last = Instant::now();
        loop {
            match timeout(idle.saturating_sub(last.elapsed()), pipe.connect()).await {
                Err(_) => return Ok(()),
                Ok(r) => r?,
            }
            let mut stop = false;
            if let Ok(Ok(req)) = timeout(Duration::from_secs(1), read_line(&mut pipe)).await {
                check(backend.try_wait()?.is_none())?;
                let v = self
                    .respond(req)
                    .await
                    .unwrap_or_else(|_| json!({"ok":false}));
                stop = v["action"] == "shutdown";
                let _ = timeout(Duration::from_secs(1), async {
                    let io = &mut pipe;
                    io.write_all(format!("{v}\n").as_bytes()).await?;
                    io.read_u8().await
                })
                .await;
                last = Instant::now();
            }
            pipe.disconnect()?;
            if stop || Config::read(&self.root)? != self.cfg {
                return Ok(());
            }
        }
    }
}
async fn backend_healthy(s: &mut TcpStream, backend: u16, key: &str) -> std::io::Result<bool> {
    s.write_all(format!("GET /health HTTP/1.1\r\nHost: {LOCAL}:{backend}\r\nAuthorization: Bearer {key}\r\nConnection: close\r\n\r\n").as_bytes()).await?;
    // 单次探测由调用方限时；响应头最多 8 KiB，避免异常后端无限占用内存。
    let mut header = Vec::new();
    while header.len() < 8192 {
        header.push(s.read_u8().await?);
        if header.ends_with(b"\r\n\r\n") {
            return Ok(header.starts_with(b"HTTP/1.1 200 "));
        }
    }
    Ok(false)
}
pub fn model_host(root: &Path, c: &Connection) -> Result<()> {
    let root = db::local_path(root)?;
    let _life = windows::shared(&root)?;
    let _model = windows::lock(&root, "model", true, Duration::ZERO)?;
    let cfg = Config::read(&root)?;
    check(cfg.enabled)?;
    let _file = cfg.model()?;
    let id = identity(&root, c)?;
    let (name, port, epoch, canonical_root) = (id.pipe, id.port, id.epoch, id.canonical_root);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // model 锁归宿主线程；请求线程独立取得 lifecycle → refresh，事务内不等锁。
    std::thread::spawn(move || {
        runtime.block_on(async move {
            let listener = bind(port)?;
            let backend = bind(0)?.local_addr()?.port();
            let args = [
                "-m",
                cfg.model_path.to_str().ok_or_else(invalid)?,
                "--embeddings",
                "-c",
                "4096",
                "-b",
                "4096",
                "-ub",
                "4096",
                "--host",
                LOCAL,
                "--port",
                &backend.to_string(),
            ]
            .map(String::from);
            let backend_key = secret();
            let mut child = windows::JobProcess::spawn_with_key(
                &cfg.llama_server_bin,
                &args,
                Some(&backend_key),
            )?;
            let proxy = Arc::new(Proxy {
                key: secret(),
                backend_key,
                node: AtomicU32::new(0),
                backend,
                pid: child.pid(),
            });
            let start = Instant::now();
            loop {
                check(
                    child.try_wait()?.is_none()
                        && start.elapsed() < Duration::from_millis(cfg.refresh_timeout_ms),
                )?;
                if let Ok(Ok(mut s)) = timeout(
                    Duration::from_millis(100),
                    TcpStream::connect((LOCAL, backend)),
                )
                .await
                {
                    if windows::tcp_owner(backend, s.local_addr()?.port(), child.pid(), true) {
                        let remaining = Duration::from_millis(cfg.refresh_timeout_ms)
                            .saturating_sub(start.elapsed());
                        if matches!(
                            timeout(
                                remaining.min(Duration::from_millis(200)),
                                backend_healthy(&mut s, backend, &proxy.backend_key)
                            )
                            .await,
                            Ok(Ok(true))
                        ) {
                            break;
                        }
                    }
                }
                sleep(Duration::from_millis(20)).await;
            }
            tokio::spawn(serve_proxy(listener, proxy.clone()));
            Host {
                root,
                canonical_root,
                epoch,
                port,
                cfg,
                proxy,
            }
            .run(&name, &mut child)
            .await
        })
    })
    .join()
    .map_err(|_| invalid())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_isolates_same_uuid_across_epoch_and_root() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root_a = dir.path().join("inst_a");
        let root_b = dir.path().join("inst_b");
        let ca = db::init_instance(&root_a, "Asia/Shanghai")?;
        let cb = db::init_instance(&root_b, "Asia/Shanghai")?;
        let uuid: String = ca.query_row("SELECT uuid FROM instance", [], |r| r.get(0))?;
        let epoch_a: String = ca.query_row("SELECT epoch FROM instance", [], |r| r.get(0))?;
        // 模拟恢复副本：相同 uuid、不同 epoch 与 root
        cb.execute("UPDATE instance SET uuid=?1", [&uuid])?;
        let id_a = identity(&root_a, &ca)?;
        let id_b = identity(&root_b, &cb)?;
        assert_ne!(id_a.pipe, id_b.pipe);
        assert_ne!(id_a.epoch, id_b.epoch);
        assert_ne!(id_a.canonical_root, id_b.canonical_root);

        // 同 uuid 同 epoch 不同 root 也必须隔离
        cb.execute("UPDATE instance SET epoch=?1", [&epoch_a])?;
        let id_b_same_epoch = identity(&root_b, &cb)?;
        assert_ne!(id_a.pipe, id_b_same_epoch.pipe);

        // 同实例不同盘符/目录大小写派生相同 identity
        let alt_root = PathBuf::from(root_a.to_string_lossy().to_uppercase());
        let id_a_upper = identity(&alt_root, &ca)?;
        assert_eq!(id_a.pipe, id_a_upper.pipe);
        assert_eq!(id_a.port, id_a_upper.port);
        assert_eq!(id_a.canonical_root, id_a_upper.canonical_root);
        Ok(())
    }

    #[test]
    fn host_respond_rejects_mismatched_epoch_or_root() -> Result<()> {
        let cfg = Config::default();
        let cfg_hash = sha(&serde_json::to_vec(&cfg)?);
        let host = Host {
            root: PathBuf::from(r"C:\dummy"),
            canonical_root: r"\\?\c:\dummy".into(),
            epoch: "epoch-a".into(),
            port: 0,
            cfg,
            proxy: Arc::new(Proxy {
                backend_key: "bk".into(),
                key: "k".into(),
                node: AtomicU32::new(0),
                backend: 0,
                pid: 0,
            }),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            let ok = host
                .respond(json!({
                    "operation": "health",
                    "config_hash": cfg_hash,
                    "epoch": "epoch-a",
                    "root": r"\\?\c:\dummy",
                }))
                .await;
            assert!(ok.is_ok());

            for bad in [
                json!({"operation":"health","config_hash":cfg_hash,"epoch":"epoch-b","root":r"\\?\c:\dummy"}),
                json!({"operation":"health","config_hash":cfg_hash,"epoch":"epoch-a","root":r"\\?\c:\other"}),
                json!({"operation":"health","config_hash":cfg_hash}),
            ] {
                assert!(host.respond(bad).await.is_err());
            }
        });
        Ok(())
    }

    #[test]
    fn proxy_rejects_unauth_64mib_header_immediately() -> Result<()> {
        use std::io::{Read, Write};
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let proxy = Arc::new(Proxy {
            backend_key: "bk".into(),
            key: "secret-key".into(),
            node: AtomicU32::new(0),
            backend: 0,
            pid: 0,
        });
        let port = rt.block_on(async {
            let listener = bind(0)?;
            let port = listener.local_addr()?.port();
            tokio::spawn(serve_proxy(listener, proxy.clone()));
            Ok::<u16, Error>(port)
        })?;

        // 1) 未授权 PID 仅发 64 MiB Content-Length 请求头不发 body：毫秒级 403，不阻塞不 OOM
        let send_and_assert_403 = |header: &str| {
            let start = Instant::now();
            let mut s = std::net::TcpStream::connect((LOCAL, port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let _ = s.write_all(header.as_bytes());
            let mut buf = [0u8; 256];
            let n = s.read(&mut buf).unwrap();
            let resp = String::from_utf8_lossy(&buf[..n]);
            assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
            assert!(
                start.elapsed() < Duration::from_millis(500),
                "took {:?}",
                start.elapsed()
            );
        };
        send_and_assert_403("POST /v1/embeddings HTTP/1.1\r\nContent-Length: 67108864\r\n\r\n");

        // 2) 授权 PID 但 Token 错误或路径非法且声明 64 MiB 不发 body：仍在分配 body 前毫秒级 403
        proxy.node.store(std::process::id(), Ordering::Release);
        send_and_assert_403(
            "POST /v1/embeddings HTTP/1.1\r\nAuthorization: Bearer wrong\r\nContent-Length: 67108864\r\n\r\n",
        );
        send_and_assert_403(
            "POST /v1/other HTTP/1.1\r\nAuthorization: Bearer secret-key\r\nContent-Length: 67108864\r\n\r\n",
        );
        Ok(())
    }
}
