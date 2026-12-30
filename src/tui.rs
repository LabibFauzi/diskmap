//! Penjelajah disk interaktif.

use crate::disks::{Volume, volumes};
use crate::scan::{CLOUD, LINK, Progress, Tree, scan};
use crate::util::{bar, date, human, pct, threads};
use crate::{fsops, report};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Block, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const LIST_MAX: usize = 1000;

#[derive(Clone, Copy, PartialEq)]
enum View {
    Drives,
    Dir(u32),
    TopFiles,
    Hotspots,
    Kinds,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Size,
    Files,
    Date,
    Name,
}

struct Job {
    root: PathBuf,
    prog: Arc<Progress>,
    start: Instant,
    handle: JoinHandle<io::Result<Tree>>,
}

struct App {
    drives: Vec<Volume>,
    tree: Option<Tree>,
    view: View,
    /// Folder terakhir, untuk kembali dari tampilan daftar.
    dir: u32,
    rows: Vec<u32>,
    table: TableState,
    sort: Sort,
    marks: BTreeSet<u32>,
    confirm: Option<Vec<u32>>,
    /// Penghapusan yang sudah disetujui, dikerjakan setelah layar digambar.
    deleting: Option<Vec<u32>>,
    job: Option<Job>,
    msg: String,
    quit: bool,
}

pub fn run(root: Option<PathBuf>) -> io::Result<()> {
    let mut app = App::new();
    if let Some(r) = root {
        app.start(r);
    }
    let mut term = ratatui::try_init()?;
    let res = (|| {
        while !app.quit {
            // Harus sebelum draw: setelah scan selesai kita tidur sampai ada input,
            // jadi hasilnya sudah harus tergambar.
            app.poll_job();
            term.draw(|f| app.draw(f))?;
            if let Some(v) = app.deleting.take() {
                app.delete(v);
                continue;
            }
            // Saat tidak ada scan, tidur sampai ada input: 0% CPU.
            let wait = if app.job.is_some() { Duration::from_millis(80) } else { Duration::from_secs(3600) };
            if event::poll(wait)?
                && let Event::Key(k) = event::read()?
                && k.kind != KeyEventKind::Release
            {
                app.key(k);
            }
        }
        Ok(())
    })();
    ratatui::restore();
    res
}

impl App {
    fn new() -> Self {
        Self {
            drives: volumes(),
            tree: None,
            view: View::Drives,
            dir: 0,
            rows: Vec::new(),
            table: TableState::default().with_selected(0),
            sort: Sort::Size,
            marks: BTreeSet::new(),
            confirm: None,
            deleting: None,
            job: None,
            msg: String::new(),
            quit: false,
        }
    }

    fn start(&mut self, root: PathBuf) {
        self.msg.clear();
        let prog = Arc::new(Progress::default());
        let (p, r) = (prog.clone(), root.clone());
        let handle = std::thread::spawn(move || scan(&r, threads(), &p));
        self.job = Some(Job { root, prog, start: Instant::now(), handle });
    }

    fn poll_job(&mut self) {
        if !self.job.as_ref().is_some_and(|j| j.handle.is_finished()) {
            return;
        }
        let j = self.job.take().unwrap();
        match j.handle.join() {
            Ok(Ok(t)) => {
                self.msg = format!("{} file dalam {:.2} detik", t.node(0).files, j.start.elapsed().as_secs_f32());
                if !t.errors.is_empty() {
                    self.msg += &format!(", {} folder tidak terbaca (coba jalankan sebagai admin)", t.errors.len());
                }
                self.marks.clear();
                self.tree = Some(t);
                self.show(View::Dir(0), None);
            }
            Ok(Err(e)) => self.msg = format!("{}: {e}", j.root.display()),
            Err(_) => self.msg = "scan gagal".into(),
        }
    }

    fn show(&mut self, v: View, select: Option<u32>) {
        self.view = v;
        if let View::Dir(d) = v {
            self.dir = d;
        }
        self.refresh();
        let at = select.and_then(|s| self.rows.iter().position(|&r| r == s)).unwrap_or(0);
        self.table = TableState::default().with_selected(at);
    }

