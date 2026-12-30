//! Ringkasan dan pencarian di atas hasil scan.

use crate::scan::{GONE, Tree};
use crate::util::{DAY, bar, date, human, now, pct};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::Write;

pub const KINDS: &[(&str, &[&str])] = &[
    ("Video", &["mp4", "mkv", "avi", "mov", "webm", "wmv", "flv", "m4v"]),
    ("Gambar", &["jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "svg", "psd", "raw", "cr2", "nef", "tif", "tiff"]),
    ("Audio", &["mp3", "wav", "flac", "aac", "ogg", "m4a", "opus"]),
    ("Dokumen", &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "csv", "epub"]),
    ("Arsip", &["zip", "rar", "7z", "tar", "gz", "xz", "zst", "bz2", "cab", "whl", "jar"]),
    ("Image/VM", &["iso", "img", "vhd", "vhdx", "vmdk", "vdi", "qcow2", "wim", "esd"]),
    ("Program", &["exe", "dll", "msi", "sys", "msix", "appx", "apk", "ocx", "node", "pyd", "so"]),
    ("Build", &["o", "obj", "lib", "a", "rlib", "rmeta", "pdb", "pyc", "class", "ilk", "d"]),
    ("Kode", &["rs", "js", "ts", "tsx", "jsx", "py", "go", "c", "cpp", "h", "java", "php", "html", "css", "json", "map"]),
    ("Data/Model", &["db", "sqlite", "safetensors", "gguf", "onnx", "pt", "pth", "bin", "dat", "pak", "parquet"]),
    ("Log/Dump", &["log", "dmp", "etl", "evtx", "tmp", "bak", "old"]),
];

pub fn kind(ext: &str) -> &'static str {
    KINDS.iter().find(|k| k.1.contains(&ext)).map_or("Lainnya", |k| k.0)
}

/// (nama, ukuran, jumlah file), terbesar dulu.
pub fn by_kind(t: &Tree) -> Vec<(&'static str, u64, u32)> {
    let mut m: HashMap<&'static str, (u64, u32)> = HashMap::new();
    for (e, s, n) in by_ext(t) {
        let v = m.entry(kind(&e)).or_default();
        v.0 += s;
        v.1 += n;
    }
    let mut v: Vec<_> = m.into_iter().map(|(k, (s, n))| (k, s, n)).collect();
    v.sort_by_key(|x| (Reverse(x.1), x.0));
    v
}

