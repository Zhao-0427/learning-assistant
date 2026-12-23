//! 有界采集：下载只产生候选原件，正式关联只能确认完整预览。
use crate::{contract::*, db, documents, objects};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    net::IpAddr,
    path::Path,
    time::{Duration, Instant},
};
fn invalid(e: impl std::fmt::Display) -> Error {
    Error::InvalidInput(e.to_string())
}
/// 采集调用契约版本；独立于学习 policy_version、Cargo 版本及发布号。
pub const INTERFACE_VERSION: &str = "materials-v1";
pub const RECOVERY: &str = "读取 guide(topic=\"mcp\") 的 acquisition_contract；刷新 tools/list，必要时重连 MCP，勿盲试参数";
#[derive(schemars::JsonSchema)]
#[schemars(inline, rename_all = "snake_case")]
pub enum SourceType {
    HttpHtml,
    HttpPdf,
    HttpText,
    LocalImport,
    YtDlpSubtitle,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline, transform = plan_item_schema)]
pub struct PlanItem {
    /// 已登记的来源记录 ID；不是域名、URL、任务 ID 或讲次名称。
    #[serde(default)]
    pub source_id: String,
    // 缺失字段留给逐项预检报告，schema 仍标必填；避免反序列化丢失批量索引。
    #[serde(default)]
    #[schemars(with = "SourceType")]
    pub source_type: String,
    /// 与登记 source_uri 一致的完整 URL；local_import 为实例外绝对文件路径。
    #[serde(default)]
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_language: Option<String>,
}
fn plan_item_schema(schema: &mut schemars::Schema) {
    schema.insert(
        "required".into(),
        json!(["source_id", "source_type", "target"]),
    );
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for field in ["source_id", "source_type", "target"] {
            if let Some(property) = properties.get_mut(field).and_then(Value::as_object_mut) {
                property.remove("default");
            }
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<PlanItem>>,
    #[serde(default)]
    pub source_id: String,
    #[serde(default)]
    pub source_type: String,
    #[serde(default)]
    pub selection: Vec<String>,
    pub max_bytes: u64,
    pub timeout_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_language: Option<String>,
}
#[derive(Clone, Copy, Default)]
pub struct Policy {
    allow_loopback: bool,
}
impl Policy {
    #[doc(hidden)]
    pub fn allow_loopback_for_test() -> Self {
        Self {
            allow_loopback: true,
        }
    }
}
fn permitted(ip: IpAddr, policy: Policy) -> bool {
    if ip.is_loopback() {
        return policy.allow_loopback;
    }
    match ip {
        IpAddr::V4(v) => {
            !(v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_multicast()
                || v.octets()[0] == 0
                || v.octets()[0] >= 224
                || v.octets()[0] == 100 && (64..=127).contains(&v.octets()[1]))
        }
        IpAddr::V6(v) => {
            if let Some(v) = v.to_ipv4() {
                return permitted(IpAddr::V4(v), policy);
            }
            !(v.is_unspecified()
                || v.is_multicast()
                || v.is_unique_local()
                || v.is_unicast_link_local())
        }
    }
}
fn url(value: &str, policy: Policy) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(value).map_err(invalid)?;
    if !["http", "https"].contains(&u.scheme())
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return Err(invalid("HTTP(S) URL without credentials required"));
    }
    let host = u.host_str().unwrap().trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost") && !policy.allow_loopback {
        return Err(invalid("SSRF loopback"));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !permitted(ip, policy) {
            return Err(invalid("SSRF address"));
        }
    }
    Ok(u)
}
impl Plan {
    fn split(&self) -> Result<Vec<Plan>> {
        let Some(items) = &self.items else {
            if self.selection.len() != 1 {
                return Err(invalid(format!(
                    "preflight.selection: 单条必须恰好 1 项完整 URL/绝对路径，不能传资料名称；多项改用 items:[{{source_id,source_type,target}}]，并设置 limits.max_items；{RECOVERY}"
                )));
            }
            if !(1..=documents::MAX_FILE_BYTES as u64).contains(&self.max_bytes)
                || !(1..=120).contains(&self.timeout_seconds)
            {
                return Err(invalid(
                    "preflight.limits/timeout_seconds: 单条 max_bytes 必须 1..20971520，timeout_seconds 为 1..120（默认 30）",
                ));
            }
            return Ok(vec![self.clone()]);
        };
        if !self.source_id.is_empty()
            || !self.selection.is_empty()
            || !self.source_type.is_empty()
            || self.subtitle_language.is_some()
        {
            return Err(invalid(format!(
                "preflight.mode: items 批量与顶层 source_id/source_type/selection/subtitle_language 互斥；每项使用 source_id/source_type/target；{RECOVERY}"
            )));
        }
        if !(1..=50).contains(&items.len()) {
            return Err(invalid(
                "preflight.items: 批量必须 1..50 项；单条使用 source_id/source_type/selection:[目标]",
            ));
        }
        if !(1..=256 * 1024 * 1024).contains(&self.max_bytes)
            || !(1..=1800).contains(&self.timeout_seconds)
        {
            return Err(invalid(
                "preflight.limits/timeout_seconds: 批量 max_bytes 必须 1..268435456，timeout_seconds 为 1..1800（默认 30）；单项仍受 20 MiB/120 秒上限保护",
            ));
        }
        Ok(items
            .iter()
            .map(|i| Plan {
                items: None,
                source_id: i.source_id.clone(),
                source_type: i.source_type.clone(),
                selection: vec![i.target.clone()],
                max_bytes: self.max_bytes.min(documents::MAX_FILE_BYTES as u64),
                timeout_seconds: self.timeout_seconds,
                subtitle_language: i.subtitle_language.clone(),
            })
            .collect())
    }
}
fn validate_item(c: &Connection, p: &Plan, policy: Policy) -> Result<()> {
    if ![
        "http_html",
        "http_pdf",
        "http_text",
        "local_import",
        "yt_dlp_subtitle",
    ]
    .contains(&p.source_type.as_str())
    {
        return Err(invalid(
            "source_type: 必填且仅支持 http_html/http_pdf/http_text/local_import/yt_dlp_subtitle；公开 Google Slides 用 http_pdf，YouTube 字幕用 yt_dlp_subtitle",
        ));
    }
    if let Some(language) = &p.subtitle_language {
        let valid = language.split(',').count() <= 8
            && language.split(',').all(|language| {
                language.len() <= 32
                    && language.starts_with(|c: char| c.is_ascii_alphabetic())
                    && language.split('-').all(|part| {
                        (1..=8).contains(&part.len())
                            && part.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
            });
        if p.source_type != "yt_dlp_subtitle" || !valid {
            return Err(invalid(
                "subtitle_language requires yt_dlp_subtitle and 1..8 comma-separated language tags",
            ));
        }
    }
    let source: String = c
        .query_row(
            "SELECT source_uri FROM materials WHERE id=?1",
            [&p.source_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("source_id: 来源记录不存在；不是域名或讲次名称。用 inspect(kind=\"source\",subject=主题ID或slug,source_uri=完整来源URL) 定位；无记录时由 AI 查官方公开资料并 prepare(kind=\"material_sources\",payload={{subject_id,sources:[{{source_uri,title}}]}})，完整预览确认后再预检；{RECOVERY}")))?;
    if p.source_type == "local_import" {
        documents::import_path(instance_root(c)?, Path::new(&p.selection[0]))?;
    } else {
        let target = url(&p.selection[0], policy).map_err(|e| invalid(format!("target: 必须使用已登记来源的完整 HTTP(S) URL，不能传讲次或资料名称；用 inspect(kind=\"source\",id=source_id) 核对；{e}")))?;
        if p.source_type == "yt_dlp_subtitle" {
            youtube_url(&p.selection[0], policy)?;
        }
        if source != p.selection[0]
            && !reqwest::Url::parse(&source).is_ok_and(|u| {
                matches!(u.host_str(), Some("docs.google.com" | "drive.google.com"))
                    && google_download_url(&u, &p.source_type) == target
            })
        {
            return Err(invalid(
                "target does not match registered material source_uri: URL 目标不匹配；用 inspect(kind=\"source\",id=source_id) 核对主题和 source_uri，selection[0]/items[n].target 使用该完整 URL（或受支持的 Google 导出 URL），不能使用资料名称；缺失的目标先 prepare(kind=\"material_sources\") 完整预览确认",
            ));
        }
    }
    Ok(())
}
fn instance_root(c: &Connection) -> Result<&Path> {
    c.path()
        .map(Path::new)
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or_else(|| invalid("instance path"))
}
pub fn preflight(c: &mut Connection, p: &Plan, policy: Policy) -> Result<Value> {
    for (index, item) in p.split()?.iter().enumerate() {
        validate_item(c, item, policy).map_err(|e| {
            let location = if p.items.is_some() {
                format!("preflight.items[{index}]")
            } else {
                "preflight.single".into()
            };
            match e {
                Error::NotFound(s) => Error::NotFound(format!("{location}: {s}")),
                Error::InvalidInput(s) => invalid(format!("{location}: {s}；{RECOVERY}")),
                // 保留原始系统错误，避免将数据库或文件 I/O 故障误报为参数错误。
                e => e,
            }
        })?;
    }
    let body = serde_json::to_string(p)?;
    let digest = objects::sha(body.as_bytes());
    db::with_write_tx(c, |tx| {
        tx.execute(
            "INSERT OR IGNORE INTO acquisition_plans VALUES(?1,?2,?3)",
            params![digest, body, p.max_bytes as i64],
        )?;
        Ok(json!({"plan_digest":digest,"byte_budget":p.max_bytes}))
    })
}
/// 只改写请求地址，计划与候选仍保留登记时的 URL。
pub fn google_download_url(u: &reqwest::Url, kind: &str) -> reqwest::Url {
    let parts: Vec<_> = u.path().split('/').skip(1).collect();
    let valid = |id: &str| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let target = match (u.host_str(), parts.as_slice()) {
        (_, [_, "d", _, "export", ..]) => return u.clone(),
        (Some("docs.google.com"), ["presentation", "d", id, ..])
            if valid(id) && kind == "http_pdf" =>
        {
            format!("https://docs.google.com/presentation/d/{id}/export/pdf")
        }
        (Some("docs.google.com"), ["document", "d", id, ..]) if valid(id) => {
            let format = match kind {
                "http_pdf" => "pdf",
                "http_text" => "txt",
                "http_html" => "html",
                _ => return u.clone(),
            };
            format!("https://docs.google.com/document/d/{id}/export?format={format}")
        }
        (Some("drive.google.com"), path) => {
            let id = match path {
                ["file", "d", id, ..] => id.to_string(),
                ["open"] => u
                    .query_pairs()
                    .find(|(k, _)| k == "id")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default(),
                _ => return u.clone(),
            };
            if !valid(&id) {
                return u.clone();
            }
            format!("https://drive.google.com/uc?export=download&id={id}")
        }
        _ => return u.clone(),
    };
    reqwest::Url::parse(&target).expect("fixed URL with ASCII identifier")
}
const AUTH: &str = "auth_required_use_gdrive_or_browser";
fn check_export_response(bytes: &[u8], html: bool) -> Result<()> {
    if html || !bytes.starts_with(b"%PDF-") {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]).to_ascii_lowercase();
        if [
            "virus scan",
            "download_warning",
            "confirm=",
            "name=\"confirm\"",
            "name='confirm'",
        ]
        .iter()
        .any(|s| head.contains(s))
        {
            return Err(invalid("virus_scan_large_file_use_gdrive_or_browser"));
        }
        if html || head.contains("accounts.google.com") || head.contains("servicelogin") {
            return Err(invalid(AUTH));
        }
    }
    Ok(())
}
async fn resolve(u: &reqwest::Url, policy: Policy) -> Result<Vec<std::net::SocketAddr>> {
    let host = u.host_str().unwrap().trim_matches(['[', ']']);
    let addresses: Vec<_> = tokio::net::lookup_host((host, u.port_or_known_default().unwrap()))
        .await
        .map_err(invalid)?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|a| !permitted(a.ip(), policy)) {
        return Err(invalid("SSRF resolved address"));
    }
    Ok(addresses)
}
pub async fn download(p: &Plan, policy: Policy) -> Result<Vec<u8>> {
    let mut remaining = p.max_bytes;
    tokio::time::timeout(
        Duration::from_secs(p.timeout_seconds),
        download_chain(p, policy, &mut remaining),
    )
    .await
    .map_err(invalid)?
}
async fn download_chain(p: &Plan, policy: Policy, shared: &mut u64) -> Result<Vec<u8>> {
    let mut current = google_download_url(&url(&p.selection[0], policy)?, &p.source_type);
    let google = matches!(
        current.host_str(),
        Some("docs.google.com" | "drive.google.com")
    );
    let mut remaining = p.max_bytes.min(documents::MAX_FILE_BYTES as u64);
    for hop in 0..=5 {
        let u = url(current.as_str(), policy)?;
        if u.host_str() == Some("accounts.google.com") {
            return Err(invalid(AUTH));
        }
        let addresses = resolve(&u, policy).await?;
        let host = u.host_str().unwrap().trim_matches(['[', ']']);
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(invalid)?;
        let mut r = client.get(u.clone()).send().await.map_err(invalid)?;
        let redirect = matches!(r.status().as_u16(), 301 | 302 | 303 | 307 | 308);
        if r.status().is_redirection() && !redirect {
            return Err(invalid("unsupported redirect"));
        }
        if redirect {
            let location = r
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| invalid("missing Location"))?
                .to_str()
                .map_err(invalid)?;
            current = u.join(location).map_err(invalid)?;
            if current.host_str() == Some("accounts.google.com") {
                return Err(invalid(AUTH));
            }
            if current.origin() != u.origin() {
                url(current.as_str(), Policy::default())?;
            }
        }
        if redirect && hop == 5 {
            return Err(invalid("too many redirects"));
        }
        if r.content_length().is_some_and(|n| n > remaining) {
            return Err(invalid("byte budget exceeded"));
        }
        let mut out = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(invalid)? {
            *shared = shared.saturating_sub(chunk.len() as u64);
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or_else(|| invalid("byte budget exceeded"))?;
            if !redirect {
                out.extend_from_slice(&chunk);
            }
        }
        if redirect {
            if remaining == 0 {
                return Err(invalid("byte budget exceeded"));
            }
            continue;
        }
        if matches!(p.source_type.as_str(), "http_pdf" | "http_text") {
            let html = r
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .is_some_and(|v| {
                    v.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .eq_ignore_ascii_case("text/html")
                });
            // 普通纯文本可能合法提到病毒扫描或登录，避免误判为 Google 确认页。
            if google || html || p.source_type == "http_pdf" {
                check_export_response(&out, html)?;
            }
        }
        r.error_for_status().map_err(invalid)?;
        return Ok(out);
    }
    Err(invalid("too many redirects"))
}
pub fn candidate(
    c: &mut Connection,
    root: &Path,
    p: &Plan,
    job: Option<&str>,
    bytes: &[u8],
) -> Result<Value> {
    candidate_generation(c, root, p, job, bytes, None)
}
fn candidate_generation(
    c: &mut Connection,
    root: &Path,
    p: &Plan,
    job: Option<&str>,
    bytes: &[u8],
    generation: Option<(i64, usize, bool)>,
) -> Result<Value> {
    if bytes.len() as u64 > p.max_bytes
        || bytes.len() > documents::MAX_FILE_BYTES
        || p.selection.len() != 1
    {
        return Err(invalid("byte budget exceeded"));
    }
    let local_html = p.source_type == "local_import"
        && Path::new(&p.selection[0])
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    let source_type = if local_html {
        "http_html"
    } else {
        &p.source_type
    };
    let (mime, text) = match source_type {
        "http_html" => (
            "text/html".to_string(),
            Some(
                documents::html(bytes)?["text"]
                    .as_str()
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec(),
            ),
        ),
        "http_text" => {
            if std::str::from_utf8(bytes)
                .map_err(invalid)?
                .trim()
                .is_empty()
            {
                return Err(invalid("non-empty UTF-8 text required"));
            }
            ("text/plain; charset=utf-8".into(), None)
        }
        "yt_dlp_subtitle" => {
            let vtt = std::str::from_utf8(bytes)
                .map_err(invalid)?
                .trim_start_matches('\u{feff}');
            if !vtt.lines().next().is_some_and(|line| {
                line == "WEBVTT" || line.starts_with("WEBVTT ") || line.starts_with("WEBVTT\t")
            }) || !vtt.lines().any(|line| {
                line.split_once(" --> ").is_some_and(|(start, end)| {
                    let Some(start) = cue_time(start.trim()) else {
                        return false;
                    };
                    end.split_whitespace()
                        .next()
                        .and_then(cue_time)
                        .is_some_and(|end| end > start)
                })
            }) {
                return Err(invalid("WebVTT with timed cues required"));
            }
            (
                "text/vtt; charset=utf-8".into(),
                Some(clean_subtitle(bytes)?),
            )
        }
        _ => {
            let m = documents::validate(bytes)?;
            if p.source_type == "http_pdf" && m.mime != "application/pdf" {
                return Err(invalid("PDF required"));
            }
            (m.mime, None)
        }
    };
    let original = objects::put_bytes(root, bytes)?;
    let text_sha = text
        .as_ref()
        .map(|t| objects::put_bytes(root, t))
        .transpose()?;
    let id = match (job, generation) {
        (Some(j), Some((_, index, _))) => format!("{j}-{index:02}"),
        _ => db::id(),
    };
    db::with_write_tx(c, |tx| {
        if let Some(job) = job {
            let state: String = tx.query_row(
                "SELECT state FROM acquisition_jobs WHERE id=?1",
                [job],
                |r| r.get(0),
            )?;
            let current: i64 = tx.query_row(
                "SELECT retries FROM acquisition_jobs WHERE id=?1",
                [job],
                |r| r.get(0),
            )?;
            if state != "running" || generation.is_some_and(|(g, _, _)| g != current) {
                return Err(invalid("job cancelled"));
            }
        }
        objects::register(tx, &original, bytes.len(), "material_candidate")?;
        if let (Some(t), Some(h)) = (&text, &text_sha) {
            objects::register(tx, h, t.len(), "extracted_text")?;
        }
        // 批量条目及本地导入使用登记来源。保留旧单条网络计划的目标地址语义。
        let registered =
            p.source_type == "local_import" || generation.is_some_and(|(_, _, batch)| batch);
        tx.execute(
            "INSERT INTO acquisition_candidates
             SELECT ?1,?2,subject_id,title,CASE WHEN ?3 THEN source_uri ELSE ?9 END,?4,?5,?6,?7
             FROM materials WHERE id=?8",
            params![
                id,
                job,
                registered,
                original,
                text_sha,
                mime,
                db::now(),
                p.source_id,
                p.selection[0]
            ],
        )?;
        if tx.changes() != 1 {
            return Err(invalid("source missing"));
        }
        Ok(json!({"candidate_id":id,"original_sha":original,"text_sha":text_sha,"mime":mime}))
    })
}
// 独立文件句柄随工作线程转移，异常退出时操作系统也会释放锁。
fn try_job_lock(root: &Path, id: &str) -> Result<Option<fs::File>> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(invalid("job id"));
    }
    let dir = root.join("locks");
    db::reject_reparse(&dir)?;
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("acq-job-{id}.lock"));
    db::reject_reparse(&path)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}
