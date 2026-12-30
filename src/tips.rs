//! Saran pembersihan, dikelompokkan menurut risikonya.

use crate::clean::{self, RULES};
use crate::fsops;
use crate::report::{kind, largest};
use crate::scan::{CLOUD, Tree};
use crate::util::{DAY, now, threads};

const MB: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Level {
    /// Dibuat ulang otomatis; boleh langsung dihapus.
    Safe,
    /// Mungkin masih dibutuhkan; pengguna memilih sendiri.
    Review,
    /// Harus lewat alat resminya; diskmap hanya memberi tahu caranya.
    Manual,
}

pub enum Action {
    Clean(&'static str),
    /// Hapus permanen artefak proyek.
    Dev,
    /// Pindahkan item terpilih ke Recycle Bin.
    Trash,
    Command(&'static str),
}

pub struct Tip {
    pub level: Level,
    pub title: String,
    pub why: String,
    pub bytes: u64,
    pub count: u64,
    pub action: Action,
    pub items: Vec<u32>,
}

/// Saran yang tidak bergantung pada hasil scan (cache & Recycle Bin).
pub fn system() -> Vec<Tip> {
    let mut v: Vec<Tip> = RULES
        .iter()
        .map(|r| {
            let t = r.run(threads(), false);
            Tip {
                level: Level::Safe,
                title: r.desc.into(),
                why: r.why.into(),
                bytes: t.bytes,
                count: t.files,
                action: Action::Clean(r.id),
                items: Vec::new(),
            }
        })
        .collect();
    let (bytes, count) = fsops::bin_info();
    v.push(Tip {
        level: Level::Review,
        title: "Isi Recycle Bin".into(),
        why: "Sudah dibuang tapi masih memakan ruang. Setelah dikosongkan tidak bisa dikembalikan.".into(),
        bytes,
        count,
        action: Action::Clean("bin"),
        items: Vec::new(),
    });
    v.retain(|t| t.bytes > 0);
    v
}

pub fn from_tree(t: &Tree) -> Vec<Tip> {
    let mut out = Vec::new();
    let mut add = |level, title: &str, why: &str, action, items: Vec<u32>| {
        let bytes = items.iter().map(|&i| t.node(i).size).sum();
        if bytes > 0 {
            out.push(Tip { level, title: title.into(), why: why.into(), bytes, count: items.len() as u64, action, items });
        }
    };
    let older = |i: u32, days: u64| u64::from(t.node(i).mtime) + days * DAY < now();

    let dev = clean::artifacts(t).into_iter().filter(|a| u64::from(a.used) + 30 * DAY < now()).map(|a| a.node).collect();
    add(Level::Review, "Dependensi dan hasil build proyek lama",
        "node_modules, target, dan venv dari proyek yang tidak disentuh 30 hari. Bisa dibuat ulang dengan install/build. Dihapus permanen.",
        Action::Dev, dev);

    let mut setups = Vec::new();
    let mut big = Vec::new();
    for i in t.files() {
        let n = t.node(i);
        if n.size < MB || n.flags & CLOUD != 0 || !older(i, 30) {
            continue;
        }
        if t.name(n.parent).eq_ignore_ascii_case("Downloads") && matches!(t.ext(i).as_str(), "exe" | "msi" | "msix" | "iso" | "apk") {
            setups.push(i);
        } else if n.size >= 100 * MB
            && older(i, 180)
            && matches!(kind(&t.ext(i)), "Video" | "Gambar" | "Audio" | "Arsip" | "Image/VM" | "Log/Dump")
            && !app_owned(t, i)
        {
            big.push(i);
        }
    }
    let allowed = |v: Vec<u32>| -> Vec<u32> {
        largest(t, v.into_iter(), 200).into_iter().filter(|&i| fsops::protected(&t.path(i)).is_none()).collect()
    };
    add(Level::Review, "Installer lama di Downloads",
        "File instalasi berumur lebih dari 30 hari. Biasanya tidak dipakai lagi setelah aplikasinya terpasang.", Action::Trash, allowed(setups));
    add(Level::Review, "File besar yang sudah lama tidak diubah",
        "Video, arsip, dan image di atas 100 MB yang tidak diubah selama 6 bulan. Pindahkan ke drive lain kalau masih perlu.", Action::Trash, allowed(big));

    let named = |names: &[&str], min: u64| -> Vec<u32> {
        t.all().filter(|&i| t.node(i).size >= min && names.iter().any(|n| t.name(i).eq_ignore_ascii_case(n))).collect()
    };
    add(Level::Manual, "File hibernasi Windows",
        "Mematikannya juga menonaktifkan Hibernate dan Fast Startup. Jalankan di terminal admin.",
        Action::Command("powercfg /h off"), named(&["hiberfil.sys"], MB));
    add(Level::Manual, "Data Docker",
        "Menghapus container berhenti, jaringan, dan image yang tidak dipakai. Setelah itu disk virtualnya masih perlu dipadatkan.",
        Action::Command("docker system prune"), named(&["docker_data.vhdx"], 1024 * MB));
    add(Level::Manual, "Disk virtual WSL",
        "Tidak mengecil sendiri walau file di dalamnya dihapus. Lihat daftar distro, lalu hapus yang tidak dipakai lewat wsl --unregister.",
        Action::Command("wsl --list --verbose"), named(&["ext4.vhdx"], 1024 * MB));
    let avd = t.all().filter(|&i| t.node(i).is_dir() && t.ext(i) == "avd" && t.node(i).size >= 1024 * MB).collect();
    add(Level::Manual, "Emulator Android",
        "Hapus lewat Device Manager di Android Studio, atau dengan perintah ini memakai nama emulatornya.",
        Action::Command("avdmanager delete avd -n NAMA"), avd);
    let old = named(&["Windows.old"], MB).into_iter().filter(|&i| t.node(i).parent == 0).collect();
    add(Level::Manual, "Windows versi sebelumnya",
        "Setelah dihapus, tidak bisa kembali ke versi Windows sebelumnya. Pilih Previous Windows installations.",
        Action::Command("cleanmgr"), old);
    out
}

/// File milik aplikasi: tidak layak disarankan walau besar dan tua.
fn app_owned(t: &Tree, i: u32) -> bool {
    let mut p = i;
    while p != 0 {
        p = t.node(p).parent;
        if p != 0 && clean::app_dir(t.name(p)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Progress, scan};
    use crate::testdir::TestDir;
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    #[test]
    fn suggestions_respect_age_type_and_owner() {
        let d = TestDir::new("tips");
        let old = SystemTime::now() - Duration::from_secs(400 * DAY);
        let put = |rel: &str, mb: u64, aged: bool| {
            let f = File::options().write(true).open(d.file(rel, 1)).unwrap();
            f.set_len(mb * MB).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
        };
        put(r"Downloads\setup.exe", 5, true);
        put(r"Downloads\baru.exe", 5, false);
        put(r"Downloads\skripsi.docx", 5, true);
        put(r"video\lama.mp4", 120, true);
        put(r"video\baru.mp4", 120, false);
        put(r"x\.android\image.img", 120, true);
        let t = scan(d.path(), 2, &Progress::default()).unwrap();
        let tips = from_tree(&t);
        let names = |s: &str| -> Vec<String> {
            tips.iter().filter(|x| x.title.starts_with(s)).flat_map(|x| &x.items).map(|&i| t.name(i).to_string_lossy().into_owned()).collect()
        };
        assert_eq!(names("Installer"), ["setup.exe"]);
        assert_eq!(names("File besar"), ["lama.mp4"]);
        assert!(tips.iter().all(|t| t.level != Level::Safe));
    }
}
