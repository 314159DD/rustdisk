// rustdisk-cli: Terminal-Oberfläche und Textausgabe.
mod engine;
use engine::*;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{self, ClearType};
use crossterm::{cursor, execute, queue};

fn tag_color(t: Tag) -> Color {
    match t {
        Tag::Worktree => Color::Red,
        Tag::Repo => Color::Cyan,
        Tag::None | Tag::Small => Color::Reset,
        _ => Color::Yellow,
    }
}


#[derive(PartialEq)]
enum Screen {
    Drives,
    Scanning,
    Browse,
    Hogs,
}

struct Confirm {
    path: PathBuf,
    size: u64,
    files: u64,
    tag: Tag,
    dirty: Option<usize>,
}

struct App {
    screen: Screen,
    drives: Vec<(String, u64, u64)>,
    drive_sel: usize,
    root_path: PathBuf,
    root: Option<Node>,
    hogs: Vec<Hog>,
    cwd: Vec<usize>,
    sel: usize,
    sel_stack: Vec<usize>,
    hog_sel: usize,
    hog_filter: u8,
    msg: String,
    confirm: Option<Confirm>,
    counters: Arc<Counters>,
    result: Arc<Mutex<Option<(Node, Vec<Hog>)>>>,
}

impl App {
    fn start_scan(&mut self, path: PathBuf) {
        self.root_path = path.clone();
        self.root = None;
        self.hogs.clear();
        self.cwd.clear();
        self.sel_stack.clear();
        self.sel = 0;
        self.hog_sel = 0;
        self.msg.clear();
        self.counters = Arc::new(Counters::default());
        self.result = Arc::new(Mutex::new(None));
        self.screen = Screen::Scanning;
        let (c, r) = (self.counters.clone(), self.result.clone());
        thread::spawn(move || {
            let out = run_scan(&path, &c);
            *r.lock().unwrap() = Some(out);
        });
    }

