//! Dashboard: server HTTP mini di 127.0.0.1 yang hanya melayani halaman diskmap.
//!
//! Karena bisa menghapus file, setiap panggilan /api wajib membawa token acak
//! lewat header (situs lain tidak bisa mengirimnya), Host harus persis alamat
//! kita (anti DNS rebinding), dan item dirujuk dengan id hasil scan, bukan path.
//! Server mati sendiri beberapa detik setelah jendelanya ditutup.

use crate::fsops;
use crate::report::{self, kind};
use crate::scan::{CLOUD, DIR, GONE, LINK, Progress, Tree, scan};
use crate::tips::{self, Action, Level, Tip};
use crate::util::{DAY, now, threads};
use crate::{apps, clean, disks, dupes};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

const HTML: &str = include_str!("ui/index.html");
const CSS: &str = include_str!("ui/app.css");
const JS: &str = include_str!("ui/app.js");
const PAGE: usize = 100;

struct Loaded {
    tree: Tree,
    /// Persentase isi tiap node yang tidak diubah > 6 bulan.
    cold: Vec<u8>,
    secs: f32,
}

struct Job {
    root: PathBuf,
    prog: Arc<Progress>,
    start: Instant,
}

#[derive(Default)]
struct Status {
    job: Option<Job>,
    /// Naik tiap scan baru; id node dari generasi lain ditolak.
    generation: u32,
    error: String,
}

struct Srv {
    tree: RwLock<Option<Loaded>>,
    status: Mutex<Status>,
    /// Penghapusan yang sedang berjalan; server tidak boleh mati di tengahnya.
    busy: AtomicUsize,
    /// Jendela yang terbuka.
    live: AtomicUsize,
    opened: AtomicUsize,
    token: String,
    host: String,
}

type Reply = Result<String, (u16, String)>;

fn bad(m: impl Into<String>) -> (u16, String) {
    (400, m.into())
}

pub fn run(root: Option<PathBuf>, open: bool) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let srv = Arc::new(Srv::new(format!("127.0.0.1:{}", listener.local_addr()?.port()))?);
    if let Some(r) = root {
        srv.start_scan(r);
    }
    // Token ada di fragment (#): tidak pernah ikut terkirim di URL maupun Referer.
    let url = format!("http://{}/#{}", srv.host, srv.token);
    println!("Dashboard: {url}\nTutup jendelanya (atau Ctrl-C) untuk berhenti.");
    if open {
        let r = match apps::edge() {
            Some(e) => std::process::Command::new(e).arg(format!("--app={url}")).arg("--window-size=1280,860").spawn(),
            None => std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", &url]).spawn(),
        };
        if let Err(e) = r {
            eprintln!("Tidak bisa membuka browser ({e}); buka alamat di atas secara manual.");
        } else if own_console() {
            unsafe { FreeConsole() }; // jendela hitam kosong hanya membingungkan
        }
    }
    let s = srv.clone();
    std::thread::spawn(move || {
        for c in listener.incoming().flatten() {
            let s = s.clone();
            std::thread::spawn(move || s.serve(c));
        }
    });
    // Berhenti setelah 6 detik tanpa jendela (cukup untuk reload halaman).
    let mut idle = 0;
    while idle < 6 {
        std::thread::sleep(Duration::from_secs(1));
        let used = srv.live.load(SeqCst) > 0 || srv.busy.load(SeqCst) > 0 || srv.opened.load(SeqCst) == 0;
        idle = if used { 0 } else { idle + 1 };
    }
    Ok(())
}

/// true bila console ini dibuat khusus untuk kita, yaitu saat diskmap.exe diklik
/// ganda dari Explorer, bukan diketik di terminal.
pub fn own_console() -> bool {
    let mut ids = [0u32; 2];
    unsafe { GetConsoleProcessList(ids.as_mut_ptr(), 2) == 1 }
}

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    head: HashMap<String, String>,
    body: String,
}

