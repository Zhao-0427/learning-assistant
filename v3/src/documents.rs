//! 原件校验、不可变附件与有界资料阅读。页码均从 1 开始。
use crate::{contract::*, db, objects};
use pdfium_render::prelude::*;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Read},
    path::{Component, Path, PathBuf},
};
pub const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
fn invalid(e: impl std::fmt::Display) -> Error {
    Error::InvalidInput(e.to_string())
}
pub fn safe_file(path: &Path) -> Result<()> {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.starts_with("//") || path.components().any(|p| matches!(p, Component::ParentDir)) {
        return Err(invalid("unsafe local path"));
    }
    db::reject_reparse(path)?;
    if !path.is_file() {
        return Err(invalid("regular file required"));
    }
    Ok(())
}
pub(crate) fn local_absolute(path: &Path) -> Result<PathBuf> {
    if path.to_string_lossy().replace('\\', "/").starts_with("//")
        || path.components().any(|c| c == Component::ParentDir)
    {
        return Err(invalid("unsafe local path"));
    }
    let absolute = std::path::absolute(path)?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        let Some(Component::Prefix(prefix)) = absolute.components().next() else {
            return Err(invalid("local drive required"));
        };
        let std::path::Prefix::Disk(d) = prefix.kind() else {
            return Err(invalid("local drive required"));
        };
        let drive = [d as u16, 58, 92, 0];
        // DRIVE_REMOVABLE / DRIVE_FIXED
        if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3)
            || absolute
                .components()
                .any(|c| matches!(c,Component::Normal(n) if n.to_string_lossy().contains(':')))
        {
            return Err(invalid("local drive required"));
        }
    }
    Ok(absolute)
}

