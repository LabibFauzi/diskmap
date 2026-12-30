//! Target bersih-bersih yang aman dibuat ulang oleh Windows/aplikasinya.

use crate::fsops::{Tally, long, protected, purge};
use crate::scan::{DIR, LINK, Progress, Tree, scan};
use crate::util::{DAY, now};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

pub struct Rule {
    pub id: &'static str,
    pub desc: &'static str,
    /// Penjelasan akibatnya, untuk dashboard.
    pub why: &'static str,
    /// Ikut dibersihkan walau tidak disebut lewat --only.
    pub default: bool,
    min_age: u64,
    /// (variabel env, sub-path; "*" = semua subfolder)
    dirs: &'static [(&'static str, &'static str)],
}

pub const RULES: &[Rule] = &[
    Rule { id: "temp", desc: "File sementara lebih dari 2 hari",
        why: "Sisa kerja aplikasi yang sudah selesai. File yang sedang dipakai dilewati.", default: true, min_age: 2 * DAY,
        dirs: &[("TEMP", ""), ("SystemRoot", "Temp")] },
    Rule { id: "crash", desc: "Crash dump dan laporan error",
        why: "Hanya berguna untuk melacak penyebab crash.", default: true, min_age: 7 * DAY,
        dirs: &[("LOCALAPPDATA", "CrashDumps"), ("LOCALAPPDATA", r"Microsoft\Windows\WER\ReportArchive"),
            ("LOCALAPPDATA", r"Microsoft\Windows\WER\ReportQueue"), ("ProgramData", r"Microsoft\Windows\WER\ReportArchive"),
            ("ProgramData", r"Microsoft\Windows\WER\ReportQueue"), ("SystemRoot", "Minidump")] },
    Rule { id: "browser", desc: "Cache browser (login & riwayat aman)",
        why: "Halaman pertama sedikit lebih lambat dimuat setelahnya. Tutup browser dulu supaya bersih maksimal.", default: true, min_age: 0,
        dirs: &[("LOCALAPPDATA", r"Google\Chrome\User Data\*\Cache"), ("LOCALAPPDATA", r"Google\Chrome\User Data\*\Code Cache"),
            ("LOCALAPPDATA", r"Microsoft\Edge\User Data\*\Cache"), ("LOCALAPPDATA", r"Microsoft\Edge\User Data\*\Code Cache"),
            ("LOCALAPPDATA", r"BraveSoftware\Brave-Browser\User Data\*\Cache"),
            ("LOCALAPPDATA", r"BraveSoftware\Brave-Browser\User Data\*\Code Cache"),
            ("LOCALAPPDATA", r"Mozilla\Firefox\Profiles\*\cache2")] },
    Rule { id: "shader", desc: "Cache shader GPU",
        why: "Dibuat ulang otomatis; game bisa sedikit tersendat saat pertama dibuka.", default: true, min_age: 0,
        dirs: &[("LOCALAPPDATA", "D3DSCache"), ("LOCALAPPDATA", r"NVIDIA\DXCache"), ("LOCALAPPDATA", r"NVIDIA\GLCache"),
            ("LOCALAPPDATA", r"AMD\DxCache")] },
    Rule { id: "paket", desc: "Cache npm/pip/uv/yarn/cargo/go (nanti download ulang)",
        why: "Install paket berikutnya perlu download ulang.", default: false, min_age: 0,
        dirs: &[("LOCALAPPDATA", r"npm-cache\_cacache"), ("LOCALAPPDATA", r"pip\Cache"), ("LOCALAPPDATA", r"uv\cache"),
            ("LOCALAPPDATA", r"Yarn\Cache"), ("LOCALAPPDATA", "go-build"), ("USERPROFILE", r".cargo\registry\cache"),
            ("USERPROFILE", r".cargo\registry\src")] },
    Rule { id: "update", desc: "Sisa download Windows Update (butuh admin)",
        why: "Diunduh ulang oleh Windows bila perlu. Butuh diskmap dijalankan sebagai admin.", default: false, min_age: 7 * DAY,
        dirs: &[("SystemRoot", r"SoftwareDistribution\Download")] },
];

