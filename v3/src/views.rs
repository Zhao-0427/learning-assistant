#[path = "notes_index.rs"]
pub(crate) mod notes_index;
use crate::{contract::*, db, evidence, mastery, objects, windows};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Component, Path, PathBuf},
    time::Duration,
};

pub fn safe_path(root: &Path, rel: &str) -> Result<PathBuf> {
    if rel
        .split('/')
        .any(|s| s.is_empty() || s == "." || s == ".." || s.ends_with('.') || s.ends_with(' '))
        || rel.is_empty()
        || rel.contains('\\')
        || rel.contains(':')
        || Path::new(rel)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(Error::InvalidInput("unsafe relative path".into()));
    }
    let p = root.join(rel);
    db::reject_reparse(&p)?;
    Ok(p)
}
fn note_path(root: &Path, rel: &str) -> Result<PathBuf> {
    if !(rel.starts_with("knowledge/") || rel.starts_with("courses/")) || !rel.ends_with(".md") {
        return Err(Error::InvalidInput("note outside knowledge/courses".into()));
    }
    safe_path(root, rel)
}
fn disk(root: &Path, rel: &str) -> Result<Option<String>> {
    let p = note_path(root, rel)?;
    match std::fs::read(p) {
        Ok(b) => Ok(Some(objects::sha(&b))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn walk(root: &Path, rel: &str, out: &mut Vec<String>) -> Result<()> {
    let p = safe_path(root, rel)?;
    if !p.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(p)? {
        let entry = entry?;
        let p = entry.path();
        db::reject_reparse(&p)?;
        let r = p
            .strip_prefix(root)
            .map_err(|_| Error::InvalidInput("outside root".into()))?
            .to_string_lossy()
            .replace('\\', "/");
        if entry.file_type()?.is_dir() {
            walk(root, &r, out)?;
        } else if p.extension().is_some_and(|e| e == "md") {
            if entry.metadata()?.len() > 4 * 1024 * 1024 {
                return Err(Error::InvalidInput("note exceeds 4 MiB".into()));
            }
            out.push(r);
        }
    }
    out.sort();
    Ok(())
}
pub fn list_notes(root: &Path, dir: &str) -> Result<Value> {
    let _l = windows::shared(root)?;
    crate::mcp::guard(&db::connect(root)?)?;
    if !["knowledge", "courses"].contains(&dir) {
        return Err(Error::InvalidInput("notes directory".into()));
    }
    let mut files = Vec::new();
    walk(root, dir, &mut files)?;
    Ok(json!(files))
}
pub fn read_note(root: &Path, rel: &str) -> Result<Value> {
    let c = db::connect(root)?;
    crate::mcp::guard_document(&c, rel)?;
    let _l = windows::shared(root)?;
    let p = note_path(root, rel)?;
    if std::fs::metadata(&p)?.len() > 4 * 1024 * 1024 {
        return Err(Error::InvalidInput("note exceeds 4 MiB".into()));
    }
    let b = std::fs::read(p)?;
    crate::mcp::guard_document(&c, &String::from_utf8_lossy(&b))?;
    Ok(
        json!({"path":rel,"sha":objects::sha(&b),"content":String::from_utf8(b).map_err(|_|Error::InvalidInput("UTF-8 note required".into()))?}),
    )
}
#[derive(Clone, Serialize, Deserialize)]
struct ScanEntry {
    concept: Concept,
    aliases: Vec<String>,
    existing: bool,
    source_sha: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
enum Plan {
    Scan {
        entries: Vec<ScanEntry>,
        conflicts: Vec<String>,
    },
    Note {
        path: String,
        expected_sha: Option<String>,
        desired_sha: String,
    },
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoteInput {
    #[serde(alias = "rel_path")]
    pub path: String,
    pub content: String,
}
fn base(c: &Connection) -> Result<String> {
    let v: (String, String, i64, i64) = c.query_row(
        "SELECT uuid,epoch,fact_seq,policy_version FROM instance",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    Ok(objects::sha(&serde_json::to_vec(&v)?))
}
fn prepare(
    c: &mut Connection,
    root: &Path,
    plan: &Plan,
    expected: &str,
    kind: &str,
) -> Result<Preview> {
    let text = format!(
        "# 完整变更预览\n\n```json\n{}\n```\n",
        serde_json::to_string_pretty(plan)?
    );
    let bytes = serde_json::to_vec(plan)?;
    let ps = objects::put_bytes(root, &bytes)?;
    let rs = objects::put_bytes(root, text.as_bytes())?;
    db::with_write_tx(c, |tx| {
        if base(tx)? != expected {
            return Err(Error::BaseHashMismatch);
        }
        objects::register(tx, &ps, bytes.len(), "plan")?;
        objects::register(tx, &rs, text.len(), "rendered")?;
        let p = Preview {
            preview_id: db::id(),
            rendered: text.clone(),
            rendered_digest: rs.clone(),
            base_hash: expected.into(),
            expires_ms: db::now() + 1_800_000,
        };
        tx.execute(
            "INSERT INTO previews VALUES(?1,'notes',?2,?3,?4,?5,NULL,?6)",
            params![p.preview_id, p.base_hash, ps, rs, p.expires_ms, kind],
        )?;
        Ok(p)
    })
}
fn scalar(s: &str) -> String {
    s.trim().trim_matches('"').trim_matches('\'').to_string()
}
fn metadata(text: &str, fallback: &str) -> (String, Vec<String>) {
    let mut title = None;
    let mut aliases = Vec::new();
    let mut in_alias = false;
    let mut body = text.lines().peekable();
    if body.peek() == Some(&"---") {
        body.next();
        for line in body.by_ref() {
            if line.trim() == "---" {
                break;
            }
            if let Some(v) = line.strip_prefix("title:") {
                title = Some(scalar(v));
                in_alias = false;
            } else if let Some(v) = line.strip_prefix("aliases:") {
                in_alias = true;
                let v = v.trim();
                if !v.is_empty() {
                    aliases.extend(v.trim_matches(['[', ']']).split(',').map(scalar));
                }
            } else if in_alias && line.trim_start().starts_with("- ") {
                aliases.push(scalar(&line.trim_start()[2..]));
            } else if !line.trim().is_empty() {
                in_alias = false;
            }
        }
    }
    (
        title
            .filter(|t| !t.is_empty())
            .or_else(|| {
                let mut fence = None;
                for line in body {
                    let trimmed = line.trim_start_matches(' ');
                    let indent = line.len() - trimmed.len();
                    let marker = trimmed.as_bytes().first().copied();
                    let count = trimmed.bytes().take_while(|b| Some(*b) == marker).count();
                    if let Some((ch, len)) = fence {
                        if indent <= 3
                            && marker == Some(ch)
                            && count >= len
                            && trimmed[count..].trim().is_empty()
                        {
                            fence = None;
                        }
                    } else if indent <= 3 && matches!(marker, Some(b'`' | b'~')) && count >= 3 {
                        fence = Some((marker.unwrap(), count));
                    } else if let Some(h1) = line
                        .strip_prefix("# ")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(h1.to_owned());
                    }
                }
                None
            })
            .unwrap_or_else(|| fallback.into()),
        aliases.into_iter().filter(|a| !a.is_empty()).collect(),
    )
}
pub fn prepare_concepts_scan(root: &Path, scan_rel_dir: &str) -> Result<Value> {
    let _l = windows::shared(root)?;
    let mut c = db::connect(root)?;
    crate::mcp::guard(&c)?;
    if scan_rel_dir != "knowledge" && !scan_rel_dir.starts_with("knowledge/") {
        return Err(Error::InvalidInput(
            "scan directory must be in knowledge".into(),
        ));
    }
    let mut files = Vec::new();
    walk(root, scan_rel_dir, &mut files)?;
    let (b, entries, conflicts) = {
        let _s = db::ReadSnapshot::new(&c)?;
        let b = base(&c)?;
        let mut names = BTreeMap::new();
        let mut paths = BTreeMap::new();
        let mut st = c.prepare("SELECT id,name_key,note_path FROM concepts")?;
        for row in st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })? {
            let (id, key, path) = row?;
            names.insert(key, id.clone());
            paths.insert(id, path);
        }
        let mut st = c.prepare("SELECT alias_key,concept_id FROM aliases")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, id) = row?;
            names.insert(k, id);
        }
        let mut entries = Vec::new();
        let mut conflicts = Vec::new();
        for path in files {
            if paths.values().any(|p| {
                p.as_ref()
                    .is_some_and(|p| evidence::path_key(p) == evidence::path_key(&path))
            }) {
                continue;
            }
            let text = std::fs::read_to_string(safe_path(root, &path)?)?;
            if text.trim().is_empty() {
                continue;
            }
            let (name, aliases) = metadata(
                &text,
                Path::new(&path)
                    .file_stem()
                    .unwrap()
                    .to_str()
                    .unwrap_or("note"),
            );
            let keys: BTreeSet<_> = std::iter::once(&name)
                .chain(aliases.iter())
                .map(|s| evidence::normalize(s))
                .collect();
            let owners: BTreeSet<_> = keys.iter().filter_map(|k| names.get(k).cloned()).collect();
            if owners.len() > 1
                || owners
                    .iter()
                    .any(|id| paths.get(id).is_some_and(Option::is_some))
            {
                conflicts.push(format!("{path}: canonical/alias conflict"));
                continue;
            }
            let existing = !owners.is_empty();
            let id = owners.into_iter().next().unwrap_or_else(db::id);
            let mut seen = BTreeSet::new();
            let aliases = aliases
                .into_iter()
                .chain(existing.then_some(name.clone()))
                .filter(|a| {
                    let k = evidence::normalize(a);
                    !names.contains_key(&k)
                        && (existing || k != evidence::normalize(&name))
                        && seen.insert(k)
                })
                .collect();
            for k in keys {
                names.insert(k, id.clone());
            }
            paths.insert(id.clone(), Some(path.clone()));
            entries.push(ScanEntry {
                concept: Concept {
                    id,
                    canonical: name,
                    note_path: Some(path),
                },
                aliases,
                existing,
                source_sha: objects::sha(text.as_bytes()),
            });
        }
        (b, entries, conflicts)
    };
    if entries.is_empty() {
        return Ok(json!({"has_changes":false,"unchanged":true,"conflicts":conflicts}));
    }
    let p = prepare(
        &mut c,
        root,
        &Plan::Scan {
            entries,
            conflicts: conflicts.clone(),
        },
        &b,
        "concept_scan",
    )?;
    Ok(json!({"has_changes":true,"preview":p,"conflicts":conflicts}))
}
pub fn prepare_note_update(c: &mut Connection, root: &Path, input: &NoteInput) -> Result<Preview> {
    let _l = windows::shared(root)?;
    let expected = disk(root, &input.path)?;
    let desired = objects::put_bytes(root, input.content.as_bytes())?;
    let b = base(c)?;
    let change = if expected.is_some() {
        "更新"
    } else {
        "新建"
    };
    let plan = Plan::Note {
        path: input.path.clone(),
        expected_sha: expected,
        desired_sha: desired,
    };
    // 完整正文直接进入不可截断的预览，而非只展示对象摘要。
    let mut p = prepare(c, root, &plan, &b, "note")?;
    p.rendered.push_str(&format!(
        "\n操作：{change}\n\n# 完整新内容\n\n{}",
        input.content
    ));
    let rs = objects::put_bytes(root, p.rendered.as_bytes())?;
    db::with_write_tx(c, |tx| {
        objects::register(tx, &rs, p.rendered.len(), "rendered")?;
        tx.execute(
            "UPDATE previews SET rendered_sha=?2 WHERE id=?1",
            params![p.preview_id, rs],
        )?;
        Ok(())
    })?;
    p.rendered_digest = rs;
    Ok(p)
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
        return Err(Error::InvalidInput("empty operation key".into()));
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
        let (b,ps,rs,expires,used):(String,String,String,i64,Option<i64>)=tx.query_row("SELECT base_hash,plan_sha,rendered_sha,expires_ms,consumed_ms FROM previews WHERE id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
        if used.is_some() {
            return Err(Error::PreviewConsumed);
        }
        if expires <= db::now() {
            return Err(Error::PreviewExpired);
        }
        if digest != rs {
            return Err(Error::DigestMismatch);
        }
        if b != base(tx)? {
            return Err(Error::BaseHashMismatch);
        }
        objects::read(root, &rs)?;
        match serde_json::from_slice::<Plan>(&objects::read(root, &ps)?)? {
            Plan::Scan { entries, .. } => {
                for entry in entries {
                    let v = &entry.concept;
                    if disk(root, v.note_path.as_ref().unwrap())?.as_deref()
                        != Some(&entry.source_sha)
                    {
                        return Err(Error::Conflict(
                            "scan source changed; rescan required".into(),
                        ));
                    }
                    if entry.existing {
                        tx.execute("UPDATE concepts SET note_path=?2,path_key=?3,version=version+1 WHERE id=?1 AND note_path IS NULL",params![v.id,v.note_path,v.note_path.as_ref().map(|p|evidence::path_key(p))])?;
                    } else {
                        evidence::insert_concept(tx, v)?;
                    }
                    for a in entry.aliases {
                        tx.execute(
                            "INSERT INTO aliases VALUES(?1,?2,?3)",
                            params![evidence::normalize(&a), a, v.id],
                        )?;
                    }
                }
            }
            Plan::Note {
                path,
                expected_sha,
                desired_sha,
            } => {
                note_path(root, &path)?;
                let prior: Option<(String, Option<String>, String)> = tx
                    .query_row(
                        "SELECT desired_sha,applied_sha,rel_path FROM managed_notes WHERE path_key=?1",
                        [evidence::path_key(&path)],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if prior.as_ref().is_some_and(|(d, a, p)| {
                    evidence::path_key(p) != evidence::path_key(&path)
                        || a.as_ref() != Some(d)
                        || a != &expected_sha
                }) {
                    return Err(Error::Conflict(
                        "managed note has pending delivery or external changes".into(),
                    ));
                }
                let bytes = objects::read(root, &desired_sha)?;
                objects::register(tx, &desired_sha, bytes.len(), "note")?;
                tx.execute("INSERT INTO managed_notes(path_key,rel_path,desired_sha,applied_sha,generation,expected_sha,conflict) SELECT ?1,?2,?3,NULL,fact_seq+1,?4,NULL FROM instance WHERE true ON CONFLICT(path_key) DO UPDATE SET desired_sha=excluded.desired_sha,expected_sha=excluded.expected_sha,generation=excluded.generation,conflict=NULL",params![evidence::path_key(&path),path,desired_sha,expected_sha])?;
            }
        }
        db::bump(tx)?;
        let seq = tx.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
        let receipt = OperationReceipt {
            operation_key: key.into(),
            preview_id: id.into(),
            fact_seq: seq,
            confirmation_source: source,
            warnings: Vec::new(),
        };
        let bytes = serde_json::to_vec(&receipt)?;
        let sha = objects::put(tx, root, &bytes, "receipt")?;
        tx.execute(
            "UPDATE previews SET consumed_ms=?2 WHERE id=?1",
            params![id, db::now()],
        )?;
        tx.execute(
            "INSERT INTO operations VALUES(?1,?2,?3,?4,?5)",
            params![key, request_hash, id, sha, db::now()],
        )?;
        tx.execute("INSERT INTO operation_notes SELECT ?1,path_key,generation,desired_sha FROM managed_notes WHERE generation=?2",params![key,seq])?;
        *committed = true;
        Ok(receipt)
    })
}
fn atomic(root: &Path, rel: &str, bytes: &[u8]) -> Result<()> {
    let p = safe_path(root, rel)?;
    let parent = p.parent().unwrap();
    std::fs::create_dir_all(parent)?;
    db::reject_reparse(parent)?;
    let temp = parent.join(format!(".la-tmp-{}.tmp", db::id()));
    let result = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&temp, &p)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(temp);
    result
}
pub fn deliver_notes(root: &Path) -> Result<Vec<String>> {
    let _l = windows::shared(root)?;
    let mut c = db::connect(root)?;
    let rows = {
        let mut s =
            c.prepare("SELECT rel_path FROM managed_notes WHERE applied_sha IS NOT desired_sha")?;
        s.query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut warnings = Vec::new();
    for path in rows {
        let _n = windows::lock(
            root,
            &windows::note_role(&evidence::path_key(&path)),
            true,
            Duration::from_millis(1500),
        )?;
        // 加锁后读取当前代次；旧队列条目不能携带旧内容进入投递。
        let conflict = db::with_write_tx(&mut c, |tx| {
            let row:Option<(String,Option<String>,i64)>=tx.query_row("SELECT desired_sha,expected_sha,generation FROM managed_notes WHERE rel_path=?1 AND applied_sha IS NOT desired_sha",[&path],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let Some((sha, expected, generation)) = row else {
                return Ok(None);
            };
            let actual = disk(root, &path)?;
            let conflict = if actual.as_ref() == Some(&sha) {
                None
            } else if actual != expected {
                Some("external modification: user bytes preserved".to_string())
            } else {
                publish_note(
                    root,
                    &path,
                    &objects::read(root, &sha)?,
                    expected.as_deref(),
                )
                .err()
                .map(|e| e.to_string())
            };
            if tx.execute("UPDATE managed_notes SET applied_sha=CASE WHEN ?3 IS NULL THEN ?2 ELSE applied_sha END,conflict=?3 WHERE rel_path=?1 AND desired_sha=?2 AND generation=?4",params![path,sha,conflict,generation])?!=1 {return Err(Error::Conflict("delivery generation changed".into()));}
            Ok(conflict)
        })?;
        if let Some(reason) = conflict {
            warnings.push(format!("{path}: {reason}"));
        }
    }
    Ok(warnings)
}
fn publish_note(root: &Path, rel: &str, bytes: &[u8], expected: Option<&str>) -> Result<()> {
    let target = note_path(root, rel)?;
    let parent = target.parent().unwrap();
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".la-note-{}.tmp", db::id()));
    let backup = parent.join(format!(".la-conflict-{}.bak", db::id()));
    let result = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if let Some(expected) = expected {
            replace_with_backup(&target, &temp, &backup)?;
            if objects::sha(&std::fs::read(&backup)?) != expected {
                // 原件是窗口内的新保存。保留备份，并原子恢复该版本。
                let restore = parent.join(format!(".la-restore-{}.tmp", db::id()));
                std::fs::copy(&backup, &restore)?;
                let displaced = parent.join(format!(".la-conflict-{}.bak", db::id()));
                replace_with_backup(&target, &restore, &displaced)?;
                return Err(Error::Conflict(format!(
                    "external save restored; preserved backup {}",
                    backup.display()
                )));
            }
            std::fs::remove_file(&backup)?;
        } else {
            std::fs::hard_link(&temp, &target)
                .map_err(|e| Error::Conflict(format!("non-overwriting publication failed: {e}")))?;
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(temp);
    result
}
#[cfg(windows)]
fn replace_with_backup(target: &Path, temp: &Path, backup: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<u16>>()
    };
    let (t, n, b) = (wide(target), wide(temp), wide(backup));
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
            t.as_ptr(),
            n.as_ptr(),
            b.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
#[cfg(not(windows))]
fn replace_with_backup(_target: &Path, _temp: &Path, _backup: &Path) -> Result<()> {
    Err(Error::InvalidInput(
        "safe note replacement requires Windows ReplaceFileW".into(),
    ))
}
pub fn pending_notes(c: &Connection) -> Result<Value> {
    let mut s=c.prepare("SELECT rel_path,desired_sha,applied_sha,conflict FROM managed_notes WHERE applied_sha IS NOT desired_sha OR conflict IS NOT NULL")?;
    Ok(json!(s.query_map([],|r|Ok(json!({"path":r.get::<_,String>(0)?,"desired_sha":r.get::<_,String>(1)?,"delivered_sha":r.get::<_,Option<String>>(2)?,"conflict":r.get::<_,Option<String>>(3)?})))?.collect::<std::result::Result<Vec<_>,_>>()?))
}

pub(crate) fn state_label(state: &str) -> &str {
    match state {
        "needs_retest" => "待复测",
        "regressed" => "回退待复测",
        "assisted_only" => "仅提示待验证",
        "mastered" => "已掌握",
        "unassessed" => "未评估",
        other => other,
    }
}
pub fn rebuild_views(root: &Path) -> Result<Value> {
    let _l = windows::shared(root)?;
    let _v = windows::lock(root, "views", true, Duration::from_millis(1500))?;
    let mut c = db::connect(root)?;
    let (generation, files) = {
        let _snapshot = db::ReadSnapshot::new(&c)?;
        let generation: i64 = c.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
        let mut files = BTreeMap::<String, Vec<u8>>::new();
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        let mut st =
            c.prepare("SELECT id,canonical,note_path FROM concepts ORDER BY canonical,id")?;
        let concepts = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let live_notes = if crate::mcp::collecting(&c)? {
            Vec::new()
        } else {
            notes_index::load(root, &c)?
        };
        for (id, name, note) in concepts {
            let m = mastery::for_concept(&c, &id)?;
            let state = json_enum(&m.state);
            let label = state_label(&state);
            let queue: Option<(Option<i64>, i64)> = c
                .query_row(
                    "SELECT due_day,step FROM review_items WHERE concept_id=?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let due = queue.as_ref().and_then(|q| q.0);
            let date = due
                .and_then(|d| i32::try_from(d).ok())
                .and_then(chrono::NaiveDate::from_num_days_from_ce_opt)
                .map(|d| d.format("%Y-%m-%d").to_string());
            let mut st=c.prepare("SELECT DISTINCT s.title,t.title FROM effective_assessments e JOIN attempts a ON a.id=e.attempt_id JOIN activities x ON x.id=a.activity_id JOIN tasks t ON t.id=x.task_id JOIN subjects s ON s.id=t.subject_id WHERE e.concept_id=?1 ORDER BY s.title,t.title")?;
            let sources = st
                .query_map([&id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let subjects: BTreeSet<_> = sources.iter().map(|s| s.0.clone()).collect();
            let cross_course_count: i64 = c.query_row("SELECT count(DISTINCT t.subject_id) FROM effective_assessments e JOIN attempts a ON a.id=e.attempt_id JOIN activities x ON x.id=a.activity_id JOIN tasks t ON t.id=x.task_id WHERE e.concept_id=?1", [&id], |r| r.get(0))?;
            let target = note
                .as_ref()
                .map(|p| format!("[[{p}]]"))
                .unwrap_or_else(|| "（尚未建原子笔记）".into());
            let front = json!({"readonly_derived":true,"concept_id":id,"canonical_name":name,"mastery_state":state,"has_pending_retest":due.is_some(),"next_retest_date":date,"retest_step":queue.map(|q|q.1).unwrap_or(0),"subjects":subjects,"cross_course_count":cross_course_count,"target_note":target,"generation":generation});
            // JSON 是 YAML 1.2 的子集，逐属性输出便于 Obsidian 与普通编辑器读取。
            let mut card = String::from("---\n");
            for (k, v) in front.as_object().unwrap() {
                card.push_str(&format!("{k}: {}\n", serde_json::to_string(v)?));
            }
            card.push_str(&format!(
                "---\n\n# {name}\n\n只读派生状态：{label}\n\n{target}\n\n## 主题与任务出处\n"
            ));
            for (s, t) in sources {
                card.push_str(&format!("- {s} / {t}\n"));
            }
            let mut names = vec![name.clone()];
            if let Some(path) = &note {
                names.push(path.clone());
                if let Some(stem) = Path::new(path).file_stem() {
                    names.push(stem.to_string_lossy().into_owned());
                }
            }
            let mut aliases =
                c.prepare("SELECT display FROM aliases WHERE concept_id=?1 ORDER BY display")?;
            for alias in aliases.query_map([&id], |r| r.get::<_, String>(0))? {
                names.push(alias?);
            }
            for n in live_notes
                .iter()
                .filter(|n| n.kind() == "course_note" && n.links_to(&names))
            {
                card.push_str(&format!("- 课程笔记：[[{}]]（{}）\n", n.path, n.title));
            }
            let mut obs = c.prepare("SELECT DISTINCT s.title,t.title,o.kind FROM observations o JOIN activities a ON a.id=o.activity_id JOIN tasks t ON t.id=a.task_id JOIN subjects s ON s.id=t.subject_id WHERE o.concept_id=?1 ORDER BY s.title,t.title,o.kind")?;
            for row in obs.query_map([&id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (subject, task, kind) = row?;
                card.push_str(&format!("- 观察记录：{subject} / {task}（{kind}）\n"));
            }
            let mut st=c.prepare("SELECT DISTINCT cause FROM effective_assessments WHERE concept_id=?1 AND cause IS NOT NULL ORDER BY cause")?;
            for cause in st.query_map([&id], |r| r.get::<_, String>(0))? {
                card.push_str(&format!("- 错因类别：{}\n", cause?));
            }
            card.push_str("\n## 近期里程碑\n");
            let mut st=c.prepare("SELECT kind,at_ms FROM observations WHERE concept_id=?1 ORDER BY at_ms DESC LIMIT 10")?;
            for row in st.query_map([&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (k, t) = row?;
                card.push_str(&format!("- {t}: {k}\n"));
            }
            let safe = objects::sha(id.as_bytes());
            let rel = format!("concepts/{safe}.md");
            let group = if state == "regressed" {
                "needs_retest"
            } else {
                &state
            };
            groups
                .entry(group.into())
                .or_default()
                .push(if group == "unassessed" {
                    format!("- [{}]({rel})", name.replace('|', "\\|"))
                } else {
                    format!(
                        "| [{}]({rel}) | {label} | {} |",
                        name.replace('|', "\\|"),
                        date.unwrap_or_else(|| "—".into())
                    )
                });
            files.insert(rel, card.into_bytes());
        }
        let mut dashboard = format!(
            "---\nreadonly_derived: true\ngeneration: {generation}\n---\n\n# 学习复盘总览\n"
        );
        for (key, label) in [
            ("needs_retest", "待复测"),
            ("assisted_only", "仅提示待独立验证"),
            ("mastered", "已掌握"),
            ("unassessed", "未评估"),
        ] {
            let rows = groups.get(key).cloned().unwrap_or_default();
            if key == "unassessed" {
                let mut st = c.prepare("SELECT s.title, t.local_key, t.title, t.progress FROM tasks t JOIN subjects s ON s.id = t.subject_id ORDER BY CASE t.progress WHEN 'in_progress' THEN 0 WHEN 'pending' THEN 1 ELSE 2 END, s.title, t.local_key, t.id")?;
                let tasks = st
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let (active, completed): (Vec<_>, Vec<_>) =
                    tasks.into_iter().partition(|(_, _, progress)| {
                        matches!(progress.as_str(), "in_progress" | "pending")
                    });
                if !active.is_empty() || completed.is_empty() {
                    dashboard.push_str(&format!(
                        "\n## 课程任务进度（进行中/待办：{}）\n\n| 主题 | 任务 | 状态 |\n| --- | --- | --- |\n",
                        active.len()
                    ));
                }
                for (subject, title, progress) in active {
                    let status = if progress == "in_progress" {
                        "进行中"
                    } else {
                        "待办"
                    };
                    dashboard.push_str(&format!(
                        "| {} | {} | {status} |\n",
                        subject.replace('|', "\\|"),
                        title.replace('|', "\\|")
                    ));
                }
                if !completed.is_empty() {
                    dashboard.push_str(&format!(
                        "\n> [!success]- 已完成/归档任务（{}）— 点击展开\n>\n",
                        completed.len()
                    ));
                }
                for (subject, title, progress) in completed {
                    let status = match progress.as_str() {
                        "pending" => "待办",
                        "in_progress" => "进行中",
                        "done" => "已完成",
                        "archived" => "已归档",
                        other => other,
                    };
                    dashboard.push_str(&format!(
                        "> - [{}] {}（{status}）\n",
                        subject.replace('|', "\\|"),
                        title.replace('|', "\\|")
                    ));
                }
                dashboard.push_str(&format!(
                    "\n> [!info]- 未评估（{}）— 点击展开历史知识锚点\n>",
                    rows.len()
                ));
                dashboard.push('\n');
                if rows.is_empty() {
                    dashboard.push_str("> （无）\n");
                }
                for row in rows {
                    dashboard.push_str(&format!("> {row}\n"));
                }
                continue;
            } else {
                dashboard.push_str(&format!("\n## {label}（{}）\n", rows.len()));
            }
            let prefix = if key == "unassessed" { "> " } else { "" };
            dashboard.push('\n');
            for row in ["| 概念 | 状态 | 下次复测 |", "| --- | --- | --- |"]
                .into_iter()
                .chain(rows.iter().map(String::as_str))
            {
                dashboard.push_str(prefix);
                dashboard.push_str(row);
                dashboard.push('\n');
            }
        }
        files.insert("_Dashboard.md".into(), dashboard.into_bytes());
        let order = vec![
            "note.target_note",
            "note.canonical_name",
            "note.mastery_state",
            "note.has_pending_retest",
            "note.next_retest_date",
            "note.subjects",
            "note.cross_course_count",
        ];
        let labels = [
            "原子笔记",
            "知识点",
            "掌握状态",
            "待复测",
            "下次复测日期",
            "主题",
            "跨课数",
        ];
        let properties: serde_json::Map<String, Value> = order
            .iter()
            .zip(labels)
            .map(|(p, l)| (p.to_string(), json!({"displayName":l})))
            .collect();
        let base = json!({"filters":{"and":["file.inFolder(\"_knowledge_views/concepts\")","note.readonly_derived == true"]},"properties":properties,"views":[{"type":"table","name":"待复测","filters":"note.has_pending_retest == true","order":order},{"type":"table","name":"仅提示待验证","filters":"note.mastery_state == \"assisted_only\"","order":order},{"type":"table","name":"跨课知识点","filters":"note.cross_course_count > 1","order":order},{"type":"table","name":"全部知识点","order":order}]});
        files.insert(
            "学习复盘看板.base".into(),
            serde_json::to_vec_pretty(&base)?,
        );
        (generation, files)
    };
    let manifest_path = safe_path(root, "_knowledge_views/manifest.json")?;
    let previous = match std::fs::read(&manifest_path) {
        Ok(b) => Some(serde_json::from_slice::<Value>(&b)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut hashes = BTreeMap::new();
    for (rel, bytes) in &files {
        atomic(root, &format!("_knowledge_views/{rel}"), bytes)?;
        hashes.insert(rel, objects::sha(bytes));
    }
    let mut warnings = Vec::new();
    if let Some(old) = previous {
        if let Some(map) = old["files"].as_object() {
            for rel in map.keys() {
                if !files.contains_key(rel)
                    && rel.starts_with("concepts/")
                    && rel.ends_with(".md")
                    && rel.split('/').count() == 2
                {
                    let p = safe_path(root, &format!("_knowledge_views/{rel}"))?;
                    if p.exists() {
                        let bytes = std::fs::read(&p)?;
                        let stem = rel.trim_start_matches("concepts/").trim_end_matches(".md");
                        let text = String::from_utf8_lossy(&bytes);
                        let id = text
                            .lines()
                            .find_map(|l| l.strip_prefix("concept_id: "))
                            .and_then(|v| serde_json::from_str::<String>(v).ok());
                        if stem.len() == 64
                            && stem.bytes().all(|b| b.is_ascii_hexdigit())
                            && map[rel].as_str() == Some(objects::sha(&bytes).as_str())
                            && text.lines().any(|l| l == "readonly_derived: true")
                            && id.is_some_and(|id| objects::sha(id.as_bytes()) == stem)
                        {
                            std::fs::remove_file(p)?;
                        } else {
                            warnings.push(format!("preserved unverified derived file: {rel}"));
                        }
                    }
                }
            }
        }
    }
    atomic(
        root,
        "_knowledge_views/manifest.json",
        &serde_json::to_vec_pretty(
            &json!({"schema_version":1,"generation":generation,"files":hashes}),
        )?,
    )?;
    db::with_write_tx(&mut c, |tx| {
        tx.execute("UPDATE projection_work SET applied=max(applied,?1),requested=max(requested,?1),last_error=NULL WHERE kind='views'",[generation])?;
        Ok(())
    })?;
    Ok(json!({"generation":generation,"files":files.len(),"warnings":warnings}))
}
pub fn post_commit(root: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    match deliver_notes(root) {
        Ok(w) => warnings.extend(w),
        Err(e) => warnings.push(format!("note delivery pending: {e}")),
    };
    match rebuild_views(root) {
        Ok(v) => {
            if let Some(items) = v["warnings"].as_array() {
                warnings.extend(items.iter().filter_map(|v| v.as_str().map(str::to_owned)));
            }
        }
        Err(e) => {
            warnings.push(format!("views rebuild pending: {e}"));
            if let Ok(c) = db::connect(root) {
                let _ = c.execute(
                    "UPDATE projection_work SET last_error=?1 WHERE kind='views'",
                    [e.to_string()],
                );
            }
        }
    }
    warnings
}

pub fn save_delivery(c: &mut Connection, receipt: &OperationReceipt) -> Result<()> {
    let status = json!({"warnings":receipt.warnings,"pending_notes":pending_notes(c)?});
    db::with_write_tx(c, |tx| {
        tx.execute("INSERT INTO operation_delivery VALUES(?1,?2) ON CONFLICT(operation_key) DO UPDATE SET status=excluded.status",params![receipt.operation_key,status.to_string()])?;
        Ok(())
    })
}

#[cfg(test)]
mod safety_regressions {
    use super::*;
    fn commit(c: &mut Connection, root: &Path, path: &str, text: &str, key: &str) {
        let p = prepare_note_update(
            c,
            root,
            &NoteInput {
                path: path.into(),
                content: text.into(),
            },
        )
        .unwrap();
        crate::preview::confirm_preview(
            c,
            root,
            &p.preview_id,
            &p.rendered_digest,
            key,
            ConfirmationSource::AiRelay,
        )
        .unwrap();
    }
    #[test]
    fn handwritten_takeover_and_space_distinct_paths() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
        for path in [
            "knowledge/handwritten.md",
            "knowledge/a b.md",
            "knowledge/a  b.md",
        ] {
            std::fs::write(root.join(path), "handwritten").unwrap();
            commit(&mut c, root, path, "updated", path);
            assert_eq!(std::fs::read_to_string(root.join(path)).unwrap(), "updated");
        }
        commit(&mut c, root, "knowledge/a  b.md", "two spaces", "two");
        assert_eq!(
            std::fs::read_to_string(root.join("knowledge/a b.md")).unwrap(),
            "updated"
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM managed_notes", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            3
        );
    }
    #[test]
    fn publication_preserves_new_and_window_saved_files() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        db::init_instance(root, "Asia/Shanghai").unwrap();
        let p = root.join("knowledge/race.md");
        std::fs::write(&p, "new external file").unwrap();
        assert!(publish_note(root, "knowledge/race.md", b"machine", None).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"new external file");
        // publish 的 expected 来自前面的检查；模拟检查后编辑器保存。
        let old = objects::sha(b"old");
        std::fs::write(&p, "editor latest save").unwrap();
        assert!(publish_note(root, "knowledge/race.md", b"machine", Some(&old)).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"editor latest save");
        assert!(
            std::fs::read_dir(p.parent().unwrap())
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".la-conflict-"))
        );
    }
    #[test]
    fn delayed_delivery_uses_current_generation_and_operation_recovers_conflicts() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
        commit(&mut c, root, "knowledge/a.md", "A", "a");
        let p = prepare_note_update(
            &mut c,
            root,
            &NoteInput {
                path: "knowledge/a.md".into(),
                content: "B".into(),
            },
        )
        .unwrap();
        confirm(
            &mut c,
            root,
            &p.preview_id,
            &p.rendered_digest,
            "b",
            ConfirmationSource::AiRelay,
        )
        .unwrap();
        deliver_notes(root).unwrap();
        commit(&mut c, root, "knowledge/a.md", "A", "a2");
        deliver_notes(root).unwrap();
        assert_eq!(std::fs::read(root.join("knowledge/a.md")).unwrap(), b"A");
        assert_eq!(
            crate::review::show_operation(&c, root, "b").unwrap()["note_delivery"][0]["status"],
            "superseded"
        );
        let p = prepare_note_update(
            &mut c,
            root,
            &NoteInput {
                path: "knowledge/a.md".into(),
                content: "C".into(),
            },
        )
        .unwrap();
        std::fs::write(root.join("knowledge/a.md"), "user").unwrap();
        crate::preview::confirm_preview(
            &mut c,
            root,
            &p.preview_id,
            &p.rendered_digest,
            "conflict",
            ConfirmationSource::AiRelay,
        )
        .unwrap();
        assert_eq!(
            crate::review::show_operation(&c, root, "conflict").unwrap()["note_delivery"][0]["status"],
            "conflict"
        );
    }
    #[test]
    fn scan_rechecks_bytes_deduplicates_aliases_and_binds_new_title() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let mut c = db::init_instance(root, "Asia/Shanghai").unwrap();
        evidence::create_concept(
            &mut c,
            &Concept {
                id: "foo".into(),
                canonical: "Foo".into(),
                note_path: None,
            },
        )
        .unwrap();
        std::fs::write(
            root.join("knowledge/a.md"),
            "---\ntitle: Bar\naliases: [Foo, foo, Extra, extra]\n---\n".replace(
                "\n", "
",
            ),
        )
        .unwrap();
        let v = prepare_concepts_scan(root, "knowledge").unwrap();
        let p: Preview = serde_json::from_value(v["preview"].clone()).unwrap();
        assert!(p.rendered.contains("Bar"));
        std::fs::write(root.join("knowledge/a.md"), "changed").unwrap();
        assert!(
            confirm(
                &mut c,
                root,
                &p.preview_id,
                &p.rendered_digest,
                "drift",
                ConfirmationSource::AiRelay
            )
            .is_err()
        );
        std::fs::write(
            root.join("knowledge/a.md"),
            "---\ntitle: Bar\naliases: [Foo, foo, Extra, extra]\n---\n".replace(
                "\n", "
",
            ),
        )
        .unwrap();
        confirm(
            &mut c,
            root,
            &p.preview_id,
            &p.rendered_digest,
            "scan",
            ConfirmationSource::AiRelay,
        )
        .unwrap();
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM aliases WHERE alias_key IN ('bar','extra')",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
    }
    #[test]
    fn cleanup_preserves_unverified_files_and_repair_watermark() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let c = db::init_instance(root, "Asia/Shanghai").unwrap();
        let dir = root.join("_knowledge_views/concepts");
        std::fs::create_dir_all(&dir).unwrap();
        let id = "removed";
        let name = format!("{}.md", objects::sha(id.as_bytes()));
        let original = format!("readonly_derived: true\nconcept_id: \"{id}\"\n");
        std::fs::write(dir.join(&name), "user replacement").unwrap();
        std::fs::write(dir.join("private.md"), "private").unwrap();
        std::fs::write(root.join("_knowledge_views/manifest.json"),json!({"files":{format!("concepts/{name}"):objects::sha(original.as_bytes()),"concepts/private.md":objects::sha(b"private")}}).to_string()).unwrap();
        assert_eq!(
            rebuild_views(root).unwrap()["warnings"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(dir.join(&name).exists());
        assert!(dir.join("private.md").exists());
        let applied: i64 = c
            .query_row(
                "SELECT applied FROM projection_work WHERE kind='views'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        std::fs::remove_file(root.join("_knowledge_views/_Dashboard.md")).unwrap();
        std::fs::create_dir(root.join("_knowledge_views/_Dashboard.md")).unwrap();
        crate::review::repair(root).unwrap();
        assert_eq!(
            c.query_row(
                "SELECT applied FROM projection_work WHERE kind='views'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            applied
        );
    }
}