pub fn job(c: &Connection, id: &str) -> Result<Value> {
    crate::mcp::guard(c)?;
    let (state, generation, total, error): (String, i64, i64, Option<String>) = c.query_row(
        "SELECT j.state,j.retries,COALESCE(json_array_length(p.body,'$.items'),1),e.message
         FROM acquisition_jobs j JOIN acquisition_plans p ON p.digest=j.plan_digest
         LEFT JOIN acquisition_errors e ON j.id=e.job_id WHERE j.id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let stale = state == "running" && try_job_lock(instance_root(c)?, id)?.is_some();
    let mut stmt = c.prepare(
        "SELECT id,original_sha,mime,source_uri,title FROM acquisition_candidates
         WHERE job_id=?1 ORDER BY id",
    )?;
    let candidates = stmt
        .query_map([id], |r| {
            Ok(json!({
                "candidate_id":r.get::<_,String>(0)?,"sha":r.get::<_,String>(1)?,
                "mime":r.get::<_,String>(2)?,"source_uri":r.get::<_,String>(3)?,
                "title":r.get::<_,String>(4)?
            }))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let failed = if state == "failed" {
        (total as usize).saturating_sub(candidates.len())
    } else {
        0
    };
    Ok(json!({
        "id":id,"job_id":id,"state":state,"stale":stale,"retries":generation,
        "total_items":total,"succeeded_count":candidates.len(),"failed_count":failed,
        "candidates":candidates,"error":error
    }))
}
fn failure(index: usize, item: &Plan, e: Error) -> Value {
    json!({"index":index,"source_id":item.source_id,"target":item.selection[0],"error":e.to_string()})
}
pub fn import(c: &mut Connection, root: &Path, p: &Plan) -> Result<Value> {
    let items = p.split()?;
    if items.iter().any(|x| x.source_type != "local_import") {
        return Err(invalid("docs import requires local_import"));
    }
    let mut remaining = p.max_bytes;
    if p.items.is_none() {
        preflight(c, p, Policy::default())?;
        return candidate(
            c,
            root,
            p,
            None,
            &documents::read_import(root, Path::new(&p.selection[0]), &mut remaining)?,
        );
    }
    let mut candidates = vec![];
    let mut failed = vec![];
    let deadline = Instant::now() + Duration::from_secs(p.timeout_seconds);
    for (index, mut item) in items.into_iter().enumerate() {
        let result = (|| {
            if Instant::now() >= deadline {
                return Err(invalid("batch timeout"));
            }
            if remaining == 0 {
                return Err(invalid("byte budget exceeded"));
            }
            validate_item(c, &item, Policy::default())?;
            item.max_bytes = item.max_bytes.min(remaining);
            let bytes =
                documents::read_import(root, Path::new(&item.selection[0]), &mut remaining)?;
            let mut v = candidate(c, root, &item, None, &bytes)?;
            v["index"] = json!(index);
            v["source_id"] = json!(item.source_id);
            Ok(v)
        })();
        match result {
            Ok(v) => candidates.push(v),
            Err(e) => failed.push(failure(index, &item, e)),
        }
    }
    Ok(
        json!({"total_items":candidates.len()+failed.len(),"succeeded_count":candidates.len(),"failed_count":failed.len(),"candidates":candidates,"failed":failed}),
    )
}
fn running(c: &Connection, id: &str, generation: i64) -> Result<()> {
    if !c.query_row(
        "SELECT state='running' AND retries=?2 FROM acquisition_jobs WHERE id=?1",
        params![id, generation],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(invalid("job cancelled"));
    }
    Ok(())
}
fn run_job(
    c: &mut Connection,
    root: &Path,
    id: &str,
    generation: i64,
    p: Plan,
    policy: Policy,
) -> Result<Option<String>> {
    let deadline = Instant::now() + Duration::from_secs(p.timeout_seconds);
    let items = p.split()?;
    let total = items.len();
    let mut errors = vec![];
    let mut youtube = false;
    let mut remaining = p.max_bytes;
    // 序号与不可变计划绑定，即使多个条目来源、路径相同也能独立恢复。
    let mut done = HashSet::new();
    {
        let mut stmt=c.prepare("SELECT a.id,o.size_bytes FROM acquisition_candidates a JOIN objects o ON a.original_sha=o.sha WHERE a.job_id=?1")?;
        for row in stmt.query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })? {
            let (key, size) = row?;
            done.insert(key);
            remaining = remaining.saturating_sub(size);
        }
    }
    for (index, mut item) in items.into_iter().enumerate() {
        if done.contains(&format!("{id}-{index:02}")) {
            continue;
        }
        running(c, id, generation)?;
        let result = (|| -> Result<()> {
            if remaining == 0 {
                return Err(invalid("byte budget exceeded"));
            }
            if Instant::now() >= deadline {
                return Err(invalid("batch timeout"));
            }
            validate_item(c, &item, policy)?;
            if item.source_type == "yt_dlp_subtitle"
                && std::mem::replace(&mut youtube, true)
                && !policy.allow_loopback
            {
                std::thread::sleep(
                    Duration::from_millis(1500)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
                running(c, id, generation)?;
            }
            if Instant::now() >= deadline {
                return Err(invalid("batch timeout"));
            }
            let item_deadline = deadline.min(Instant::now() + Duration::from_secs(120));
            item.max_bytes = item.max_bytes.min(remaining);
            let bytes = match item.source_type.as_str() {
                "local_import" => {
                    documents::read_import(root, Path::new(&item.selection[0]), &mut remaining)?
                }
                "yt_dlp_subtitle" => subtitle_job(
                    c,
                    root,
                    id,
                    &item,
                    generation,
                    policy,
                    item_deadline,
                    &mut remaining,
                )?,
                _ => {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(async {
                        let work=tokio::time::timeout_at(item_deadline.into(),download_chain(&item,policy,&mut remaining));
                        tokio::pin!(work);
                        loop {
                            tokio::select! {
                                result = &mut work => break result.map_err(invalid)?,
                                _ = tokio::time::sleep(Duration::from_millis(20)) => running(c,id,generation)?,
                            }
                        }
                    })?
                }
            };
            if Instant::now() >= deadline {
                return Err(invalid("batch timeout"));
            }
            candidate_generation(
                c,
                root,
                &item,
                Some(id),
                &bytes,
                Some((generation, index, p.items.is_some())),
            )?;
            Ok(())
        })();
        if let Err(e) = result {
            if p.items.is_none() {
                return Err(e);
            }
            errors.push(failure(index, &item, e));
        }
    }
    Ok((!errors.is_empty()).then(||json!({"total":total,"succeeded":total-errors.len(),"failed":errors.len(),"errors":errors}).to_string()))
}
pub fn action(
    c: &mut Connection,
    root: &Path,
    action: &str,
    digest: Option<&str>,
    id: Option<&str>,
    policy: Policy,
) -> Result<Value> {
    crate::mcp::guard(c)?;
    let need = |v: Option<&str>| {
        v.map(str::to_string)
            .ok_or_else(|| invalid("identifier required"))
    };
    if action == "check" {
        return job(c, &need(id)?);
    }
    if action == "cancel" {
        let id = need(id)?;
        db::with_write_tx(c, |tx| {
            tx.execute("UPDATE acquisition_jobs SET state='cancelled' WHERE id=?1 AND state IN ('queued','running')",[&id])?;
            if tx.changes() != 1 {
                return Err(invalid("job transition"));
            }
            job(tx, &id)
        })
    } else {
        let id = if action == "start" {
            db::id()
        } else {
            need(id)?
        };
        let (plan, generation, registration) = db::with_write_tx(c, |tx| {
            if action == "start" {
                tx.execute(
                    "INSERT INTO acquisition_jobs(id,plan_digest,state) VALUES(?1,?2,'running')",
                    params![id, need(digest)?],
                )?;
            } else if action == "retry" {
                let _: i64 =
                    tx.query_row("SELECT 1 FROM acquisition_jobs WHERE id=?1", [&id], |r| {
                        r.get(0)
                    })?;
            } else {
                return Err(invalid("action"));
            }
            let registration =
                try_job_lock(root, &id)?.ok_or_else(|| invalid("job is still running"))?;
            if action == "retry" {
                tx.execute("UPDATE acquisition_jobs SET state='running',retries=retries+1 WHERE id=?1 AND state IN ('failed','cancelled','running') AND retries<3",[&id])?;
                if tx.changes() != 1 {
                    return Err(invalid("retry limit/transition"));
                }
            }
            let row: (String, i64) = tx.query_row(
                "SELECT p.body, j.retries FROM acquisition_plans p JOIN acquisition_jobs j ON j.plan_digest=p.digest WHERE j.id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            tx.execute("DELETE FROM acquisition_errors WHERE job_id=?1", [&id])?;
            Ok((serde_json::from_str::<Plan>(&row.0)?, row.1, registration))
        })?;
        let root = root.to_path_buf();
        let jid = id.clone();
        std::thread::Builder::new().spawn(move || {
            let _guard=registration;
            let Ok(mut c)=db::connect(&root) else{return};
            let error=run_job(&mut c,&root,&jid,generation,plan,policy)
                .unwrap_or_else(|e|Some(e.to_string()));
            let state=if error.is_some(){"failed"}else{"succeeded"};
            let _=db::with_write_tx(&mut c,|tx|{
                let changed=tx.execute(
                    "UPDATE acquisition_jobs SET state=?3 WHERE id=?1 AND state='running' AND retries=?2",
                    params![jid,generation,state],
                )?;
                if changed==1 {
                    if let Some(message)=&error {
                        tx.execute("INSERT OR REPLACE INTO acquisition_errors VALUES(?1,?2)",params![jid,message])?;
                    }
                }
                Ok(())
            });
        })?;
        job(c, &id)
    }
}
// WebVTT 时间戳为 [HH:]MM:SS.mmm，小时允许超过两位。
fn cue_time(s: &str) -> Option<u64> {
    let (time, ms) = s.split_once('.')?;
    let mut parts = time.rsplit(':');
    let seconds = parts.next()?;
    let minutes = parts.next()?;
    let hours = parts.next().unwrap_or("00");
    if parts.next().is_some()
        || seconds.len() != 2
        || minutes.len() != 2
        || hours.len() < 2
        || ms.len() != 3
        || ![hours, minutes, seconds, ms]
            .iter()
            .all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let m = minutes.parse::<u64>().ok()?;
    let s = seconds.parse::<u64>().ok()?;
    if m >= 60 || s >= 60 {
        return None;
    }
    hours
        .parse::<u64>()
        .ok()?
        .checked_mul(3600000)?
        .checked_add(m * 60000 + s * 1000 + ms.parse::<u64>().ok()?)
}
pub fn clean_subtitle(bytes: &[u8]) -> Result<Vec<u8>> {
    let s = std::str::from_utf8(bytes).map_err(invalid)?;
    let mut out = String::new();
    let lines: Vec<_> = s
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .collect();
    for block in lines.split(|line| line.is_empty()) {
        let Some(first) = block.first() else { continue };
        if matches!(
            first.split_whitespace().next(),
            Some("WEBVTT" | "NOTE" | "STYLE" | "REGION")
        ) {
            continue;
        }
        let Some(start) = block.iter().position(|line| line.contains("-->")) else {
            continue;
        };
        out.push_str(block[start]);
        out.push('\n');
        for line in &block[start + 1..] {
            let mut clean = String::new();
            let mut tag = false;
            for ch in line.chars() {
                match ch {
                    '<' => tag = true,
                    '>' => tag = false,
                    _ if !tag => clean.push(ch),
                    _ => (),
                }
            }
            if !clean.is_empty() {
                out.push_str(&clean);
                out.push('\n');
            }
        }
    }
    if out.trim().is_empty() {
        return Err(invalid("empty subtitle"));
    }
    Ok(out.into_bytes())
}

fn youtube_url(value: &str, policy: Policy) -> Result<reqwest::Url> {
    let u = url(value, policy)?;
    let host = u.host_str().unwrap();
    if policy.allow_loopback
        && (host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()))
    {
        return Ok(u);
    }
    if u.scheme() != "https"
        || !matches!(
            host,
            "youtube.com"
                | "www.youtube.com"
                | "m.youtube.com"
                | "music.youtube.com"
                | "youtu.be"
                | "youtube-nocookie.com"
                | "www.youtube-nocookie.com"
        )
    {
        return Err(invalid("trusted HTTPS YouTube URL required"));
    }
    Ok(u)
}
fn check_tool_url(value: &str, deadline: Instant, policy: Policy) -> Result<()> {
    let u = youtube_url(value, policy)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        use std::net::ToSocketAddrs;
        let host = u.host_str().unwrap().trim_matches(['[', ']']);
        let _ = tx.send(
            (host, u.port_or_known_default().unwrap())
                .to_socket_addrs()
                .map(|mut a| a.len() > 0 && a.all(|addr| permitted(addr.ip(), policy))),
        );
    });
    if !rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(invalid)??
    {
        return Err(invalid("SSRF resolved address"));
    }
    Ok(())
}