    fn refresh(&mut self) {
        let Some(t) = &self.tree else { return };
        self.rows = match self.view {
            View::Dir(d) => {
                let mut v: Vec<u32> = t.children(d).collect();
                match self.sort {
                    Sort::Size => v.sort_by_key(|&i| (Reverse(t.node(i).size), i)),
                    Sort::Files => v.sort_by_key(|&i| (Reverse(t.node(i).files), i)),
                    Sort::Date => v.sort_by_key(|&i| (Reverse(t.node(i).mtime), i)),
                    Sort::Name => v.sort_by_cached_key(|&i| t.name(i).to_string_lossy().to_lowercase()),
                }
                v
            }
            View::TopFiles => report::top_files(t, LIST_MAX),
            View::Hotspots => report::hotspots(t, LIST_MAX),
            View::Drives | View::Kinds => Vec::new(),
        };
    }

    fn len(&self) -> usize {
        if self.view == View::Drives { self.drives.len() } else { self.rows.len() }
    }

    fn current(&self) -> Option<u32> {
        self.rows.get(self.table.selected()?).copied()
    }

    fn step(&mut self, by: isize) {
        let n = self.len() as isize;
        if n > 0 {
            let at = self.table.selected().unwrap_or(0) as isize;
            self.table.select(Some((at + by).clamp(0, n - 1) as usize));
        }
    }

    fn key(&mut self, k: KeyEvent) {
        let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(j) = &self.job {
            if ctrl_c || matches!(k.code, KeyCode::Esc | KeyCode::Char('q')) {
                j.prog.cancel.store(true, Relaxed);
                self.quit = ctrl_c;
            }
            return;
        }
        if ctrl_c {
            self.quit = true;
            return;
        }
        if let Some(v) = self.confirm.take() {
            if matches!(k.code, KeyCode::Char('y' | 'Y')) {
                self.deleting = Some(v);
            } else {
                self.msg = "batal menghapus".into();
            }
            return;
        }
        self.msg.clear();
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::PageUp => self.step(-15),
            KeyCode::PageDown => self.step(15),
            KeyCode::Home => self.step(isize::MIN / 2),
            KeyCode::End => self.step(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open(),
            KeyCode::Left | KeyCode::Backspace | KeyCode::Esc | KeyCode::Char('h') => self.back(),
            _ if self.tree.is_none() || self.view == View::Drives => {}
            KeyCode::Char('s') => {
                self.sort = match self.sort {
                    Sort::Size => Sort::Files,
                    Sort::Files => Sort::Date,
                    Sort::Date => Sort::Name,
                    Sort::Name => Sort::Size,
                };
                self.show(self.view, self.current());
            }
            KeyCode::Char('t') => self.show(View::TopFiles, None),
            KeyCode::Char('b') => self.show(View::Hotspots, None),
            KeyCode::Char('y') => self.show(View::Kinds, None),
            KeyCode::Char('r') => {
                let root = self.tree.as_ref().unwrap().root.clone();
                self.start(root);
            }
            KeyCode::Char(' ') => {
                if let Some(i) = self.current() {
                    if !self.marks.remove(&i) {
                        self.marks.insert(i);
                    }
                    self.step(1);
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => self.ask_delete(),
            KeyCode::Char('o') => {
                if let Some(i) = self.current() {
                    let p = self.tree.as_ref().unwrap().path(i);
                    if let Err(e) = fsops::reveal(&p) {
                        self.msg = format!("gagal membuka Explorer: {e}");
                    }
                }
            }
            _ => {}
        }
    }

    fn open(&mut self) {
        if self.view == View::Drives {
            if let Some(v) = self.table.selected().and_then(|i| self.drives.get(i)) {
                self.start(PathBuf::from(&v.root));
            }
            return;
        }
        let (Some(i), Some(t)) = (self.current(), &self.tree) else { return };
        if t.node(i).flags & LINK != 0 {
            self.msg = "link/junction tidak diikuti".into();
        } else if t.node(i).is_dir() {
            self.show(View::Dir(i), None);
        } else if !matches!(self.view, View::Dir(_)) {
            // Dari daftar file: lompat ke folder tempatnya.
            self.show(View::Dir(t.node(i).parent), Some(i));
        }
    }

    fn back(&mut self) {
        match self.view {
            View::Drives => self.quit = true,
            View::Dir(0) => {
                self.drives = volumes();
                self.show(View::Drives, None);
            }
            View::Dir(d) => {
                let p = self.tree.as_ref().unwrap().node(d).parent;
                self.show(View::Dir(p), Some(d));
            }
            _ => self.show(View::Dir(self.dir), None),
        }
    }

    fn ask_delete(&mut self) {
        let t = self.tree.as_ref().unwrap();
        let mut v: Vec<u32> = if self.marks.is_empty() { self.current().into_iter().collect() } else { self.marks.iter().copied().collect() };
        // Buang item yang induknya juga ikut dipilih.
        let set: BTreeSet<u32> = v.iter().copied().collect();
        v.retain(|&i| {
            let mut p = i;
            while p != 0 {
                p = t.node(p).parent;
                if set.contains(&p) {
                    return false;
                }
            }
            true
        });
        if let Some((p, why)) = v.iter().map(|&i| t.path(i)).find_map(|p| fsops::protected(&p).map(|w| (p, w))) {
            self.msg = format!("ditolak, {}: {why}", p.display());
        } else if !v.is_empty() {
            self.confirm = Some(v);
        }
    }

    fn delete(&mut self, v: Vec<u32>) {
        let t = self.tree.as_mut().unwrap();
        let (mut ok, mut bytes, mut err) = (0, 0, None);
        for i in v {
            let p = t.path(i);
            match fsops::trash(&p) {
                Ok(()) => {
                    ok += 1;
                    bytes += t.node(i).size;
                    t.remove(i);
                    self.marks.remove(&i);
                }
                Err(e) => err = Some(format!("{}: {e}", p.display())),
            }
        }
        self.marks.retain(|&m| t.node(m).flags & crate::scan::GONE == 0);
        self.msg = format!("{ok} item ({}) dipindah ke Recycle Bin", human(bytes));
        if let Some(e) = err {
            self.msg += &format!(" | GAGAL {e}");
        }
        self.refresh();
        self.step(0);
    }

    fn draw(&mut self, f: &mut Frame) {
        let [head, body, msg, foot] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(1), Constraint::Length(1)]).areas(f.area());
        f.render_widget(Paragraph::new(self.title()).bold().fg(Color::Black).bg(Color::Cyan), head);
        if self.job.is_some() {
            self.draw_scan(f, body);
        } else {
            match self.view {
                View::Drives => self.draw_drives(f, body),
                View::Kinds => self.draw_kinds(f, body),
                _ => self.draw_rows(f, body),
            }
        }
        f.render_widget(Paragraph::new(self.msg.as_str()).fg(Color::Yellow), msg);
        let help = if self.job.is_some() {
            "Esc batal"
        } else if self.view == View::Drives {
            "↑↓ pilih  Enter scan  q keluar"
        } else {
            "⏎ buka  ← balik  Spasi tandai  d hapus  t file besar  b folder boros  y jenis  s urut  o Explorer  r ulang  q keluar"
        };
        f.render_widget(Paragraph::new(help).dim(), foot);
        if let Some(v) = &self.confirm {
            self.draw_confirm(f, v);
        }
        if self.deleting.is_some() {
            popup(f, " Menghapus ", vec![Line::from("Memindahkan ke Recycle Bin...")]);
        }
    }