impl Req {
    fn read(c: &mut TcpStream) -> Option<Self> {
        let (mut buf, mut tmp) = (Vec::new(), [0u8; 4096]);
        let end = loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p;
            }
            let n = c.read(&mut tmp).ok().filter(|&n| n > 0 && buf.len() < 32 * 1024)?;
            buf.extend_from_slice(&tmp[..n]);
        };
        let text = std::str::from_utf8(&buf[..end]).ok()?;
        let mut lines = text.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, target) = (first.next()?.to_string(), first.next()?);
        let (path, q) = target.split_once('?').unwrap_or((target, ""));
        let query = q.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), unescape(v))).collect();
        let head: HashMap<_, _> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_lowercase(), v.trim().to_string())).collect();
        let len: usize = head.get("content-length").map_or(Some(0), |v| v.parse().ok())?;
        let (path, mut body) = (path.to_string(), buf[end + 4..].to_vec());
        if len > 1 << 20 {
            return None;
        }
        while body.len() < len {
            let n = c.read(&mut tmp).ok().filter(|&n| n > 0)?;
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(len);
        Some(Self { method, path, query, head, body: String::from_utf8(body).ok()? })
    }
    fn q(&self, k: &str) -> &str {
        self.query.get(k).map_or("", |s| s)
    }
    fn num(&self, k: &str) -> u64 {
        self.q(k).parse().unwrap_or(0)
    }
    fn ids(&self) -> Result<Vec<u32>, (u16, String)> {
        self.body.split_whitespace().map(|x| x.parse().map_err(|_| bad("id tidak valid"))).collect()
    }
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 2;
            }
            (b'+', ..) => out.push(b' '),
            (c, ..) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// String -> literal JSON.
