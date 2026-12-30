//! Snapshot ukuran folder, untuk menjawab "apa yang bikin disk mendadak penuh?".

use crate::scan::Tree;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Folder di bawah ukuran ini tidak dicatat supaya snapshot tetap kecil.
const FLOOR: u64 = 1 << 20;

pub struct Snapshot {
    pub time: u64,
    pub dirs: HashMap<String, u64>,
}

pub fn file_for(root: &Path) -> io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("LOCALAPPDATA tidak ada"))?;
    let h = blake3::hash(root.to_string_lossy().to_lowercase().as_bytes()).to_hex();
    Ok(PathBuf::from(base).join("diskmap").join(format!("{}.tsv", &h[..16])))
}

pub fn capture(t: &Tree, time: u64) -> Snapshot {
    let dirs = t
        .all()
        .filter(|&i| t.node(i).is_dir() && (i == 0 || t.node(i).size >= FLOOR))
        .map(|i| (t.path(i).to_string_lossy().into_owned(), t.node(i).size))
        .collect();
    Snapshot { time, dirs }
}

impl Snapshot {
    pub fn save(&self, p: &Path) -> io::Result<()> {
        std::fs::create_dir_all(p.parent().unwrap())?;
        let mut s = format!("diskmap1\t{}\n", self.time);
        for (k, v) in &self.dirs {
            s.push_str(&format!("{v}\t{k}\n"));
        }
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, s)?;
        std::fs::rename(tmp, p)
    }

    pub fn load(p: &Path) -> Option<Self> {
        let s = std::fs::read_to_string(p).ok()?;
        let mut lines = s.lines();
        let time = lines.next()?.strip_prefix("diskmap1\t")?.parse().ok()?;
        let dirs = lines.filter_map(|l| l.split_once('\t')).filter_map(|(v, k)| Some((k.to_string(), v.parse().ok()?))).collect();
        Some(Self { time, dirs })
    }
}

/// Perubahan per folder, terbesar dulu. Folder yang perubahannya hampir seluruhnya
/// berasal dari satu subfolder dilewati agar yang tampil langsung sumbernya.
pub fn diff(old: &Snapshot, new: &Snapshot) -> Vec<(String, i64)> {
    let mut d: HashMap<&str, i64> = new.dirs.iter().map(|(k, v)| (k.as_str(), *v as i64)).collect();
    for (k, v) in &old.dirs {
        *d.entry(k).or_default() -= *v as i64;
    }
    let mut best: HashMap<&Path, i64> = HashMap::new();
    for (k, v) in &d {
        if let Some(p) = Path::new(k).parent() {
            let b = best.entry(p).or_default();
            if v.abs() > b.abs() {
                *b = *v;
            }
        }
    }
    let mut out: Vec<_> = d
        .iter()
        .filter(|(k, v)| {
            let b = best.get(Path::new(k)).copied().unwrap_or(0);
            v.unsigned_abs() >= FLOOR && !(b.signum() == v.signum() && b.abs() >= v.abs() / 5 * 4)
        })
        .map(|(k, v)| (k.to_string(), *v))
        .collect();
    out.sort_by(|a, b| b.1.abs().cmp(&a.1.abs()).then_with(|| a.0.cmp(&b.0)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn snap(v: &[(&str, u64)]) -> Snapshot {
        Snapshot { time: 42, dirs: v.iter().map(|(k, s)| (k.to_string(), s << 20)).collect() }
    }

    #[test]
    fn diff_points_at_the_source() {
        let a = snap(&[(r"C:\x", 100), (r"C:\x\log", 10), (r"C:\x\old", 30)]);
        let b = snap(&[(r"C:\x", 570), (r"C:\x\log", 510)]);
        assert_eq!(diff(&a, &b), [(r"C:\x\log".into(), 500 << 20), (r"C:\x\old".into(), -(30 << 20))]);
    }

    #[test]
    fn roundtrip() {
        let d = TestDir::new("track");
        let p = d.path().join("s/a.tsv");
        assert!(Snapshot::load(&p).is_none());
        let s = snap(&[(r"D:\ünï", 5)]);
        s.save(&p).unwrap();
        s.save(&p).unwrap();
        let l = Snapshot::load(&p).unwrap();
        assert_eq!((l.time, l.dirs), (42, s.dirs));
    }
}