impl Rule {
    pub fn paths(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self
            .dirs
            .iter()
            .filter_map(|&(var, sub)| Some((std::env::var_os(var).filter(|v| !v.is_empty())?, var, sub)))
            .flat_map(|(base, var, sub)| {
                let base = PathBuf::from(base);
                // %TEMP% bisa diatur sembarangan; hanya percaya kalau memang folder temp.
                let odd = var == "TEMP" && !base.file_name().is_some_and(|n| n.eq_ignore_ascii_case("temp") || n.eq_ignore_ascii_case("tmp"));
                if odd || !base.is_absolute() { Vec::new() } else { expand(&base, sub) }
            })
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// Jalankan (atau simulasikan) satu aturan.
    pub fn run(&self, threads: usize, apply: bool) -> Tally {
        let cutoff = if self.min_age == 0 { u64::MAX } else { now().saturating_sub(self.min_age) };
        let mut sum = Tally::default();
        for p in self.paths() {
            let Ok(t) = scan(&p, threads, &Progress::default()) else { continue };
            let r = purge(&t, cutoff, apply);
            sum.bytes += r.bytes;
            sum.files += r.files;
            sum.failed += r.failed;
        }
        sum
    }
}

fn expand(base: &Path, sub: &str) -> Vec<PathBuf> {
    let mut v = match sub.split_once(r"\*\") {
        None if sub.is_empty() => vec![base.to_path_buf()],
        None => vec![base.join(sub)],
        Some((a, b)) => std::fs::read_dir(base.join(a))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join(b))
            .collect(),
    };
    // symlink_metadata: folder yang dibelokkan jadi junction dilewati, bukan diikuti.
    v.retain(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()));
    v
}

/// Folder yang isinya dikelola aplikasi, bukan proyek atau dokumen pengguna.
/// `node_modules` di dalamnya adalah bagian dari program terpasang: menghapusnya
/// merusak program itu.
pub fn app_dir(name: &OsStr) -> bool {
    const DIRS: [&str; 14] = [
        "AppData", "Program Files", "Program Files (x86)", "ProgramData", "Windows", "WindowsApps", "$Recycle.Bin",
        "node_modules", "site-packages", "pkgs", "steamapps", "Sdk", "resources", "System Volume Information",
    ];
    // Folder titik (.android, .vscode, .cache, .git) juga dikelola aplikasi.
    name.as_encoded_bytes().starts_with(b".") || DIRS.iter().any(|d| name.eq_ignore_ascii_case(d))
}

/// Root scan-nya sendiri berada di dalam folder aplikasi (kecuali folder Temp).
fn root_is_app(root: &Path) -> bool {
    let temp = std::env::temp_dir();
    !root.starts_with(&temp) && root.components().any(|c| matches!(c, Component::Normal(n) if app_dir(n)))
}

pub struct Artifact {
    pub node: u32,
    pub kind: &'static str,
    /// Terakhir kali sumber proyeknya (di luar artefak) disentuh.
    pub used: u32,
}