    fn title(&self) -> String {
        if let Some(j) = &self.job {
            return format!(" diskmap | memindai {}", j.root.display());
        }
        let Some(t) = self.tree.as_ref().filter(|_| self.view != View::Drives) else { return " diskmap | pilih drive".into() };
        let marked = if self.marks.is_empty() {
            String::new()
        } else {
            format!(" | {} ditandai ({})", self.marks.len(), human(self.marks.iter().map(|&i| t.node(i).size).sum()))
        };
        match self.view {
            View::Dir(d) => format!(" {} | {} | {} file{marked}", t.path(d).display(), human(t.node(d).size), t.node(d).files),
            View::TopFiles => format!(" File terbesar di {}{marked}", t.root.display()),
            View::Hotspots => format!(" Folder paling boros di {}{marked}", t.root.display()),
            _ => format!(" Jenis file di {}", t.root.display()),
        }
    }

    fn draw_scan(&self, f: &mut Frame, area: Rect) {
        let j = self.job.as_ref().unwrap();
        let s = j.start.elapsed().as_secs_f32();
        let files = j.prog.files.load(Relaxed);
        let text = vec![
            Line::from(""),
            Line::from(format!("{files} file   {}", human(j.prog.bytes.load(Relaxed)))).bold(),
            Line::from(format!("{s:.1} detik   {:.0} file/detik", files as f32 / s.max(0.01))).dim(),
        ];
        f.render_widget(Paragraph::new(text).alignment(Alignment::Center), area);
    }

