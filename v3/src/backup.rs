//! 备份只通过 latest/index 公开完成点；未公开残留永不参与恢复。
use crate::{contract::*, db, objects, windows};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
const MAX_ZIP_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ZIP_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
#[derive(Clone, Serialize, Deserialize)]
struct Blob {
    sha: String,
    size: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    point_id: String,
    uuid: String,
    epoch: String,
    fact_seq: i64,
    study_day: i64,
    database: Blob,
    objects: BTreeMap<String, u64>,
    notes: BTreeMap<String, Blob>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acquisition_candidates: Option<i64>,
}
#[derive(Serialize, Deserialize)]
struct Latest {
    point_id: String,
    manifest_sha: String,
}
#[derive(Serialize, Deserialize, Default)]
struct Index {
    version: u32,
    points: Vec<Archive>,
}
#[derive(Serialize, Deserialize)]
struct Archive {
    seq: usize,
    file: String,
    sha: String,
    parent: Option<String>,
    objects: Vec<String>,
}
fn bad(s: impl Into<String>) -> Error {
    Error::InvariantViolation(s.into())
}
fn ziperr(e: impl std::fmt::Display) -> Error {
    bad(format!("corrupt ZIP: {e}"))
}
fn read_json<T: serde::de::DeserializeOwned>(p: &Path) -> Result<T> {
    db::reject_reparse(p)?;
    Ok(serde_json::from_slice(&fs::read(p)?)?)
}
fn hash(p: &Path) -> Result<Blob> {
    db::reject_reparse(p)?;
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    let mut size = 0;
    let mut b = [0u8; 65536];
    loop {
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
        size += n as u64;
    }
    Ok(Blob {
        sha: format!("{:x}", h.finalize()),
        size,
    })
}
fn check(p: &Path, b: &Blob, deep: bool) -> Result<()> {
    db::reject_reparse(p)?;
    if !p.is_file() || fs::metadata(p)?.len() != b.size {
        return Err(bad(format!("missing/size mismatch: {}", p.display())));
    }
    if deep && hash(p)?.sha != b.sha {
        return Err(bad(format!(
            "SHA-256 mismatch: {} expected {}",
            p.display(),
            b.sha
        )));
    }
    Ok(())
}
fn safe(base: &Path, rel: &str) -> Result<PathBuf> {
    if rel.is_empty()
        || rel.contains('\\')
        || rel.contains(':')
        || rel.split('/').any(|s| s.ends_with('.') || s.ends_with(' '))
        || Path::new(rel)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(bad("unsafe backup path"));
    }
    let p = base.join(rel);
    db::reject_reparse(&p)?;
    Ok(p)
}
fn sha_path(base: &Path, s: &str) -> Result<PathBuf> {
    if s.len() != 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(bad("invalid object SHA"));
    }
    safe(base, &format!("objects/{}/{s}", &s[..2]))
}
fn write(p: &Path, bytes: &[u8]) -> Result<()> {
    db::reject_reparse(p)?;
    fs::create_dir_all(p.parent().unwrap())?;
    let mut f = OpenOptions::new().write(true).create_new(true).open(p)?;
    f.write_all(bytes)?;
    f.flush()?;
    f.sync_all()?;
    Ok(())
}
fn publish(p: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = p.with_extension(format!("{}.tmp", db::id()));
    write(&tmp, bytes)?;
    let r = fs::rename(&tmp, p);
    let _ = fs::remove_file(tmp);
    r?;
    Ok(())
}
fn copy_checked(src: &Path, dest: &Path, b: &Blob, deep: bool) -> Result<()> {
    check(src, b, deep)?;
    db::reject_reparse(dest)?;
    fs::create_dir_all(dest.parent().unwrap())?;
    fs::copy(src, dest)?;
    OpenOptions::new().write(true).open(dest)?.sync_all()?;
    check(dest, b, deep)
}
fn integrity(c: &Connection) -> Result<()> {
    let v: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if v != "ok" {
        return Err(bad(v));
    }
    if c.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(bad("foreign_key_check"));
    }
    Ok(())
}
fn notes(root: &Path) -> Result<BTreeMap<String, Blob>> {
    fn walk(root: &Path, p: &Path, out: &mut BTreeMap<String, Blob>) -> Result<()> {
        db::reject_reparse(p)?;
        if !p.exists() {
            return Ok(());
        }
        for e in fs::read_dir(p)? {
            let e = e?;
            let p = e.path();
            let name = e.file_name();
            if name == ".qmd" || name == "_knowledge_views" {
                continue;
            }
            db::reject_reparse(&p)?;
            if e.file_type()?.is_dir() {
                walk(root, &p, out)?
            } else if e.file_type()?.is_file() {
                out.insert(
                    p.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                    hash(&p)?,
                );
            } else {
                return Err(bad("non regular note"));
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    for d in ["knowledge", "courses"] {
        walk(root, &root.join(d), &mut out)?
    }
    Ok(out)
}
fn latest(base: &Path) -> Result<(Manifest, PathBuf)> {
    let l: Latest = read_json(&base.join("latest.json"))?;
    let point = safe(&base.join("points"), &l.point_id)?;
    let p = point.join("manifest.json");
    if hash(&p)?.sha != l.manifest_sha {
        return Err(bad("manifest SHA-256 mismatch"));
    }
    let m: Manifest = read_json(&p)?;
    if m.version != 1 || m.point_id != l.point_id {
        return Err(bad("manifest identity"));
    }
    Ok((m, point))
}
fn query_objects(c: &Connection) -> Result<BTreeMap<String, u64>> {
    let mut stmt = c.prepare("SELECT sha,size_bytes FROM objects ORDER BY sha")?;
    let map = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?
        .collect::<std::result::Result<BTreeMap<_, _>, _>>()?;
    Ok(map)
}
pub fn backup_tick(root: &Path, local: bool, if_changed: bool) -> Result<Value> {
    let _life = windows::shared(root)?;
    let _archive = match windows::lock(
        root,
        "archive",
        true,
        if local {
            Duration::ZERO
        } else {
            Duration::from_millis(1500)
        },
    ) {
        Ok(g) => g,
        Err(Error::Io(e)) if local && e.raw_os_error() == Some(33) => {
            return Ok(json!({"status":"skipped_busy"}));
        }
        Err(e) => return Err(e),
    };
    let c = db::connect(root)?;
    let base = root.join("backups/local");
    db::reject_reparse(&base)?;
    let pre_ns = notes(root)?;
    let day = db::study_day(&c)?;
    let seq: i64 = c.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
    let current_objects = query_objects(&c)?;
    let cand_count: i64 = c.query_row("SELECT count(*) FROM acquisition_candidates", [], |r| {
        r.get(0)
    })?;
    let old = if base.join("latest.json").exists() {
        Some(latest(&base)?.0)
    } else {
        None
    };
    if (local || if_changed)
        && old.as_ref().is_some_and(|m| {
            m.study_day == day
                && m.fact_seq == seq
                && m.objects == current_objects
                && m.acquisition_candidates == Some(cand_count)
                && serde_json::to_vec(&m.notes).ok() == serde_json::to_vec(&pre_ns).ok()
        })
    {
        return Ok(json!({"status":"unchanged","fact_seq":seq}));
    }
    let id = db::id();
    let point = base.join("points").join(&id);
    db::reject_reparse(&point)?;
    fs::create_dir_all(&point)?;
    let tmp = point.join("learning.sqlite3.tmp");
    let mut dst = Connection::open(&tmp)?;
    {
        let b = rusqlite::backup::Backup::new(&c, &mut dst)?;
        b.run_to_completion(128, Duration::from_millis(1), None)?;
    }
    integrity(&dst)?;
    let (uuid, epoch, fact_seq): (String, String, i64) =
        dst.query_row("SELECT uuid,epoch,fact_seq FROM instance", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let os = query_objects(&dst)?;
    let dst_cand_count: i64 =
        dst.query_row("SELECT count(*) FROM acquisition_candidates", [], |r| {
            r.get(0)
        })?;
    drop(dst);
    OpenOptions::new().write(true).open(&tmp)?.sync_all()?;
    fs::rename(&tmp, point.join("learning.sqlite3"))?;
    // Online Backup 完成后再扫描 notes/，确保 DB 中已提交 applied_sha 的受管笔记必在快照内。
    let ns = notes(root)?;
    for (s, size) in &os {
        let dest = sha_path(&base, s)?;
        let b = Blob {
            sha: s.clone(),
            size: *size,
        };
        if old.as_ref().is_some_and(|m| m.objects.contains_key(s)) {
            check(&dest, &b, false)?
        } else {
            let src = sha_path(root, s)?;
            check(&src, &b, true)?;
            if dest.exists() {
                check(&dest, &b, true)?
            } else {
                let temp = dest.with_extension(format!("{}.tmp", db::id()));
                copy_checked(&src, &temp, &b, true)?;
                fs::hard_link(&temp, &dest)?;
                fs::remove_file(temp)?;
            }
        }
    }
    for (rel, b) in &ns {
        copy_checked(&safe(root, rel)?, &safe(&point, rel)?, b, true)?;
    }
    let m = Manifest {
        version: 1,
        point_id: id.clone(),
        uuid,
        epoch,
        fact_seq,
        study_day: day,
        database: hash(&point.join("learning.sqlite3"))?,
        objects: os,
        notes: ns,
        acquisition_candidates: Some(dst_cand_count),
    };
    let bytes = serde_json::to_vec_pretty(&m)?;
    publish(&point.join("manifest.json"), &bytes)?;
    publish(
        &base.join("latest.json"),
        &serde_json::to_vec(&Latest {
            point_id: id.clone(),
            manifest_sha: objects::sha(&bytes),
        })?,
    )?;
    Ok(json!({"status":"created","point_id":id,"fact_seq":fact_seq}))
}
pub fn post_confirm(root: &Path, receipt: &mut OperationReceipt) {
    match backup_tick(root, true, true) {
        Ok(v) if v["status"] == "skipped_busy" => {
            receipt.warnings.push("backup: skipped_busy".into())
        }
        Err(e) => receipt.warnings.push(format!("backup: {e}")),
        _ => (),
    }
}
fn snapshot_uri(path: &Path) -> Result<String> {
    use std::fmt::Write;
    let absolute = std::path::absolute(path)?;
    let path = absolute
        .to_str()
        .ok_or_else(|| Error::InvalidInput("invalid snapshot path".into()))?;
    #[cfg(windows)]
    let path = path
        .strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('\\', "/");
    let mut uri = String::from("file://");
    if !path.starts_with('/') {
        uri.push('/');
    }
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/:._-~".contains(&b) {
            uri.push(b as char);
        } else {
            write!(uri, "%{b:02X}").unwrap();
        }
    }
    uri.push_str("?immutable=1");
    Ok(uri)
}
fn verify_local(base: &Path, deep: bool) -> Result<(Manifest, PathBuf, i64)> {
    let (m, p) = latest(base)?;
    check(&p.join("learning.sqlite3"), &m.database, true)?;
    for suffix in ["-wal", "-shm"] {
        let companion = p.join(format!("learning.sqlite3{suffix}"));
        db::reject_reparse(&companion)?;
        if companion.try_exists()? {
            return Err(bad("unverified SQLite companion"));
        }
    }
    let c = Connection::open_with_flags(
        snapshot_uri(&p.join("learning.sqlite3"))?,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )?;
    integrity(&c)?;
    let identity: (String, String, i64) =
        c.query_row("SELECT uuid,epoch,fact_seq FROM instance", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if identity != (m.uuid.clone(), m.epoch.clone(), m.fact_seq) {
        return Err(bad("database identity"));
    }
    let registered = c
        .prepare("SELECT sha,size_bytes FROM objects")?
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?
        .collect::<std::result::Result<BTreeMap<_, _>, _>>()?;
    if registered != m.objects {
        return Err(bad("object manifest mismatch"));
    }
    for (s, size) in &m.objects {
        check(
            &sha_path(base, s)?,
            &Blob {
                sha: s.clone(),
                size: *size,
            },
            deep,
        )?
    }
    for (r, b) in &m.notes {
        if !(r.starts_with("knowledge/") || r.starts_with("courses/"))
            || r.split('/')
                .any(|s| [".qmd", "_knowledge_views"].contains(&s))
        {
            return Err(bad("invalid note path"));
        }
        check(&safe(&p, r)?, b, deep)?
    }
    Ok((
        m,
        p,
        c.pragma_query_value(None, "user_version", |r| r.get(0))?,
    ))
}
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self> {
        let p = std::env::temp_dir().join(format!("la-backup-{}", db::id()));
        fs::create_dir(&p)?;
        Ok(Self(p))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn index(dest: &Path) -> Result<Index> {
    let i: Index = read_json(&dest.join("index.json"))?;
    if i.version != 1 || i.points.is_empty() {
        return Err(bad("corrupt index"));
    }
    let mut parent = None;
    let mut seen = BTreeSet::new();
    for (n, a) in i.points.iter().enumerate() {
        if a.seq != n + 1
            || a.parent != parent
            || !a.file.ends_with(".zip")
            || !seen.insert(a.file.clone())
        {
            return Err(bad("corrupt archive chain"));
        }
        let p = safe(dest, &a.file)?;
        if hash(&p)?.sha != a.sha {
            return Err(bad(format!("corrupt ZIP SHA-256: {}", a.file)));
        }
        parent = Some(a.sha.clone());
    }
    Ok(i)
}
pub fn probe_destination(dest: &Path) -> Value {
    let status = if !dest.exists() {
        if dest.ancestors().last().is_some_and(|p| p.exists()) {
            "missing"
        } else {
            "offline"
        }
    } else if !dest.is_dir()
        || (dest.join("index.json").exists() && index(dest).is_err())
        || (!dest.join("index.json").exists()
            && fs::read_dir(dest).map_or(true, |mut r| r.next().is_some()))
    {
        "corrupt"
    } else {
        "present"
    };
    json!({"status":status})
}
fn copy_bounded(
    reader: &mut impl Read,
    target: &Path,
    entry_limit: u64,
    total: &mut u64,
    total_limit: u64,
) -> Result<()> {
    db::reject_reparse(target)?;
    fs::create_dir_all(target.parent().unwrap())?;
    if target.exists() {
        fs::remove_file(target)?;
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    let remaining = total_limit.saturating_sub(*total);
    let cap = entry_limit.min(remaining);
    let mut limited = reader.take(cap.saturating_add(1));
    let mut written = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = limited.read(&mut buf)?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > cap {
            drop(out);
            let _ = fs::remove_file(target);
            return Err(bad("ZIP size budget exceeded"));
        }
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    out.sync_all()?;
    *total += written;
    Ok(())
}
fn unpack(dest: &Path, out: &Path) -> Result<()> {
    unpack_with_limits(dest, out, MAX_ZIP_ENTRY_BYTES, MAX_ZIP_TOTAL_BYTES)
}
fn unpack_with_limits(dest: &Path, out: &Path, entry_limit: u64, total_limit: u64) -> Result<()> {
    let i = index(dest)?;
    let mut known = BTreeSet::new();
    let mut total_bytes = 0u64;
    for a in &i.points {
        if out.join("point").exists() {
            fs::remove_dir_all(out.join("point"))?;
        }
        let mut z = zip::ZipArchive::new(File::open(safe(dest, &a.file)?)?).map_err(ziperr)?;
        let mut entries = BTreeSet::new();
        let mut added = BTreeSet::new();
        for n in 0..z.len() {
            let mut f = z.by_index(n).map_err(ziperr)?;
            let name = f.name().map_err(ziperr)?.to_string();
            if !entries.insert(name.clone())
                || f.is_dir()
                || f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
            {
                return Err(bad("invalid ZIP entry"));
            }
            let target = if let Some(s) = name.strip_prefix("objects/") {
                let sha = s.rsplit('/').next().unwrap_or("");
                let p = sha_path(out, sha)?;
                if name != format!("objects/{}/{sha}", &sha[..2]) || !known.insert(sha.to_string())
                {
                    return Err(bad("duplicate ZIP object"));
                }
                added.insert(sha.to_string());
                p
            } else {
                if name != "manifest.json"
                    && name != "learning.sqlite3"
                    && !name.starts_with("knowledge/")
                    && !name.starts_with("courses/")
                {
                    return Err(bad("unexpected ZIP entry"));
                }
                safe(&out.join("point"), &name)?
            };
            copy_bounded(&mut f, &target, entry_limit, &mut total_bytes, total_limit)?;
        }
        if added != a.objects.iter().cloned().collect() {
            return Err(bad("ZIP index objects mismatch"));
        }
    }
    let m: Manifest = read_json(&out.join("point/manifest.json"))?;
    fs::create_dir_all(out.join("points"))?;
    let point = safe(&out.join("points"), &m.point_id)?;
    fs::rename(out.join("point"), &point)?;
    write(
        &out.join("latest.json"),
        &serde_json::to_vec(&Latest {
            point_id: m.point_id,
            manifest_sha: hash(&point.join("manifest.json"))?.sha,
        })?,
    )?;
    Ok(())
}
pub fn backup_verify(root: &Path, source: Option<&Path>, deep: bool) -> Result<Value> {
    let base = source
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("backups/local"));
    let _life = if source.is_none() {
        windows::shared(root)?
    } else {
        None
    };
    let _archive = if source.is_none() {
        Some(windows::lock(
            root,
            "archive",
            true,
            Duration::from_millis(1500),
        )?)
    } else {
        None
    };
    let _source_lock = if source.is_some() {
        Some(source_locks(&base)?)
    } else {
        None
    };
    let scratch;
    let p = if base.join("index.json").exists() {
        scratch = Scratch::new()?;
        unpack(&base, &scratch.0)?;
        &scratch.0
    } else {
        &base
    };
    let (m, _, _) = verify_local(p, deep)?;
    Ok(
        json!({"status":"ok","deep":deep,"fact_seq":m.fact_seq,"objects":m.objects.len(),"notes":m.notes.len()}),
    )
}
struct TempFile(Option<PathBuf>);
impl TempFile {
    fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}
pub fn backup_export(root: &Path, dest: &Path) -> Result<Value> {
    let state = probe_destination(dest);
    if state["status"] == "offline" || state["status"] == "corrupt" {
        return Ok(state);
    }
    backup_tick(root, false, true)?;
    let _life = windows::shared(root)?;
    let _archive = windows::lock(root, "archive", true, Duration::from_millis(1500))?;
    let base = root.join("backups/local");
    let (m, p, _) = verify_local(&base, true)?;
    db::reject_reparse(dest)?;
    fs::create_dir_all(dest)?;
    db::reject_reparse(dest)?;
    let mut i = if dest.join("index.json").exists() {
        index(dest)?
    } else {
        Index {
            version: 1,
            points: vec![],
        }
    };
    let known: BTreeSet<_> = i
        .points
        .iter()
        .flat_map(|a| a.objects.iter().cloned())
        .collect();
    let added: Vec<_> = m
        .objects
        .keys()
        .filter(|s| !known.contains(*s))
        .cloned()
        .collect();
    let seq = i.points.len() + 1;
    let name = format!("point-{seq}-{}.zip", m.point_id);
    if i.points.iter().any(|a| a.file == name) {
        return Err(bad("archive name already published"));
    }
    let final_path = safe(dest, &name)?;
    let tmp = dest.join(format!("{}.zip.tmp", db::id()));
    let mut tmp_guard = TempFile(Some(tmp.clone()));
    let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let mut zip = zip::ZipWriter::new(file);
    let opt = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut files = vec![
        ("manifest.json".to_string(), p.join("manifest.json")),
        ("learning.sqlite3".into(), p.join("learning.sqlite3")),
    ];
    for r in m.notes.keys() {
        files.push((r.clone(), safe(&p, r)?))
    }
    for s in &added {
        files.push((format!("objects/{}/{s}", &s[..2]), sha_path(&base, s)?))
    }
    for (r, p) in files {
        zip.start_file(r, opt).map_err(ziperr)?;
        std::io::copy(&mut File::open(p)?, &mut zip)?;
    }
    let f = zip.finish().map_err(ziperr)?;
    f.sync_all()?;
    drop(f);
    let sha = hash(&tmp)?.sha;
    fs::rename(&tmp, &final_path)?;
    tmp_guard.disarm();
    i.points.push(Archive {
        seq,
        file: name.clone(),
        sha,
        parent: i.points.last().map(|a| a.sha.clone()),
        objects: added.clone(),
    });
    publish(&dest.join("index.json"), &serde_json::to_vec_pretty(&i)?)?;
    Ok(
        json!({"status":"exported","destination_status":state["status"],"file":name,"new_objects":added}),
    )
}
// 字段依次析构：先 archive，再 lifecycle；恢复复制结束后释放源锁才打开新实例。
struct SourceLocks {
    _archive: Option<windows::Guard>,
    _life: Option<windows::Guard>,
}
fn normalize_path(path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    let abs = std::path::absolute(path)?;
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}
fn source_locks(base: &Path) -> Result<SourceLocks> {
    let norm = normalize_path(base)?;
    let root = norm
        .parent()
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("backups"))
        })
        .and_then(Path::parent)
        .filter(|p| p.join("db/learning.sqlite3").exists());
    if let Some(root) = root {
        let life = windows::shared(root)?;
        let archive = windows::lock(root, "archive", true, Duration::from_millis(1500))?;
        Ok(SourceLocks {
            _archive: Some(archive),
            _life: life,
        })
    } else {
        Ok(SourceLocks {
            _archive: None,
            _life: None,
        })
    }
}
const MIGRATION_V5_TO_V6_SQL: &str = "CREATE TABLE teaching_followups (
  id TEXT PRIMARY KEY NOT NULL,
  subject_id TEXT NOT NULL REFERENCES subjects(id),
  source_activity_id TEXT NOT NULL REFERENCES activities(id),
  source_observation_id TEXT REFERENCES observations(id),
  concept_id TEXT REFERENCES concepts(id),
  summary TEXT NOT NULL CHECK(length(trim(summary))>0),
  suggested_check TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL CHECK(status IN ('open','resolved','dismissed')),
  resolution_note TEXT,
  resolved_activity_id TEXT REFERENCES activities(id),
  created_ms INTEGER NOT NULL,
  resolved_ms INTEGER,
  CHECK((status='open') = (resolved_ms IS NULL))
) STRICT;
CREATE INDEX idx_teaching_followups_subject_status ON teaching_followups(subject_id,status,created_ms);";

