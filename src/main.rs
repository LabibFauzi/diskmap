#[cfg(not(windows))]
compile_error!("diskmap khusus Windows");

mod apps;
mod clean;
mod disks;
mod dupes;
mod fsops;
mod report;
mod scan;
mod server;
#[cfg(test)]
mod testdir;
mod tips;
mod track;
mod tui;
mod util;

use lexopt::prelude::*;
use scan::{Progress, Tree};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;
use util::*;

const HELP: &str = "\
diskmap - kelola disk Windows: cepat, dalam, enteng

PEMAKAIAN
  diskmap [PATH]              penjelajah interaktif (tanpa PATH: pilih drive)
  (klik ganda diskmap.exe)    langsung membuka dashboard
  diskmap ui [PATH]           dashboard: peta disk, semua file, aplikasi, saran pembersihan
  diskmap drives              kapasitas volume + kesehatan disk fisik
  diskmap scan [PATH]         laporan: folder boros, file terbesar, jenis, umur
  diskmap find [PATH]         cari file: --min 100M --older 6mo --ext mp4,zip --name teks
  diskmap dupes [PATH]        cari file kembar (--min, default 1M)
  diskmap track [PATH]        apa yang membengkak sejak track terakhir
  diskmap clean               bersihkan temp, cache, crash dump (--only id,id)
  diskmap dev [PATH]          node_modules, target, venv, dll. dari proyek lama (--older, default 30d)

OPSI
  -n, --limit N     jumlah baris per bagian (default 15)
  -j, --threads N   jumlah thread
      --apply       benar-benar hapus (dupes, clean, dev). Tanpa ini hanya simulasi
  -y, --yes         lewati konfirmasi saat --apply
      --no-open     (ui) cetak alamatnya saja, jangan buka jendela
  -h, --help / -V, --version

PATH default: folder saat ini.
";

#[derive(Default)]
struct Args {
    cmd: Option<String>,
    path: Option<PathBuf>,
    limit: Option<usize>,
    threads: Option<usize>,
    min: Option<u64>,
    older: Option<u64>,
    exts: Vec<String>,
    name: Option<String>,
    only: Vec<String>,
    apply: bool,
    yes: bool,
    no_open: bool,
}

const CMDS: [&str; 8] = ["ui", "drives", "scan", "find", "dupes", "track", "clean", "dev"];

fn list(s: String) -> Vec<String> {
    s.split(',').map(|x| x.trim().trim_start_matches('.').to_lowercase()).filter(|x| !x.is_empty()).collect()
}

fn parse(mut p: lexopt::Parser) -> Result<Option<Args>, lexopt::Error> {
    let mut a = Args::default();
    let mut used = Vec::new();
    while let Some(arg) = p.next()? {
        match arg {
            Short('h') | Long("help") => {
                emit(HELP);
                return Ok(None);
            }
            Short('V') | Long("version") => {
                emit(concat!("diskmap ", env!("CARGO_PKG_VERSION"), "\n"));
                return Ok(None);
            }
            Short('n') | Long("limit") => a.limit = Some(p.value()?.parse()?),
            Short('j') | Long("threads") => a.threads = Some(p.value()?.parse::<usize>()?.clamp(1, 64)),
            Short('y') | Long("yes") => a.yes = true,
            Long("no-open") => a.no_open = true,
            Long(o @ ("min" | "older" | "ext" | "name" | "only" | "apply")) => {
                let o = o.to_string();
                match o.as_str() {
                    "min" => a.min = Some(parse_size(&p.value()?.string()?)?),
                    "older" => a.older = Some(parse_age(&p.value()?.string()?)?),
                    "ext" => a.exts = list(p.value()?.string()?),
                    "name" => a.name = Some(p.value()?.string()?),
                    "only" => a.only = list(p.value()?.string()?),
                    _ => a.apply = true,
                }
                used.push(o);
            }
            Value(v) if a.cmd.is_none() && a.path.is_none() && CMDS.iter().any(|c| v == *c) => a.cmd = Some(v.string()?),
            Value(v) if a.path.is_none() => a.path = Some(v.into()),
            _ => return Err(arg.unexpected()),
        }
    }
    // Opsi yang tidak berlaku ditolak, bukan diabaikan diam-diam.
    let cmd = a.cmd.as_deref().unwrap_or("");
    for o in used {
        let ok = match o.as_str() {
            "min" => matches!(cmd, "find" | "dupes"),
            "older" => matches!(cmd, "find" | "dev"),
            "ext" | "name" => cmd == "find",
            "only" => cmd == "clean",
            _ => matches!(cmd, "dupes" | "clean" | "dev"),
        };
        if !ok {
            return Err(format!("--{o} tidak berlaku untuk {}", if cmd.is_empty() { "mode interaktif" } else { cmd }).into());
        }
    }
    if a.path.is_some() && matches!(cmd, "drives" | "clean") {
        return Err(format!("{cmd} tidak menerima PATH").into());
    }
    Ok(Some(a))
}