fn js(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn arr<T>(it: impl IntoIterator<Item = T>, f: impl FnMut(T) -> String) -> String {
    format!("[{}]", it.into_iter().map(f).collect::<Vec<_>>().join(","))
}

/// Porsi (persen) isi tiap node yang lebih tua dari 6 bulan.
fn coldness(t: &Tree) -> Vec<u8> {
    let cutoff = now().saturating_sub(180 * DAY);
    let mut v: Vec<u64> = t.nodes.iter().map(|n| if n.is_file() && u64::from(n.mtime) < cutoff { n.size } else { 0 }).collect();
    for i in (1..v.len()).rev() {
        v[t.nodes[i].parent as usize] += v[i];
    }
    v.iter().zip(&t.nodes).map(|(&c, n)| if n.size == 0 { 0 } else { (c as f64 * 100.0 / n.size as f64) as u8 }).collect()
}

impl Srv {
    fn new(host: String) -> io::Result<Self> {
        let mut b = [0u8; 24];
        if unsafe { BCryptGenRandom(std::ptr::null_mut(), b.as_mut_ptr(), b.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) } != 0 {
            return Err(io::Error::other("gagal membuat token acak"));
        }
        Ok(Self {
            tree: RwLock::new(None),
            status: Mutex::default(),
            busy: AtomicUsize::new(0),
            live: AtomicUsize::new(0),
            opened: AtomicUsize::new(0),
            token: b.iter().map(|x| format!("{x:02x}")).collect(),
            host,
        })
    }

    fn serve(self: &Arc<Self>, mut c: TcpStream) {
        let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = c.set_write_timeout(Some(Duration::from_secs(10)));
        let Some(r) = Req::read(&mut c) else { return };
        let (code, mime, body) = if r.head.get("host") != Some(&self.host) {
            (403, "text/plain", "host ditolak".into())
        } else if let Some(p) = r.path.strip_prefix("/api/") {
            if r.head.get("x-diskmap-token") != Some(&self.token) {
                (403, "text/plain", "token salah; buka ulang dashboard dari diskmap".into())
            } else if p == "live" {
                return self.keep_alive(c);
            } else {
                match self.api(p, &r) {
                    Ok(b) => (200, "application/json", b),
                    Err((code, m)) => (code, "text/plain", m),
                }
            }
        } else {
            match r.path.as_str() {
                "/" => (200, "text/html", HTML.into()),
                "/app.css" => (200, "text/css", CSS.into()),
                "/app.js" => (200, "text/javascript", JS.into()),
                _ => (404, "text/plain", "tidak ada".into()),
            }
        };
        let _ = write!(
            c,
            "HTTP/1.1 {code} -\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
             Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n",
            body.len()
        )
        .and_then(|_| c.write_all(body.as_bytes()));
    }

    /// Koneksi yang dibiarkan terbuka selama halaman hidup. Lebih andal dari ping
    /// berkala, karena browser memperlambat timer di jendela yang tidak aktif.
    fn keep_alive(&self, mut c: TcpStream) {
        self.live.fetch_add(1, SeqCst);
        self.opened.store(1, SeqCst);
        let mut r = write!(c, "HTTP/1.1 200 -\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n");
        while r.is_ok() {
            std::thread::sleep(Duration::from_secs(1));
            r = c.write_all(b".").and_then(|_| c.flush());
        }
        self.live.fetch_sub(1, SeqCst);
    }

    fn api(self: &Arc<Self>, p: &str, r: &Req) -> Reply {
        let get = matches!(p, "state" | "overview" | "dir" | "files" | "apps" | "tips" | "dupes");
        if r.method != if get { "GET" } else { "POST" } {
            return Err((405, "metode salah".into()));
        }
        match p {
            "state" => Ok(self.state()),
            "apps" => Ok(self.apps()),
            "apps-settings" => {
                std::process::Command::new("explorer.exe").arg("ms-settings:appsfeatures").spawn().map_err(|e| bad(e.to_string()))?;
                Ok("{}".into())
            }
            "open-bin" => {
                std::process::Command::new("explorer.exe").arg("shell:RecycleBinFolder").spawn().map_err(|e| bad(e.to_string()))?;
                Ok("{}".into())
            }
            "cancel" => {
                if let Some(j) = &self.status.lock().unwrap().job {
                    j.prog.cancel.store(true, SeqCst);
                }
                Ok("{}".into())
            }
            "scan" => {
                let p = crate::util::absolute(Path::new(r.body.trim())).map_err(|e| bad(e.to_string()))?;
                if self.busy.load(SeqCst) > 0 {
                    return Err((409, "tunggu penghapusan selesai dulu".into()));
                }
                self.start_scan(p);
                Ok("{}".into())
            }
            "clean" => self.clean(&r.body),
            "overview" => self.with(r, |l| Ok(overview(l))),
            "dir" => self.with(r, |l| dir(l, r.num("id") as u32)),
            "files" => self.with(r, |l| Ok(files(l, r))),
            "tips" => self.tips(r),
            "dupes" => self.with(r, |l| Ok(dupes_json(&l.tree, r.num("min").max(1 << 20)))),
            "reveal" => self.with(r, |l| {
                for i in r.ids()?.into_iter().take(1) {
                    fsops::reveal(&l.tree.path(valid(&l.tree, i)?)).map_err(|e| bad(e.to_string()))?;
                }
                Ok("{}".into())
            }),
            "trash" => self.delete(r, |_| true, fsops::trash),
            "dev" => {
                let ok = self.with(r, |l| Ok(clean::artifacts(&l.tree).into_iter().map(|a| a.node).collect::<Vec<_>>()))?;
                self.delete(r, |i| ok.contains(&i), clean::remove_artifact)
            }
            _ => Err((404, "tidak ada".into())),
        }
    }

    /// Jalankan `f` atas hasil scan, asalkan halaman memegang generasi yang sama.
    fn with<T>(&self, r: &Req, f: impl FnOnce(&Loaded) -> Result<T, (u16, String)>) -> Result<T, (u16, String)> {
        let g = self.tree.read().unwrap();
        self.check(r)?;
        f(g.as_ref().ok_or((409, "belum ada hasil pindai".to_string()))?)
    }

    fn check(&self, r: &Req) -> Result<(), (u16, String)> {
        let s = self.status.lock().unwrap();
        if r.head.get("x-diskmap-gen").and_then(|g| g.parse().ok()) != Some(s.generation) || s.job.is_some() {
            return Err((409, "hasil pindai sudah berganti, muat ulang tampilan".into()));
        }
        Ok(())
    }

    fn start_scan(self: &Arc<Self>, root: PathBuf) {
        let prog = Arc::new(Progress::default());
        {
            let mut s = self.status.lock().unwrap();
            if s.job.is_some() {
                return;
            }
            s.generation += 1;
            s.error.clear();
            s.job = Some(Job { root: root.clone(), prog: prog.clone(), start: Instant::now() });
        }
        let me = self.clone();
        std::thread::spawn(move || {
            *me.tree.write().unwrap() = None; // lepas memori hasil lama dulu
            let t0 = Instant::now();
            let res = scan(&root, threads(), &prog).map(|tree| Loaded { cold: coldness(&tree), secs: t0.elapsed().as_secs_f32(), tree });
            let mut g = me.tree.write().unwrap();
            let mut s = me.status.lock().unwrap();
            match res {
                Ok(l) => *g = Some(l),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => s.error = format!("{}: {e}", root.display()),
            }
            s.job = None;
        });
    }

    fn state(&self) -> String {
        let vols = arr(disks::volumes(), |v| {
            format!("{{\"root\":{},\"label\":{},\"fs\":{},\"kind\":{},\"total\":{},\"free\":{},\"disk\":{}}}",
                js(&v.root), js(&v.label), js(&v.fs), js(v.kind), v.total, v.free, v.disk.map_or("null".into(), |d| d.to_string()))
        });
        let s = self.status.lock().unwrap();
        let job = s.job.as_ref().map_or("null".into(), |j| {
            format!("{{\"root\":{},\"files\":{},\"bytes\":{},\"secs\":{:.1}}}", js(&j.root.to_string_lossy()),
                j.prog.files.load(SeqCst), j.prog.bytes.load(SeqCst), j.start.elapsed().as_secs_f32())
        });
        format!("{{\"volumes\":{vols},\"job\":{job},\"gen\":{},\"error\":{}}}", s.generation, js(&s.error))
    }

    fn apps(&self) -> String {
        let g = self.tree.read().unwrap();
        let t = g.as_ref().map(|l| &l.tree);
        arr(apps::list(t), |a| {
            let node = a.dir.as_ref().and_then(|d| t?.lookup(d));
            let dir = a.dir.map_or(String::new(), |d| d.display().to_string());
            format!("{{\"name\":{},\"publisher\":{},\"version\":{},\"installed\":{},\"dir\":{},\"size\":{},\"estimate\":{},\"store\":{},\"id\":{}}}",
                js(&a.name), js(&a.publisher), js(&a.version), js(&a.installed), js(&dir), a.size, a.estimate, a.store,
                node.map_or("null".into(), |n| n.to_string()))
        })
    }

    fn tips(&self, r: &Req) -> Reply {
        let mut v = tips::system(); // tidak perlu memegang kunci tree
        let g = self.tree.read().unwrap();
        let l = g.as_ref();
        if let Some(l) = l {
            self.check(r)?;
            v.extend(tips::from_tree(&l.tree));
        }
        v.sort_by_key(|t| (t.level as u8, Reverse(t.bytes)));
        Ok(arr(v, |t| tip(l, &t)))
    }

    fn clean(&self, body: &str) -> Reply {
        let ids: Vec<&str> = body.split_whitespace().collect();
        if ids.is_empty() || ids.iter().any(|i| *i != "bin" && !clean::RULES.iter().any(|r| r.id == *i)) {
            return Err(bad("target tidak dikenal"));
        }
        let _b = Busy::new(&self.busy);
        let mut sum = fsops::Tally::default();
        for id in ids {
            if id == "bin" {
                let (bytes, n) = fsops::bin_info();
                if n > 0 && fsops::empty_bin() {
                    sum.bytes += bytes;
                    sum.files += n;
                } else {
                    sum.failed += n;
                }
            } else if let Some(r) = clean::RULES.iter().find(|r| r.id == id) {
                let t = r.run(threads(), true);
                sum.bytes += t.bytes;
                sum.files += t.files;
                sum.failed += t.failed;
            }
        }
        Ok(format!("{{\"bytes\":{},\"count\":{},\"failed\":{},\"errors\":[]}}", sum.bytes, sum.files, sum.failed))
    }

    fn delete(&self, r: &Req, allow: impl Fn(u32) -> bool, f: impl Fn(&Path) -> Result<(), String>) -> Reply {
        let _b = Busy::new(&self.busy);
        let (mut bytes, mut count, mut errors) = (0, 0, Vec::new());
        for i in r.ids()? {
            // Kunci dilepas selama operasi disk supaya halaman tetap responsif.
            let got = self.with(r, |l| {
                valid(&l.tree, i)?;
                if i == 0 || !allow(i) {
                    return Err(bad("item ini tidak boleh dihapus"));
                }
                Ok((l.tree.path(i), l.tree.node(i).size))
            });
            let (p, size) = match got {
                Ok(x) => x,
                Err((410, _)) => continue, // sudah ikut terhapus bersama induknya
                Err(e) => return Err(e),
            };
            match f(&p) {
                Ok(()) => {
                    bytes += size;
                    count += 1;
                    let mut g = self.tree.write().unwrap();
                    if self.check(r).is_ok()
                        && let Some(l) = g.as_mut()
                    {
                        l.tree.remove(i);
                    }
                }
                Err(e) => errors.push(format!("{}: {e}", p.display())),
            }
        }
        Ok(format!("{{\"bytes\":{bytes},\"count\":{count},\"failed\":{},\"errors\":{}}}", errors.len(), arr(errors.iter().take(20), |e| js(e))))
    }
}

struct Busy<'a>(&'a AtomicUsize);
impl<'a> Busy<'a> {
    fn new(a: &'a AtomicUsize) -> Self {
        a.fetch_add(1, SeqCst);
        Self(a)
    }
}
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