fn overlaps(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    let (a, b) = (
        PathBuf::from(a.to_string_lossy().to_lowercase()),
        PathBuf::from(b.to_string_lossy().to_lowercase()),
    );
    a.starts_with(&b) || b.starts_with(&a)
}
pub fn backup_restore(source: &Path, target: &Path) -> Result<Value> {
    backup_restore_with_options(source, target, false)
}
pub fn backup_restore_with_options(source: &Path, target: &Path, upgrade: bool) -> Result<Value> {
    let src = normalize_path(source)?;
    let dst = normalize_path(target)?;
    let instance = src
        .ancestors()
        .filter(|p| {
            p.file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case("backups"))
        })
        .filter_map(Path::parent)
        .find(|p| p.join("db/learning.sqlite3").exists());
    if overlaps(&src, &dst) || instance.is_some_and(|root| overlaps(root, &dst)) {
        return Err(Error::InvalidInput(
            "restore target overlaps backup or instance".into(),
        ));
    }
    let source_lock = source_locks(source)?;
    db::local_path(target)?;
    let existed = target.try_exists()?;
    if existed && (!target.is_dir() || fs::read_dir(target)?.next().is_some()) {
        return Err(Error::Conflict(
            "restore requires a new empty directory".into(),
        ));
    }
    let scratch;
    let base = if source.join("index.json").exists() {
        scratch = Scratch::new()?;
        unpack(source, &scratch.0)?;
        &scratch.0
    } else {
        source
    };
    let (m, p, version) = verify_local(base, true)?;
    if version == 5 && !upgrade {
        return Err(Error::InvalidInput(
            "backup schema v5 requires --upgrade to restore into v6".into(),
        ));
    }
    if version != 5 && version != db::CURRENT_SCHEMA_VERSION {
        return Err(Error::InvalidInput(format!(
            "unsupported backup schema {version}"
        )));
    }
    if !existed {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(target)?;
    }
    let mut created = Vec::new();
    let result = (|| {
        for d in [
            "db",
            "objects",
            "knowledge",
            "courses",
            "locks",
            "backups",
            "_knowledge_views",
        ] {
            let path = target.join(d);
            fs::create_dir(&path)?;
            created.push(path);
        }
        copy_checked(
            &p.join("learning.sqlite3"),
            &target.join("db/learning.sqlite3"),
            &m.database,
            true,
        )?;
        for (s, size) in &m.objects {
            copy_checked(
                &sha_path(base, s)?,
                &sha_path(target, s)?,
                &Blob {
                    sha: s.clone(),
                    size: *size,
                },
                true,
            )?
        }
        for (r, b) in &m.notes {
            copy_checked(&safe(&p, r)?, &safe(target, r)?, b, true)?
        }
        drop(source_lock);
        let upgraded = version == 5;
        if upgraded {
            let mut c = Connection::open(target.join("db/learning.sqlite3"))?;
            c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=250;")?;
            check_upgrade_integrity(&c)?;
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute_batch(MIGRATION_V5_TO_V6_SQL)?;
            tx.pragma_update(None, "user_version", db::CURRENT_SCHEMA_VERSION)?;
            tx.commit()?;
            check_upgrade_integrity(&c)?;
        }
        let epoch = db::id();
        {
            let mut c = db::connect(target)?;
            db::with_write_tx(&mut c, |tx| {
                tx.execute("UPDATE instance SET epoch=?1", [&epoch])?;
                tx.execute(
                    "UPDATE previews SET expires_ms=0 WHERE consumed_ms IS NULL",
                    [],
                )?;
                Ok(())
            })?;
        }
        crate::review::repair(target)?;
        crate::views::rebuild_views(target)?;
        let doctor = crate::review::doctor(target)?;
        let healthy = doctor["integrity_check"] == "ok"
            && doctor["foreign_key_errors"] == 0
            && doctor["missing_objects"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && doctor["review_drift"].as_array().is_some_and(Vec::is_empty)
            && doctor["temporary_files"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && doctor["pending_projections"] == 0;
        if !healthy {
            return Err(bad(format!("restored doctor unhealthy: {doctor}")));
        }
        let warnings: Vec<String> = doctor["managed_notes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| {
                format!(
                    "managed_note conflict ({}): {}",
                    n["path"].as_str().unwrap_or(""),
                    n["conflict"].as_str().unwrap_or("pending")
                )
            })
            .collect();
        Ok(
            json!({"schema_version":db::CURRENT_SCHEMA_VERSION,"upgraded_from_schema":if upgraded {Some(5)} else {None},"status":"restored","old_epoch":m.epoch,"new_epoch":epoch,"fact_seq":m.fact_seq,"objects":m.objects.len(),"notes":m.notes.len(),"warnings":warnings,"doctor":doctor}),
        )
    })();
    if result.is_err() {
        if existed {
            for path in created.into_iter().rev() {
                fs::remove_dir_all(path)?;
            }
        } else {
            fs::remove_dir_all(target)?;
        }
    }
    result
}