/// Cari hasil build/dependensi yang bisa dibuat ulang. Nama folder saja tidak
/// cukup: harus ada bukti di sebelahnya (Cargo.toml, package.json, dst).
pub fn artifacts(t: &Tree) -> Vec<Artifact> {
    let mut out = Vec::new();
    let mut stack = if root_is_app(&t.root) { vec![] } else { vec![0u32] };
    while let Some(d) = stack.pop() {
        let has = |n: &str| t.child_named(d, n).is_some_and(|c| t.node(c).is_file());
        let mut hits = Vec::new();
        for c in t.children(d).filter(|&c| t.node(c).flags & (DIR | LINK) == DIR) {
            let inside = |n: &str| t.child_named(c, n).is_some();
            let name = t.name(c).to_string_lossy().to_lowercase();
            let kind = match name.as_str() {
                "node_modules" if has("package.json") => "node_modules",
                ".next" | ".nuxt" | ".turbo" | ".parcel-cache" if has("package.json") => "cache web",
                "target" if has("Cargo.toml") && (inside("CACHEDIR.TAG") || inside(".rustc_info.json")) => "rust target",
                "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" => "cache python",
                ".venv" | "venv" if inside("pyvenv.cfg") && (has("requirements.txt") || has("pyproject.toml")) => "venv python",
                _ => {
                    // Instalasi Python/Anaconda, bukan proyek.
                    if !app_dir(t.name(c)) && !inside("conda-meta") && !inside("python.exe") {
                        stack.push(c);
                    }
                    continue;
                }
            };
            hits.push((c, kind));
        }
        if !hits.is_empty() {
            let used = t.children(d).filter(|c| !hits.iter().any(|h| h.0 == *c)).map(|c| t.node(c).mtime).max().unwrap_or(0);
            out.extend(hits.into_iter().map(|(node, kind)| Artifact { node, kind, used }));
        }
    }
    out.retain(|a| t.node(a.node).size > 0);
    out.sort_by_key(|a| std::cmp::Reverse(t.node(a.node).size));
    out
}

/// Hapus permanen satu artefak hasil `artifacts`.
pub fn remove_artifact(p: &Path) -> Result<(), String> {
    match protected(p) {
        Some(w) => Err(w.into()),
        None => std::fs::remove_dir_all(long(p)).map_err(|e| e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn artifacts_need_evidence() {
        let d = TestDir::new("dev");
        for f in [
            "rs/Cargo.toml", "rs/target/CACHEDIR.TAG", "rs/target/debug/node_modules/x",
            "js/package.json", "js/node_modules/a/package.json", "js/node_modules/a/node_modules/b/i.js",
            "foto/target/liburan.jpg", "foto/node_modules/liburan.jpg",
            // milik aplikasi terpasang, bukan proyek
            "AppData/Roaming/npm/node_modules/cli/package.json", "AppData/Roaming/npm/node_modules/cli/node_modules/x/i.js",
            "AppData/Local/agent/package.json", "AppData/Local/agent/node_modules/x/i.js",
            ".vscode/extensions/e/package.json", ".vscode/extensions/e/node_modules/x/i.js",
            "nodejs/node_modules/npm/package.json", "nodejs/node_modules/npm/node_modules/x/i.js",
            "Editor/resources/app/package.json", "Editor/resources/app/node_modules/x/i.js",
            "conda/conda-meta/history", "conda/Lib/__pycache__/a.pyc", "py313/python.exe", "py313/Lib/__pycache__/a.pyc",
            "py/.venv/pyvenv.cfg", "py/m/__pycache__/a.pyc",
        ] {
            d.file(f, 10);
        }
        let t = scan(d.path(), 2, &Progress::default()).unwrap();
        let mut got: Vec<_> = artifacts(&t).iter().map(|a| t.path(a.node).strip_prefix(d.path()).unwrap().display().to_string()).collect();
        got.sort();
        assert_eq!(got, [r"js\node_modules", r"py\m\__pycache__", r"rs\target"]);
    }

    #[test]
    fn app_roots_are_never_projects() {
        for p in [r"C:\Users\x\AppData\Roaming\npm", r"C:\Program Files\nodejs", r"C:\Users\x\.vscode\extensions"] {
            assert!(root_is_app(Path::new(p)), "{p}");
        }
        assert!(!root_is_app(Path::new(r"D:\projects")) && !root_is_app(Path::new("C:\\")));
    }

    #[test]
    fn wildcard_expansion() {
        let d = TestDir::new("glob");
        d.file(r"User Data\Default\Cache\f", 1);
        d.file(r"User Data\Profile 1\Cache\f", 1);
        d.file(r"User Data\Lain\f", 1);
        assert_eq!(expand(d.path(), r"User Data\*\Cache").len(), 2);
        assert!(expand(d.path(), "tidak-ada").is_empty());
    }
}