fn valid(t: &Tree, i: u32) -> Result<u32, (u16, String)> {
    match t.nodes.get(i as usize) {
        None => Err(bad("id tidak valid")),
        Some(n) if n.flags & GONE != 0 => Err((410, "sudah dihapus".into())),
        Some(_) => Ok(i),
    }
}

/// Satu baris item. `path` = folder tempatnya, untuk daftar lintas folder;
/// `lock` = sertakan alasan bila item ini dilindungi.
fn item(l: &Loaded, i: u32, path: bool, lock: bool, kids: usize) -> String {
    let (t, n) = (&l.tree, l.tree.node(i));
    let mut o = format!(
        "{{\"id\":{i},\"name\":{},\"size\":{},\"files\":{},\"mtime\":{},\"cold\":{},\"dir\":{},\"link\":{},\"cloud\":{}",
        js(&t.name(i).to_string_lossy()), n.size, n.files, n.mtime, l.cold[i as usize], n.flags & DIR != 0, n.flags & LINK != 0, n.flags & CLOUD != 0
    );
    if path {
        let _ = write!(o, ",\"path\":{},\"parent\":{}", js(&t.path(n.parent).to_string_lossy()), n.parent);
    }
    if lock && let Some(why) = fsops::protected(&t.path(i)) {
        let _ = write!(o, ",\"lock\":{}", js(why));
    }
    if kids > 0 && n.is_dir() {
        let _ = write!(o, ",\"kids\":{}", arr(report::largest(t, t.children(i), kids).into_iter().filter(|&k| t.node(k).size > 0), |k| item(l, k, false, false, 0)));
    }
    o.push('}');
    o
}