/// 显式深度审计：包含全部引用对象与笔记的 SHA-256 验真。
pub fn backup_audit(root: &Path, source: Option<&Path>) -> Result<Value> {
    backup_verify(root, source, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn followup_migration_matches_fresh_schema() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let c = db::init_instance(dir.path(), "Asia/Shanghai")?;
        let schema = || -> Result<Vec<String>> {
            Ok(c.prepare("SELECT sql FROM sqlite_schema WHERE tbl_name='teaching_followups' AND sql IS NOT NULL ORDER BY name")?
                .query_map([],|r| r.get::<_,String>(0))?.map(|row|row.map(|s|s.replace("\r\n","\n"))).collect::<rusqlite::Result<_>>()?)
        };
        let fresh = schema()?;
        c.execute_batch("DROP TABLE teaching_followups; PRAGMA user_version=5;")?;
        c.execute_batch(MIGRATION_V5_TO_V6_SQL)?;
        assert_eq!(schema()?, fresh);
        Ok(())
    }

    #[test]
    fn unpack_enforces_entry_and_cumulative_chain_limits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ext = dir.path().join("ext");
        fs::create_dir_all(&ext)?;
        let make_zip = |name: &str, entry_name: &str, payload: &[u8]| -> Result<String> {
            let p = ext.join(name);
            let mut z = zip::ZipWriter::new(File::create(&p)?);
            let opt = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            z.start_file(entry_name, opt).map_err(ziperr)?;
            z.write_all(payload)?;
            z.finish().map_err(ziperr)?;
            Ok(hash(&p)?.sha)
        };
        let sha1 = make_zip("point-1.zip", "knowledge/a.txt", &vec![b'a'; 900])?;
        let sha2 = make_zip("point-2.zip", "knowledge/b.txt", &vec![b'b'; 900])?;
        let idx = Index {
            version: 1,
            points: vec![
                Archive {
                    seq: 1,
                    file: "point-1.zip".into(),
                    sha: sha1.clone(),
                    parent: None,
                    objects: vec![],
                },
                Archive {
                    seq: 2,
                    file: "point-2.zip".into(),
                    sha: sha2,
                    parent: Some(sha1),
                    objects: vec![],
                },
            ],
        };
        write(&ext.join("index.json"), &serde_json::to_vec(&idx)?)?;

        let out1 = dir.path().join("out1");
        fs::create_dir_all(&out1)?;
        let err_entry = unpack_with_limits(&ext, &out1, 512, 4096)
            .unwrap_err()
            .to_string();
        assert!(
            err_entry.contains("ZIP size budget exceeded"),
            "{err_entry}"
        );

        let out2 = dir.path().join("out2");
        fs::create_dir_all(&out2)?;
        let err_total = unpack_with_limits(&ext, &out2, 1024, 1500)
            .unwrap_err()
            .to_string();
        assert!(
            err_total.contains("ZIP size budget exceeded"),
            "{err_total}"
        );
        Ok(())
    }

    #[test]
    fn source_locks_normalizes_dot_and_parent_segments() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("inst");
        let _c = db::init_instance(&root, "Asia/Shanghai")?;
        let (ready, wait) = std::sync::mpsc::channel();
        let (release, done) = std::sync::mpsc::channel();
        let r = root.clone();
        let holder = std::thread::spawn(move || {
            let _l = windows::shared(&r).unwrap();
            let _a = windows::lock(&r, "archive", true, Duration::ZERO).unwrap();
            ready.send(()).unwrap();
            done.recv().unwrap();
        });
        wait.recv().unwrap();
        // 含 `.` 和 `..` 组件的路径仍能识别实例并尝试获取 archive 锁（因被占用而报错）
        let dot_path = root.join("backups").join("local").join(".");
        let parent_path = root.join("backups").join("other").join("..").join("local");
        assert_eq!(
            normalize_path(&dot_path)?,
            normalize_path(&root.join("backups/local"))?
        );
        assert_eq!(
            normalize_path(&parent_path)?,
            normalize_path(&root.join("backups/local"))?
        );
        assert!(source_locks(&dot_path).is_err());
        assert!(source_locks(&parent_path).is_err());
        release.send(()).unwrap();
        holder.join().unwrap();
        // 释放锁后可正常获取
        assert!(source_locks(&dot_path)?._archive.is_some());
        Ok(())
    }
}

fn check_upgrade_integrity(c: &rusqlite::Connection) -> Result<()> {
    let integrity: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok"
        || c.prepare("PRAGMA foreign_key_check")?
            .query([])?
            .next()?
            .is_some()
    {
        return Err(Error::InvalidInput("backup integrity check failed".into()));
    }
    Ok(())
}
