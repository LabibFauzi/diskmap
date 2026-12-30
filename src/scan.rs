//! Mesin scan: banyak thread membaca direktori lewat satu handle per folder
//! (`FileFullDirectoryInfo`), jadi ukuran, ukuran-di-disk, waktu, dan atribut
//! semua file didapat tanpa membuka file satu per satu.
//!
//! Hasilnya disimpan sebagai arena rata: satu `Vec<Node>` + satu buffer nama.
//! Anak sebuah folder selalu bersebelahan, dan induk selalu sebelum anaknya.

use crate::util::wide_long;
use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::Range;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;

pub const DIR: u8 = 1;
/// Junction / symlink / mount point: dicatat, tidak pernah diikuti.
pub const LINK: u8 = 2;
/// Isi hanya ada di cloud (OneDrive dkk). Membacanya akan memicu download.
pub const CLOUD: u8 = 4;
/// Sudah dihapus lewat diskmap setelah scan.
pub const GONE: u8 = 8;

const NONE: u32 = u32::MAX;
const BUF: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub struct Node {
    /// Ukuran yang benar-benar dipakai di disk.
    pub size: u64,
    /// Ukuran logis.
    pub len: u64,
    name_off: u32,
    pub parent: u32,
    first: u32,
    count: u32,
    /// Jumlah file di dalamnya (file = 1).
    pub files: u32,
    /// Waktu modifikasi (detik unix); untuk folder = yang terbaru dari seluruh isinya.
    pub mtime: u32,
    name_len: u16,
    pub flags: u8,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.flags & DIR != 0
    }
    pub fn is_file(&self) -> bool {
        self.flags & (DIR | LINK) == 0
    }
}

pub struct Tree {
    pub root: PathBuf,
    pub nodes: Vec<Node>,
    names: Vec<u8>,
    /// Folder yang gagal dibaca (biasanya akses ditolak).
    pub errors: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub cancel: AtomicBool,
}

struct Work {
    dir_id: u32,
    path: Vec<u16>,
}

struct Queue {
    stack: Vec<Work>,
    /// Folder yang masih antre atau sedang dikerjakan.
    pending: usize,
}

#[derive(Default)]
struct Local {
    raw: Vec<Node>,
    names: Vec<u8>,
    dirs: Vec<(u32, u32, u32)>, // (dir_id, awal, jumlah)
    errors: Vec<PathBuf>,
}

pub fn scan(root: &Path, threads: usize, prog: &Progress) -> io::Result<Tree> {
    let mut wide = wide_long(root);
    wide.pop();
    // Validasi root lebih dulu supaya kesalahannya jelas.
    unsafe { CloseHandle(open_dir(&wide)?) };

    let queue = Mutex::new(Queue { stack: vec![Work { dir_id: 0, path: wide }], pending: 1 });
    let (cv, next_id) = (Condvar::new(), AtomicU32::new(1));
    let locals: Vec<Local> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads.max(1)).map(|_| s.spawn(|| worker(&queue, &cv, &next_id, prog))).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    if prog.cancel.load(Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "scan dibatalkan"));
    }
    Ok(assemble(root.to_path_buf(), locals, next_id.into_inner()))
}

fn worker(queue: &Mutex<Queue>, cv: &Condvar, next_id: &AtomicU32, prog: &Progress) -> Local {
    let mut out = Local::default();
    let mut buf = vec![0u64; BUF / 8];
    let mut found = Vec::new();
    loop {
        let work = {
            let mut q = queue.lock().unwrap();
            loop {
                if q.pending == 0 || prog.cancel.load(Relaxed) {
                    cv.notify_all();
                    return out;
                }
                if let Some(w) = q.stack.pop() {
                    break w;
                }
                q = cv.wait(q).unwrap();
            }
        };
        let start = out.raw.len();
        if list_dir(&work, &mut buf, &mut out, &mut found, next_id).is_err() {
            out.errors.push(display_path(&work.path));
        }
        let added = &out.raw[start..];
        prog.files.fetch_add(added.iter().filter(|n| n.is_file()).count() as u64, Relaxed);
        prog.bytes.fetch_add(added.iter().map(|n| n.size).sum(), Relaxed);
        out.dirs.push((work.dir_id, start as u32, (out.raw.len() - start) as u32));

        let n = found.len();
        let mut q = queue.lock().unwrap();
        q.pending += n;
        q.pending -= 1;
        q.stack.append(&mut found);
        let done = q.pending == 0;
        drop(q);
        if done || n > 2 {
            cv.notify_all();
        } else {
            (0..n).for_each(|_| cv.notify_one());
        }
    }
}

