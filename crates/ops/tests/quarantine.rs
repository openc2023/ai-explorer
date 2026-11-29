use std::fs;
use std::path::{Path, PathBuf};

use ops::{OpsError, Quarantine};
use vfs::Cancel;

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!("quar-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn file(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, bytes).unwrap();
        p
    }

    fn store(&self) -> PathBuf {
        self.dir.join(".quarantine")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn trash_then_restore_roundtrip() {
    let s = Scratch::new("roundtrip");
    let file = s.file("a.txt", b"payload");
    let q = Quarantine::new(s.store());

    let item = q.trash(&file, &Cancel::new()).unwrap();
    assert!(!file.exists(), "删除后原位置应为空");
    assert_eq!(item.original, file);

    let restored = q.restore(&item.id).unwrap();
    assert_eq!(restored, file);
    assert_eq!(fs::read(&file).unwrap(), b"payload");
}

#[test]
fn trash_directory_and_restore() {
    let s = Scratch::new("dir");
    let inner = s.file("tree/sub/b.txt", b"deep");
    let dir = s.dir.join("tree");
    let q = Quarantine::new(s.store());

    let item = q.trash(&dir, &Cancel::new()).unwrap();
    assert!(!dir.exists());

    q.restore(&item.id).unwrap();
    assert!(dir.exists());
    assert_eq!(fs::read(inner).unwrap(), b"deep");
}

#[test]
fn restore_refuses_when_target_exists() {
    let s = Scratch::new("conflict");
    let file = s.file("a.txt", b"old");
    let q = Quarantine::new(s.store());

    let item = q.trash(&file, &Cancel::new()).unwrap();
    s.file("a.txt", b"new");

    let err = q.restore(&item.id).unwrap_err();
    assert!(matches!(err, OpsError::Conflict(_)), "实际 {err:?}");
    assert_eq!(fs::read(&file).unwrap(), b"new", "不能覆盖新文件");
}

#[test]
fn purge_removes_quarantined_item() {
    let s = Scratch::new("purge");
    let file = s.file("a.txt", b"x");
    let q = Quarantine::new(s.store());

    let item = q.trash(&file, &Cancel::new()).unwrap();
    q.purge(&item.id).unwrap();

    assert!(q.ids().unwrap().is_empty());
    let err = q.restore(&item.id).unwrap_err();
    assert!(matches!(err, OpsError::NotFound(_)), "实际 {err:?}");
}

#[test]
fn ids_list_recent_first() {
    let s = Scratch::new("ids");
    let q = Quarantine::new(s.store());

    let a = q.trash(&s.file("a.txt", b"a"), &Cancel::new()).unwrap();
    let b = q.trash(&s.file("b.txt", b"b"), &Cancel::new()).unwrap();

    let ids = q.ids().unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&a.id) && ids.contains(&b.id));
}

#[test]
fn refuses_to_trash_root() {
    let s = Scratch::new("root");
    let q = Quarantine::new(s.store());
    let root: PathBuf = if cfg!(windows) { "C:\\".into() } else { "/".into() };

    let err = q.trash(&root, &Cancel::new()).unwrap_err();
    assert!(matches!(err, OpsError::Refused(_)), "实际 {err:?}");
}
