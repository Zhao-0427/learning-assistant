use crate::contract::*;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
pub fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub fn local_path(root: &Path) -> Result<PathBuf> {
    let s = root.to_string_lossy();
    if s.starts_with("\\\\") || s.starts_with("//") {
        return Err(Error::InvalidInput("network path".into()));
    }
    let abs = std::path::absolute(root)?;
    for candidate in [
        abs.clone(),
        abs.join("db"),
        abs.join("objects"),
        abs.join("locks"),
        abs.join("db/learning.sqlite3"),
        abs.join("locks/lifecycle.lock"),
    ] {
        reject_reparse(&candidate)?;
        let existing = candidate
            .ancestors()
            .find(|p| p.exists())
            .ok_or_else(|| Error::InvalidInput("missing volume".into()))?;
        let resolved = existing.canonicalize()?;
        for path in [&candidate, &resolved] {
            let text = path.to_string_lossy().replace('\\', "/").to_lowercase();
            if text.starts_with("//") && !text.starts_with("//?/")
                || text.starts_with("//?/unc/")
                || text.split('/').any(|s| {
                    ["onedrive", "dropbox", "google drive", "iclouddrive"].contains(&s)
                        || s.starts_with("onedrive - ")
                })
            {
                return Err(Error::InvalidInput(
                    "network or cloud hot database path".into(),
                ));
            }
            for env in ["OneDrive", "OneDriveCommercial", "OneDriveConsumer"] {
                if std::env::var_os(env).is_some_and(|v| path.starts_with(PathBuf::from(v))) {
                    return Err(Error::InvalidInput("cloud hot database path".into()));
                }
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        // 跟随已有祖先的 junction / symlink，避免本地盘路径实际落在网络卷。
        let existing = abs
            .ancestors()
            .find(|p| p.exists())
            .ok_or_else(|| Error::InvalidInput("missing volume".into()))?;
        let resolved = existing.canonicalize()?;
        if let Some(std::path::Component::Prefix(prefix)) = resolved.components().next() {
            if matches!(
                prefix.kind(),
                std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..)
            ) {
                return Err(Error::InvalidInput("network path".into()));
            }
        }
        let anchor: PathBuf = resolved.components().take(2).collect();
        let wide: Vec<u16> = anchor.as_os_str().encode_wide().chain(Some(0)).collect();
        let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(wide.as_ptr()) };
        if kind != 3 && kind != 2 && kind != 6 {
            return Err(Error::InvalidInput(
                "only local volumes are supported".into(),
            ));
        }
    }
    Ok(abs)
}
pub const CURRENT_SCHEMA_VERSION: i64 = 6;
pub fn connect(root: &Path) -> Result<Connection> {
    let _lock = crate::windows::shared(root)?;
    let root = local_path(root)?;
    let c = Connection::open_with_flags(
        root.join("db/learning.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    let version: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != CURRENT_SCHEMA_VERSION {
        return Err(Error::InvalidInput(format!(
            "incompatible schema {version}; expected {CURRENT_SCHEMA_VERSION}; upgrade an isolated backup before opening"
        )));
    }
    configure(&c)?;
    Ok(c)
}
fn configure(c: &Connection) -> Result<()> {
    c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA recursive_triggers=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=250;")?;
    Ok(())
}
pub fn init_instance(root: &Path, timezone: &str) -> Result<Connection> {
    timezone
        .parse::<chrono_tz::Tz>()
        .map_err(|_| Error::InvalidInput("invalid IANA timezone".into()))?;
    let root = local_path(root)?;
    let _lock = crate::windows::lock(
        &root,
        "lifecycle",
        true,
        std::time::Duration::from_millis(1500),
    )?;
    for d in [
        "db",
        "objects",
        "locks",
        "backups",
        "knowledge",
        "courses",
        "_knowledge_views",
    ] {
        std::fs::create_dir_all(root.join(d))?;
    }
    let path = root.join("db/learning.sqlite3");
    if path.exists() {
        return Err(Error::Conflict("instance already exists".into()));
    }
    let staging = root
        .join("db")
        .join(format!("learning.sqlite3.init-{}.tmp", id()));
    let result = (|| -> Result<()> {
        let c = Connection::open(&staging)?;
        configure(&c)?;
        let schema = include_str!("../sql/schema_v3.sql").replace("COMMIT;", "");
        c.execute_batch(&schema)?;
        c.execute(
            "INSERT INTO instance VALUES(1,?1,?2,0,?3,1)",
            rusqlite::params![id(), id(), timezone],
        )?;
        c.execute("INSERT INTO projection_work VALUES('views',0,-1,NULL)", [])?;
        c.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE);")?;
        c.close().map_err(|(_, e)| e)?;
        for suffix in ["-wal", "-shm"] {
            let companion = format!("{}{suffix}", staging.display());
            match std::fs::remove_file(companion) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        std::fs::hard_link(&staging, &path)?;
        Ok(())
    })();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", staging.display()));
    }
    result?;
    connect(&root)
}
pub fn with_write_tx<T>(
    c: &mut Connection,
    mut f: impl FnMut(&Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let _lifecycle = crate::windows::for_connection(c)?;
    let _transaction = crate::windows::Guard::transaction()?;
    for n in 0..4 {
        let result = (|| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let value = f(&tx)?;
            tx.commit()?;
            Ok(value)
        })();
        match result {
            Err(Error::Sql(rusqlite::Error::SqliteFailure(ref e, _)))
                if e.code == rusqlite::ErrorCode::DatabaseBusy && n < 3 =>
            {
                std::thread::sleep(std::time::Duration::from_millis([30, 90, 180][n]))
            }
            other => return other,
        }
    }
    unreachable!()
}
pub fn bump(c: &Connection) -> Result<()> {
    c.execute("UPDATE instance SET fact_seq=fact_seq+1", [])?;
    c.execute("INSERT INTO projection_work SELECT 'views',fact_seq,-1,NULL FROM instance WHERE true ON CONFLICT(kind) DO UPDATE SET requested=excluded.requested", [])?;
    Ok(())
}
pub fn study_day(c: &Connection) -> Result<i64> {
    use chrono::Datelike;
    let tz: String = c.query_row("SELECT timezone FROM instance", [], |r| r.get(0))?;
    let tz = tz
        .parse::<chrono_tz::Tz>()
        .map_err(|_| Error::InvariantViolation("timezone".into()))?;
    Ok(chrono::Utc::now()
        .with_timezone(&tz)
        .date_naive()
        .num_days_from_ce() as i64)
}

