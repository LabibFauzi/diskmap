//! Folder sementara untuk test; terhapus otomatis.

use std::path::{Path, PathBuf};

pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("diskmap-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(std::path::absolute(p).unwrap())
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
    pub fn file(&self, rel: &str, len: usize) -> PathBuf {
        self.write(rel, &vec![b'a'; len])
    }
    pub fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        p
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(format!(r"\\?\{}", self.0.display()));
    }
}
