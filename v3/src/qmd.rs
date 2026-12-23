use crate::{
    contract::{Error, Result},
    db, mcp,
    objects::sha,
    windows,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
#[cfg(windows)]
mod host;
fn invalid() -> Error {
    Error::InvalidInput("QMD unavailable or stale".into())
}
fn check(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(invalid()) }
}
#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    enabled: bool,
    node_bin: PathBuf,
    qmd_module_path: PathBuf,
    llama_server_bin: PathBuf,
    model_path: PathBuf,
    model_sha256: String,
    model_revision: String,
    idle_timeout_ms: u64,
    query_timeout_ms: u64,
    refresh_timeout_ms: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            node_bin: Default::default(),
            qmd_module_path: Default::default(),
            llama_server_bin: Default::default(),
            model_path: Default::default(),
            model_sha256: String::new(),
            model_revision: String::new(),
            idle_timeout_ms: 420000,
            query_timeout_ms: 5000,
            refresh_timeout_ms: 60000,
        }
    }
}
fn safe(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = root.join(rel);
    db::reject_reparse(&p)?;
    Ok(p)
}
fn publish_in(tmp_dir: &Path, path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("qmd");
    let tmp = tmp_dir.join(format!("{stem}.{}.tmp", db::id()));
    let result = (|| -> Result<()> {
        let mut f = fs::File::create_new(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
fn publish(path: &Path, data: &[u8]) -> Result<()> {
    publish_in(path.parent().ok_or_else(invalid)?, path, data)
}
#[cfg(windows)]
fn is_corpus_temp(name: &str) -> bool {
    if name.len() <= 65 || name.as_bytes()[64] != b'.' {
        return false;
    }
    if !name.as_bytes()[..64].iter().all(u8::is_ascii_hexdigit) {
        return false;
    }
    let rest = &name[65..];
    let id = rest.strip_suffix(".tmp").unwrap_or(rest);
    uuid::Uuid::parse_str(id).is_ok_and(|u| u.get_version_num() == 4 && u.to_string() == id)
}
impl Config {
    fn validate(&self) -> Result<()> {
        if !self.enabled && self == &Self::default() {
            return Ok(());
        }
        for p in [
            &self.node_bin,
            &self.qmd_module_path,
            &self.llama_server_bin,
            &self.model_path,
        ] {
            check(p.is_absolute())?;
            crate::documents::safe_file(p)?;
        }
        check(
            self.model_sha256.len() == 64
                && self.model_sha256.bytes().all(|x| x.is_ascii_hexdigit())
                && !self.model_revision.trim().is_empty()
                && !self.model_revision.contains('\0')
                && (1..=30000).contains(&self.query_timeout_ms)
                && (1..=86400000).contains(&self.refresh_timeout_ms)
                && (1..=86400000).contains(&self.idle_timeout_ms),
        )
    }
    fn read(root: &Path) -> Result<Self> {
        let p = safe(root, "config/qmd.json")?;
        if !p.try_exists()? {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_slice(&fs::read(p)?)?;
        cfg.validate()?;
        Ok(cfg)
    }
    fn model(&self) -> Result<fs::File> {
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(1);
        }
        let mut f = opts.open(&self.model_path)?;
        let mut digest = Sha256::new();
        std::io::copy(&mut f, &mut digest)?;
        if !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&self.model_sha256) {
            return Err(Error::DigestMismatch);
        }
        Ok(f)
    }
}
pub fn configure(root: &Path, config: Config) -> Result<Value> {
    config.validate()?;
    fs::create_dir_all(safe(root, "config")?)?;
    publish(
        &safe(root, "config/qmd.json")?,
        &serde_json::to_vec_pretty(&config)?,
    )?;
    Ok(json!({"enabled":config.enabled}))
}
#[derive(Serialize, Deserialize, PartialEq)]
struct Entry {
    sha256: String,
    generation: i64,
    model_revision: String,
    sources: Vec<Value>,
}
#[derive(Serialize, Deserialize)]
struct Manifest {
    generation: i64,
    model_revision: String,
    model_sha256: String,
    documents: BTreeMap<String, Entry>,
}
impl PartialEq for Manifest {
    // generation 仅记录刷新时点。课中首答和观察会推进 fact_seq，但不会改变语料。
    fn eq(&self, other: &Self) -> bool {
        self.model_revision == other.model_revision
            && self.model_sha256 == other.model_sha256
            && self.documents.len() == other.documents.len()
            && self.documents.iter().all(|(path, a)| {
                other.documents.get(path).is_some_and(|b| {
                    a.sha256 == b.sha256
                        && a.sources == b.sources
                        && a.model_revision == b.model_revision
                })
            })
    }
}
const APPROVED: &str =
    "SELECT r.task_id,r.activity_id,r.completed_part,r.material_id,r.rev,r.snapshot_sha
 FROM completed_ranges r JOIN activities a ON a.id=r.activity_id JOIN tasks t ON t.id=r.task_id
 JOIN material_versions mv ON mv.material_id=r.material_id AND mv.rev=r.rev
 WHERE mv.access='allowed' AND r.approved=1 AND a.phase='closed' AND t.progress='done'
 ORDER BY 1,2,3,4,5,6";
type Corpus = BTreeMap<String, String>;
fn projection(root: &Path, c: &Connection, cfg: &Config) -> Result<(Manifest, Corpus)> {
    let _snapshot = db::ReadSnapshot::new(c)?;
    mcp::guard(c)?;
    let generation = c.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
    let mut m = Manifest {
        generation,
        model_revision: cfg.model_revision.clone(),
        model_sha256: cfg.model_sha256.clone(),
        documents: BTreeMap::new(),
    };
    let mut files = Corpus::new();
    let mut add = |body: String, source: Value| {
        let hash = sha(body.as_bytes());
        let path = format!("{hash}.md");
        files.insert(path.clone(), body);
        m.documents
            .entry(path)
            .or_insert_with(|| Entry {
                sha256: hash,
                generation,
                model_revision: cfg.model_revision.clone(),
                sources: vec![],
            })
            .sources
            .push(source);
    };
    let mut aliases =
        c.prepare("SELECT display FROM aliases WHERE concept_id=? ORDER BY alias_key")?;
    let mut causes=c.prepare("SELECT DISTINCT e.cause FROM effective_assessments e JOIN attempts a ON a.id=e.attempt_id JOIN activities x ON x.id=a.activity_id WHERE x.phase='closed' AND e.concept_id=? AND e.cause IS NOT NULL ORDER BY e.cause")?;
    let mut concepts = c.prepare("SELECT id,canonical FROM concepts ORDER BY id")?;
    let mut rows = concepts.query([])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let mut body: String = r.get(1)?;
        for stmt in [&mut aliases, &mut causes] {
            for v in stmt.query_map([&id], |r| r.get::<_, String>(0))? {
                body.push('\n');
                body.push_str(&v?);
            }
        }
        add(body, json!({"concept_id":id}));
    }
    // 只读明确批准的完成部分，不把整份材料、题目或评分依据视为摘要。
    let mut ranges = c.prepare(APPROVED)?;
    let mut rows = ranges.query([])?;
    while let Some(r) = rows.next()? {
        let body: String = r.get(2)?;
        crate::objects::read(root, &r.get::<_, String>(5)?)?;
        if !body.trim().is_empty() {
            add(
                body,
                json!({"task_id":r.get::<_,String>(0)?,"activity_id":r.get::<_,String>(1)?,"material_id":r.get::<_,String>(3)?,"rev":r.get::<_,i64>(4)?,"snapshot_sha":r.get::<_,String>(5)?}),
            );
        }
    }
    for note in crate::views::notes_index::load(root, c)? {
        if !note.qmd_excluded && !note.body.trim().is_empty() {
            let source = json!({"note_kind":note.kind(),"note_path":note.path,"title":note.title});
            add(note.body, source);
        }
    }
    check(!files.is_empty())?;
    Ok((m, files))
}
fn manifest(root: &Path, c: &Connection, cfg: &Config) -> Result<Manifest> {
    check(Config::read(root)? == *cfg)?;
    let m: Manifest = serde_json::from_slice(&fs::read(safe(root, ".qmd/allowlist.json")?)?)?;
    check(
        m == projection(root, c, cfg)?.0 && safe(root, ".qmd/index.sqlite")?.metadata()?.len() > 0,
    )?;
    Ok(m)
}
pub fn window(text: &str, pos: u64) -> Option<Value> {
    let mut units = 0;
    let mut begin = None;
    let mut end = text.len();
    let mut used = 0;
    for (i, ch) in text.char_indices() {
        let n = ch.len_utf16() as u64;
        if units + n > pos {
            begin.get_or_insert(i);
            if used + n > 3600 {
                end = i;
                break;
            }
            used += n;
        }
        units += n;
    }
    let start = begin?;
    let lines = |s: &str| s.bytes().filter(|&b| b == b'\n').count();
    let body = &text[start..end];
    let first = 1 + lines(&text[..start]);
    Some(
        json!({"text":body,"start_line":first,"end_line":first+lines(body.strip_suffix('\n').unwrap_or(body)),"total_lines":lines(text)+usize::from(!text.ends_with('\n')),"complete":start==0 && end==text.len()}),
    )
}
fn verified(root: &Path, path: &str, e: &Entry) -> Result<String> {
    let bytes = fs::read(safe(root, &format!(".qmd/corpus/{path}"))?)?;
    check(sha(&bytes) == e.sha256)?;
    String::from_utf8(bytes).map_err(|_| invalid())
}
fn candidates(root: &Path, m: &Manifest, response: &Value) -> Result<Vec<Value>> {
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for row in response["candidates"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .take(3)
    {
        let (Some(hash), Some(path), Some(pos)) = (
            row["hash"].as_str(),
            row["filepath"].as_str(),
            row["chunkPos"].as_u64(),
        ) else {
            continue;
        };
        let rel = format!("{hash}.md");
        let Some(e) = m.documents.get(&rel) else {
            continue;
        };
        if e.sha256 != hash || seen.contains(hash) || db::reject_reparse(Path::new(path)).is_err() {
            continue;
        }
        let (Ok(expected), Ok(actual)) = (
            fs::canonicalize(root.join(".qmd/corpus").join(&rel)),
            fs::canonicalize(Path::new(path)),
        ) else {
            continue;
        };
        if expected != actual {
            continue;
        }
        let Ok(body) = verified(root, &rel, e) else {
            continue;
        };
        if let Some(mut item) = window(&body, pos) {
            item["sources"] = json!(e.sources);
            item["sha256"] = json!(hash);
            item["learning_scope_status"] = json!("requires_review");
            seen.insert(hash);
            out.push(item);
        }
    }
    Ok(out)
}
#[cfg(windows)]
use host::rpc;
#[cfg(not(windows))]
fn rpc(_: &Path, _: &Connection, _: &Config, _: Value) -> Result<Value> {
    Err(invalid())
}
pub fn refresh(root: &Path, c: &Connection) -> Result<Value> {
    mcp::guard(c)?;
    let cfg = Config::read(root)?;
    check(cfg.enabled)?;
    rpc(root, c, &cfg, json!({"operation":"refresh"}))
}
fn file_digest(path: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}
fn receipt_valid(root: &Path) -> Result<bool> {
    let receipt: Value = serde_json::from_slice(&fs::read(safe(root, ".qmd/receipt.json")?)?)?;
    Ok(
        receipt["index_sha256"] == file_digest(&safe(root, ".qmd/index.sqlite")?)?
            && receipt["allowlist_sha256"] == file_digest(&safe(root, ".qmd/allowlist.json")?)?,
    )
}
pub fn doctor(root: &Path, c: &Connection) -> Result<Value> {
    let cfg = Config::read(root)?;
    let valid = receipt_valid(root).unwrap_or(false)
        && manifest(root, c, &cfg).is_ok_and(|m| {
            m.documents
                .iter()
                .all(|(p, e)| verified(root, p, e).is_ok())
        });
    Ok(
        json!({"enabled":cfg.enabled,"model_ok":cfg.enabled&&cfg.model().is_ok(),"bridge":!include_str!("../scripts/qmd_bridge.mjs").is_empty(),"host":rpc(root,c,&cfg,json!({"operation":"health"})).ok(),"index_ok":valid}),
    )
}
pub fn search(root: &Path, c: &Connection, q: &str, semantic: bool) -> Result<Value> {
    let snapshot = db::ReadSnapshot::new(c)?;
    if mcp::collecting(c)? {
        if !semantic {
            mcp::guard(c)?;
        }
        return Ok(
            json!({"results":[],"lexical":[],"observations":[],"notes":[],"semantic_candidates":[],"semantic_status":"collect_blocked"}),
        );
    }
    let mut v = mcp::search(c, root, q)?;
    let mut aliases = c.prepare("SELECT concept_id,display FROM aliases ORDER BY alias_key")?;
    let matches = mcp::term_matcher(q);
    for row in aliases.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, alias) = row?;
        if matches(&alias) {
            v["results"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id,"alias":alias}));
        }
    }
    let mut gap = false;
    if !q.is_empty() {
        let mut stmt = c.prepare(APPROVED)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let body: String = r.get(2)?;
            if crate::objects::read(root, &r.get::<_, String>(5)?).is_err() {
                gap = true;
                continue;
            }
            if matches(&body) {
                let hits = v["lexical"].as_array_mut().unwrap();
                if hits.len() >= 50 {
                    gap = true;
                    break;
                }
                hits.push(json!({"activity_id":r.get::<_,String>(1)?,"body":body}));
            }
        }
    }
    let gap = gap || v["lexical"].as_array().is_some_and(|a| a.len() > 50);
    if gap {
        v["lexical"].as_array_mut().unwrap().truncate(50);
    }
    let hit = ["results", "observations", "lexical", "notes"]
        .iter()
        .any(|k| v[*k].as_array().is_some_and(|a| !a.is_empty()));
    v["semantic_candidates"] = json!([]);
    drop(snapshot);
    let status = (|| -> Result<&str> {
        if !semantic {
            return Ok("disabled");
        }
        let cfg = Config::read(root)?;
        if !cfg.enabled {
            return Ok("disabled");
        }
        if gap {
            return Ok("scan_gap");
        }
        if hit {
            return Ok("lexical_hit");
        }
        check(!q.trim().is_empty() && q.len() <= 8192)?;
        check(receipt_valid(root)?)?;
        let before = manifest(root, c, &cfg)?;
        let response = rpc(root, c, &cfg, json!({"operation":"query","query":q}))?;
        let after = manifest(root, c, &cfg)?;
        check(before == after)?;
        let items = candidates(&db::local_path(root)?, &after, &response)?;
        check(manifest(root, c, &cfg)? == after)?;
        v["semantic_candidates"] = json!(items);
        Ok("ok")
    })()
    .unwrap_or("degraded");
    v["semantic_status"] = json!(status);
    Ok(v)
}
#[cfg(windows)]
pub use host::model_host;
#[cfg(not(windows))]
pub fn model_host(_: &Path, _: &Connection) -> Result<()> {
    Err(invalid())
}