pub struct ReadSnapshot<'a> {
    c: &'a Connection,
    owned: bool,
}
impl<'a> ReadSnapshot<'a> {
    pub fn new(c: &'a Connection) -> Result<Self> {
        let owned = c.is_autocommit();
        if owned {
            c.execute_batch("BEGIN DEFERRED")?;
        }
        Ok(Self { c, owned })
    }
}
impl Drop for ReadSnapshot<'_> {
    fn drop(&mut self) {
        if self.owned {
            let _ = self.c.execute_batch("ROLLBACK");
        }
    }
}

pub fn record_tx<T: serde::Serialize + serde::de::DeserializeOwned>(
    c: &mut Connection,
    key: Option<&str>,
    request: &impl serde::Serialize,
    mut apply: impl FnMut(&Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let Some(key) = key else {
        return with_write_tx(c, apply);
    };
    if key.trim().is_empty() {
        return Err(Error::InvalidInput("empty operation key".into()));
    }
    let hash = crate::objects::sha(&serde_json::to_vec(request)?);
    let root = Path::new(
        c.path()
            .ok_or_else(|| Error::InvalidInput("database path".into()))?,
    )
    .parent()
    .and_then(Path::parent)
    .ok_or_else(|| Error::InvalidInput("instance path".into()))?
    .to_path_buf();
    with_write_tx(c, |tx| {
        use rusqlite::OptionalExtension;
        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT request_hash,receipt_sha FROM operations WHERE operation_key=?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((h, s)) = prior {
            if h != hash {
                return Err(Error::IdempotencyConflict);
            }
            let envelope: serde_json::Value =
                serde_json::from_slice(&crate::objects::read(&root, &s)?)?;
            return Ok(serde_json::from_value(envelope["result"].clone())?);
        }
        let result = apply(tx)?;
        let seq: i64 = tx.query_row("SELECT fact_seq FROM instance", [], |r| r.get(0))?;
        let bytes = serde_json::to_vec(
            &serde_json::json!({"operation_key":key,"request_hash":hash,"fact_seq":seq,"result":result,"result_json":result}),
        )?;
        let sha = crate::objects::put_bytes(&root, &bytes)?;
        crate::objects::register(tx, &sha, bytes.len(), "receipt")?;
        tx.execute(
            "INSERT INTO operations VALUES(?1,?2,NULL,?3,?4)",
            rusqlite::params![key, hash, sha, now()],
        )?;
        Ok(result)
    })
}

pub fn reject_reparse(path: &Path) -> Result<()> {
    for component in path.ancestors() {
        match std::fs::symlink_metadata(component) {
            Ok(m) => {
                #[cfg(windows)]
                let linked = {
                    use std::os::windows::fs::MetadataExt;
                    m.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let linked = m.file_type().is_symlink();
                if linked {
                    return Err(Error::InvalidInput("reparse point rejected".into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod schema_regressions {
    #[test]
    fn refuses_previous_schema_before_first_query() {
        let t = tempfile::tempdir().unwrap();
        let c = super::init_instance(t.path(), "Asia/Shanghai").unwrap();
        assert_eq!(
            c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            super::CURRENT_SCHEMA_VERSION
        );
        c.pragma_update(None, "user_version", super::CURRENT_SCHEMA_VERSION - 1)
            .unwrap();
        drop(c);
        assert!(
            super::connect(t.path())
                .unwrap_err()
                .to_string()
                .contains("upgrade an isolated backup")
        );
    }
}