    fn draw_drives(&mut self, f: &mut Frame, area: Rect) {
        let rows = self.drives.iter().map(|v| {
            let used = v.total - v.free;
            let p = pct(used, v.total).round();
            let c = if p >= 95.0 { Color::Red } else if p >= 85.0 { Color::Yellow } else { Color::Green };
            Row::new([
                Cell::from(v.root.clone()).bold(),
                Cell::from(bar(used, v.total, 24)).fg(c),
                Cell::from(format!("{p:.0}%")),
                Cell::from(format!("{} / {}", human(used), human(v.total))),
                Cell::from(format!("sisa {}", human(v.free))),
                Cell::from(format!("{} {} {}", v.fs, v.kind, v.label)),
            ])
        });
        let w = [4, 24, 4, 20, 13, 30].map(Constraint::Length);
        f.render_stateful_widget(table(Table::new(rows, w)), area, &mut self.table);
    }

    fn draw_kinds(&self, f: &mut Frame, area: Rect) {
        let t = self.tree.as_ref().unwrap();
        let total = t.node(0).size;
        let [a, b] = Layout::horizontal([Constraint::Percentage(50); 2]).areas(area);
        let table = |title: &'static str, v: Vec<(String, u64, u32)>| {
            let rows = v.into_iter().take(area.height as usize).map(move |(k, s, n)| {
                Row::new([format!("{:>8}", human(s)), bar(s, total, 12), if k.is_empty() { "(tanpa ekstensi)".into() } else { k }, format!("{n} file")])
            });
            let w = [Constraint::Length(8), Constraint::Length(12), Constraint::Min(8), Constraint::Length(13)];
            Table::new(rows, w).block(Block::bordered().title(title))
        };
        let kinds = report::by_kind(t).into_iter().map(|(k, s, n)| (k.to_string(), s, n)).collect();
        f.render_widget(table(" Kategori ", kinds), a);
        f.render_widget(table(" Ekstensi ", report::by_ext(t)), b);
    }

    fn draw_rows(&mut self, f: &mut Frame, area: Rect) {
        let t = self.tree.as_ref().unwrap();
        let (total, full) = match self.view {
            View::Dir(d) => (t.node(d).size, false),
            _ => (t.node(0).size, true),
        };
        // Hanya bangun baris yang terlihat; folder berisi 100 ribu file tetap mulus.
        let h = area.height.saturating_sub(1).max(1) as usize;
        let sel = self.table.selected().unwrap_or(0);
        let off = self.table.offset().min(sel).max((sel + 1).saturating_sub(h));
        *self.table.offset_mut() = off;
        let rows = self.rows.iter().skip(off).take(h).map(|&i| {
            let n = t.node(i);
            let mut name = if full { t.path(i).display().to_string() } else { t.name(i).to_string_lossy().into_owned() };
            if n.flags & LINK != 0 {
                name += " -> (link)";
            } else if n.is_dir() {
                name += "\\";
            }
            if n.flags & CLOUD != 0 {
                name += " (cloud)";
            }
            let mark = self.marks.contains(&i);
            let style = if mark {
                Style::new().fg(Color::Red)
            } else if n.is_dir() {
                Style::new().fg(Color::Cyan)
            } else {
                Style::new()
            };
            Row::new([
                Cell::from(if mark { "*" } else { " " }),
                Cell::from(format!("{:>8}", human(n.size))),
                Cell::from(bar(n.size, total, 14)),
                Cell::from(format!("{:>5.1}%", pct(n.size, total))),
                Cell::from(format!("{:>8}", if n.is_dir() { n.files.to_string() } else { String::new() })),
                Cell::from(date(n.mtime)),
                Cell::from(name),
            ])
            .style(style)
        });
        let w = [1, 8, 14, 6, 8, 10].map(Constraint::Length).into_iter().chain([Constraint::Min(10)]);
        let on = |s: Sort, l: &str| if !full && self.sort == s { format!("{l}▼") } else { l.to_string() };
        let head = Row::new([
            String::new(), on(Sort::Size, " Ukuran"), String::new(), String::new(), on(Sort::Files, "   File"), on(Sort::Date, "Diubah"), on(Sort::Name, "Nama"),
        ])
        .add_modifier(Modifier::DIM);
        let mut st = TableState::default().with_selected(sel - off);
        f.render_stateful_widget(table(Table::new(rows, w).header(head)), area, &mut st);
        if self.rows.is_empty() {
            f.render_widget(Paragraph::new("\n\n(kosong)").alignment(Alignment::Center).dim(), area);
        }
    }

    fn draw_confirm(&self, f: &mut Frame, v: &[u32]) {
        let t = self.tree.as_ref().unwrap();
        let mut text: Vec<Line> = v.iter().take(8).map(|&i| Line::from(format!("{:>8}  {}", human(t.node(i).size), t.path(i).display()))).collect();
        if v.len() > 8 {
            text.push(Line::from(format!("... dan {} lagi", v.len() - 8)));
        }
        let sum: u64 = v.iter().map(|&i| t.node(i).size).sum();
        text.push(Line::from(""));
        text.push(Line::from(format!("Pindahkan {} item ({}) ke Recycle Bin?  y = ya, tombol lain = batal", v.len(), human(sum))).bold());
        popup(f, " Hapus ", text);
    }
}

