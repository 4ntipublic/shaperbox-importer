use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use std::{fs, io::Write, path::{Path, PathBuf}};
use tempfile::NamedTempFile;
use walkdir::WalkDir;

pub const MODULES: &str = "time,drive,crush,noise,filter,pan,reverb,compressor,oscilloscope";
pub fn cas_path(root: &Path, hash: &str) -> PathBuf {
    root.join(&hash[0..1]).join(&hash[1..2]).join(format!("{hash}.dat"))
}
pub fn hash(chunk: &[u8], name: &str) -> String {
    let mut ctx = md5::Context::new();
    ctx.consume(chunk); ctx.consume(name.as_bytes());
    format!("{:x}", ctx.compute())
}
pub fn backup(root: &Path) -> Result<PathBuf> {
    // Random suffix avoids overwriting a previous backup. Preserve a partial backup on error.
    let parent = root.parent().context("data directory has no parent")?;
    let name = root.file_name().context("invalid data directory")?.to_string_lossy();
    let dst = tempfile::Builder::new().prefix(&format!("{name}.backup-")).tempdir_in(parent)?.keep();
    for e in WalkDir::new(root).follow_links(false) {
        let e = e?;
        let target = dst.join(e.path().strip_prefix(root)?);
        if e.file_type().is_dir() { fs::create_dir_all(target)?; }
        else if e.file_type().is_file() { fs::copy(e.path(), target)?; }
        else { anyhow::bail!("unsupported entry in backup: {}", e.path().display()); }
    }
    Ok(dst)
}

// One transaction per preset. The CAS file is finalized before the commit so
// database rows never refer to a half-written file. An abrupt crash can leave
// an unreferenced file; a later import reuses it after comparing its bytes.
pub fn insert(conn: &mut Connection, root: &Path, chunk: &[u8], name: &str, version: i64) -> Result<bool> {
    let h = hash(chunk, name);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM presets WHERE name=?1 OR hash=?2)", params![name,h], |r| r.get(0))?;
    if exists { return Ok(false); }
    let dat = cas_path(root,&h);
    let parent = dat.parent().context("invalid CAS path")?;
    fs::create_dir_all(parent)?;
    let mut created = false;
    if dat.exists() {
        ensure!(fs::read(&dat)? == chunk, "existing CAS file differs: {}", dat.display());
    } else {
        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(chunk)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&dat).map_err(|e| e.error)?;
        created = true;
    }
    let result = (|| -> Result<()> {
        tx.execute("INSERT INTO presets(hash,name,author,liked,version,custom) VALUES (?1,?2,'','0',?3,?4)", params![h,name,version,MODULES])?;
        let ver = version.to_string();
        for (cmd,col,val) in [("new__begin","",""),("new__part","author",""),("new__part","custom",MODULES),("new__part","liked","0"),("new__part","name",name),("new__part","version",ver.as_str()),("new__end","","")] {
            tx.execute("INSERT INTO queue VALUES (?1,'presets',?2,'',?3,?4,0)",params![cmd,h,col,val])?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        // Only remove files created by this transaction, after successful rollback.
        tx.rollback()?;
        if created { fs::remove_file(&dat).context("could not clean failed CAS write")?; }
        return Err(error);
    }
    // A commit error can be ambiguous; leave the data file intact in that case.
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE presets(hash TEXT PRIMARY KEY,name TEXT,author TEXT,liked TEXT,version INTEGER,custom TEXT); CREATE TABLE queue(a,b,c,d,e,f,g);").unwrap();
        conn
    }
    #[test] fn committed_and_deduped() {
        let mut c=db(); let d=tempfile::tempdir().unwrap();
        assert!(insert(&mut c,d.path(),b"abc","Test",75).unwrap());
        assert!(!insert(&mut c,d.path(),b"abc","Test",75).unwrap());
        assert_eq!(c.query_row("SELECT count(*) FROM queue",[],|r|r.get::<_,i64>(0)).unwrap(),7);
        assert_eq!(fs::read(cas_path(d.path(),&hash(b"abc","Test"))).unwrap(),b"abc");
    }
    #[test] fn rollback_removes_new_file() {
        let mut c=db(); let d=tempfile::tempdir().unwrap();
        c.execute_batch("DROP TABLE queue").unwrap();
        assert!(insert(&mut c,d.path(),b"abc","Test",75).is_err());
        assert!(!cas_path(d.path(),&hash(b"abc","Test")).exists());
        assert_eq!(c.query_row("SELECT count(*) FROM presets",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    }
}
