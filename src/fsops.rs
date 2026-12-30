//! Operasi yang mengubah disk, beserta pagar pengamannya.

use crate::scan::{LINK, Tree};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::UI::Shell::*;

fn env_path(k: &str) -> Option<PathBuf> {
    std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn lower(p: &Path) -> PathBuf {
    let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
}

/// Alasan kenapa `p` tidak boleh dihapus, atau None kalau boleh.
pub fn protected(p: &Path) -> Option<&'static str> {
    let check = |p: &Path| {
        let p = lower(p);
        if p.parent().is_none() || p.components().any(|c| c.as_os_str() == "..") {
            return Some("root drive tidak boleh dihapus");
        }
        // Seluruh isinya terlarang.
        for k in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(s) = env_path(k).map(|s| lower(&s))
                && (p.starts_with(&s) || s.starts_with(&p))
            {
                return Some("folder sistem/aplikasi; pakai Settings > Apps untuk uninstall");
            }
        }
        // Foldernya sendiri (dan induknya) terlarang, isinya boleh.
        for k in ["USERPROFILE", "LOCALAPPDATA", "APPDATA", "ProgramData", "PUBLIC"] {
            if env_path(k).is_some_and(|s| lower(&s).starts_with(&p)) {
                return Some("folder profil/data utama Windows");
            }
        }
        const ROOT: [&str; 11] = [
            "pagefile.sys", "hiberfil.sys", "swapfile.sys", "dumpstack.log.tmp", "bootmgr", "boot", "efi",
            "recovery", "system volume information", "$recycle.bin", "$winreagent",
        ];
        let mut comps = p.components().skip(2);
        if let Some(c) = comps.next()
            && ROOT.iter().any(|r| c.as_os_str() == *r)
        {
            return Some("file/folder milik sistem Windows");
        }
        None
    };
    // Periksa juga path asli di balik nama 8.3 / junction.
    check(p).or_else(|| std::fs::canonicalize(p).ok().and_then(|c| check(&c)))
}

/// Pindahkan ke Recycle Bin. Kalau item tidak muat di sana, Windows sendiri
/// yang bertanya sebelum menghapus permanen (FOF_WANTNUKEWARNING).
pub fn trash(p: &Path) -> Result<(), String> {
    if let Some(why) = protected(p) {
        return Err(why.into());
    }
    let mut from: Vec<u16> = p.as_os_str().encode_wide().collect();
    if from.len() >= 260 {
        return Err("path lebih dari 260 karakter, tidak didukung Recycle Bin".into());
    }
    from.extend([0, 0]);
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING) as _;
    let rc = unsafe { SHFileOperationW(&mut op) };
    if std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        Ok(())
    } else if op.fAnyOperationsAborted != 0 {
        Err("dibatalkan".into())
    } else {
        Err(format!("gagal (kode {rc:#x}); mungkin sedang dipakai atau butuh admin"))
    }
}

/// (byte, jumlah item) di Recycle Bin semua drive.
pub fn bin_info() -> (u64, u64) {
    let mut q: SHQUERYRBINFO = unsafe { std::mem::zeroed() };
    q.cbSize = size_of::<SHQUERYRBINFO>() as u32;
    if unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut q) } != 0 {
        return (0, 0);
    }
    (q.i64Size as u64, q.i64NumItems as u64)
}

pub fn empty_bin() -> bool {
    let f = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
    unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), f) == 0 }
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Tally {
    pub bytes: u64,
    pub files: u64,
    pub failed: u64,
}

/// Hitung (`apply` = false) atau hapus permanen isi `t` yang terakhir diubah
/// sebelum `cutoff`. Folder root dan link tidak disentuh.
pub fn purge(t: &Tree, cutoff: u64, apply: bool) -> Tally {
    let mut r = Tally::default();
    for i in t.files() {
        let n = t.node(i);
        if u64::from(n.mtime) > cutoff {
            continue;
        }
        if apply && std::fs::remove_file(long(&t.path(i))).is_err() {
            r.failed += 1;
            continue;
        }
        r.bytes += n.size;
        r.files += 1;
    }
    if apply {
        // Anak selalu sesudah induk di arena, jadi urutan terbalik = dari yang terdalam.
        // remove_dir menolak folder yang masih berisi, jadi ini aman.
        for i in (1..t.nodes.len() as u32).rev() {
            let n = t.node(i);
            if n.is_dir() && n.flags & LINK == 0 && u64::from(n.mtime) <= cutoff {
                let _ = std::fs::remove_dir(long(&t.path(i)));
            }
        }
    }
    r
}

pub fn long(p: &Path) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let mut w = crate::util::wide_long(p);
    w.pop();
    std::ffi::OsString::from_wide(&w).into()
}

/// Tampilkan item di Explorer.
pub fn reveal(p: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", p.display())).spawn().map(drop)
}

pub fn confirm(q: &str) -> bool {
    print!("{q} Ketik \"ya\" untuk lanjut: ");
    let _ = io::stdout().flush();
    let mut s = String::new();
    io::stdin().read_line(&mut s).is_ok() && s.trim().eq_ignore_ascii_case("ya")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Progress, scan};
    use crate::testdir::TestDir;
    use crate::util::{DAY, now};
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    #[test]
    fn protects_system_and_profile() {
        let win = env_path("SystemRoot").unwrap();
        let home = env_path("USERPROFILE").unwrap();
        for p in [
            PathBuf::from("C:\\"),
            win.clone(),
            win.join("System32\\drivers"),
            PathBuf::from("C:\\WINDOWS\\system32"),
            PathBuf::from("c:/windows/system32"),
            PathBuf::from("C:\\PROGRA~1"),
            home.clone(),
            home.parent().unwrap().into(),
            home.join("AppData"),
            home.join("AppData\\Local"),
            PathBuf::from("C:\\pagefile.sys"),
            PathBuf::from("D:\\$RECYCLE.BIN\\x"),
            PathBuf::from("D:\\data\\..\\.."),
        ] {
            assert!(protected(&p).is_some(), "{p:?} harusnya dilindungi");
        }
        for p in [home.join("Downloads\\a.zip"), "D:\\boot-notes".into(), "D:\\projects\\boot".into()] {
            assert!(protected(&p).is_none(), "{p:?} harusnya boleh");
        }
    }

    #[test]
    fn purge_respects_age_and_links() {
        let d = TestDir::new("purge");
        let old = SystemTime::now() - Duration::from_secs(10 * DAY);
        let outside = d.file("luar/penting.txt", 100);
        File::options().write(true).open(&outside).unwrap().set_modified(old).unwrap();
        let a = d.file("tmp/sub/lama.txt", 5000);
        File::options().write(true).open(&a).unwrap().set_modified(old).unwrap();
        let b = d.file("tmp/baru.txt", 5000);
        let link = d.path().join("tmp\\link");
        std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(d.path().join("luar")).output().unwrap();

        let t = scan(&d.path().join("tmp"), 2, &Progress::default()).unwrap();
        let cutoff = now() - DAY;
        let dry = purge(&t, cutoff, false);
        assert_eq!((dry.files, dry.failed), (1, 0));
        assert!(a.exists());
        assert_eq!(purge(&t, cutoff, true), dry);
        assert!(!a.exists() && b.exists() && outside.exists() && link.exists());
    }

    #[test]
    fn trash_refuses_protected() {
        assert!(trash(&env_path("SystemRoot").unwrap().join("diskmap-tidak-ada")).is_err());
    }
}