fn run_tool(
    dir: &Path,
    args: Vec<String>,
    output: Option<&Path>,
    budget: u64,
    shared: &mut u64,
    deadline: Instant,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    let mut charged = 0;
    let log = dir.join("stderr.log");
    db::reject_reparse(&log)?;
    check()?;
    if Instant::now() >= deadline {
        return Err(invalid("yt-dlp timed out"));
    }
    let bin = std::env::var_os("LA_YTDLP_BIN").unwrap_or_else(|| "yt-dlp".into());
    let mut child = crate::windows::JobProcess::spawn_without_proxy(
        Path::new(&bin),
        &args,
        output.map(fs::File::create_new).transpose()?,
        fs::File::create_new(&log)?,
    )?;
    loop {
        check()?;
        if Instant::now() >= deadline {
            return Err(invalid("yt-dlp timed out"));
        }
        let status = child.try_wait()?;
        let mut total = 0;
        for f in fs::read_dir(dir)? {
            let f = f?;
            db::reject_reparse(&f.path())?;
            if f.path() == log {
                if f.metadata()?.len() > 1024 * 1024 {
                    return Err(invalid("stderr too large"));
                }
            } else {
                total += f.metadata()?.len();
            }
        }
        if total > charged {
            *shared = shared.saturating_sub(total - charged);
            charged = total;
        }
        if total > budget {
            return Err(invalid("yt-dlp byte budget exceeded"));
        }
        if let Some(code) = status {
            drop(child);
            documents::safe_file(&log)?;
            let bytes = fs::read(&log)?;
            fs::remove_file(&log)?;
            let message = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
            let limited = message.lines().any(|line| {
                line.contains("http")
                    && line
                        .split(|c: char| !c.is_ascii_digit())
                        .any(|n| n == "429")
            }) || message.contains("too many requests");
            if limited || code != 0 {
                let reason = if limited {
                    "rate_limited_429"
                } else {
                    "failed"
                };
                let tail = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(512)..]);
                return Err(invalid(format!("yt-dlp {reason} exit code {code}: {tail}")));
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn expand_playlist(
    value: &str,
    max_items: usize,
    timeout_seconds: u64,
    policy: Policy,
) -> Result<Value> {
    if max_items == 0 {
        return Err(invalid("positive max_items required"));
    }
    if !(1..=120).contains(&timeout_seconds) {
        return Err(invalid("timeout 1..120 seconds required"));
    }
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    check_tool_url(value, deadline, policy)?;
    let dir = std::env::temp_dir().join(format!("la-playlist-{}", db::id()));
    db::reject_reparse(&dir)?;
    fs::create_dir(&dir)?;
    let result = (|| {
        let output = dir.join("playlist.json");
        let mut remaining = 8 * 1024 * 1024;
        run_tool(
            &dir,
            vec![
                "--ignore-config".into(),
                "--proxy".into(),
                "".into(),
                "--flat-playlist".into(),
                "--dump-single-json".into(),
                "--playlist-end".into(),
                max_items.to_string(),
                "--".into(),
                value.into(),
            ],
            Some(&output),
            remaining,
            &mut remaining,
            deadline,
            || Ok(()),
        )?;
        documents::safe_file(&output)?;
        let data: Value = serde_json::from_slice(&fs::read(output)?)?;
        let items = match data.get("entries") {
            Some(v) => v
                .as_array()
                .ok_or_else(|| invalid("playlist entries"))?
                .as_slice(),
            None => std::slice::from_ref(&data),
        };
        let mut entries = Vec::new();
        for (i, item) in items.iter().take(max_items).enumerate() {
            let id = item["id"].as_str().ok_or_else(|| invalid("video id"))?;
            let link = item["webpage_url"]
                .as_str()
                .or_else(|| item["url"].as_str())
                .unwrap_or("");
            let link = if link.is_empty() || link == id {
                format!("https://www.youtube.com/watch?v={id}")
            } else {
                link.to_owned()
            };
            entries.push(json!({"index":i+1,"video_id":id,"title":item["title"],"url":link}));
        }
        Ok(
            json!({"playlist_title":data["title"],"playlist_url":value,"count":entries.len(),"entries":entries}),
        )
    })();
    if db::reject_reparse(&dir).is_ok() {
        let _ = fs::remove_dir_all(&dir);
    }
    result
}

fn subtitle_job(
    c: &Connection,
    root: &Path,
    id: &str,
    p: &Plan,
    generation: i64,
    policy: Policy,
    deadline: Instant,
    shared: &mut u64,
) -> Result<Vec<u8>> {
    check_tool_url(&p.selection[0], deadline, policy)?;
    let dir = root.join("tmp").join(format!("acquire-{id}-{generation}"));
    db::reject_reparse(&dir)?;
    fs::create_dir_all(root.join("tmp"))?;
    fs::create_dir(&dir)?;
    let result = (|| {
        let languages = p
            .subtitle_language
            .as_deref()
            .unwrap_or("en-US,en,en-orig,zh-Hans,zh-CN,zh");
        for flag in ["--write-subs", "--write-auto-subs"] {
            for language in languages.split(',') {
                let args = vec![
                    "--ignore-config".into(),
                    "--proxy".into(),
                    "".into(),
                    "--skip-download".into(),
                    "--no-playlist".into(),
                    flag.into(),
                    "--sub-format".into(),
                    "vtt".into(),
                    "--sub-langs".into(),
                    format!("^{language}$"),
                    "--output".into(),
                    dir.join("lecture.%(ext)s").to_string_lossy().into_owned(),
                    "--".into(),
                    p.selection[0].clone(),
                ];
                run_tool(
                    &dir,
                    args,
                    None,
                    p.max_bytes.min(*shared),
                    shared,
                    deadline,
                    || {
                        let active: bool = c.query_row(
                        "SELECT state='running' AND retries=?2 FROM acquisition_jobs WHERE id=?1",
                        params![id, generation],
                        |r| r.get(0),
                    )?;
                        if !active {
                            return Err(invalid("subtitle cancelled"));
                        }
                        Ok(())
                    },
                )?;
                let mut subtitle = None;
                for f in fs::read_dir(&dir)? {
                    let path = f?.path();
                    if path.extension().is_some_and(|e| e == "vtt") {
                        documents::safe_file(&path)?;
                        if subtitle.is_some() {
                            return Err(invalid("expected one selected WebVTT track"));
                        }
                        subtitle = Some(fs::read(path)?);
                    }
                }
                if let Some(bytes) = subtitle {
                    return Ok(bytes);
                }
            }
        }
        Err(invalid("selected WebVTT track not available"))
    })();
    // 所有子进程句柄已关闭；仅移除本任务创建的隔离目录。
    let absolute = std::path::absolute(&dir)?;
    let expected = std::path::absolute(root.join("tmp"))?;
    if absolute.starts_with(&expected)
        && absolute.parent() == Some(expected.as_path())
        && db::reject_reparse(&absolute).is_ok()
    {
        let _ = std::fs::remove_dir_all(&absolute);
    }
    result
}
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct MaterialSources {
    pub subject_id: String,
    #[schemars(length(min = 1))]
    pub sources: Vec<MaterialSource>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct MaterialSource {
    pub source_uri: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct MaterialAttach {
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::mcp::selector_string"
    )]
    #[schemars(with = "String", length(min = 1), regex(pattern = r"\S"))]
    pub subject: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::mcp::selector_string"
    )]
    #[schemars(with = "String", length(min = 1), regex(pattern = r"\S"))]
    pub task_key: Option<String>,
}