fn dir(l: &Loaded, id: u32) -> Reply {
    const MAX: usize = 400;
    let t = &l.tree;
    valid(t, id)?;
    let mut crumbs = vec![id];
    while *crumbs.last().unwrap() != 0 {
        crumbs.push(t.node(*crumbs.last().unwrap()).parent);
    }
    let total = t.children(id).count();
    let top = report::largest(t, t.children(id), MAX);
    Ok(format!(
        "{{\"crumbs\":{},\"size\":{},\"files\":{},\"total\":{total},\"items\":{}}}",
        arr(crumbs.into_iter().rev(), |c| format!("{{\"id\":{c},\"name\":{}}}", js(&t.name(c).to_string_lossy()))),
        t.node(id).size, t.node(id).files,
        arr(top.iter().enumerate(), |(k, &i)| item(l, i, false, true, if k < 24 { 14 } else { 0 }))
    ))
}

fn overview(l: &Loaded) -> String {
    let t = &l.tree;
    let mut ages = [0u64; 5];
    let today = now();
    for i in t.files() {
        let d = today.saturating_sub(t.node(i).mtime.into()) / DAY;
        ages[[30, 180, 365, 730].iter().position(|&a| d < a).unwrap_or(4)] += t.node(i).size;
    }
    format!(
        "{{\"root\":{},\"size\":{},\"files\":{},\"secs\":{:.1},\"unreadable\":{},\"kinds\":{},\"ages\":{ages:?},\"hot\":{}}}",
        js(&t.root.to_string_lossy()), t.node(0).size, t.node(0).files, l.secs, t.errors.len(),
        arr(report::by_kind(t), |(k, s, n)| format!("{{\"name\":{},\"size\":{s},\"files\":{n}}}", js(k))),
        arr(report::hotspots(t, 8), |i| item(l, i, true, false, 0))
    )
}