fn table<'a>(t: Table<'a>) -> Table<'a> {
    t.row_highlight_style(Style::new().add_modifier(Modifier::REVERSED)).column_spacing(1)
}

fn popup(f: &mut Frame, title: &str, text: Vec<Line>) {
    let a = f.area();
    let w = a.width.saturating_sub(6).min(100);
    let h = (text.len() as u16 + 4).min(a.height);
    let r = Rect::new((a.width - w) / 2, (a.height - h) / 2, w, h);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(Block::bordered().title(title.to_string()).fg(Color::Red)), r);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use ratatui::{Terminal, backend::TestBackend};

    fn screen(app: &mut App) -> String {
        let mut t = Terminal::new(TestBackend::new(120, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        t.backend().to_string()
    }
    fn press(app: &mut App, keys: &str) {
        for c in keys.chars() {
            let code = match c {
                '>' => KeyCode::Enter,
                '<' => KeyCode::Left,
                'v' => KeyCode::Down,
                c => KeyCode::Char(c),
            };
            app.key(KeyEvent::new(code, KeyModifiers::NONE));
        }
    }
    fn load(d: &TestDir) -> App {
        let mut a = App::new();
        a.start(d.path().into());
        while a.job.is_some() {
            a.poll_job();
            std::thread::sleep(Duration::from_millis(5));
        }
        a
    }

    #[test]
    fn navigation_and_views() {
        let d = TestDir::new("tui");
        d.file("besar/dalam/film.mp4", 500_000);
        d.file("kecil.txt", 10);
        let mut a = load(&d);
        let s = screen(&mut a);
        assert!(s.contains("Ukuran▼") && s.contains("q keluar") && s.contains("besar\\") && s.contains("kecil.txt") && s.contains("100.0%"), "{s}");
        press(&mut a, ">>");
        assert!(screen(&mut a).contains("film.mp4"));
        press(&mut a, "<<v");
        assert_eq!(a.current().map(|i| a.tree.as_ref().unwrap().name(i).to_owned()), Some("kecil.txt".into()));
        press(&mut a, "t>");
        assert!(matches!(a.view, View::Dir(x) if x != 0), "Enter di daftar file lompat ke foldernya");
        press(&mut a, "y");
        assert!(screen(&mut a).contains("Video"));
        press(&mut a, "bsss");
        screen(&mut a);
        press(&mut a, "<<<<");
        assert!(a.view == View::Drives && !a.quit);
        assert!(screen(&mut a).contains("sisa"));
    }

    #[test]
    fn delete_needs_confirmation_and_dedups_nested_marks() {
        let d = TestDir::new("tuidel");
        d.file("a/b.bin", 9000);
        let mut a = load(&d);
        press(&mut a, " >");
        press(&mut a, " d");
        assert_eq!(a.confirm.as_ref().map(Vec::len), Some(1));
        assert!(screen(&mut a).contains("Recycle Bin?"));
        press(&mut a, "n");
        assert!(a.confirm.is_none() && a.deleting.is_none());
        assert!(d.path().join("a/b.bin").exists());
    }

    #[test]
    fn huge_folder_scrolls() {
        let d = TestDir::new("tuiscroll");
        (0..200).for_each(|i| drop(d.file(&format!("f{i:03}"), 1)));
        let mut a = load(&d);
        press(&mut a, "sss");
        a.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert!(screen(&mut a).contains("f199"));
        a.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert!(screen(&mut a).contains("f000"));
    }
}