fn open_dir(path: &[u16]) -> io::Result<HANDLE> {
    let mut p = path.to_vec();
    p.push(0);
    let h = unsafe {
        CreateFileW(
            p.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(h) }
}

fn list_dir(work: &Work, buf: &mut [u64], out: &mut Local, found: &mut Vec<Work>, next_id: &AtomicU32) -> io::Result<()> {
    let h = open_dir(&work.path)?;
    let res = loop {
        let ok = unsafe { GetFileInformationByHandleEx(h, FileFullDirectoryInfo, buf.as_mut_ptr().cast(), BUF as u32) };
        if ok == 0 {
            let e = io::Error::last_os_error();
            break if e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) { Ok(()) } else { Err(e) };
        }
        let mut p = buf.as_ptr().cast::<u8>();
        loop {
            // SAFETY: kernel menulis rantai FILE_FULL_DIR_INFO yang sejajar 8 byte ke dalam buf.
            let (info, name) = unsafe {
                let info = &*p.cast::<FILE_FULL_DIR_INFO>();
                let np = p.add(std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName)).cast::<u16>();
                (info, std::slice::from_raw_parts(np, info.FileNameLength as usize / 2))
            };
            const DOT: u16 = b'.' as u16;
            if !matches!(name, [DOT] | [DOT, DOT]) {
                add_entry(info, name, work, out, found, next_id);
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            p = unsafe { p.add(info.NextEntryOffset as usize) };
        }
    };
    unsafe { CloseHandle(h) };
    res
}

fn add_entry(info: &FILE_FULL_DIR_INFO, name: &[u16], work: &Work, out: &mut Local, found: &mut Vec<Work>, next_id: &AtomicU32) {
    let attr = info.FileAttributes;
    let mut flags = 0;
    if attr & FILE_ATTRIBUTE_DIRECTORY != 0 {
        flags |= DIR;
    }
    // Untuk reparse point, EaSize berisi tag-nya. Bit 0x20000000 = "name surrogate"
    // (menunjuk ke tempat lain); tag lain seperti OneDrive tetap folder/file biasa.
    if attr & FILE_ATTRIBUTE_REPARSE_POINT != 0 && info.EaSize & 0x2000_0000 != 0 {
        flags |= LINK;
    }
    if attr & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0 {
        flags |= CLOUD;
    }
    let mut first = NONE;
    if flags & (DIR | LINK) == DIR && attr & FILE_ATTRIBUTE_RECALL_ON_OPEN == 0 {
        first = next_id.fetch_add(1, Relaxed);
        let mut path = Vec::with_capacity(work.path.len() + name.len() + 1);
        path.extend_from_slice(&work.path);
        if path.last() != Some(&(b'\\' as u16)) {
            path.push(b'\\' as u16);
        }
        path.extend_from_slice(name);
        found.push(Work { dir_id: first, path });
    }
    let off = out.names.len();
    push_name(&mut out.names, name);
    let plain = flags & (DIR | LINK) == 0;
    out.raw.push(Node {
        size: if plain { info.AllocationSize as u64 } else { 0 },
        len: if plain { info.EndOfFile as u64 } else { 0 },
        name_off: off as u32,
        parent: 0,
        first,
        count: 0,
        files: u32::from(plain),
        mtime: unix_time(info.LastWriteTime),
        name_len: (out.names.len() - off) as u16,
        flags,
    });
}

/// Simpan nama sebagai WTF-8 (encoding internal OsStr di Windows), jadi nama
/// dengan UTF-16 rusak pun bisa dibuka/dihapus dengan tepat.
fn push_name(pool: &mut Vec<u8>, name: &[u16]) {
    let start = pool.len();
    let mut tmp = [0; 4];
    for c in char::decode_utf16(name.iter().copied()) {
        match c {
            Ok(c) => pool.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes()),
            Err(_) => {
                pool.truncate(start);
                pool.extend_from_slice(OsString::from_wide(name).as_encoded_bytes());
                return;
            }
        }
    }
}

