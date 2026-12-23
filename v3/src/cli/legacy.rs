//! 只读核对 v2 旧原件。输出清单不代表来源已登记或候选已转正。
use crate::{acquisition, contract::*, db, documents, objects};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, io::Write, path::Path};
fn invalid(msg: &str) -> Error {
    Error::InvalidInput(msg.into())
}
fn segment(name: &str) -> String {
    name.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn read(dir: &Path, name: &str) -> Result<Vec<u8>> {
    if name.is_empty() || name.contains(['/', '\\', ':']) || name == "." || name.contains("..") {
        return Err(invalid("unsafe artifact name"));
    }
    let path = dir.join(name);
    db::reject_reparse(&path)?;
    documents::read_local(&path)
}
fn artifact_name<'a>(manifest: &'a Value, row: &Value, a: &'a Value) -> Result<&'a str> {
    let original = a["name"]
        .as_str()
        .ok_or_else(|| invalid("missing artifact name"))?;
    let Some(files) = manifest.get("files") else {
        return Ok(original);
    };
    let version = row["id"]
        .as_str()
        .or(row["item"]["id"].as_str())
        .ok_or_else(|| invalid("missing version"))?;
    let identity = row.get("identity").unwrap_or(&row["item"]["identity"]);
    let key = objects::sha(&serde_json::to_vec(&json!([
        identity,
        original,
        a["role"],
        a["purpose"].as_str().unwrap_or("learning"),
        a["blob"]
    ]))?);
    let key = a["artifact_key"].as_str().unwrap_or(&key);
    let legacy_id = format!(
        "{}:{}:{}",
        identity.as_str().unwrap_or_default(),
        original,
        a["role"].as_str().unwrap_or_default()
    );
    let mut names: Vec<&'a str> = files
        .as_object()
        .ok_or_else(|| invalid("invalid files"))?
        .iter()
        .filter(|(name, v)| {
            v["version_id"] == version
                && v["blob"] == a["blob"]
                && match v.get("artifact_key") {
                    Some(k) => k == key,
                    None => match v.get("identity").and_then(Value::as_str) {
                        Some(id) => id == legacy_id,
                        None => name.as_str() == original,
                    },
                }
        })
        .map(|(name, _)| name.as_str())
        .collect();
    names.sort_unstable();
    names
        .into_iter()
        .next()
        .ok_or_else(|| invalid("missing mapped artifact"))
}
pub(super) fn export(
    root: &Path,
    dir: &Path,
    subject: &str,
    filters: &[String],
    out: Option<&Path>,
) -> Result<()> {
    let root = db::local_path(root)?;
    let _lock = crate::windows::shared(&root)?;
    let c = Connection::open_with_flags(
        root.join("db/learning.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    if c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
        != db::CURRENT_SCHEMA_VERSION
    {
        return Err(invalid("incompatible schema"));
    }
    crate::mcp::guard(&c)?;
    let slug: String = c.query_row("SELECT slug FROM subjects WHERE id=?1", [subject], |r| {
        r.get(0)
    })?;
    if dir.to_string_lossy().replace('\\', "/").starts_with("//") {
        return Err(invalid("local directory required"));
    }
    let dir = std::path::absolute(dir)?;
    db::reject_reparse(&dir)?;
    let mut dirs = fs::read_dir(&dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    dirs.sort();
    let mut scanned = 0;
    let mut matched = HashSet::new();
    let mut unmatched = vec![];
    let mut duplicates = 0;
    let mut seen = HashSet::new();
    let mut uris = HashSet::new();
    let mut issues = vec![];
    let mut sources = vec![];
    let mut entries = vec![];
    for path in dirs {
        if !path.is_dir() {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy();
        let selected = filters.is_empty() || filters.contains(&name.to_string());
        let manifest: Value =
            match read(&path, "materials.json").and_then(|b| Ok(serde_json::from_slice(&b)?)) {
                Ok(v) => v,
                Err(e) => {
                    if selected {
                        scanned += 1;
                        issues.push(json!({"task_dir":name,"error":e.to_string()}));
                    }
                    continue;
                }
            };
        let id = manifest["task_id"].as_str().unwrap_or_default();
        if !selected && !filters.iter().any(|f| f == id) {
            continue;
        }
        scanned += 1;
        if !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE subject_id=?1 AND id=?2)",
            params![subject, id],
            |r| r.get::<_, bool>(0),
        )? {
            unmatched.push(json!({"task_dir":name,"task_id":id}));
            continue;
        }
        matched.insert(id.to_owned());
        let Some(items) = manifest["items"].as_array() else {
            issues.push(json!({"task_dir":name,"error":"missing items"}));
            continue;
        };
        for row in items {
            let item = &row["item"];
            let Some(artifacts) = row["artifacts"].as_array() else {
                issues.push(json!({"task_dir":name,"error":"missing artifacts"}));
                continue;
            };
            for a in artifacts {
                let file = match artifact_name(&manifest, row, a) {
                    Ok(name) => name,
                    Err(e) => {
                        issues
                            .push(json!({"task_dir":name,"file":a["name"],"error":e.to_string()}));
                        continue;
                    }
                };
                let bytes = match read(&path, file) {
                    Ok(b) => b,
                    Err(e) => {
                        issues.push(json!({"task_dir":name,"file":file,"error":e.to_string()}));
                        continue;
                    }
                };
                let sha = objects::sha(&bytes);
                if a["blob"] != sha {
                    issues.push(json!({"task_dir":name,"file":file,"error":"SHA-256 mismatch","actual":sha,"expected":a["blob"]}));
                    continue;
                }
                if !seen.insert((id.to_owned(), sha.clone())) {
                    duplicates += 1;
                    continue;
                }
                let mut uri = item["locator"].as_str().unwrap_or_default().to_owned();
                if !uri.starts_with("http")
                    || !acquisition::valid_source(&uri)
                    || !uris.insert(uri.clone())
                {
                    uri = format!(
                        "local://{}/{}/{}",
                        segment(&slug),
                        segment(&name),
                        segment(file)
                    );
                    if !acquisition::valid_source(&uri) || !uris.insert(uri.clone()) {
                        return Err(invalid("invalid or duplicate logical source"));
                    }
                }
                let title = match item["title"].as_str().map(str::trim) {
                    Some(t) if !t.is_empty() && t != file => format!("{t} ({file})"),
                    _ => file.to_owned(),
                };
                sources.push(json!({"source_uri":uri,"title":title}));
                entries.push(json!({"source_uri":uri,"title":title,"task_id":id,"task_dir":name,"local_path":path.join(file),"sha256":sha,"bytes":bytes.len(),"role":a["role"]}));
            }
        }
    }
    let value = json!({"summary":{"scanned_task_dirs":scanned,"matched_tasks":matched.len(),"unmatched_tasks":unmatched.len(),"valid_files":entries.len(),"skipped_duplicates":duplicates,"issues_count":issues.len()},"unmatched_tasks":unmatched,"issues":issues,"material_sources_payload":{"subject_id":subject,"sources":sources},"import_entries":entries,"instructions":"确认 material_sources 后，从 docs list 按 source_uri 查 source_id。每批最多 50 项，以 local_path 为 target、local_import 为 source_type，设置 max_bytes 和 timeout_seconds 后执行 docs import。按返回 index 配对 candidate_id 和 task_id，预览确认 material_attach。"});
    let body = serde_json::to_string_pretty(&value)?;
    if let Some(out) = out {
        let out = documents::local_absolute(out)?;
        db::reject_reparse(&out)?;
        let parent = out
            .parent()
            .ok_or_else(|| invalid("out path"))?
            .canonicalize()?;
        if documents::inside(&parent, &dir.canonicalize()?)
            || documents::inside(&parent, &root.canonicalize()?)
        {
            return Err(invalid("output must be outside both data directories"));
        }
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        db::reject_reparse(&out)?;
        opts.open(out)?.write_all(body.as_bytes())?;
    } else {
        println!("{body}");
    }
    Ok(())
}