    fn visible_hogs(&self) -> Vec<usize> {
        self.hogs
            .iter()
            .enumerate()
            .filter(|(_, h)| match self.hog_filter {
                1 => h.tag == Tag::Worktree,
                2 => h.tag == Tag::Repo,
                3 => h.tag.is_junk(),
                _ => true,
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn ask_delete(&mut self, path: PathBuf, size: u64, files: u64, tag: Tag) {
        if tag == Tag::Small {
            self.msg = "Sammelzeile: geh in den Explorer (o), um einzelne kleine Dateien zu löschen.".into();
            return;
        }
        if path == self.root_path || protected(&path) {
            self.msg = "Geschützt: Laufwerk, Windows, Programme und Benutzerordner lösche ich nicht.".into();
            return;
        }
        let dirty = if tag == Tag::Worktree || tag == Tag::Repo { dirty_count(&path) } else { None };
        self.confirm = Some(Confirm { path, size, files, tag, dirty });
    }

    fn do_delete(&mut self, to_bin: bool) {
        let Some(c) = self.confirm.take() else { return };
        let gitdir = if c.tag == Tag::Worktree { main_gitdir(&c.path) } else { None };
        let errs = if to_bin {
            if recycle(&c.path) { 0 } else { 1 }
        } else {
            rm_all(&c.path)
        };
        if let Some(g) = gitdir {
            let _ = Command::new("git").arg(format!("--git-dir={}", g.display())).args(["worktree", "prune"]).output();
        }
        if errs > 0 {
            self.msg = format!("{} Einträge ließen sich nicht löschen (in Benutzung oder kein Zugriff). Mit r neu scannen.", errs);
            return;
        }
        if let Some(root) = self.root.as_mut() {
            if let Some(idx) = find_idx(root, &self.root_path, &c.path) {
                remove_at(root, &idx);
            }
        }
        self.hogs.retain(|h| !h.path.starts_with(&c.path));
        for h in self.hogs.iter_mut() {
            if c.path.starts_with(&h.path) {
                h.size = h.size.saturating_sub(c.size);
                h.files = h.files.saturating_sub(c.files);
            }
        }
        self.hogs.sort_by(|a, b| b.size.cmp(&a.size));
        // Auswahl und Position gültig halten.
        while !self.cwd.is_empty() && self.root.as_ref().map(|r| find_valid(r, &self.cwd)).unwrap_or(false) == false {
            self.cwd.pop();
            self.sel_stack.pop();
        }
        self.msg = format!(
            "Gelöscht: {} ({}){}",
            c.path.display(),
            human(c.size),
            if to_bin { ", liegt im Papierkorb. Platz wird erst beim Leeren frei." } else { "" }
        );
    }
}

fn find_valid(root: &Node, idx: &[usize]) -> bool {
    let mut n = root;
    for &i in idx {
        if i >= n.children.len() {
            return false;
        }
        n = &n.children[i];
    }
    n.is_dir
}

fn line(out: &mut impl Write, y: u16, text: &str, selected: bool, color: Color) -> io::Result<()> {
    queue!(out, cursor::MoveTo(0, y), terminal::Clear(ClearType::CurrentLine))?;
    if selected {
        queue!(out, SetAttribute(Attribute::Reverse))?;
    }
    if color != Color::Reset {
        queue!(out, SetForegroundColor(color))?;
    }
    queue!(out, Print(text), ResetColor, SetAttribute(Attribute::Reset))
}

fn draw(app: &mut App, out: &mut impl Write) -> io::Result<()> {
    let (w, h) = terminal::size()?;
    let (w, h) = (w as usize, h as usize);
    let body = h.saturating_sub(5).max(1);
    let mut y = 0u16;
    let put = |out: &mut dyn Write, text: String, sel: bool, col: Color, y: &mut u16| -> io::Result<()> {
        let mut o = out;
        line(&mut o, *y, &clip(&text, w.saturating_sub(1)), sel, col)?;
        *y += 1;
        Ok(())
    };

    let space = disk_space(&app.root_path)
        .map(|(t, f)| format!("frei {} von {}", human(f), human(t)))
        .unwrap_or_default();

    match app.screen {
        Screen::Drives => {
            put(out, " rustdisk   Laufwerk wählen".into(), false, Color::Cyan, &mut y)?;
            put(out, String::new(), false, Color::Reset, &mut y)?;
            for (i, (name, total, free)) in app.drives.iter().enumerate() {
                let used = total - free;
                let t = format!(
                    "  {}  [{}]  belegt {:>9} von {:>9}   frei {:>9}",
                    name,
                    bar(used, *total, 30),
                    human(used),
                    human(*total),
                    human(*free)
                );
                let col = if *total > 0 && (*free as f64 / *total as f64) < 0.05 { Color::Red } else { Color::Reset };
                put(out, t, i == app.drive_sel, col, &mut y)?;
            }
            put(out, String::new(), false, Color::Reset, &mut y)?;
            put(out, " Pfeile wählen   Enter scannen   q beenden".into(), false, Color::DarkGrey, &mut y)?;
        }
        Screen::Scanning => {
            put(out, format!(" rustdisk   scanne {}", app.root_path.display()), false, Color::Cyan, &mut y)?;
            put(out, String::new(), false, Color::Reset, &mut y)?;
            put(
                out,
                format!(
                    "  {} Dateien   {}   {} Ordner ohne Zugriff",
                    app.counters.files.load(Ordering::Relaxed),
                    human(app.counters.bytes.load(Ordering::Relaxed)),
                    app.counters.errors.load(Ordering::Relaxed)
                ),
                false,
                Color::Reset,
                &mut y,
            )?;
            put(out, String::new(), false, Color::Reset, &mut y)?;
            put(out, " q beenden".into(), false, Color::DarkGrey, &mut y)?;
        }
        Screen::Browse => {
            let root = app.root.as_ref().unwrap();
            let cur = node_at(root, &app.cwd);
            let cur_path = path_of(&app.root_path, root, &app.cwd);
            if app.sel >= cur.children.len() {
                app.sel = cur.children.len().saturating_sub(1);
            }
            put(out, format!(" rustdisk   {}   {}   {}", cur_path.display(), human(cur.size), space), false, Color::Cyan, &mut y)?;
            put(out, "      Größe    Anteil                    Dateien  Name".into(), false, Color::DarkGrey, &mut y)?;
            let start = if app.sel >= body { app.sel + 1 - body } else { 0 };
            for (i, ch) in cur.children.iter().enumerate().skip(start).take(body) {
                let pct = if cur.size == 0 { 0.0 } else { ch.size as f64 * 100.0 / cur.size as f64 };
                let tag = if ch.tag.label().is_empty() { String::new() } else { format!("  [{}]", ch.tag.label()) };
                let t = format!(
                    " {:>10}  {:>5.1}%  {}  {:>9}  {}{}{}",
                    human(ch.size),
                    pct,
                    bar(ch.size, cur.size, 16),
                    ch.files,
                    ch.name,
                    if ch.is_dir { "\\" } else { "" },
                    tag
                );
                put(out, t, i == app.sel, tag_color(ch.tag), &mut y)?;
            }
            while (y as usize) < h.saturating_sub(3) {
                put(out, String::new(), false, Color::Reset, &mut y)?;
            }
            put(out, format!(" {}", app.msg), false, Color::Green, &mut y)?;
            put(out, " Enter rein   Backspace raus   d löschen   o Explorer   Tab Fresser-Liste   r neu scannen   l Laufwerke   q Ende".into(), false, Color::DarkGrey, &mut y)?;
        }
        Screen::Hogs => {
            let vis = app.visible_hogs();
            if app.hog_sel >= vis.len() {
                app.hog_sel = vis.len().saturating_sub(1);
            }
            let sum = |f: &dyn Fn(&Hog) -> bool| -> (usize, u64) {
                app.hogs.iter().filter(|h| f(h)).fold((0, 0), |a, h| (a.0 + 1, a.1 + h.size))
            };
            let (wn, ws) = sum(&|h| h.tag == Tag::Worktree);
            let (jn, js) = sum(&|h| h.tag.is_junk());
            let filter = ["Alle", "nur Worktrees", "nur Projekte", "nur Build-Müll"][app.hog_filter as usize];
            put(out, format!(" rustdisk   Fresser in {}   {}", app.root_path.display(), space), false, Color::Cyan, &mut y)?;
            put(
                out,
                format!("  Worktrees: {} mit {}   Build-Müll: {} Ordner mit {}   Filter: {}", wn, human(ws), jn, human(js), filter),
                false,
                Color::Yellow,
                &mut y,
            )?;
            let start = if app.hog_sel >= body { app.hog_sel + 1 - body } else { 0 };
            for (row, &hi) in vis.iter().enumerate().skip(start).take(body) {
                let hg = &app.hogs[hi];
                let t = format!(" {:>10}  {:>9} Dateien  {:<13} {}", human(hg.size), hg.files, hg.tag.label(), hg.path.display());
                put(out, t, row == app.hog_sel, tag_color(hg.tag), &mut y)?;
            }
            while (y as usize) < h.saturating_sub(3) {
                put(out, String::new(), false, Color::Reset, &mut y)?;
            }
            put(out, format!(" {}", app.msg), false, Color::Green, &mut y)?;
            put(out, " Enter hinspringen   d löschen   f Filter   o Explorer   Tab Ordneransicht   q Ende".into(), false, Color::DarkGrey, &mut y)?;
        }
    }

    if let Some(c) = &app.confirm {
        let y0 = h.saturating_sub(3) as u16;
        let extra = match (c.tag, c.dirty) {
            (Tag::Worktree, Some(0)) => "  Worktree ist sauber, Commits bleiben im Hauptrepo.".to_string(),
            (Tag::Worktree, Some(n)) => format!("  ACHTUNG: {} nicht committete Änderungen gehen verloren.", n),
            (Tag::Repo, Some(n)) if n > 0 => format!("  ACHTUNG: ganzes Projekt, {} nicht committete Änderungen.", n),
            (Tag::Repo, _) => "  ACHTUNG: ganzes Projekt samt Git-Verlauf.".to_string(),
            _ => String::new(),
        };
        line(out, y0, &clip(&format!(" LÖSCHEN? {}   {}   {} Dateien{}", c.path.display(), human(c.size), c.files, extra), w.saturating_sub(1)), false, Color::Red)?;
        line(out, y0 + 1, " j endgültig löschen   p in den Papierkorb   jede andere Taste: abbrechen", true, Color::Red)?;
    }
    queue!(out, terminal::Clear(ClearType::FromCursorDown))?;
    out.flush()
}

fn key(app: &mut App, code: KeyCode, out: &mut impl Write) -> io::Result<bool> {
    if app.confirm.is_some() {
        match code {
            KeyCode::Char('j') | KeyCode::Char('J') | KeyCode::Char('p') | KeyCode::Char('P') => {
                let bin = matches!(code, KeyCode::Char('p') | KeyCode::Char('P'));
                let h = terminal::size()?.1;
                line(out, h.saturating_sub(2), " Lösche, bitte warten …", true, Color::Red)?;
                out.flush()?;
                app.do_delete(bin);
            }
            _ => {
                app.confirm = None;
                app.msg = "Abgebrochen.".into();
            }
        }
        return Ok(true);
    }
    if matches!(code, KeyCode::Char('q') | KeyCode::Esc) {
        return Ok(false);
    }
    match app.screen {
        Screen::Drives => match code {
            KeyCode::Up | KeyCode::Char('k') => app.drive_sel = app.drive_sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => app.drive_sel = (app.drive_sel + 1).min(app.drives.len().saturating_sub(1)),
            KeyCode::Enter | KeyCode::Right => {
                if let Some(d) = app.drives.get(app.drive_sel) {
                    let p = PathBuf::from(&d.0);
                    app.start_scan(p);
                }
            }
            _ => {}
        },
        Screen::Scanning => {}
        Screen::Browse => {
            let root = app.root.as_ref().unwrap();
            let cur = node_at(root, &app.cwd);
            let n = cur.children.len();
            let page = (terminal::size()?.1 as usize).saturating_sub(5).max(1);
            match code {
                KeyCode::Up | KeyCode::Char('k') => app.sel = app.sel.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => app.sel = (app.sel + 1).min(n.saturating_sub(1)),
                KeyCode::PageUp => app.sel = app.sel.saturating_sub(page),
                KeyCode::PageDown => app.sel = (app.sel + page).min(n.saturating_sub(1)),
                KeyCode::Home => app.sel = 0,
                KeyCode::End => app.sel = n.saturating_sub(1),
                KeyCode::Enter | KeyCode::Right => {
                    if let Some(ch) = cur.children.get(app.sel) {
                        if ch.is_dir && !ch.children.is_empty() {
                            app.cwd.push(app.sel);
                            app.sel_stack.push(app.sel);
                            app.sel = 0;
                            app.msg.clear();
                        }
                    }
                }
                KeyCode::Backspace | KeyCode::Left => {
                    if app.cwd.pop().is_some() {
                        app.sel = app.sel_stack.pop().unwrap_or(0);
                        app.msg.clear();
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    if let Some(ch) = cur.children.get(app.sel) {
                        let mut idx = app.cwd.clone();
                        idx.push(app.sel);
                        let (p, s, f, t) = (path_of(&app.root_path, root, &idx), ch.size, ch.files, ch.tag);
                        app.ask_delete(p, s, f, t);
                    }
                }
                KeyCode::Char('o') => {
                    let _ = Command::new("explorer").arg(path_of(&app.root_path, root, &app.cwd)).spawn();
                }
                KeyCode::Tab => app.screen = Screen::Hogs,
                KeyCode::Char('r') => {
                    let p = app.root_path.clone();
                    app.start_scan(p);
                }
                KeyCode::Char('l') => {
                    app.drives = drives();
                    app.screen = Screen::Drives;
                }
                _ => {}
            }
        }
        Screen::Hogs => {
            let vis = app.visible_hogs();
            let n = vis.len();
            let page = (terminal::size()?.1 as usize).saturating_sub(5).max(1);
            match code {
                KeyCode::Up | KeyCode::Char('k') => app.hog_sel = app.hog_sel.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => app.hog_sel = (app.hog_sel + 1).min(n.saturating_sub(1)),
                KeyCode::PageUp => app.hog_sel = app.hog_sel.saturating_sub(page),
                KeyCode::PageDown => app.hog_sel = (app.hog_sel + page).min(n.saturating_sub(1)),
                KeyCode::Char('f') => {
                    app.hog_filter = (app.hog_filter + 1) % 4;
                    app.hog_sel = 0;
                }
                KeyCode::Tab | KeyCode::Backspace => app.screen = Screen::Browse,
                KeyCode::Enter => {
                    if let Some(&hi) = vis.get(app.hog_sel) {
                        let target = app.hogs[hi].path.clone();
                        let root = app.root.as_ref().unwrap();
                        if let Some(mut idx) = find_idx(root, &app.root_path, &target) {
                            let last = idx.pop().unwrap_or(0);
                            app.sel_stack = idx.clone();
                            app.cwd = idx;
                            app.sel = last;
                            app.screen = Screen::Browse;
                        }
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    if let Some(&hi) = vis.get(app.hog_sel) {
                        let hg = &app.hogs[hi];
                        let (p, s, f, t) = (hg.path.clone(), hg.size, hg.files, hg.tag);
                        app.ask_delete(p, s, f, t);
                    }
                }
                KeyCode::Char('o') => {
                    if let Some(&hi) = vis.get(app.hog_sel) {
                        let _ = Command::new("explorer").arg(&app.hogs[hi].path).spawn();
                    }
                }
                _ => {}
            }
        }
    }
    Ok(true)
}

fn ui(start: Option<PathBuf>) -> io::Result<()> {
    let mut app = App {
        screen: Screen::Drives,
        drives: drives(),
        drive_sel: 0,
        root_path: PathBuf::new(),
        root: None,
        hogs: Vec::new(),
        cwd: Vec::new(),
        sel: 0,
        sel_stack: Vec::new(),
        hog_sel: 0,
        hog_filter: 0,
        msg: String::new(),
        confirm: None,
        counters: Arc::new(Counters::default()),
        result: Arc::new(Mutex::new(None)),
    };
    if let Some(p) = start {
        app.start_scan(p);
    }
    let mut out = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(out, terminal::EnterAlternateScreen, cursor::Hide)?;
    let res = (|| -> io::Result<()> {
        loop {
            if app.screen == Screen::Scanning {
                let done = app.result.lock().unwrap().take();
                if let Some((node, hogs)) = done {
                    let errs = app.counters.errors.load(Ordering::Relaxed);
                    app.msg = format!("{} Dateien, {}. {} Ordner ohne Zugriff.", node.files, human(node.size), errs);
                    app.root = Some(node);
                    app.hogs = hogs;
                    app.screen = Screen::Browse;
                }
            }
            draw(&mut app, &mut out)?;
            if event::poll(Duration::from_millis(120))? {
                if let Event::Key(k) = event::read()? {
                    if k.kind == KeyEventKind::Press && !key(&mut app, k.code, &mut out)? {
                        return Ok(());
                    }
                }
            }
        }
    })();
    execute!(out, terminal::LeaveAlternateScreen, cursor::Show)?;
    terminal::disable_raw_mode()?;
    res
}

/// Ohne Oberfläche: Übersicht als Text, für Skripte und Agenten.
fn list(path: &Path, top: usize) {
    let c = Counters::default();
    let t0 = std::time::Instant::now();
    let (root, hogs) = run_scan(path, &c);
    println!("{}  {}  {} Dateien  ({:.1} s, {} Ordner ohne Zugriff)", path.display(), human(root.size), root.files, t0.elapsed().as_secs_f64(), c.errors.load(Ordering::Relaxed));
    println!("\nGrößte Einträge:");
    for ch in root.children.iter().take(top) {
        println!("  {:>10}  {}{}", human(ch.size), ch.name, if ch.is_dir { "\\" } else { "" });
    }
    println!("\nFresser (Projekte, Worktrees, Build-Ordner):");
    for h in hogs.iter().take(top) {
        println!("  {:>10}  {:<13} {}", human(h.size), h.tag.label(), h.path.display());
    }
    let wt: u64 = hogs.iter().filter(|h| h.tag == Tag::Worktree).map(|h| h.size).sum();
    let junk: u64 = hogs.iter().filter(|h| h.tag.is_junk()).map(|h| h.size).sum();
    println!("\nWorktrees zusammen: {}   Build-Müll zusammen: {}", human(wt), human(junk));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("--help") | Some("-h") => {
            println!("rustdisk              Laufwerk wählen, dann durchklicken");
            println!("rustdisk <Pfad>       direkt diesen Ordner oder dieses Laufwerk scannen");
            println!("rustdisk --list <Pfad> [Anzahl]   Übersicht als Text, ohne Oberfläche");
        }
        Some("--list") => {
            let p = args.get(1).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
            let top = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(25);
            let p = fs::canonicalize(&p).map(strip_verbatim).unwrap_or(p);
            list(&p, top);
        }
        other => {
            let start = other.map(|s| {
                let p = PathBuf::from(s);
                fs::canonicalize(&p).map(strip_verbatim).unwrap_or(p)
            });
            if let Err(e) = ui(start) {
                eprintln!("Fehler: {e}");
            }
        }
    }
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}