// 复用 v3 的资料预览存储类型，继续读取此前只含 candidate_id 的预览。
#[derive(Deserialize)]
#[serde(untagged)]
enum MaterialPlan {
    Sources(MaterialSources),
    Attach(AttachRequest),
}

pub(crate) fn valid_source(uri: &str) -> bool {
    if let Some(path) = uri.strip_prefix("local://") {
        return path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !matches!(b, b'#' | b'?' | b'\\'))
        });
    }
    url(uri, Policy::default()).is_ok_and(|u| u.fragment().is_none() && u.as_str() == uri)
}
fn source_details(c: &Connection, p: &MaterialSources) -> Result<Value> {
    let subject = c
        .query_row(
            "SELECT title FROM subjects WHERE id=?1",
            [&p.subject_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound(p.subject_id.clone()))?;
    if p.sources.is_empty() {
        return Err(invalid("sources is empty"));
    }
    let mut uris = std::collections::HashSet::new();
    let mut details = Vec::with_capacity(p.sources.len());
    for source in &p.sources {
        if !valid_source(&source.source_uri)
            || source.title.trim().is_empty()
            || !uris.insert(&source.source_uri)
        {
            return Err(invalid(
                "provide unique local:// paths or canonical source URLs without fragments and non-empty titles",
            ));
        }
        let existing = c
            .query_row(
                "SELECT id,title FROM materials WHERE subject_id=?1 AND source_uri=?2",
                params![p.subject_id, source.source_uri],
                |row| Ok(json!({"id":row.get::<_, String>(0)?, "title":row.get::<_, String>(1)?})),
            )
            .optional()?;
        details
            .push(json!({"source_uri":source.source_uri,"title":source.title,"existing":existing}));
    }
    Ok(json!({"subject_id":p.subject_id,"subject":subject,"sources":details}))
}

fn task_details(c: &Connection, subject_id: &str, task_id: &str) -> Result<Value> {
    c.query_row(
        "SELECT title,local_key FROM tasks WHERE id=?1 AND subject_id=?2",
        params![task_id, subject_id],
        |row| Ok(json!({"id":task_id,"title":row.get::<_, String>(0)?,"local_key":row.get::<_, String>(1)?,"locator":"all"})),
    ).optional()?.ok_or_else(|| Error::NotFound(format!(
        "task {task_id} in subject {subject_id}; verify course and task via overview(view=tasks,filter=title)"
    )))
}

pub fn prepare_sources(c: &mut Connection, root: &Path, p: &MaterialSources) -> Result<Preview> {
    crate::mcp::guard(c)?;
    let details = source_details(c, p)?;
    store_material_preview(c, root, p, &details, "# 资料来源登记完整预览")
}

fn attach_details(c: &Connection, p: &MaterialAttach) -> Result<Value> {
    let mut details = c.query_row(
        "SELECT subject_id,title,source_uri,original_sha,text_sha,mime FROM acquisition_candidates WHERE id=?1",
        [&p.candidate_id],
        |r| Ok(json!({
            "subject_id": r.get::<_,String>(0)?, "title": r.get::<_,String>(1)?,
            "source_uri": r.get::<_,String>(2)?, "original_sha": r.get::<_,String>(3)?,
            "text_sha": r.get::<_,Option<String>>(4)?, "mime": r.get::<_,String>(5)?
        })),
    ).optional()?.ok_or_else(|| Error::NotFound(format!(
        "candidate {}; verify candidate_id via acquisition(action=check,job_id=...)", p.candidate_id
    )))?;
    if let Some(task_id) = crate::mcp::resolve_task(
        c,
        p.task_id.as_deref(),
        p.subject.as_deref(),
        p.task_key.as_deref(),
    )? {
        details["task"] = task_details(c, details["subject_id"].as_str().unwrap(), &task_id)?;
    }
    Ok(details)
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
#[schemars(inline, transform = attach_schema)]
pub enum AttachRequest {
    Single(MaterialAttach),
    Batch {
        #[schemars(length(min = 1, max = 100))]
        items: Vec<MaterialAttach>,
    },
}
fn attach_schema(schema: &mut schemars::Schema) {
    schema.insert("type".into(), json!("object"));
}
impl AttachRequest {
    fn items(&self) -> &[MaterialAttach] {
        match self {
            Self::Single(i) => std::slice::from_ref(i),
            Self::Batch { items } => items,
        }
    }
}
#[derive(PartialEq)]
struct Content(String, String, Option<String>);
struct Versions {
    next: i64,
    latest: Option<(i64, Content)>,
}
fn attachment_plan(c: &Connection, p: &AttachRequest) -> Result<Value> {
    let items = p.items();
    if !(1..=100).contains(&items.len()) {
        return Err(invalid("attach 1..100 items"));
    }
    let mut seen = HashSet::new();
    let mut versions = std::collections::HashMap::new();
    let mut rows = Vec::new();
    for item in items {
        let mut d = attach_details(c, item).map_err(|err| {
            let context = |msg: String| format!("attachment items[{}]: {msg}", rows.len());
            match err {
                Error::NotFound(msg) => Error::NotFound(context(msg)),
                Error::InvalidInput(msg) => Error::InvalidInput(context(msg)),
                other => other,
            }
        })?;
        let target = d["task"]["id"].as_str().map(str::to_owned);
        if !seen.insert((item.candidate_id.clone(), target)) {
            return Err(invalid(format!(
                "duplicate attachment items[{}] candidate {}",
                rows.len(),
                item.candidate_id
            )));
        }
        let subject = d["subject_id"].as_str().unwrap();
        let uri = d["source_uri"].as_str().unwrap();
        // 在内存中按确认顺序推进版本，预览不写入资料表。
        let state = match versions.entry((subject.to_owned(), uri.to_owned())) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let material: Option<String> = c
                    .query_row(
                        "SELECT id FROM materials WHERE subject_id=?1 AND source_uri=?2",
                        params![subject, uri],
                        |r| r.get(0),
                    )
                    .optional()?;
                let next = c.query_row(
                    "SELECT COALESCE(MAX(rev)+1,1) FROM material_versions WHERE material_id=?1",
                    [&material],
                    |r| r.get(0),
                )?;
                let latest=c.query_row("SELECT rev,original_sha,mime,text_sha FROM material_versions WHERE material_id=?1 AND access='allowed' ORDER BY rev DESC LIMIT 1",[&material],|r|Ok((r.get(0)?,Content(r.get(1)?,r.get(2)?,r.get(3)?)))).optional()?;
                e.insert(Versions { next, latest })
            }
        };
        let content = Content(
            d["original_sha"].as_str().unwrap().into(),
            d["mime"].as_str().unwrap().into(),
            d["text_sha"].as_str().map(str::to_owned),
        );
        let reuse = state.latest.as_ref().is_some_and(|(_, x)| *x == content);
        if !reuse {
            state.latest = Some((state.next, content));
            state.next += 1;
        }
        d["candidate_id"] = json!(item.candidate_id);
        d["rev"] = json!(state.latest.as_ref().unwrap().0);
        d["action"] = json!(if reuse {
            "reuse_existing_rev"
        } else {
            "create_new_rev"
        });
        rows.push(d);
    }
    Ok(json!({"items":rows}))
}
pub fn prepare(c: &mut Connection, root: &Path, p: &MaterialAttach) -> Result<Preview> {
    prepare_attach(c, root, &AttachRequest::Single(p.clone()))
}
pub fn prepare_attach(c: &mut Connection, root: &Path, p: &AttachRequest) -> Result<Preview> {
    crate::mcp::guard(c)?;
    let details = attachment_plan(c, p)?;
    store_material_preview(c, root, p, &details, "# 资料关联完整确认")
}

