//! Daftar aplikasi terpasang: registry Uninstall (desktop) + paket Store/MSIX.

use crate::scan::{Progress, Tree, scan};
use crate::util::par_map;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Shell::SHLoadIndirectString;

pub struct App {
    pub name: String,
    pub publisher: String,
    pub version: String,
    /// "YYYYMMDD" dari installer, sering kosong.
    pub installed: String,
    pub dir: Option<PathBuf>,
    pub size: u64,
    /// true = klaim installer, bukan hasil ukur di disk.
    pub estimate: bool,
    pub store: bool,
}

struct Key(HKEY);

impl Key {
    fn open(root: HKEY, path: &str, view: u32) -> Option<Self> {
        let (w, mut k) = (wz(path), null_mut());
        (unsafe { RegOpenKeyExW(root, w.as_ptr(), 0, KEY_READ | view, &mut k) } == 0).then_some(Self(k))
    }
    fn subkeys(&self) -> Vec<String> {
        let mut v = Vec::new();
        for i in 0.. {
            let (mut b, mut n) = ([0u16; 256], 256u32);
            let rc = unsafe { RegEnumKeyExW(self.0, i, b.as_mut_ptr(), &mut n, null(), null_mut(), null_mut(), null_mut()) };
            if rc != 0 {
                break;
            }
            v.push(String::from_utf16_lossy(&b[..n as usize]));
        }
        v
    }
    fn text(&self, name: &str) -> String {
        let (mut b, w) = (vec![0u16; 2048], wz(name));
        let mut n = (b.len() * 2) as u32;
        let rc = unsafe { RegGetValueW(self.0, null(), w.as_ptr(), RRF_RT_REG_SZ, null_mut(), b.as_mut_ptr().cast(), &mut n) };
        if rc != 0 {
            return String::new();
        }
        String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)]).trim().to_string()
    }
    fn num(&self, name: &str) -> u32 {
        let (mut v, mut n, w) = (0u32, 4u32, wz(name));
        let rc = unsafe { RegGetValueW(self.0, null(), w.as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&raw mut v).cast(), &mut n) };
        if rc == 0 { v } else { 0 }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Lokasi Edge, untuk membuka dashboard sebagai jendela tersendiri.
pub fn edge() -> Option<PathBuf> {
    let k = Key::open(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\msedge.exe", 0)?;
    Some(PathBuf::from(k.text(""))).filter(|p| p.is_file())
}

pub fn list(tree: Option<&Tree>) -> Vec<App> {
    let mut v = desktop();
    v.extend(store());
    let mut seen = HashSet::new();
    v.retain(|a| seen.insert((a.name.to_lowercase(), a.version.clone())));
    // Banyak folder kecil: lebih cepat beberapa aplikasi sekaligus daripada satu-satu.
    let sizes = par_map(&v, |a| {
        let Some(d) = &a.dir else { return 0 };
        match tree.and_then(|t| t.lookup(d).map(|i| t.node(i).size)) {
            Some(s) => s,
            None => scan(d, 2, &Progress::default()).map_or(0, |t| t.node(0).size),
        }
    });
    for (a, measured) in v.iter_mut().zip(sizes) {
        if measured > 0 {
            (a.size, a.estimate) = (measured, false);
        }
    }
    v.retain(|a| !a.store || a.size > 0); // sisa entri paket yang foldernya sudah tidak ada
    v.sort_by(|a, b| (Reverse(a.size), &a.name).cmp(&(Reverse(b.size), &b.name)));
    v
}

fn desktop() -> Vec<App> {
    const PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    let mut out = Vec::new();
    for (root, view) in [(HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY), (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY), (HKEY_CURRENT_USER, 0)] {
        let Some(k) = Key::open(root, PATH, view) else { continue };
        for s in k.subkeys() {
            let Some(e) = Key::open(k.0, &s, view) else { continue };
            let name = e.text("DisplayName");
            // Aturan yang sama dengan daftar aplikasi di Settings.
            if name.is_empty() || e.num("SystemComponent") == 1 || !e.text("ParentKeyName").is_empty() {
                continue;
            }
            let dir = install_dir(&e.text("InstallLocation"), &e.text("DisplayIcon"), &e.text("UninstallString"));
            out.push(App {
                name,
                publisher: e.text("Publisher"),
                version: e.text("DisplayVersion"),
                installed: e.text("InstallDate"),
                dir,
                size: u64::from(e.num("EstimatedSize")) * 1024,
                estimate: true,
                store: false,
            });
        }
    }
    out
}

/// Folder khusus aplikasi itu. Folder bersama seperti `C:\Program Files` ditolak,
/// supaya ukuran satu aplikasi tidak menghitung semua tetangganya.
fn install_dir(location: &str, icon: &str, uninstall: &str) -> Option<PathBuf> {
    let own = |p: &Path| {
        let s = p.to_string_lossy().to_lowercase();
        let win = std::env::var("SystemRoot").unwrap_or_default().to_lowercase();
        let shared = ["program files", "program files (x86)", "common files", "programs", "programdata", "local", "roaming", "users", "package cache", "downloads", "desktop", "documents", "temp"];
        let home = std::env::var("USERPROFILE").unwrap_or_default().to_lowercase();
        p.is_absolute()
            && p.parent().is_some()
            && s != home
            && !p.starts_with(r"\\")
            && (win.is_empty() || !Path::new(&s).starts_with(&win))
            && !p.components().any(|c| c.as_os_str().eq_ignore_ascii_case("Package Cache"))
            && !p.file_name().is_some_and(|n| shared.iter().any(|x| n.eq_ignore_ascii_case(x)))
            && p.is_dir()
    };
    let loc = PathBuf::from(location.trim_matches('"').trim_end_matches('\\'));
    if own(&loc) {
        return Some(loc);
    }
    // Uninstaller hampir selalu berada di folder aplikasinya sendiri.
    let cmd = uninstall.trim_start();
    let exe = match cmd.strip_prefix('"') {
        Some(q) => q.split('"').next(),
        None => cmd.to_lowercase().find(".exe").and_then(|i| cmd.get(..i + 4)),
    };
    let is_un = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with("unins"));
    if let Some(e) = exe.map(Path::new).filter(|e| is_un(e))
        && let Some(d) = e.parent()
        && let Some(d) = if is_un(d) { d.parent() } else { Some(d) }
        && own(d)
    {
        return Some(d.to_path_buf());
    }
    // "C:\App\app.exe,0" -> C:\App, hanya bila App langsung di bawah folder program.
    let exe = icon.rsplit_once(',').filter(|x| x.1.trim().parse::<i32>().is_ok()).map_or(icon, |x| x.0);
    let dir = Path::new(exe.trim_matches('"')).parent()?;
    let parent = dir.parent()?.file_name()?.to_string_lossy().to_lowercase();
    (matches!(parent.as_str(), "program files" | "program files (x86)" | "programs") && own(dir)).then(|| dir.to_path_buf())
}

