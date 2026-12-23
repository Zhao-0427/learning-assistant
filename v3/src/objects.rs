use crate::{contract::*, db};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path};
pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn put_bytes(root: &Path, bytes: &[u8]) -> Result<String> {
    db::local_path(root)?;
    let hash = sha(bytes);
    let dir = root.join("objects").join(&hash[..2]);
    db::reject_reparse(&dir)?;
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(&hash);
    db::reject_reparse(&dest)?;
    if dest.exists() {
        if std::fs::read(dest)? != bytes {
            return Err(Error::InvariantViolation("object tampering".into()));
        }
        return Ok(hash);
    }
    let tmp = dir.join(format!(".la-tmp-{}.tmp", db::id()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        // hard_link 是同卷原子、不覆盖发布；目标已存在时校验原字节。
        match std::fs::hard_link(&tmp, &dest) {
            Ok(()) => (),
            Err(e) => {
                if !dest.exists() {
                    return Err(e.into());
                }
                if std::fs::read(&dest)? != bytes {
                    return Err(Error::InvariantViolation("object tampering".into()));
                }
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(tmp);
    result?;
    Ok(hash)
}
pub fn register(c: &Connection, hash: &str, size: usize, kind: &str) -> Result<()> {
    c.execute("INSERT INTO objects(sha,size_bytes,kind,created_at) VALUES(?1,?2,?3,?4) ON CONFLICT(sha) DO NOTHING",rusqlite::params![hash,size as i64,kind,db::now()])?;
    Ok(())
}
pub fn put(c: &Connection, root: &Path, bytes: &[u8], kind: &str) -> Result<String> {
    let h = put_bytes(root, bytes)?;
    register(c, &h, bytes.len(), kind)?;
    Ok(h)
}
pub fn read(root: &Path, hash: &str) -> Result<Vec<u8>> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::InvalidInput("invalid SHA".into()));
    }
    let path = root.join("objects").join(&hash[..2]).join(hash);
    db::reject_reparse(&path)?;
    let b = std::fs::read(path)?;
    if sha(&b) != hash {
        return Err(Error::InvariantViolation("object tampering".into()));
    }
    Ok(b)
}