fn unix_time(ft: i64) -> u32 {
    (ft / 10_000_000 - 11_644_473_600).clamp(0, i64::from(u32::MAX)) as u32
}

fn display_path(w: &[u16]) -> PathBuf {
    let s = OsString::from_wide(w);
    match s.to_str() {
        Some(t) if t.starts_with(r"\\?\UNC\") => PathBuf::from(format!(r"\\{}", &t[8..])),
        Some(t) => PathBuf::from(t.strip_prefix(r"\\?\").unwrap_or(t)),
        None => s.into(),
    }
}

/// Gabungkan hasil semua thread jadi satu arena urutan BFS lalu jumlahkan ke atas.
fn assemble(root: PathBuf, mut locals: Vec<Local>, dir_count: u32) -> Tree {
    let mut dirs = vec![(0u32, 0u32, 0u32); dir_count as usize];
    let mut names = Vec::with_capacity(locals.iter().map(|l| l.names.len()).sum());
    let mut bases = Vec::new();
    let mut errors = Vec::new();
    for (w, l) in locals.iter_mut().enumerate() {
        for &(id, start, count) in &l.dirs {
            dirs[id as usize] = (w as u32, start, count);
        }
        bases.push(names.len() as u32);
        names.append(&mut l.names);
        l.names = Vec::new();
        errors.append(&mut l.errors);
    }
    let mut nodes = Vec::with_capacity(1 + locals.iter().map(|l| l.raw.len()).sum::<usize>());
    nodes.push(Node { size: 0, len: 0, name_off: 0, parent: NONE, first: 0, count: 0, files: 0, mtime: 0, name_len: 0, flags: DIR });
    let mut i = 0;
    while i < nodes.len() {
        if nodes[i].first != NONE {
            let (w, start, count) = dirs[nodes[i].first as usize];
            nodes[i].first = nodes.len() as u32;
            nodes[i].count = count;
            let raw = &locals[w as usize].raw[start as usize..(start + count) as usize];
            nodes.extend(raw.iter().map(|n| Node { parent: i as u32, name_off: n.name_off + bases[w as usize], ..*n }));
        }
        i += 1;
    }
    for i in (1..nodes.len()).rev() {
        let n = nodes[i];
        let p = &mut nodes[n.parent as usize];
        p.size += n.size;
        p.len += n.len;
        p.files += n.files;
        p.mtime = p.mtime.max(n.mtime);
    }
    errors.sort();
    Tree { root, nodes, names, errors }
}

impl Tree {
    pub fn node(&self, i: u32) -> &Node {
        &self.nodes[i as usize]
    }

    pub fn name(&self, i: u32) -> &OsStr {
        if i == 0 {
            return self.root.as_os_str();
        }
        let n = self.node(i);
        let b = &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize];
        // SAFETY: isi pool hanya berasal dari push_name (UTF-8 utuh atau as_encoded_bytes).
        unsafe { OsStr::from_encoded_bytes_unchecked(b) }
    }

    pub fn path(&self, i: u32) -> PathBuf {
        let mut chain = Vec::new();
        let mut c = i;
        while c != 0 {
            chain.push(c);
            c = self.node(c).parent;
        }
        let mut p = self.root.clone();
        for c in chain.into_iter().rev() {
            p.push(self.name(c));
        }
        p
    }

    fn range(&self, i: u32) -> Range<u32> {
        let n = self.node(i);
        if n.first == NONE { 0..0 } else { n.first..n.first + n.count }
    }

    /// Anak langsung yang masih ada.
    pub fn children(&self, i: u32) -> impl Iterator<Item = u32> + '_ {
        self.range(i).filter(|&c| self.node(c).flags & GONE == 0)
    }

    /// Semua node yang masih ada. Menandai GONE selalu menyeluruh ke bawah.
    pub fn all(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.nodes.len() as u32).filter(|&i| self.node(i).flags & GONE == 0)
    }

    pub fn files(&self) -> impl Iterator<Item = u32> + '_ {
        self.all().filter(|&i| self.node(i).is_file())
    }

    pub fn child_named(&self, dir: u32, name: &str) -> Option<u32> {
        self.children(dir).find(|&c| self.name(c).eq_ignore_ascii_case(name))
    }

    /// Node untuk path absolut di dalam root (tidak peka huruf besar/kecil).
    pub fn lookup(&self, p: &Path) -> Option<u32> {
        let mut want = p.components();
        for r in self.root.components() {
            if !want.next()?.as_os_str().eq_ignore_ascii_case(r.as_os_str()) {
                return None;
            }
        }
        want.try_fold(0, |d, c| self.children(d).find(|&i| self.name(i).eq_ignore_ascii_case(c.as_os_str())))
    }

    /// Ekstensi huruf kecil tanpa titik ("" kalau tidak ada).
    pub fn ext(&self, i: u32) -> String {
        Path::new(self.name(i)).extension().map_or(String::new(), |e| e.to_string_lossy().to_lowercase())
    }

    /// Keluarkan node (dan isinya) dari hitungan setelah dihapus dari disk.
    pub fn remove(&mut self, i: u32) {
        if self.node(i).flags & GONE != 0 {
            return;
        }
        let n = *self.node(i);
        let mut p = n.parent;
        while p != NONE {
            let a = &mut self.nodes[p as usize];
            a.size -= n.size;
            a.len -= n.len;
            a.files -= n.files;
            p = a.parent;
        }
        let mut stack = vec![i];
        while let Some(c) = stack.pop() {
            self.nodes[c as usize].flags |= GONE;
            stack.extend(self.range(c));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use std::fs;

    fn run(p: &Path) -> Tree {
        scan(p, 4, &Progress::default()).unwrap()
    }

    #[test]
    fn totals_paths_and_remove() {
        let d = TestDir::new("scan");
        d.file("a/b/c/deep.bin", 50_000);
        d.file("a/x.TXT", 10);
        d.file("ünï 日本 🦀.dat", 7);
        fs::create_dir(d.path().join("empty")).unwrap();
        let mut t = run(d.path());
        assert_eq!(t.node(0).files, 3);
        assert_eq!(t.node(0).len, 50_017);
        assert!(t.node(0).size >= 50_000);
        for i in t.all() {
            assert!(t.path(i).exists(), "{:?}", t.path(i));
        }
        let a = t.child_named(0, "a").unwrap();
        assert_eq!(t.ext(t.child_named(a, "x.txt").unwrap()), "txt");
        let b = t.child_named(a, "b").unwrap();
        assert_eq!(t.lookup(&d.path().join("A\\B")), Some(b));
        assert_eq!(t.lookup(d.path()), Some(0));
        assert_eq!(t.lookup(&d.path().join("a\\zz")), None);
        assert_eq!(t.lookup(Path::new("Q:\\a")), None);
        t.remove(b);
        t.remove(b);
        assert_eq!(t.node(0).len, 17);
        assert_eq!(t.node(a).files, 1);
        assert_eq!(t.files().count(), 2);
    }

    #[test]
    fn many_entries_span_several_buffers() {
        let d = TestDir::new("many");
        for i in 0..3000 {
            d.file(&format!("d{}/file-dengan-nama-agak-panjang-{i}.txt", i % 2), 1);
        }
        let t = run(d.path());
        assert_eq!((t.node(0).files, t.node(0).len), (3000, 3000));
    }

    #[test]
    fn junctions_are_not_followed() {
        let d = TestDir::new("junction");
        d.file("real/f.bin", 1000);
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(d.path().join("link"))
            .arg(d.path().join("real"))
            .output()
            .unwrap();
        assert!(ok.status.success());
        let t = run(d.path());
        assert_eq!(t.node(0).len, 1000);
        let l = t.child_named(0, "link").unwrap();
        assert_ne!(t.node(l).flags & LINK, 0);
        assert_eq!(t.children(l).count(), 0);
    }

    #[test]
    fn paths_longer_than_260() {
        let d = TestDir::new("long");
        let rel = vec!["x".repeat(60); 6].join("\\");
        let p = PathBuf::from(format!(r"\\?\{}\{rel}", d.path().display()));
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("f"), b"123").unwrap();
        assert_eq!(run(d.path()).node(0).len, 3);
    }

    #[test]
    fn missing_root_is_error() {
        assert!(scan(Path::new(r"C:\tidak-ada-diskmap"), 2, &Progress::default()).is_err());
    }
}