pub fn by_ext(t: &Tree) -> Vec<(String, u64, u32)> {
    let mut m: HashMap<String, (u64, u32)> = HashMap::new();
    for i in t.files() {
        let v = m.entry(t.ext(i)).or_default();
        v.0 += t.node(i).size;
        v.1 += 1;
    }
    let mut v: Vec<_> = m.into_iter().map(|(k, (s, n))| (k, s, n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// `n` node terbesar dari `it` tanpa mengurutkan semuanya.
pub fn largest(t: &Tree, it: impl Iterator<Item = u32>, n: usize) -> Vec<u32> {
    let mut v: Vec<u32> = it.collect();
    let key = |i: &u32| (Reverse(t.node(*i).size), *i);
    if n == 0 {
        return Vec::new();
    }
    if v.len() > n {
        v.select_nth_unstable_by_key(n - 1, key);
        v.truncate(n);
    }
    v.sort_unstable_by_key(key);
    v
}

pub fn top_files(t: &Tree, n: usize) -> Vec<u32> {
    largest(t, t.files(), n)
}

/// Folder tempat ruang benar-benar habis: folder yang isinya cuma satu subfolder
/// dominan (>80%) dilewati, supaya yang tampil subfolder itu, bukan rantai induknya.
pub fn hotspots(t: &Tree, n: usize) -> Vec<u32> {
    let mut max_child = vec![0u64; t.nodes.len()];
    for x in t.nodes.iter().skip(1).filter(|x| x.is_dir() && x.flags & GONE == 0) {
        let m = &mut max_child[x.parent as usize];
        *m = (*m).max(x.size);
    }
    largest(t, t.all().skip(1).filter(|&i| t.node(i).is_dir() && max_child[i as usize] <= t.node(i).size / 5 * 4), n)
}

pub fn summary(t: &Tree, limit: usize) -> String {
    let mut o = String::new();
    let r = t.node(0);
    let _ = writeln!(
        o, "{}\n  {} di disk ({} logis), {} file, {} folder",
        t.root.display(), human(r.size), human(r.len), r.files, t.all().filter(|&i| t.node(i).is_dir()).count() - 1
    );
    let row = |o: &mut String, size: u64, extra: &str| {
        let _ = writeln!(o, "  {:>8} {} {:>5.1}%  {extra}", human(size), bar(size, r.size, 16), pct(size, r.size));
    };
    o.push_str("\nFOLDER PALING BOROS\n");
    for i in hotspots(t, limit) {
        row(&mut o, t.node(i).size, &t.path(i).display().to_string());
    }
    o.push_str("\nFILE TERBESAR\n");
    for i in top_files(t, limit) {
        row(&mut o, t.node(i).size, &format!("{}  {}", date(t.node(i).mtime), t.path(i).display()));
    }
    o.push_str("\nJENIS FILE\n");
    for (k, s, n) in by_kind(t) {
        row(&mut o, s, &format!("{k} ({n} file)"));
    }
    o.push_str("\nTERAKHIR DIUBAH\n");
    let now = now();
    let ages = [("< 1 bulan", 30), ("1-6 bulan", 180), ("6-12 bulan", 365), ("1-2 tahun", 730), ("> 2 tahun", u64::MAX)];
    let mut sums = [0u64; 5];
    for i in t.files() {
        let d = now.saturating_sub(t.node(i).mtime.into()) / DAY;
        sums[ages.iter().position(|a| d < a.1).unwrap_or(4)] += t.node(i).size;
    }
    for (a, s) in ages.iter().zip(sums) {
        row(&mut o, s, a.0);
    }
    o
}

#[derive(Default)]
pub struct Filter {
    pub min: u64,
    pub older: Option<u64>,
    pub exts: Vec<String>,
    pub name: Option<String>,
}

pub fn find(t: &Tree, f: &Filter) -> Vec<u32> {
    let cutoff = f.older.map(|a| now().saturating_sub(a));
    let name = f.name.as_ref().map(|n| n.to_lowercase());
    let hits = t.files().filter(|&i| {
        let n = t.node(i);
        n.size.max(n.len) >= f.min
            && cutoff.is_none_or(|c| u64::from(n.mtime) <= c)
            && (f.exts.is_empty() || f.exts.contains(&t.ext(i)))
            && name.as_ref().is_none_or(|s| t.name(i).to_string_lossy().to_lowercase().contains(s))
    });
    largest(t, hits, usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Progress, scan};
    use crate::testdir::TestDir;

    #[test]
    fn hotspot_kinds_and_find() {
        let d = TestDir::new("report");
        d.file("a/b/c/film.MP4", 900_000);
        d.file("a/b/c/film2.mp4", 800_000);
        d.file("a/catatan.txt", 5_000);
        d.file("z.zip", 50_000);
        let t = scan(d.path(), 2, &Progress::default()).unwrap();
        assert_eq!(t.path(hotspots(&t, 1)[0]), d.path().join("a\\b\\c"));
        assert_eq!(by_kind(&t)[0].0, "Video");
        assert_eq!(by_kind(&t)[0].2, 2);
        assert_eq!(kind("ts"), "Kode"); // TypeScript jauh lebih umum daripada MPEG-TS
        let top = top_files(&t, 2);
        assert_eq!(t.name(top[0]), "film.MP4");
        assert_eq!(t.name(top[1]), "film2.mp4");
        assert!(top_files(&t, 0).is_empty());
        assert_eq!(find(&t, &Filter { min: 40_000, exts: vec!["zip".into()], ..Default::default() }).len(), 1);
        assert_eq!(find(&t, &Filter { name: Some("FILM".into()), ..Default::default() }).len(), 2);
        assert!(find(&t, &Filter { older: Some(DAY), ..Default::default() }).is_empty());
        assert!(summary(&t, 5).contains("film.MP4"));
    }
}