/// Tulis ke stdout tanpa panik kalau pipe ditutup (mis. `| Select -First 5`).
fn emit(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.as_bytes()).and_then(|_| o.flush());
}

fn main() -> ExitCode {
    let r = match parse(lexopt::Parser::from_env()) {
        Ok(None) => Ok(()),
        Ok(Some(a)) => run(a),
        Err(e) => Err(format!("{e}\nLihat: diskmap --help")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn load(a: &Args) -> Result<Tree, String> {
    let root = absolute(a.path.as_deref().unwrap_or(".".as_ref())).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let t = scan::scan(&root, a.threads.unwrap_or_else(threads), &Progress::default()).map_err(|e| format!("{}: {e}", root.display()))?;
    eprintln!("[{} file dalam {:.2} detik]", t.node(0).files, t0.elapsed().as_secs_f32());
    if !t.errors.is_empty() {
        eprintln!("[{} folder tidak terbaca, mis. {}; jalankan sebagai admin untuk hasil penuh]", t.errors.len(), t.errors[0].display());
    }
    Ok(t)
}

fn run(a: Args) -> Result<(), String> {
    let limit = a.limit.unwrap_or(15);
    match a.cmd.as_deref() {
        None if a.path.is_none() && server::own_console() => server::run(None, true).map_err(|e| e.to_string()),
        None => {
            let root = a.path.as_deref().map(absolute).transpose().map_err(|e| e.to_string())?;
            tui::run(root).map_err(|e| e.to_string())
        }
        Some("ui") => {
            let root = a.path.as_deref().map(absolute).transpose().map_err(|e| e.to_string())?;
            server::run(root, !a.no_open).map_err(|e| e.to_string())
        }
        Some("drives") => {
            emit(&disks::report());
            Ok(())
        }
        Some("scan") => {
            emit(&report::summary(&load(&a)?, limit));
            Ok(())
        }
        Some("find") => find(&a),
        Some("dupes") => dupes(&a, limit),
        Some("track") => track(&a, limit),
        Some("clean") => clean(&a),
        _ => dev(&a),
    }
}

fn find(a: &Args) -> Result<(), String> {
    let t = load(a)?;
    let f = report::Filter { min: a.min.unwrap_or(0), older: a.older, exts: a.exts.clone(), name: a.name.clone() };
    let hits = report::find(&t, &f);
    let mut o = String::new();
    for &i in hits.iter().take(a.limit.unwrap_or(100)) {
        let _ = writeln!(o, "{:>8}  {}  {}", human(t.node(i).size), date(t.node(i).mtime), t.path(i).display());
    }
    let _ = writeln!(o, "{} file cocok, total {}", hits.len(), human(hits.iter().map(|&i| t.node(i).size).sum()));
    emit(&o);
    Ok(())
}

fn dupes(a: &Args, limit: usize) -> Result<(), String> {
    let t = load(a)?;
    let groups = dupes::find(&t, a.min.unwrap_or(1 << 20));
    let mut o = String::new();
    for g in groups.iter().take(limit) {
        let _ = writeln!(o, "{} x {}  (boros {})", g.files.len(), human(g.len), human(g.waste()));
        for (k, &i) in g.files.iter().enumerate() {
            let _ = writeln!(o, "  {}  {}  {}", if k == 0 { "simpan" } else { "kembar" }, date(t.node(i).mtime), t.path(i).display());
        }
    }
    if groups.len() > limit {
        let _ = writeln!(o, "... dan {} grup lagi (pakai -n)", groups.len() - limit);
    }
    let _ = writeln!(o, "{} grup, bisa hemat {}", groups.len(), human(groups.iter().map(|g| g.waste()).sum()));
    emit(&o);
    if groups.is_empty() || !a.apply {
        return hint(a, !groups.is_empty());
    }
    if groups.len() > limit {
        return Err(format!("hanya {limit} dari {} grup yang ditampilkan; pakai -n {} supaya semua terlihat sebelum --apply", groups.len(), groups.len()));
    }
    if !(a.yes || fsops::confirm("Pindahkan semua yang bertanda \"kembar\" ke Recycle Bin?")) {
        return Err("dibatalkan".into());
    }
    let (mut n, mut bytes) = (0u64, 0u64);
    for g in &groups {
        for &i in &g.files[1..] {
            let p = t.path(i);
            let r = if dupes::still_same(&t, g.files[0], i) { fsops::trash(&p) } else { Err("isi sudah berubah, dilewati".into()) };
            match r {
                Ok(()) => (n, bytes) = (n + 1, bytes + g.len),
                Err(e) => eprintln!("lewati {}: {e}", p.display()),
            }
        }
    }
    emit(&format!("{n} file ({}) dipindah ke Recycle Bin\n", human(bytes)));
    Ok(())
}

fn hint(a: &Args, any: bool) -> Result<(), String> {
    if any && !a.apply {
        emit("Ini simulasi, belum ada yang dihapus. Tambahkan --apply untuk menjalankan.\n");
    }
    Ok(())
}

fn track(a: &Args, limit: usize) -> Result<(), String> {
    let t = load(a)?;
    let file = track::file_for(&t.root).map_err(|e| e.to_string())?;
    let new = track::capture(&t, now());
    match track::Snapshot::load(&file) {
        None => emit("Snapshot pertama disimpan. Jalankan lagi nanti untuk melihat perubahannya.\n"),
        Some(old) => {
            let root = t.root.to_string_lossy().into_owned();
            let total = t.node(0).size as i64 - old.dirs.get(&root).copied().unwrap_or(0) as i64;
            let signed = |v: i64| format!("{}{}", if v < 0 { "-" } else { "+" }, human(v.unsigned_abs()));
            let hours = now().saturating_sub(old.time) / 3600;
            let mut o = format!("Sejak {} ({} hari {} jam lalu): total {}\n", date(old.time as u32), hours / 24, hours % 24, signed(total));
            let d = track::diff(&old, &new);
            for (p, v) in d.iter().take(limit) {
                let _ = writeln!(o, "  {:>9}  {p}", signed(*v));
            }
            if d.is_empty() {
                o.push_str("  tidak ada folder yang berubah lebih dari 1 MB\n");
            }
            emit(&o);
        }
    }
    new.save(&file).map_err(|e| format!("gagal menyimpan snapshot: {e}"))
}

fn clean(a: &Args) -> Result<(), String> {
    const BIN: &str = "bin";
    if let Some(x) = a.only.iter().find(|x| *x != BIN && !clean::RULES.iter().any(|r| r.id == *x)) {
        let ids: Vec<_> = clean::RULES.iter().map(|r| r.id).chain([BIN]).collect();
        return Err(format!("target tidak dikenal: {x} (pilihan: {})", ids.join(", ")));
    }
    let picked = |id: &str, default: bool| if a.only.is_empty() { default } else { a.only.iter().any(|x| x == id) };
    let th = a.threads.unwrap_or_else(threads);
    let mut o = String::new();
    let mut sum = 0;
    let mut row = |id: &str, on: bool, bytes: u64, n: u64, desc: &str| {
        sum += if on { bytes } else { 0 };
        let _ = writeln!(o, "  {} {id:<8} {:>8}  {n:>7} file  {desc}", if on { "[x]" } else { "[ ]" }, human(bytes));
    };
    for r in clean::RULES {
        let t = r.run(th, false);
        row(r.id, picked(r.id, r.default), t.bytes, t.files, r.desc);
    }
    let (bytes, n) = fsops::bin_info();
    row(BIN, picked(BIN, false), bytes, n, "Isi Recycle Bin semua drive");
    let _ = writeln!(o, "Terpilih: {}. Pilih sendiri dengan --only id,id", human(sum));
    emit(&o);
    if !a.apply {
        return hint(a, true);
    }
    if !(a.yes || fsops::confirm("Hapus PERMANEN semua yang bertanda [x]?")) {
        return Err("dibatalkan".into());
    }
    let mut tot = fsops::Tally::default();
    for r in clean::RULES.iter().filter(|r| picked(r.id, r.default)) {
        let t = r.run(th, true);
        tot.bytes += t.bytes;
        tot.files += t.files;
        tot.failed += t.failed;
    }
    if picked(BIN, false) && n > 0 {
        if fsops::empty_bin() {
            tot.bytes += bytes;
            tot.files += n;
        } else {
            tot.failed += n;
        }
    }
    emit(&format!("Selesai: {} dari {} file dihapus, {} dilewati (sedang dipakai / butuh admin)\n", human(tot.bytes), tot.files, tot.failed));
    Ok(())
}

fn dev(a: &Args) -> Result<(), String> {
    let t = load(a)?;
    let cutoff = now().saturating_sub(a.older.unwrap_or(30 * DAY));
    let (old, fresh): (Vec<_>, Vec<_>) = clean::artifacts(&t).into_iter().partition(|x| u64::from(x.used) <= cutoff);
    let size = |v: &[clean::Artifact]| human(v.iter().map(|x| t.node(x.node).size).sum());
    let mut o = String::new();
    for x in &old {
        let _ = writeln!(o, "{:>8}  {:<12}  proyek terakhir disentuh {}  {}", human(t.node(x.node).size), x.kind, date(x.used), t.path(x.node).display());
    }
    let _ = writeln!(o, "{} artefak lama, {}. ({} lagi, {}, dari proyek yang masih aktif; atur dengan --older)", old.len(), size(&old), fresh.len(), size(&fresh));
    emit(&o);
    if old.is_empty() || !a.apply {
        return hint(a, !old.is_empty());
    }
    if !(a.yes || fsops::confirm("Hapus PERMANEN semua folder di atas?")) {
        return Err("dibatalkan".into());
    }
    let mut freed = 0;
    for x in &old {
        let p = t.path(x.node);
        match clean::remove_artifact(&p) {
            Ok(()) => freed += t.node(x.node).size,
            Err(e) => eprintln!("gagal {}: {e}", p.display()),
        }
    }
    emit(&format!("Selesai: {} dibebaskan\n", human(freed)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Option<Args>, lexopt::Error> {
        parse(lexopt::Parser::from_iter(std::iter::once("diskmap").chain(s.split_whitespace())))
    }

    #[test]
    fn args() {
        let a = p("find D:\\x --min 5M --ext .MP4,zip -n 3").unwrap().unwrap();
        assert_eq!((a.cmd.as_deref(), a.min, a.limit), (Some("find"), Some(5 << 20), Some(3)));
        assert_eq!(a.exts, ["mp4", "zip"]);
        let a = p("./scan").unwrap().unwrap();
        assert!(a.cmd.is_none() && a.path.is_some());
        for bad in ["scan --apply", "clean D:\\", "--only temp", "find --min x", "scan a b", "dev --min 1M"] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }
}