fn files(l: &Loaded, r: &Req) -> String {
    let t = &l.tree;
    let (q, k) = (r.q("q").to_lowercase(), r.q("kind"));
    let (min, days, off) = (r.num("min"), r.num("older"), r.num("offset") as usize);
    let cutoff = if days == 0 { u64::MAX } else { now().saturating_sub(days * DAY) };
    let mut hits: Vec<u32> = t
        .files()
        .filter(|&i| {
            let n = t.node(i);
            n.size >= min
                && u64::from(n.mtime) <= cutoff
                && (k.is_empty() || kind(&t.ext(i)) == k)
                && (q.is_empty() || t.name(i).to_string_lossy().to_lowercase().contains(&q))
        })
        .collect();
    let (total, bytes) = (hits.len(), hits.iter().map(|&i| t.node(i).size).sum::<u64>());
    let end = (off + PAGE).min(total);
    // Cukup urutkan sampai halaman yang diminta, bukan jutaan baris.
    let mut page = |cmp: &dyn Fn(&u32, &u32) -> std::cmp::Ordering| {
        if end > 0 && end < total {
            hits.select_nth_unstable_by(end - 1, cmp);
            hits.truncate(end);
        }
        hits.sort_unstable_by(cmp);
    };
    match r.q("sort") {
        "old" => page(&|&a, &b| (t.node(a).mtime, a).cmp(&(t.node(b).mtime, b))),
        "new" => page(&|&a, &b| (t.node(b).mtime, a).cmp(&(t.node(a).mtime, b))),
        "name" => page(&|&a, &b| t.name(a).cmp(t.name(b)).then(a.cmp(&b))),
        _ => page(&|&a, &b| (t.node(b).size, a).cmp(&(t.node(a).size, b))),
    }
    format!("{{\"total\":{total},\"bytes\":{bytes},\"items\":{}}}", arr(hits.iter().skip(off), |&i| item(l, i, true, true, 0)))
}

fn dupes_json(t: &Tree, min: u64) -> String {
    let g = dupes::find(t, min);
    let waste: u64 = g.iter().map(|g| g.waste()).sum();
    format!("{{\"total\":{},\"waste\":{waste},\"groups\":{}}}", g.len(), arr(g.iter().take(100), |g| {
        format!("{{\"len\":{},\"files\":{}}}", g.len, arr(&g.files, |&i| {
            format!("{{\"id\":{i},\"name\":{},\"path\":{},\"mtime\":{},\"size\":{}}}", js(&t.name(i).to_string_lossy()),
                js(&t.path(t.node(i).parent).to_string_lossy()), t.node(i).mtime, t.node(i).size)
        }))
    }))
}