fn store_material_preview(
    c: &mut Connection,
    root: &Path,
    p: &impl Serialize,
    details: &Value,
    heading: &str,
) -> Result<Preview> {
    let rendered = format!("{heading}\n{}", serde_json::to_string_pretty(details)?);
    let base = objects::sha(&serde_json::to_vec(details)?);
    let bytes = serde_json::to_vec(p)?;
    let ps = objects::put_bytes(root, &bytes)?;
    let rs = objects::put_bytes(root, rendered.as_bytes())?;
    let id = db::id();
    let expires = db::now() + 15 * 60 * 1000;
    db::with_write_tx(c, |tx| {
        crate::mcp::guard(tx)?;
        objects::register(tx, &ps, bytes.len(), "material_plan")?;
        objects::register(tx, &rs, rendered.len(), "rendered")?;
        tx.execute("INSERT INTO previews(id,binding_hash,base_hash,plan_sha,rendered_sha,expires_ms,preview_kind) VALUES(?1,?2,?2,?3,?4,?5,'material_attach')",params![id,base,ps,rs,expires])?;
        Ok(Preview {
            preview_id: id.clone(),
            rendered: rendered.clone(),
            rendered_digest: rs.clone(),
            base_hash: base.clone(),
            expires_ms: expires,
        })
    })
}
pub fn confirm(
    c: &mut Connection,
    root: &Path,
    id: &str,
    digest: &str,
    key: &str,
    source: ConfirmationSource,
) -> Result<OperationReceipt> {
    confirm_with_outcome(c, root, id, digest, key, source, &mut false)
}
pub(crate) fn confirm_with_outcome(
    c: &mut Connection,
    root: &Path,
    id: &str,
    digest: &str,
    key: &str,
    source: ConfirmationSource,
    committed: &mut bool,
) -> Result<OperationReceipt> {
    if key.trim().is_empty() {
        return Err(invalid("empty operation key"));
    }
    let request_hash = objects::sha(&serde_json::to_vec(&(id, digest, source))?);
    db::with_write_tx(c, |tx| {
        *committed = false;
        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT request_hash,receipt_sha FROM operations WHERE operation_key=?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((hash, sha)) = prior {
            if hash != request_hash {
                return Err(Error::IdempotencyConflict);
            }
            return Ok(serde_json::from_slice(&objects::read(root, &sha)?)?);
        }
        crate::mcp::guard(tx)?;
        let (ps,rs,expires,consumed,base):(String,String,i64,Option<i64>,String)=tx.query_row("SELECT plan_sha,rendered_sha,expires_ms,consumed_ms,base_hash FROM previews WHERE id=?1 AND preview_kind='material_attach'",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
        if consumed.is_some() {
            return Err(Error::PreviewConsumed);
        }
        if expires <= db::now() {
            return Err(Error::PreviewExpired);
        }
        if rs != digest {
            return Err(Error::DigestMismatch);
        }
        objects::read(root, &rs)?;
        let plan: MaterialPlan = serde_json::from_slice(&objects::read(root, &ps)?)?;
        match plan {
            MaterialPlan::Sources(p) => {
                let details = source_details(tx, &p)?;
                if objects::sha(&serde_json::to_vec(&details)?) != base {
                    return Err(Error::BaseHashMismatch);
                }
                for source in p.sources {
                    register_material(tx, &p.subject_id, &source.source_uri, &source.title)?;
                }
            }
            MaterialPlan::Attach(p) => {
                let details = attachment_plan(tx, &p)?;
                if objects::sha(&serde_json::to_vec(&details)?) != base {
                    // 兼容升级前单条预览，仅接受原始详情完全匹配的旧绑定。
                    let AttachRequest::Single(i) = &p else {
                        return Err(Error::BaseHashMismatch);
                    };
                    if objects::sha(&serde_json::to_vec(&attach_details(tx, i)?)?) != base {
                        return Err(Error::BaseHashMismatch);
                    }
                }
                for (i, item) in p.items().iter().enumerate() {
                    apply_attach(tx, root, item, &details["items"][i])?;
                }
            }
        }
        db::bump(tx)?;
        let seq = tx.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
        let receipt = OperationReceipt {
            warnings: vec![],
            operation_key: key.into(),
            preview_id: id.into(),
            fact_seq: seq,
            confirmation_source: source,
        };
        let bytes = serde_json::to_vec(&receipt)?;
        let h = objects::put(tx, root, &bytes, "receipt")?;
        tx.execute(
            "INSERT INTO operations VALUES(?1,?2,?3,?4,?5)",
            params![key, request_hash, id, h, db::now()],
        )?;
        tx.execute(
            "UPDATE previews SET consumed_ms=?2 WHERE id=?1",
            params![id, db::now()],
        )?;
        *committed = true;
        Ok(receipt)
    })
}

fn register_material(c: &Connection, subject: &str, uri: &str, title: &str) -> Result<()> {
    c.execute(
        "INSERT INTO materials VALUES(?1,?2,?3,?4) ON CONFLICT(subject_id,source_uri) DO NOTHING",
        params![db::id(), subject, uri, title],
    )?;
    Ok(())
}

fn apply_attach(c: &Connection, root: &Path, p: &MaterialAttach, decision: &Value) -> Result<()> {
    let (subject,title,uri,sha,text,mime):(String,String,String,String,Option<String>,String)=c.query_row(
        "SELECT subject_id,title,source_uri,original_sha,text_sha,mime FROM acquisition_candidates WHERE id=?1",
        [&p.candidate_id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
    )?;
    objects::read(root, &sha)?;
    if let Some(h) = &text {
        objects::read(root, h)?;
    }
    register_material(c, &subject, &uri, &title)?;
    let material: String = c.query_row(
        "SELECT id FROM materials WHERE subject_id=?1 AND source_uri=?2",
        params![subject, uri],
        |r| r.get(0),
    )?;
    let rev = decision["rev"].as_i64().unwrap();
    if decision["action"] == "create_new_rev" {
        c.execute(
            "INSERT INTO material_versions VALUES(?1,?2,?3,?4,?5,?6,'allowed')",
            params![material, rev, sha, mime, text, db::now()],
        )?;
    }
    if let Some(task_id) = decision["task"]["id"].as_str() {
        c.execute(
            "INSERT OR IGNORE INTO task_materials VALUES(?1,?2,?3,'all')",
            params![task_id, material, rev],
        )?;
    }
    Ok(())
}