pub(crate) fn inside(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        path.ancestors()
            .any(|p| p.to_string_lossy().to_lowercase() == root.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
}

// 逐段检查链接本身，再从目标驱动器重新开始，避免 canonicalize 先访问远程目标。
#[cfg(windows)]
fn checked_path(mut path: PathBuf, root: Option<&Path>) -> Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::*;
    'resolve: for _ in 0..32 {
        if root.is_some_and(|r| inside(&path, r)) {
            return Err(invalid("instance path forbidden"));
        }
        let mut prefix = PathBuf::new();
        let mut parts = path.components();
        while let Some(part) = parts.next() {
            prefix.push(part);
            if matches!(part, Component::Prefix(_)) {
                continue;
            }
            let wide: Vec<_> = prefix.as_os_str().encode_wide().chain([0]).collect();
            let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
            if attrs == INVALID_FILE_ATTRIBUTES {
                return Err(std::io::Error::last_os_error().into());
            }
            if attrs
                & (FILE_ATTRIBUTE_OFFLINE
                    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                    | FILE_ATTRIBUTE_RECALL_ON_OPEN)
                != 0
            {
                return Err(invalid("offline file"));
            }
            if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                // 无显式 root 的附件和工具入口也不能经实例受管子目录换向。
                for dir in prefix.ancestors() {
                    if dir.file_name().is_some_and(|n| {
                        [
                            "db",
                            "objects",
                            "locks",
                            "tmp",
                            ".cache",
                            "courses",
                            "knowledge",
                        ]
                        .iter()
                        .any(|d| n.eq_ignore_ascii_case(d))
                    }) {
                        if let Some(base) = dir.parent() {
                            let db_dir = base.join("db");
                            if db::reject_reparse(&db_dir).is_err()
                                || db_dir.join("learning.sqlite3").symlink_metadata().is_ok()
                            {
                                return Err(invalid("managed reparse point"));
                            }
                        }
                    }
                }
                let link = std::fs::read_link(&prefix)?;
                let target = match link.components().next() {
                    Some(Component::Prefix(p))
                        if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_)) =>
                    {
                        // read_link 对本机 junction 返回带扩展前缀的盘符路径。
                        PathBuf::from(&link.to_str().ok_or_else(|| invalid("link target"))?[4..])
                    }
                    Some(Component::Prefix(_)) => link,
                    _ => prefix
                        .parent()
                        .ok_or_else(|| invalid("link target"))?
                        .join(link),
                };
                path = local_absolute(&target.join(parts.as_path()))?;
                continue 'resolve;
            }
        }
        return Ok(path);
    }
    Err(invalid("too many links"))
}
fn external(path: &Path, root: Option<&Path>) -> Result<PathBuf> {
    let path = local_absolute(path)?;
    #[cfg(windows)]
    let path = checked_path(path, root)?;
    let path = path.canonicalize()?;
    if let Some(root) = root {
        if inside(&path, &root.canonicalize()?) {
            return Err(invalid("instance path forbidden"));
        }
    }
    if !path.is_file() {
        return Err(invalid("regular file required"));
    }
    Ok(path)
}
pub fn safe_readonly_external_file(path: &Path) -> Result<PathBuf> {
    external(path, None)
}
pub(crate) fn import_path(root: &Path, path: &Path) -> Result<PathBuf> {
    external(path, Some(&std::path::absolute(root)?))
}
pub(crate) fn read_import(root: &Path, path: &Path, remaining: &mut u64) -> Result<Vec<u8>> {
    if *remaining == 0 {
        return Err(invalid("byte budget exceeded"));
    }
    read_bounded(&import_path(root, path)?, remaining)
}
pub fn read_local(path: &Path) -> Result<Vec<u8>> {
    let mut remaining = MAX_FILE_BYTES as u64;
    read_bounded(&safe_readonly_external_file(path)?, &mut remaining)
}
fn read_bounded(path: &Path, remaining: &mut u64) -> Result<Vec<u8>> {
    let limit = (*remaining).min(MAX_FILE_BYTES as u64);
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > limit {
        return Err(invalid("byte budget exceeded"));
    }
    let mut reader = file.take(limit + 1);
    let mut bytes = Vec::new();
    let mut buf = [0; 16384];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(bytes);
        }
        *remaining = remaining.saturating_sub(n as u64);
        if bytes.len() + n > limit as usize {
            return Err(invalid("byte budget exceeded"));
        }
        bytes.extend_from_slice(&buf[..n]);
    }
}
pub fn bind_pdfium(explicit: Option<&Path>) -> Result<&'static Pdfium> {
    let path = explicit
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("LA_PDFIUM_DLL").map(PathBuf::from))
        .unwrap_or(std::env::current_exe()?.with_file_name("pdfium.dll"));
    #[cfg(test)]
    let path = if !path.exists() {
        std::env::var_os("LA_TEST_PDFIUM_DLL")
            .map(PathBuf::from)
            .unwrap_or(path)
    } else {
        path
    };
    let path = safe_readonly_external_file(&path)?;
    static BINDING: std::sync::OnceLock<(PathBuf, Pdfium)> = std::sync::OnceLock::new();
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = LOCK.lock().map_err(invalid)?;
    if let Some((prior, pdf)) = BINDING.get() {
        if prior != &path {
            return Err(invalid("Pdfium already bound to another DLL"));
        }
        return Ok(pdf);
    }
    let pdf = Pdfium::new(Pdfium::bind_to_library(&path).map_err(invalid)?);
    BINDING
        .set((path, pdf))
        .map_err(|_| invalid("Pdfium initialization race"))?;
    Ok(&BINDING.get().unwrap().1)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMetadata {
    pub mime: String,
    pub page_count: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}