fn store() -> Vec<App> {
    const PATH: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    // Komponen bersama, bukan aplikasi yang bisa dipilih pengguna.
    const PARTS: [&str; 6] = ["Microsoft.VCLibs", "Microsoft.NET", "Microsoft.UI.Xaml", "Microsoft.WindowsAppRuntime", "MicrosoftCorporationII.WinAppRuntime", "Microsoft.Services.Store"];
    let Some(k) = Key::open(HKEY_CURRENT_USER, PATH, 0) else { return Vec::new() };
    let mut out = Vec::new();
    for full in k.subkeys() {
        let Some(e) = Key::open(k.0, &full, 0) else { continue };
        let dir = PathBuf::from(e.text("PackageRootFolder"));
        if PARTS.iter().any(|p| full.starts_with(p)) || !dir.components().any(|c| c.as_os_str().eq_ignore_ascii_case("WindowsApps")) {
            continue;
        }
        let mut parts = full.split('_');
        let (id, version) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let mut name = e.text("DisplayName");
        if name.starts_with('@') {
            name = indirect(&name).unwrap_or_else(|| id.rsplit('.').next().unwrap_or(id).to_string());
        }
        if name.starts_with("ms-resource") {
            name = id.rsplit('.').next().unwrap_or(id).to_string();
        }
        if name.is_empty() {
            continue;
        }
        out.push(App {
            name,
            publisher: String::new(),
            version: version.into(),
            installed: String::new(),
            dir: Some(dir),
            size: 0,
            estimate: false,
            store: true,
        });
    }
    out
}

fn indirect(s: &str) -> Option<String> {
    let (w, mut b) = (wz(s), [0u16; 512]);
    let rc = unsafe { SHLoadIndirectString(w.as_ptr(), b.as_mut_ptr(), 512, null()) };
    let t = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)]);
    (rc == 0 && !t.is_empty() && !t.starts_with('@')).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn install_dir_rejects_shared_folders() {
        for s in ["", "C:\\", r"C:\Program Files", r"C:\Program Files\", r"C:\Windows\System32", "relatif\\x", r"\\server\x"] {
            assert_eq!(install_dir(s, "", ""), None, "{s}");
        }
        let d = TestDir::new("apps");
        let exe = d.file(r"Programs\Aplikasi\a.exe", 1);
        let app = exe.parent().unwrap().to_path_buf();
        assert_eq!(install_dir(&format!("\"{}\\\"", app.display()), "", ""), Some(app.clone()));
        assert_eq!(install_dir("", &format!("{},0", exe.display()), ""), Some(app));
        let un = d.file(r"lain\Ana conda\Uninstall-Ana.exe", 1);
        let want = Some(un.parent().unwrap().to_path_buf());
        assert_eq!(install_dir("", "", &format!("\"{}\" /S", un.display())), want);
        assert_eq!(install_dir("", "", &format!("{} /S", un.display())), want);
        assert_eq!(install_dir("", "", &d.file(r"Downloads\uninstall.exe", 1).display().to_string()), None);
        assert_eq!(install_dir("", "", "MsiExec.exe /X{GUID}"), None);
        assert_eq!(install_dir("", &d.file(r"lain\x\b.exe", 1).display().to_string(), ""), None);
    }

    #[test]
    fn registry_is_readable() {
        let v = desktop();
        assert!(v.iter().all(|a| !a.name.is_empty()));
        assert!(!v.is_empty() || !store().is_empty());
    }
}
