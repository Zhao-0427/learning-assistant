use crate::{contract::Result, db, mcp, views};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::Read, path::Path};

pub(crate) struct Note {
    pub qmd_excluded: bool,
    pub path: String,
    pub title: String,
    pub body: String,
    pub links: Vec<String>,
    pub backlinks: Vec<String>,
}
fn link_key(name: &str) -> String {
    let mut key = name.to_lowercase();
    if key.ends_with(".md") {
        key.truncate(key.len() - 3);
    }
    key
}
impl Note {
    pub fn kind(&self) -> &'static str {
        if self.path.starts_with("courses/") {
            "course_note"
        } else {
            "knowledge_note"
        }
    }
    pub fn links_to(&self, names: &[String]) -> bool {
        self.links.iter().any(|link| {
            let key = link_key(link);
            names.iter().any(|name| key == link_key(name))
        })
    }
}
// 仅正规化链接文本；落盘读取仍必须经过 safe_path 与 reparse 检查。
fn relative(source: &str, target: &str) -> Option<String> {
    let target = target.split('#').next()?.trim();
    if !target.ends_with(".md") || target.contains([':', '\\', '?']) || target.starts_with('/') {
        return None;
    }
    let mut parts: Vec<_> = source.split('/').collect();
    parts.pop();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    let rel = parts.join("/");
    (rel.starts_with("courses/") || rel.starts_with("knowledge/")).then_some(rel)
}
fn extract(path: &str, body: &str) -> (String, Vec<String>, bool) {
    let lower = path.to_ascii_lowercase();
    let (dirs, name) = lower.rsplit_once('/').unwrap();
    let mut excluded = dirs
        .split('/')
        .any(|d| matches!(d, "drafts" | "answers" | "solutions"))
        || matches!(name, "answers.md" | "solutions.md")
        || name.contains(".draft.")
        || name.ends_with("-draft.md");
    let mut links = BTreeSet::new();
    let mut heading = None;
    let mut yaml_title = None;
    let mut yaml = body
        .trim_start_matches('\u{feff}')
        .lines()
        .next()
        .map(str::trim)
        == Some("---");
    let mut fence: Option<(char, usize)> = None;
    for (i, line) in body.lines().enumerate() {
        if yaml {
            if i > 0 && line.trim() == "---" {
                yaml = false;
            } else if let Some(t) = line.strip_prefix("title:") {
                yaml_title = Some(t.trim().trim_matches(['\'', '"']).to_string());
            } else if let Some((key, value)) = line.split_once(':') {
                excluded |= matches!(
                    key.trim().to_ascii_lowercase().as_str(),
                    "draft" | "qmd_exclude"
                ) && value
                    .split('#')
                    .next()
                    .unwrap()
                    .trim()
                    .eq_ignore_ascii_case("true");
            }
            continue;
        }
        let s = line.trim_start();
        let ch = s.chars().next().unwrap_or(' ');
        let n = s.chars().take_while(|c| *c == ch).count();
        if let Some((marker, count)) = fence {
            if ch == marker && n >= count && s[n..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if matches!(ch, '`' | '~') && n >= 3 {
            fence = Some((ch, n));
            continue;
        }
        if heading.is_none() {
            heading = s
                .strip_prefix("# ")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        let mut offset = 0;
        while let Some(start) = line[offset..].find("[[") {
            let start = offset + start;
            let Some(end) = line[start + 2..].find("]]") else {
                break;
            };
            let end = start + 2 + end;
            if start == 0 || line.as_bytes()[start - 1] != b'!' {
                let target = line[start + 2..end]
                    .split(['#', '|'])
                    .next()
                    .unwrap()
                    .trim();
                if !target.is_empty() {
                    links.insert(target.to_string());
                }
            }
            offset = end + 2;
        }
        let mut offset = 0;
        while let Some(start) = line[offset..].find("](") {
            let start = offset + start + 2;
            let Some(end) = line[start..].find(')') else {
                break;
            };
            let end = start + end;
            let mut depth = 1;
            let open = line[..start - 2]
                .rmatch_indices(['[', ']'])
                .find_map(|(pos, ch)| {
                    if ch == "]" {
                        depth += 1;
                    } else {
                        depth -= 1;
                    }
                    (depth == 0).then_some(pos)
                });
            if open.is_some_and(|pos| !line[..pos].ends_with('!'))
                && let Some(target) = relative(path, &line[start..end])
            {
                links.insert(target);
            }
            offset = end + 1;
        }
    }
    let title = heading
        .or(yaml_title)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            Path::new(path)
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        });
    (title, links.into_iter().collect(), excluded)
}
fn check_path(root: &Path, path: &Path) -> Result<()> {
    db::reject_reparse(path)?;
    if !path.canonicalize()?.starts_with(root) {
        return Err(crate::contract::Error::InvalidInput(
            "note outside instance".into(),
        ));
    }
    Ok(())
}
fn walk(root: &Path, rel: &str, notes: &mut Vec<Note>) -> Result<()> {
    let p = views::safe_path(root, rel)?;
    if !p.try_exists()? {
        return Ok(());
    }
    check_path(root, &p)?;
    for entry in std::fs::read_dir(&p)? {
        let entry = entry?;
        db::reject_reparse(&entry.path())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "_knowledge_views" {
            continue;
        }
        let rel = format!("{rel}/{name}");
        let p = views::safe_path(root, &rel)?;
        if entry.file_type()?.is_dir() {
            walk(root, &rel, notes)?;
        } else if name.ends_with(".md") && entry.metadata()?.len() <= 4 * 1024 * 1024 {
            let mut bytes = Vec::new();
            check_path(root, &p)?;
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(
                    windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                );
            }
            let file = options.open(&p)?;
            let meta = file.metadata()?;
            if !meta.is_file() {
                return Err(crate::contract::Error::InvalidInput(
                    "not a regular note".into(),
                ));
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                use std::os::windows::io::AsRawHandle;
                use windows_sys::Win32::Storage::FileSystem::{
                    FILE_ATTRIBUTE_REPARSE_POINT, GetFinalPathNameByHandleW,
                };
                let mut buf = vec![0u16; 32768];
                // 检查实际句柄路径，防止打开时父目录被临时替换为联接点。
                let n = unsafe {
                    GetFinalPathNameByHandleW(
                        file.as_raw_handle(),
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        0,
                    )
                } as usize;
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                    || n == 0
                    || n >= buf.len()
                    || !Path::new(&String::from_utf16_lossy(&buf[..n])).starts_with(root)
                {
                    return Err(crate::contract::Error::InvalidInput(
                        "unsafe note handle".into(),
                    ));
                }
            }
            file.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
            check_path(root, &p)?;
            if bytes.len() > 4 * 1024 * 1024 {
                continue;
            }
            let Ok(body) = String::from_utf8(bytes) else {
                continue;
            };
            let (title, links, qmd_excluded) = extract(&rel, &body);
            notes.push(Note {
                qmd_excluded,
                path: rel,
                title,
                body,
                links,
                backlinks: vec![],
            });
        }
    }
    Ok(())
}
pub(crate) fn load(root: &Path, c: &rusqlite::Connection) -> Result<Vec<Note>> {
    mcp::guard(c)?;
    db::reject_reparse(root)?;
    let canonical_root = root.canonicalize()?;
    let root = canonical_root.as_path();
    let mut notes = vec![];
    for dir in ["courses", "knowledge"] {
        walk(root, dir, &mut notes)?;
    }
    notes.sort_by(|a, b| a.path.cmp(&b.path));
    let mut titles = std::collections::BTreeMap::new();
    let mut incoming = std::collections::BTreeMap::<String, Vec<String>>::new();
    for note in &notes {
        *titles.entry(link_key(&note.title)).or_insert(0) += 1;
        for link in &note.links {
            incoming
                .entry(link_key(link))
                .or_default()
                .push(note.path.clone());
        }
    }
    for note in &mut notes {
        let title = link_key(&note.title);
        let stem = Path::new(&note.path)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_lowercase();
        let mut keys = vec![link_key(&note.path), stem];
        if !title.contains('/') && titles[&title] == 1 {
            keys.push(title);
        }
        let sources: BTreeSet<_> = keys
            .iter()
            .filter_map(|key| incoming.get(key))
            .flatten()
            .filter(|source| **source != note.path)
            .cloned()
            .collect();
        note.backlinks = sources.into_iter().collect();
    }
    Ok(notes)
}
pub(crate) fn search(root: &Path, c: &rusqlite::Connection, q: &str) -> Result<Vec<Value>> {
    if q.trim().is_empty() {
        return Ok(vec![]);
    }
    let matches = mcp::term_matcher(q);
    let mut hits = vec![];
    for n in load(root, c)? {
        let meta = format!(
            "{} {} {} {}",
            n.path,
            n.title,
            n.links.join(" "),
            n.backlinks.join(" ")
        );
        let priority = matches(&meta);
        if !matches(&format!("{meta} {}", n.body)) {
            continue;
        }
        let lines: Vec<_> = n.body.lines().collect();
        let first = if priority {
            None
        } else {
            lines.iter().position(|s| matches(s))
        };
        let start = first.map(|i| i.saturating_sub(1)).unwrap_or(0);
        let end = first
            .map(|i| (i + 3).min(lines.len()))
            .unwrap_or(lines.len().min(5));
        let snippet: String = lines[start..end].join("\n").chars().take(400).collect();
        let v = json!({"path":n.path,"note_kind":n.kind(),"title":n.title,"start_line":start+1,"end_line":end.max(1),"snippet":snippet,"links":n.links,"backlinks":n.backlinks});
        hits.push((!priority, n.path, v));
    }
    hits.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Ok(hits.into_iter().take(20).map(|(_, _, v)| v).collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn images_and_ambiguous_titles() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let c = db::init_instance(root, "Asia/Shanghai")?;
        std::fs::write(root.join("knowledge/foo.md"), "# 笔记")?;
        std::fs::write(root.join("courses/foo.md"), "# 笔记")?;
        std::fs::write(
            root.join("courses/ref.md"),
            "![img](foo.md) [[笔记]] [[Knowledge/Foo.MD]]",
        )?;
        let notes = load(root, &c)?;
        assert!(notes[0].backlinks.is_empty());
        assert_eq!(notes[1].links, ["Knowledge/Foo.MD", "笔记"]);
        assert_eq!(notes[2].backlinks, ["courses/ref.md"]);
        Ok(())
    }
    #[test]
    fn live_search_links_filters_and_limits() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let c = db::init_instance(root, "Asia/Shanghai")?;
        for dir in [
            "courses/c/notes",
            "knowledge",
            "courses/.obsidian",
            "knowledge/_knowledge_views",
            "knowledge/.qmd",
        ] {
            std::fs::create_dir_all(root.join(dir))?;
        }
        std::fs::write(
            root.join("courses/c/notes/L11.md"),
            "---\ntitle: YAML\n---\n# Lecture\nunique body\n[[Stack|Alias]] [[Stack#Heading]]\n[ref](../../../knowledge/stack.md#x)\n![[Embed]]\n```\n[[Code]]\n```\n~~~\n[[OtherCode]]\n~~~\n文[[Unicode]]",
        )?;
        std::fs::write(root.join("knowledge/stack.md"), "# Stack\nreverse needle")?;
        for p in [
            "courses/.obsidian/a.md",
            "knowledge/.la-tmp-a.md",
            "knowledge/_knowledge_views/a.md",
            "knowledge/.qmd/a.md",
        ] {
            std::fs::write(root.join(p), "hidden sentinel")?;
        }
        std::fs::write(root.join("knowledge/bad.md"), [255])?;
        std::fs::write(
            root.join("knowledge/large.md"),
            vec![b'x'; 4 * 1024 * 1024 + 1],
        )?;
        let notes = load(root, &c)?;
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].title, "Lecture");
        assert_eq!(
            notes[0].links,
            vec!["Stack", "Unicode", "knowledge/stack.md"]
        );
        assert_eq!(notes[1].backlinks, vec!["courses/c/notes/L11.md"]);
        for query in [
            "unique BODY",
            "Lecture",
            "Stack",
            "knowledge/stack.md",
            "L11",
        ] {
            assert!(!search(root, &c, query)?.is_empty(), "{query}");
        }
        assert!(search(root, &c, "hidden sentinel")?.is_empty());
        assert!(search(root, &c, " ")?.is_empty());
        std::fs::write(
            root.join("knowledge/stack.md"),
            "# Stack\nchanged immediately",
        )?;
        assert_eq!(search(root, &c, "changed immediately")?.len(), 1);
        assert!(search(root, &c, "reverse needle")?.is_empty());
        let hash = crate::objects::put(&c, root, b"rules", "draft")?;
        c.execute_batch(&format!("INSERT INTO subjects VALUES('s','course','s','s','{hash}',1); INSERT INTO tasks VALUES('t','s','k','t','pending',1); INSERT INTO activities VALUES('a','t','study','collect',NULL,'{hash}',1,NULL,1);"))?;
        c.execute(
            "INSERT INTO sessions(activity_id,resume_phase) VALUES('a','collect')",
            [],
        )?;
        for phase in ["collect", "paused"] {
            c.execute("UPDATE activities SET phase=?1", [phase])?;
            assert!(load(root, &c).is_err());
            assert!(crate::qmd::search(root, &c, "changed", false).is_err());
            let v = crate::qmd::search(root, &c, "changed", true)?;
            assert_eq!(v["notes"], json!([]));
            assert_eq!(v["semantic_status"], "collect_blocked");
        }
        Ok(())
    }
}