pub fn validate(bytes: &[u8]) -> Result<FileMetadata> {
    if bytes.is_empty() || bytes.len() > MAX_FILE_BYTES {
        return Err(invalid("empty or oversized file"));
    }
    let mut m = FileMetadata {
        mime: String::new(),
        page_count: None,
        width: None,
        height: None,
    };
    if bytes.starts_with(b"%PDF-") {
        let pdfium = bind_pdfium(None)?;
        let doc = pdfium
            .load_pdf_from_byte_slice(bytes, None)
            .map_err(invalid)?;
        m.mime = "application/pdf".into();
        m.page_count = Some(doc.pages().len().try_into().map_err(invalid)?);
        if m.page_count == Some(0) {
            return Err(invalid("empty PDF"));
        }
    } else if let Ok(format) = image::guess_format(bytes) {
        m.mime = match format {
            image::ImageFormat::Png => "image/png",
            image::ImageFormat::Jpeg => "image/jpeg",
            image::ImageFormat::WebP => "image/webp",
            _ => return Err(invalid("unsupported image")),
        }
        .into();
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let img = reader.decode().map_err(invalid)?;
        m.width = Some(img.width());
        m.height = Some(img.height());
    } else {
        std::str::from_utf8(bytes).map_err(invalid)?;
        m.mime = "text/plain; charset=utf-8".into();
    }
    Ok(m)
}
pub fn extract_pdf_pages(bytes: &[u8], page_start: u16, page_end: u16) -> Result<Value> {
    let p = bind_pdfium(None)?;
    let d = p.load_pdf_from_byte_slice(bytes, None).map_err(invalid)?;
    if page_start == 0
        || page_end < page_start
        || i32::from(page_end) > d.pages().len()
        || page_end - page_start >= 20
    {
        return Err(invalid("PDF page range: 1-based, at most 20 pages"));
    }
    let mut text = String::new();
    for n in page_start..=page_end {
        text.push_str(
            &d.pages()
                .get(i32::from(n) - 1)
                .map_err(invalid)?
                .text()
                .map_err(invalid)?
                .all(),
        );
        text.push('\n');
    }
    Ok(
        json!({"text":bounded(&text), "page_count":d.pages().len(), "page_start":page_start,"page_end":page_end}),
    )
}
pub fn render_pdf_page_png(
    bytes: &[u8],
    page_no: u16,
    max_dim: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    if !(64..=2400).contains(&max_dim) || page_no == 0 {
        return Err(invalid("invalid render bounds"));
    }
    let p = bind_pdfium(None)?;
    let d = p.load_pdf_from_byte_slice(bytes, None).map_err(invalid)?;
    let page = d.pages().get(i32::from(page_no) - 1).map_err(invalid)?;
    let img = page
        .render_with_config(
            &PdfRenderConfig::new()
                .set_target_width(max_dim as i32)
                .set_maximum_height(max_dim as i32),
        )
        .map_err(invalid)?
        .as_image()
        .map_err(invalid)?;
    let (w, h) = (img.width(), img.height());
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(invalid)?;
    Ok((out.into_inner(), w, h))
}
fn bounded(text: &str) -> &str {
    let mut end = text.len().min(MAX_TEXT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
pub fn html(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes).map_err(invalid)?;
    let mut r = dom_smoothie::Readability::new(text, None, None).map_err(invalid)?;
    let a = r.parse().map_err(invalid)?;
    Ok(json!({"title":a.title,"excerpt":a.excerpt,"text":a.text_content.to_string()}))
}
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub attempt_id: String,
    pub path: String,
}
pub fn attach_submission_file(
    c: &mut Connection,
    root: &Path,
    a: &Attachment,
    key: Option<&str>,
) -> Result<Value> {
    let bytes = read_local(Path::new(&a.path))?;
    let m = validate(&bytes)?;
    let ext = Path::new(&a.path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let expected = match ext.as_str() {
        "pdf" => Some("application/pdf"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        _ => None,
    };
    if expected.is_some_and(|mime| mime != m.mime) {
        return Err(invalid("file extension/header mismatch"));
    }
    let sha = objects::put_bytes(root, &bytes)?;
    let name = Path::new(&a.path)
        .file_name()
        .ok_or_else(|| invalid("filename"))?
        .to_string_lossy()
        .to_string();
    let request = json!({"attachment":a,"sha":sha});
    db::record_tx(c, key, &request, |tx| {
        let allowed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts a JOIN activities v ON v.id=a.activity_id WHERE a.id=?1 AND v.phase='collect' AND NOT EXISTS(SELECT 1 FROM grading_revisions g WHERE g.attempt_id=a.id))",[&a.attempt_id],|r|r.get(0))?;
        if !allowed {
            return Err(invalid("sealed submission: collect and ungraded required"));
        }
        objects::register(tx, &sha, bytes.len(), "submission")?;
        let ordinal: i64 = tx.query_row(
            "SELECT COALESCE(MAX(ordinal)+1,0) FROM submission_files WHERE attempt_id=?1",
            [&a.attempt_id],
            |r| r.get(0),
        )?;
        tx.execute("INSERT INTO submission_files(attempt_id,ordinal,sha,mime,original_name,page_count,width,height) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![a.attempt_id,ordinal,sha,m.mime,name,m.page_count,m.width,m.height])?;
        db::bump(tx)?;
        Ok(json!({"attempt_id":a.attempt_id,"ordinal":ordinal,"sha":sha,"metadata":m}))
    })
}
pub fn list(c: &Connection) -> Result<Value> {
    crate::mcp::guard(c)?;
    let mut s = c.prepare("SELECT id,title,source_uri FROM materials ORDER BY id")?;
    Ok(json!(s.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"source_uri":r.get::<_,String>(2)?})))?.collect::<std::result::Result<Vec<_>,_>>()?))
}
pub fn list_task_materials(c: &Connection, task_id: &str) -> Result<Value> {
    crate::mcp::guard(c)?;
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
        [task_id],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(Error::NotFound(task_id.into()));
    }
    let mut stmt = c.prepare(
        "SELECT m.id,m.title,m.source_uri,v.rev,t.locator,v.mime,v.original_sha
         FROM task_materials t JOIN materials m ON m.id=t.material_id
         JOIN material_versions v ON v.material_id=t.material_id AND v.rev=t.rev
         WHERE t.task_id=?1 AND v.access='allowed'
         ORDER BY m.source_uri,v.rev,t.locator",
    )?;
    let rows = stmt
        .query_map([task_id], |row| {
            Ok(json!({
                "id":row.get::<_, String>(0)?,"title":row.get::<_, String>(1)?,
                "source_uri":row.get::<_, String>(2)?,"revision":row.get::<_, i64>(3)?,
                "locator":row.get::<_, String>(4)?,"mime":row.get::<_, String>(5)?,
                "original_sha":row.get::<_, String>(6)?,
            }))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(json!(rows))
}

pub fn check(c: &Connection, root: &Path) -> Result<Value> {
    crate::mcp::guard(c)?;
    let mut s = c.prepare("SELECT material_id,original_sha,text_sha FROM material_versions")?;
    let rows = s.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, sha, text) = row?;
        for hash in std::iter::once(sha).chain(text) {
            let state = match objects::read(root, &hash) {
                Ok(_) => "ready",
                Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => "missing",
                Err(_) => "corrupt",
            };
            out.push(json!({"material_id":id,"sha":hash,"status":state}));
        }
    }
    Ok(json!(out))
}
fn cache_image(
    root: &Path,
    sha: &str,
    page: u16,
    dim: u32,
    png: &[u8],
    mut meta: Value,
) -> Result<Value> {
    use std::{fs, io::Write};
    let dir = std::path::absolute(root)?.join(".cache/rendered");
    // reject_reparse 沿路径逐级检查，包括 .cache 与 rendered。
    db::reject_reparse(&dir)?;
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{sha}_p{page}_d{dim}.png"));
    db::reject_reparse(&path)?;
    let temp = dir.join(format!("{}.tmp", db::id()));
    let mut file = fs::File::create_new(&temp)?;
    let publish = || -> Result<()> {
        file.write_all(png)?;
        drop(file);
        fs::rename(&temp, &path)?;
        Ok(())
    };
    if let Err(e) = publish() {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    let url = reqwest::Url::from_file_path(&path).map_err(|_| invalid("invalid image path"))?;
    meta["rendered_path"] = json!(path);
    meta["markdown_image"] = json!(format!(
        "![资料第{page}页]({})",
        url.as_str().replace('(', "%28").replace(')', "%29")
    ));
    Ok(meta)
}
pub fn read(
    c: &Connection,
    root: &Path,
    kind: &str,
    id: &str,
    mode: &str,
    range: Option<[usize; 2]>,
    page_start: u16,
    page_end: u16,
    max_dim: u32,
) -> Result<Value> {
    crate::mcp::guard(c)?;
    let (sha, mime, width, height, text_sha): (
        String,
        String,
        Option<u32>,
        Option<u32>,
        Option<String>,
    ) = if kind == "submission" {
        let (attempt, ordinal) = id
            .rsplit_once(':')
            .ok_or_else(|| invalid("submission ref must be attempt_id:ordinal"))?;
        let ordinal: i64 = ordinal.parse().map_err(invalid)?;
        c.query_row(
            "SELECT sha,mime,width,height FROM submission_files WHERE attempt_id=?1 AND ordinal=?2",
            params![attempt, ordinal],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, None)),
        )?
    } else {
        c.query_row("SELECT original_sha,mime,text_sha FROM material_versions WHERE material_id=?1 AND access='allowed' ORDER BY rev DESC LIMIT 1",[id],|r|Ok((r.get(0)?,r.get(1)?,None,None,r.get(2)?)))?
    };
    let content_sha = if mode == "text" && mime.starts_with("text/vtt") {
        text_sha.as_ref().unwrap_or(&sha)
    } else {
        &sha
    };
    let bytes = objects::read(root, content_sha)?;
    if mode == "image" {
        use base64::Engine;
        if mime == "application/pdf" {
            let (png, w, h) = render_pdf_page_png(&bytes, page_start, max_dim)?;
            return cache_image(
                root,
                &sha,
                page_start,
                max_dim,
                &png,
                json!({"mime":"image/png","width":w,"height":h,"page":page_start,"page_count":validate(&bytes)?.page_count,"sha":sha,"data":base64::engine::general_purpose::STANDARD.encode(&png)}),
            );
        }
        if matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp") {
            let (w, h) = match (width, height) {
                (Some(w), Some(h)) => (Some(w), Some(h)),
                _ => {
                    let m = validate(&bytes)?;
                    (m.width, m.height)
                }
            };
            let mut converted = Cursor::new(Vec::new());
            let png = if mime == "image/png" {
                &bytes
            } else {
                image::load_from_memory(&bytes)
                    .map_err(invalid)?
                    .write_to(&mut converted, image::ImageFormat::Png)
                    .map_err(invalid)?;
                converted.get_ref()
            };
            return cache_image(
                root,
                &sha,
                1,
                max_dim,
                png,
                json!({"mime":mime,"width":w,"height":h,"page":Value::Null,"page_count":Value::Null,"sha":sha,"data":base64::engine::general_purpose::STANDARD.encode(&bytes)}),
            );
        }
        return Err(invalid("image mode requires PDF or image"));
    }
    if mode != "text" {
        return Err(invalid("mode"));
    }
    let mut v = if mime == "application/pdf" {
        extract_pdf_pages(&bytes, page_start, page_end)?
    } else if mime.starts_with("text/html") {
        html(&bytes)?
    } else {
        json!({"text":std::str::from_utf8(&bytes).map_err(invalid)?})
    };
    let text = v["text"].as_str().unwrap_or("");
    let length = text.chars().count();
    let [start, end] = range.unwrap_or([0, length]);
    if start > end || end > length {
        return Err(invalid("character range"));
    }
    let text: String = text.chars().skip(start).take(end - start).collect();
    v["text"] = json!(bounded(&text));
    v["mime"] = json!(mime);
    v["sha"] = json!(sha);
    Ok(v)
}