fn tip(l: Option<&Loaded>, t: &Tip) -> String {
    let (act, arg) = match t.action {
        Action::Clean(id) => ("clean", id),
        Action::Dev => ("dev", ""),
        Action::Trash => ("trash", ""),
        Action::Command(c) => ("command", c),
    };
    let level = match t.level {
        Level::Safe => "safe",
        Level::Review => "review",
        Level::Manual => "manual",
    };
    let items = l.map_or("[]".into(), |l| arr(&t.items, |&i| item(l, i, true, false, 0)));
    format!("{{\"level\":\"{level}\",\"title\":{},\"why\":{},\"bytes\":{},\"count\":{},\"action\":\"{act}\",\"arg\":{},\"items\":{items}}}",
        js(&t.title), js(&t.why), t.bytes, t.count, js(arg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    struct Client {
        srv: Arc<Srv>,
        port: u16,
    }

    impl Client {
        fn new(root: &Path) -> Self {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let srv = Arc::new(Srv::new(format!("127.0.0.1:{port}")).unwrap());
            srv.start_scan(root.into());
            let s = srv.clone();
            std::thread::spawn(move || l.incoming().flatten().for_each(|c| s.serve(c)));
            while srv.status.lock().unwrap().job.is_some() {
                std::thread::sleep(Duration::from_millis(5));
            }
            Self { srv, port }
        }
        fn raw(&self, req: &str) -> (u16, String) {
            let mut c = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            c.write_all(req.as_bytes()).unwrap();
            let mut s = String::new();
            c.read_to_string(&mut s).unwrap();
            let (h, b) = s.split_once("\r\n\r\n").unwrap();
            (h.split(' ').nth(1).unwrap().parse().unwrap(), b.to_string())
        }
        fn call(&self, method: &str, path: &str, generation: u32, body: &str) -> (u16, String) {
            self.raw(&format!("{method} /api/{path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Diskmap-Token: {}\r\nX-Diskmap-Gen: {generation}\r\nContent-Length: {}\r\n\r\n{body}",
                self.port, self.srv.token, body.len()))
        }
        fn id(&self, rel: &str) -> u32 {
            let g = self.srv.tree.read().unwrap();
            let t = &g.as_ref().unwrap().tree;
            t.lookup(&t.root.join(rel)).unwrap()
        }
    }

    #[test]
    fn rejects_foreign_requests() {
        let d = TestDir::new("srvauth");
        let f = d.file("a.txt", 10);
        let c = Client::new(d.path());
        let (id, port, tok) = (c.id("a.txt"), c.port, c.srv.token.clone());
        let post = |host: &str, head: &str| c.raw(&format!("POST /api/trash HTTP/1.1\r\nHost: {host}\r\n{head}X-Diskmap-Gen: 1\r\nContent-Length: 1\r\n\r\n{id}")).0;
        assert_eq!(post(&format!("127.0.0.1:{port}"), ""), 403);
        assert_eq!(post(&format!("127.0.0.1:{port}"), "X-Diskmap-Token: salah\r\n"), 403);
        assert_eq!(post(&format!("evil.test:{port}"), &format!("X-Diskmap-Token: {tok}\r\n")), 403);
        assert_eq!(c.call("GET", "trash", 1, "").0, 405);
        assert_eq!(c.call("POST", "trash", 0, &id.to_string()).0, 409, "generasi lama");
        assert_eq!(c.call("POST", "trash", 1, "0").0, 400, "root");
        assert_eq!(c.call("POST", "trash", 1, "99999").0, 400);
        assert_eq!(c.call("POST", "dev", 1, &id.to_string()).0, 400, "bukan artefak");
        assert_eq!(c.call("POST", "clean", 1, "temp ../x").0, 400);
        assert!(f.exists());
        assert!(!c.raw(&format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")).1.contains(&tok));
    }

    #[test]
    fn listing_filters_and_paging() {
        let d = TestDir::new("srvlist");
        (0..150).for_each(|i| drop(d.file(&format!("teks/f{i:03}.txt"), 10)));
        d.file("film & \"kutip\".mp4".replace('"', "'").as_str(), 900_000);
        let c = Client::new(d.path());
        let n = |s: &str| s.matches("\"id\":").count();
        let (code, b) = c.call("GET", "files?sort=name", 1, "");
        assert_eq!((code, n(&b)), (200, 100));
        assert!(b.starts_with("{\"total\":151,"), "{b}");
        assert_eq!(n(&c.call("GET", "files?sort=name&offset=100", 1, "").1), 51);
        assert_eq!(n(&c.call("GET", "files?offset=9999", 1, "").1), 0);
        assert_eq!(n(&c.call("GET", "files?q=FILM+%26", 1, "").1), 1);
        assert_eq!(n(&c.call("GET", "files?kind=Video", 1, "").1), 1);
        assert_eq!(n(&c.call("GET", "files?older=30", 1, "").1), 0);
        assert!(c.call("GET", "dir?id=0", 1, "").1.contains("\"kids\":["));
        assert!(c.call("GET", "overview", 1, "").1.contains("\"Video\""));
        assert_eq!(c.call("GET", "dir?id=77777", 1, "").0, 400);
    }

    #[test]
    fn dev_delete_updates_totals() {
        let d = TestDir::new("srvdev");
        d.file("p/package.json", 5);
        d.file("p/node_modules/x/i.js", 50_000);
        let c = Client::new(d.path());
        let (nm, inner) = (c.id("p/node_modules"), c.id("p/node_modules/x"));
        assert_eq!(c.call("POST", "dev", 1, &inner.to_string()).0, 400);
        let (code, b) = c.call("POST", "dev", 1, &format!("{nm}\n{nm}"));
        assert_eq!(code, 200);
        assert!(b.contains("\"count\":1") && b.contains("\"failed\":0"), "{b}");
        assert!(!d.path().join("p/node_modules").exists() && d.path().join("p/package.json").exists());
        assert!(c.call("GET", "overview", 1, "").1.contains("\"files\":1,"));
    }

    #[test]
    fn json_and_url_escaping() {
        assert_eq!(js("a\"b\\c\n"), r#""a\"b\\c\u000a""#);
        assert_eq!(unescape("a%20b+c%5C%zz%"), "a b c\\%zz%");
    }
}
