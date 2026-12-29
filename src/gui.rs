// rustdisk: Fenster-Oberfläche. Reines Win32 und GDI, kein Netzwerk, keine Telemetrie.
#![windows_subsystem = "windows"]

mod engine;
mod shell;
use engine::*;

/// Text mit Platzhaltern in der Sprache der Oberfläche.
macro_rules! tf {
    ($de:literal, $en:literal $(, $a:expr)* $(,)?) => {
        if en() { format!($en $(, $a)*) } else { format!($de $(, $a)*) }
    };
}

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use rayon::prelude::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// Farben wie bei Dusk.
const PAPER: u32 = 0x0B0D12;
const SURF: u32 = 0x1A1E27;
const SURF2: u32 = 0x232836;
const LINE: u32 = 0x262B38;
const INK: u32 = 0xEEF0F4;
const SOFT: u32 = 0xB4BAC6;
const MUTED: u32 = 0x8E95A3;
const GLOW: u32 = 0x8FA2FF;
const BRAND: u32 = 0x2B3A8C;
const WARN: u32 = 0xF0B26B;
const RED: u32 = 0xF07A7A;
const REDBG: u32 = 0x7A2B2B;
const GREEN: u32 = 0x7ED4A0;

fn rgb(c: u32) -> COLORREF {
    ((c >> 16) & 0xFF) | (c & 0xFF00) | ((c & 0xFF) << 16)
}

fn w16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn tag_color(t: Tag) -> u32 {
    match t {
        Tag::Worktree => RED,
        Tag::Repo => GLOW,
        Tag::None | Tag::Small => SOFT,
        _ => WARN,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Folders,
    Worktrees,
    Junk,
}

#[derive(Clone, PartialEq)]
enum Act {
    Drive(usize),
    Tab(Tab),
    Row(Vec<usize>),
    Box(Vec<usize>),
    Up,
    WtToggle(usize),
    Keep(PathBuf, usize),
    WtNone(PathBuf),
    JunkToggle(usize),
    JunkAll,
    JunkNone,
    DeleteChecked,
    DeleteSel,
    Explorer,
    Rescan,
    ModalOk,
    ModalCancel,
}

struct Wt {
    path: PathBuf,
    repo: PathBuf,
    size: u64,
    files: u64,
    branch: String,
    when: String,
    ct: i64,
    dirty: Option<usize>,
    loaded: bool,
    checked: bool,
}

#[derive(Clone)]
struct DelItem {
    path: PathBuf,
    size: u64,
    files: u64,
    tag: Tag,
}

// Einträge im Kontextmenü. Nummern ab shell::SHELL_FIRST gehören der Shell.
const M_OPEN: u32 = 1;
const M_REVEAL: u32 = 2;
const M_TERMINAL: u32 = 3;
const M_COPY_PATH: u32 = 4;
const M_COPY_INFO: u32 = 5;
const M_DELETE: u32 = 6;
const M_PROPS: u32 = 7;

struct Modal {
    items: Vec<DelItem>,
    dirty: usize,
}

type WtInfo = (PathBuf, String, String, i64, Option<usize>);

struct Gui {
    hwnd: HWND,
    scale: f32,
    f_big: HFONT,
    f_norm: HFONT,
    f_bold: HFONT,
    f_small: HFONT,
    tab: Tab,
    drives: Vec<(String, u64, u64)>,
    root_path: PathBuf,
    root: Option<Node>,
    hogs: Vec<Hog>,
    sel: Vec<usize>,
    expanded: HashSet<PathBuf>,
    tree_view: i32,
    scanning: bool,
    scan_start: std::time::Instant,
    scan_total: u64,
    counters: Arc<Counters>,
    result: Arc<Mutex<Option<(Node, Vec<Hog>)>>>,
    wts: Vec<Wt>,
    wt_in: Arc<Mutex<Vec<WtInfo>>>,
    junk_checked: HashSet<PathBuf>,
    scroll: i32,
    max_scroll: i32,
    hits: Vec<(RECT, Act)>,
    modal: Option<Modal>,
    deleting: bool,
    del_prog: Arc<DelProg>,
    del_cur: Arc<Mutex<(usize, String)>>,
    del_start: std::time::Instant,
    del_out: Arc<Mutex<Option<Vec<(DelItem, u64)>>>>,
    msg: String,
    demo: bool,
    /// Eintrag, dessen Kontextmenü gerade offen ist.
    ctx: Option<Act>,
}

static APP: AtomicPtr<Gui> = AtomicPtr::new(null_mut());

fn app() -> &'static mut Gui {
    unsafe { &mut *APP.load(Ordering::Relaxed) }
}

// ---------------------------------------------------------------- Logik

fn wt_info(p: &Path) -> WtInfo {
    let run = |args: &[&str]| -> Option<String> {
        let o = git().arg("-C").arg(p).args(args).output().ok()?;
        if o.status.success() { Some(String::from_utf8_lossy(&o.stdout).trim().to_string()) } else { None }
    };
    let log = run(&["log", "-1", "--format=%ct\t%cd", t("--date=format:%d.%m.%Y %H:%M", "--date=format:%Y-%m-%d %H:%M")]).unwrap_or_default();
    let mut parts = log.splitn(2, '\t');
    let ct = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let when = parts.next().unwrap_or("").to_string();
    let mut branch = run(&["branch", "--show-current"]).unwrap_or_default();
    if branch.is_empty() {
        branch = t("(ohne Branch)", "(no branch)").into();
    }
    let dirty = run(&["--no-optional-locks", "status", "--porcelain"]).map(|s| s.lines().filter(|l| !l.trim().is_empty()).count());
    (p.to_path_buf(), branch, when, ct, dirty)
}

impl Gui {
    fn start_scan(&mut self, path: PathBuf) {
        self.root_path = path.clone();
        self.demo = false;
        self.root = None;
        self.hogs.clear();
        self.wts.clear();
        self.junk_checked.clear();
        self.sel.clear();
        self.expanded.clear();
        self.scroll = 0;
        self.msg.clear();
        self.modal = None;
        self.counters = Arc::new(Counters::default());
        self.result = Arc::new(Mutex::new(None));
        self.scanning = true;
        self.scan_start = std::time::Instant::now();
        // Ganzes Laufwerk: belegter Platz ist das Ziel. Unterordner: Größe vorher unbekannt.
        let key = path.to_string_lossy().to_uppercase();
        self.scan_total = self.drives.iter().find(|d| d.0.to_uppercase() == key).map(|d| d.1.saturating_sub(d.2)).unwrap_or(0);
        let (c, r) = (self.counters.clone(), self.result.clone());
        thread::spawn(move || {
            let out = run_scan(&path, &c);
            *r.lock().unwrap() = Some(out);
        });
    }

    fn scan_done(&mut self, node: Node, hogs: Vec<Hog>) {
        self.scanning = false;
        self.msg = tf!("{} Dateien, {}. {} Ordner ohne Zugriff.", "{} files, {}. {} folders without access.",
            node.files,
            human(node.size),
            self.counters.errors.load(Ordering::Relaxed)
        );
        self.wts = hogs
            .iter()
            .filter(|h| h.tag == Tag::Worktree)
            .map(|h| {
                let repo = main_gitdir(&h.path)
                    .and_then(|g| g.parent().map(|p| p.to_path_buf()))
                    .unwrap_or_else(|| h.path.parent().unwrap_or(&h.path).to_path_buf());
                let repo = PathBuf::from(repo.to_string_lossy().replace('/', "\\"));
                Wt { path: h.path.clone(), repo, size: h.size, files: h.files, branch: String::new(), when: String::new(), ct: 0, dirty: None, loaded: false, checked: false }
            })
            .collect();
        self.root = Some(node);
        self.hogs = hogs;
        self.drives = drives();
        self.wt_in = Arc::new(Mutex::new(Vec::new()));
        let paths: Vec<PathBuf> = self.wts.iter().map(|w| w.path.clone()).collect();
        let sink = self.wt_in.clone();
        thread::spawn(move || {
            paths.par_iter().for_each(|p| {
                let info = wt_info(p);
                sink.lock().unwrap().push(info);
            });
        });
    }

    /// Gruppen: Hauptrepo, Worktree-Indizes (neuester zuerst), Summe.
    fn groups(&self) -> Vec<(PathBuf, Vec<usize>, u64)> {
        let mut out: Vec<(PathBuf, Vec<usize>, u64)> = Vec::new();
        for (i, w) in self.wts.iter().enumerate() {
            match out.iter_mut().find(|g| g.0 == w.repo) {
                Some(g) => {
                    g.1.push(i);
                    g.2 += w.size;
                }
                None => out.push((w.repo.clone(), vec![i], w.size)),
            }
        }
        for g in out.iter_mut() {
            g.1.sort_by(|a, b| self.wts[*b].ct.cmp(&self.wts[*a].ct));
        }
        out.sort_by(|a, b| b.2.cmp(&a.2));
        out
    }

    fn junk(&self) -> Vec<usize> {
        self.hogs.iter().enumerate().filter(|(_, h)| h.tag.is_junk()).map(|(i, _)| i).collect()
    }

    fn checked_items(&self) -> Vec<DelItem> {
        match self.tab {
            Tab::Worktrees => self.wts.iter().filter(|w| w.checked).map(|w| DelItem { path: w.path.clone(), size: w.size, files: w.files, tag: Tag::Worktree }).collect(),
            Tab::Junk => self
                .hogs
                .iter()
                .filter(|h| h.tag.is_junk() && self.junk_checked.contains(&h.path))
                .map(|h| DelItem { path: h.path.clone(), size: h.size, files: h.files, tag: h.tag })
                .collect(),
            Tab::Folders => Vec::new(),
        }
    }

    fn ask(&mut self, items: Vec<DelItem>) {
        if self.demo {
            self.msg = t("Demo-Daten: hier wird nichts gelöscht.", "Demo data: nothing is deleted here.").into();
            return;
        }
        let before = items.len();
        let items: Vec<DelItem> = items.into_iter().filter(|i| i.tag != Tag::Small && i.path != self.root_path && !protected(&i.path)).collect();
        if items.is_empty() {
            self.msg = if before > 0 { t("Geschützt oder Sammelzeile: das lösche ich nicht.", "Protected folder or summary row: not deleting that.").into() } else { t("Nichts ausgewählt.", "Nothing selected.").into() };
            return;
        }
        let dirty = items
            .iter()
            .filter_map(|i| self.wts.iter().find(|w| w.path == i.path))
            .filter_map(|w| w.dirty)
            .sum();
        self.modal = Some(Modal { items, dirty });
    }

    fn start_delete(&mut self) {
        let Some(m) = self.modal.as_ref() else { return };
        if self.deleting {
            return;
        }
        self.deleting = true;
        let items = m.items.clone();
        self.del_out = Arc::new(Mutex::new(None));
        let sink = self.del_out.clone();
        self.del_prog = Arc::new(DelProg::default());
        self.del_cur = Arc::new(Mutex::new((0, String::new())));
        self.del_start = std::time::Instant::now();
        let (prog, cur) = (self.del_prog.clone(), self.del_cur.clone());
        thread::spawn(move || {
            let mut done = Vec::new();
            for (n, it) in items.into_iter().enumerate() {
                *cur.lock().unwrap() = (n + 1, it.path.display().to_string());
                let gitdir = if it.tag == Tag::Worktree { main_gitdir(&it.path) } else { None };
                let errs = rm_all_p(&it.path, &prog);
                if let Some(g) = gitdir {
                    let _ = git().arg(format!("--git-dir={}", g.display())).args(["worktree", "prune"]).output();
                }
                done.push((it, errs));
            }
            *sink.lock().unwrap() = Some(done);
        });
    }

    fn delete_done(&mut self, done: Vec<(DelItem, u64)>) {
        self.deleting = false;
        self.modal = None;
        let sel_path = self.root.as_ref().map(|r| path_of(&self.root_path, r, &self.sel));
        let (mut freed, mut ok, mut failed) = (0u64, 0usize, 0usize);
        for (it, errs) in done {
            if errs > 0 {
                failed += 1;
                continue;
            }
            ok += 1;
            freed += it.size;
            if let Some(root) = self.root.as_mut() {
                if let Some(idx) = find_idx(root, &self.root_path, &it.path) {
                    if !idx.is_empty() {
                        remove_at(root, &idx);
                    }
                }
            }
            self.hogs.retain(|h| !h.path.starts_with(&it.path));
            for h in self.hogs.iter_mut() {
                if it.path.starts_with(&h.path) {
                    h.size = h.size.saturating_sub(it.size);
                    h.files = h.files.saturating_sub(it.files);
                }
            }
            self.wts.retain(|w| !w.path.starts_with(&it.path));
            self.junk_checked.retain(|p| !p.starts_with(&it.path));
            self.expanded.retain(|p| !p.starts_with(&it.path));
        }
        self.hogs.sort_by(|a, b| b.size.cmp(&a.size));
        self.sel.clear();
        if let (Some(root), Some(mut sp)) = (self.root.as_ref(), sel_path) {
            loop {
                if let Some(i) = find_idx(root, &self.root_path, &sp) {
                    self.sel = i;
                    break;
                }
                if !sp.pop() {
                    break;
                }
            }
        }
        self.drives = drives();
        self.msg = if failed == 0 {
            tf!("{} gelöscht, {} frei geworden.", "{} deleted, {} freed.", ok, human(freed))
        } else {
            tf!("{} gelöscht ({}), {} nicht vollständig: Dateien in Benutzung oder kein Zugriff. F5 scannt neu.", "{} deleted ({}), {} incomplete: files in use or no access. F5 rescans.", ok, human(freed), failed)
        };
    }

    fn act(&mut self, a: Act, dbl: bool) {
        if self.deleting {
            return;
        }
        match a {
            Act::Drive(i) => {
                if let Some(d) = self.drives.get(i) {
                    let p = PathBuf::from(&d.0);
                    self.start_scan(p);
                }
            }
            Act::Tab(t) => {
                self.tab = t;
                self.scroll = 0;
            }
            Act::Row(idx) => {
                let _ = dbl;
                self.select(idx, true);
            }
            Act::Box(idx) => self.select(idx, false),
            Act::Up => self.up(),
            Act::WtToggle(i) => {
                if let Some(w) = self.wts.get_mut(i) {
                    w.checked = !w.checked;
                }
            }
            Act::Keep(repo, n) => {
                let groups = self.groups();
                if let Some(g) = groups.iter().find(|g| g.0 == repo) {
                    let mut skipped = 0;
                    for (pos, &i) in g.1.iter().enumerate() {
                        let w = &mut self.wts[i];
                        w.checked = pos >= n && w.dirty == Some(0);
                        if pos >= n && w.dirty != Some(0) {
                            skipped += 1;
                        }
                    }
                    self.msg = if skipped > 0 {
                        tf!("{} mit nicht committeten Änderungen oder ohne Status ausgelassen. Die kannst du von Hand anhaken.", "Skipped {} with uncommitted changes or without a status. Tick those by hand if you want.", skipped)
                    } else {
                        tf!("Die neuesten {} bleiben, der Rest ist angehakt.", "The newest {} stay, the rest is ticked.", n)
                    };
                }
            }
            Act::WtNone(repo) => {
                for w in self.wts.iter_mut().filter(|w| w.repo == repo) {
                    w.checked = false;
                }
            }
            Act::JunkToggle(hi) => {
                if let Some(h) = self.hogs.get(hi) {
                    if !self.junk_checked.remove(&h.path) {
                        self.junk_checked.insert(h.path.clone());
                    }
                }
            }
            Act::JunkAll => {
                for i in self.junk() {
                    self.junk_checked.insert(self.hogs[i].path.clone());
                }
            }
            Act::JunkNone => self.junk_checked.clear(),
            Act::DeleteChecked => {
                let items = self.checked_items();
                self.ask(items);
            }
            Act::DeleteSel => {
                match self.item_at(&self.sel) {
                    Some(item) => self.ask(vec![item]),
                    None => self.msg = t("Erst links einen Ordner oder eine Datei anklicken.", "Click a folder or file on the left first.").into(),
                }
            }
            Act::Explorer => {
                if let Some(root) = self.root.as_ref() {
                    let _ = Command::new("explorer").arg(path_of(&self.root_path, root, &self.focus())).spawn();
                }
            }
            Act::Rescan => {
                if !self.root_path.as_os_str().is_empty() {
                    let p = self.root_path.clone();
                    self.start_scan(p);
                }
            }
            Act::ModalOk => self.start_delete(),
            Act::ModalCancel => {
                self.modal = None;
                self.msg = t("Abgebrochen.", "Cancelled.").into();
            }
        }
    }

    fn item_at(&self, idx: &[usize]) -> Option<DelItem> {
        let root = self.root.as_ref().filter(|_| !idx.is_empty())?;
        let n = node_at(root, idx);
        Some(DelItem { path: path_of(&self.root_path, root, idx), size: n.size, files: n.files, tag: n.tag })
    }

    /// Eintrag unter einer klickbaren Fläche, für das Kontextmenü.
    fn item_of(&self, a: &Act) -> Option<DelItem> {
        match a {
            Act::Row(idx) | Act::Box(idx) => self.item_at(idx),
            Act::WtToggle(i) => self.wts.get(*i).map(|w| DelItem { path: w.path.clone(), size: w.size, files: w.files, tag: Tag::Worktree }),
            Act::JunkToggle(i) => self.hogs.get(*i).map(|h| DelItem { path: h.path.clone(), size: h.size, files: h.files, tag: h.tag }),
            _ => None,
        }
    }

    /// Führt einen eigenen Menüeintrag oder sein Tastenkürzel aus.
    fn command(&mut self, id: u32, item: DelItem) {
        let copy = matches!(id, M_COPY_PATH | M_COPY_INFO);
        if id == M_DELETE {
            self.ask(vec![item]);
            return;
        }
        if item.tag == Tag::Small && id != M_COPY_INFO {
            self.msg = t("Das ist eine Sammelzeile, keine einzelne Datei.", "That is a summary row, not a single file.").into();
            return;
        }
        if self.demo && !copy {
            self.msg = t("Demo-Daten: diesen Eintrag gibt es nicht.", "Demo data: this entry does not exist.").into();
            return;
        }
        let p = item.path.as_path();
        let ok = match id {
            M_OPEN => shell::open(self.hwnd, p),
            M_REVEAL => shell::reveal(p),
            M_TERMINAL => shell::terminal(self.hwnd, if p.is_dir() { p } else { p.parent().unwrap_or(p) }),
            M_COPY_PATH => shell::copy_text(self.hwnd, &p.to_string_lossy()),
            M_COPY_INFO => shell::copy_text(self.hwnd, &format!("{}\t{}", p.file_name().unwrap_or_default().to_string_lossy(), human(item.size))),
            _ => shell::properties(self.hwnd, p),
        };
        self.msg = match (ok, copy) {
            (true, true) => t("Kopiert.", "Copied.").into(),
            (true, false) => String::new(),
            (false, _) => tf!("Hat nicht geklappt: {}", "That did not work: {}", p.display()),
        };
    }

    /// Geöffneter Ordner, dessen Inhalt im Baum hinterlegt wird.
    fn branch(&self) -> Vec<usize> {
        let mut b = self.sel.clone();
        if let Some(root) = self.root.as_ref() {
            if !self.expanded.contains(&path_of(&self.root_path, root, &b)) {
                b.pop();
            }
        }
        b
    }

    /// Sichtbare Zeilen des Verzeichnisbaums: Indexpfad und Tiefe.
    fn flat(&self) -> Vec<(Vec<usize>, usize)> {
        fn walk(n: &Node, path: &Path, idx: &mut Vec<usize>, exp: &HashSet<PathBuf>, out: &mut Vec<(Vec<usize>, usize)>) {
            for (i, ch) in n.children.iter().enumerate() {
                idx.push(i);
                out.push((idx.clone(), idx.len() - 1));
                if ch.is_dir && !ch.children.is_empty() {
                    let p = path.join(&ch.name);
                    if exp.contains(&p) {
                        walk(ch, &p, idx, exp, out);
                    }
                }
                idx.pop();
            }
        }
        let mut out = Vec::new();
        if let Some(root) = self.root.as_ref() {
            walk(root, &self.root_path, &mut Vec::new(), &self.expanded, &mut out);
        }
        out
    }

    /// Ordner, den die Kachelansicht rechts zeigt.
    fn focus(&self) -> Vec<usize> {
        let Some(root) = self.root.as_ref() else { return Vec::new() };
        let n = node_at(root, &self.sel);
        let mut f = self.sel.clone();
        if !(n.is_dir && !n.children.is_empty()) {
            f.pop();
        }
        f
    }

    /// Auswählen. toggle: ein aufgeklappter Ordner klappt wieder zu.
    fn select(&mut self, idx: Vec<usize>, toggle: bool) {
        let Some(root) = self.root.as_ref() else { return };
        for k in 1..idx.len() {
            self.expanded.insert(path_of(&self.root_path, root, &idx[..k]));
        }
        let n = node_at(root, &idx);
        if !idx.is_empty() && n.is_dir && !n.children.is_empty() {
            let p = path_of(&self.root_path, root, &idx);
            if toggle && self.expanded.contains(&p) {
                self.expanded.remove(&p);
            } else {
                self.expanded.insert(p);
            }
        }
        self.sel = idx;
        self.scroll_to_sel();
    }

    fn up(&mut self) {
        let mut f = self.focus();
        f.pop();
        self.sel = f;
        self.scroll_to_sel();
    }

    fn collapse_or_parent(&mut self) {
        let Some(root) = self.root.as_ref() else { return };
        let p = path_of(&self.root_path, root, &self.sel);
        if !self.expanded.remove(&p) && self.sel.len() > 1 {
            self.sel.pop();
        }
        self.scroll_to_sel();
    }

    fn scroll_to_sel(&mut self) {
        let rowh = (30.0 * self.scale).round() as i32;
        if let Some(pos) = self.flat().iter().position(|r| r.0 == self.sel) {
            let top = pos as i32 * rowh;
            if top < self.scroll {
                self.scroll = top;
            } else if top + rowh > self.scroll + self.tree_view {
                self.scroll = top + rowh - self.tree_view;
            }
        }
    }

    fn make_fonts(&mut self) {
        unsafe {
            for f in [self.f_big, self.f_norm, self.f_bold, self.f_small] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
            let face = w16("Segoe UI");
            let sc = self.scale;
            let mk = |px: f32, weight: i32| CreateFontW(-(px * sc).round() as i32, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            self.f_big = mk(22.0, 600);
            self.f_norm = mk(14.0, 400);
            self.f_bold = mk(14.0, 600);
            self.f_small = mk(12.0, 400);
        }
    }
}

// ---------------------------------------------------------------- Zeichnen

struct Dc {
    hdc: HDC,
    s: f32,
    mouse: POINT,
    hits: Vec<(RECT, Act)>,
    live: bool,
}

impl Dc {
    fn px(&self, v: i32) -> i32 {
        (v as f32 * self.s).round() as i32
    }
    fn fill(&self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        unsafe {
            let b = CreateSolidBrush(rgb(c));
            let r = RECT { left: x, top: y, right: x + w, bottom: y + h };
            FillRect(self.hdc, &r, b);
            DeleteObject(b);
        }
    }
    fn rr(&self, x: i32, y: i32, w: i32, h: i32, rad: i32, fill: u32, border: Option<u32>) {
        unsafe {
            let b = CreateSolidBrush(rgb(fill));
            let p = CreatePen(PS_SOLID, 1, rgb(border.unwrap_or(fill)));
            let ob = SelectObject(self.hdc, b);
            let op = SelectObject(self.hdc, p);
            RoundRect(self.hdc, x, y, x + w, y + h, rad, rad);
            SelectObject(self.hdc, ob);
            SelectObject(self.hdc, op);
            DeleteObject(b);
            DeleteObject(p);
        }
    }
    fn text(&self, s: &str, x: i32, y: i32, w: i32, h: i32, c: u32, f: HFONT, fmt: u32) {
        if w <= 0 || s.is_empty() {
            return;
        }
        unsafe {
            // Mit Platz am Ende: DrawTextW darf bei Auslassungspunkten bis zu vier Zeichen anhängen.
            let mut t: Vec<u16> = s.encode_utf16().chain([0; 8]).collect();
            let mut r = RECT { left: x, top: y, right: x + w, bottom: y + h };
            let of = SelectObject(self.hdc, f);
            SetTextColor(self.hdc, rgb(c));
            DrawTextW(self.hdc, t.as_mut_ptr(), t.len() as i32 - 8, &mut r, fmt | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            SelectObject(self.hdc, of);
        }
    }
    fn text_w(&self, s: &str, f: HFONT) -> i32 {
        let t: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let mut size: SIZE = std::mem::zeroed();
            let of = SelectObject(self.hdc, f);
            GetTextExtentPoint32W(self.hdc, t.as_ptr(), t.len() as i32, &mut size);
            SelectObject(self.hdc, of);
            size.cx
        }
    }
    fn frame(&self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        unsafe {
            let b = CreateSolidBrush(rgb(c));
            let r = RECT { left: x, top: y, right: x + w, bottom: y + h };
            FrameRect(self.hdc, &r, b);
            DeleteObject(b);
        }
    }
    /// Kleines Dreieck für auf- und zugeklappte Ordner.
    fn tri(&self, cx: i32, cy: i32, open: bool, c: u32) {
        let r = self.px(4);
        let pts = if open {
            [POINT { x: cx - r, y: cy - r / 2 }, POINT { x: cx + r, y: cy - r / 2 }, POINT { x: cx, y: cy + r }]
        } else {
            [POINT { x: cx - r / 2, y: cy - r }, POINT { x: cx + r, y: cy }, POINT { x: cx - r / 2, y: cy + r }]
        };
        unsafe {
            let b = CreateSolidBrush(rgb(c));
            let p = CreatePen(PS_SOLID, 1, rgb(c));
            let ob = SelectObject(self.hdc, b);
            let op = SelectObject(self.hdc, p);
            Polygon(self.hdc, pts.as_ptr(), 3);
            SelectObject(self.hdc, ob);
            SelectObject(self.hdc, op);
            DeleteObject(b);
            DeleteObject(p);
        }
    }
    fn over(&self, x: i32, y: i32, w: i32, h: i32) -> bool {
        self.live && self.mouse.x >= x && self.mouse.x < x + w && self.mouse.y >= y && self.mouse.y < y + h
    }
    fn hit(&mut self, x: i32, y: i32, w: i32, h: i32, a: Act) {
        if self.live {
            self.hits.push((RECT { left: x, top: y, right: x + w, bottom: y + h }, a));
        }
    }
    /// kind: 0 normal, 1 betont, 2 rot
    fn button(&mut self, label: &str, x: i32, y: i32, w: i32, h: i32, kind: u8, f: HFONT, a: Act) {
        let hov = self.over(x, y, w, h);
        let (bg, fg, border) = match (kind, hov) {
            (1, false) => (BRAND, INK, Some(GLOW)),
            (1, true) => (0x3A4CB0, INK, Some(GLOW)),
            (2, false) => (REDBG, INK, Some(RED)),
            (2, true) => (0x9A3636, INK, Some(RED)),
            (_, false) => (SURF, SOFT, Some(LINE)),
            (_, true) => (SURF2, INK, Some(MUTED)),
        };
        self.rr(x, y, w, h, self.px(8), bg, border);
        self.text(label, x, y, w, h, fg, f, DT_CENTER);
        self.hit(x, y, w, h, a);
    }
    fn check(&self, x: i32, y: i32, on: bool, f: HFONT) {
        let d = self.px(16);
        if on {
            self.rr(x, y, d, d, self.px(5), GLOW, Some(GLOW));
            self.text("✓", x, y, d, d, PAPER, f, DT_CENTER);
        } else {
            self.rr(x, y, d, d, self.px(5), PAPER, Some(MUTED));
        }
    }
}

fn box_color(t: Tag, is_dir: bool) -> u32 {
    match t {
        Tag::Worktree => 0x8A3A3A,
        Tag::Repo => 0x3550B8,
        Tag::Small => 0x2A2F3B,
        Tag::None => if is_dir { 0x2B3A8C } else { 0x3C4560 },
        _ => 0x8A6332,
    }
}

/// Farbe zwischen a und b.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let f = |s: u32| {
        let (x, y) = (((a >> s) & 0xFF) as f32, ((b >> s) & 0xFF) as f32);
        ((x + (y - x) * t) as u32) << s
    };
    f(16) | f(8) | f(0)
}

fn lighten(c: u32, t: f32) -> u32 {
    let f = |v: u32| (v as f32 + (255.0 - v as f32) * t) as u32;
    (f((c >> 16) & 0xFF) << 16) | (f((c >> 8) & 0xFF) << 8) | f(c & 0xFF)
}

/// Squarified Treemap: Rechtecke (x, y, w, h) für absteigend sortierte Größen.
fn treemap(sizes: &[u64], mut x: f64, mut y: f64, mut w: f64, mut h: f64) -> Vec<(f64, f64, f64, f64)> {
    let mut out = vec![(0.0, 0.0, 0.0, 0.0); sizes.len()];
    let total: f64 = sizes.iter().map(|&s| s as f64).sum();
    if total <= 0.0 || w <= 1.0 || h <= 1.0 {
        return out;
    }
    let scale = w * h / total;
    let n = sizes.iter().position(|&s| s as f64 * scale < 1.0).unwrap_or(sizes.len());
    let mut i = 0;
    while i < n {
        let side = w.min(h);
        if side <= 0.5 {
            break;
        }
        let (mut j, mut sum, mut best, mut mn, mut mx) = (i, 0.0f64, f64::MAX, f64::MAX, 0.0f64);
        while j < n {
            let a = sizes[j] as f64 * scale;
            let (s2, mn2, mx2) = (sum + a, mn.min(a), mx.max(a));
            let worst = (side * side * mx2 / (s2 * s2)).max(s2 * s2 / (side * side * mn2));
            if j > i && worst > best {
                break;
            }
            sum = s2;
            mn = mn2;
            mx = mx2;
            best = worst;
            j += 1;
        }
        let thick = sum / side;
        let mut off = 0.0;
        for k in i..j {
            let len = sizes[k] as f64 * scale / thick;
            out[k] = if w >= h { (x, y + off, thick, len) } else { (x + off, y, len, thick) };
            off += len;
        }
        if w >= h {
            x += thick;
            w -= thick;
        } else {
            y += thick;
            h -= thick;
        }
        i = j;
    }
    out
}

fn paint(g: &mut Gui, win: HDC) {
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(g.hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        let mem = CreateCompatibleDC(win);
        let bmp = CreateCompatibleBitmap(win, w.max(1), h.max(1));
        let old = SelectObject(mem, bmp);
        SetBkMode(mem, TRANSPARENT as _);

        let mut mouse: POINT = std::mem::zeroed();
        GetCursorPos(&mut mouse);
        ScreenToClient(g.hwnd, &mut mouse);
        let mut d = Dc { hdc: mem, s: g.scale, mouse, hits: Vec::new(), live: g.modal.is_none() };
        let (fb, fnm, fbd, fs) = (g.f_big, g.f_norm, g.f_bold, g.f_small);
        let sc = g.scale;
        let p = |v: i32| (v as f32 * sc).round() as i32;

        d.fill(0, 0, w, h, PAPER);

        // Kopf: Name und Laufwerke
        d.text("rustdisk", p(20), p(10), p(120), p(44), GLOW, fb, DT_LEFT);
        let mut x = p(140);
        for (i, (name, total, free)) in g.drives.iter().enumerate() {
            let (cw, ch) = (p(210), p(44));
            let active = !g.root_path.as_os_str().is_empty() && g.root_path.starts_with(name);
            let hov = d.over(x, p(10), cw, ch);
            d.rr(x, p(10), cw, ch, p(10), if hov { SURF2 } else { SURF }, Some(if active { GLOW } else { LINE }));
            d.text(name.trim_end_matches('\\'), x + p(12), p(12), p(40), p(24), INK, fbd, DT_LEFT);
            d.text(&tf!("{} frei von {}", "{} free of {}", human(*free), human(*total)), x + p(46), p(12), cw - p(56), p(24), SOFT, fs, DT_RIGHT);
            let low = *total > 0 && (*free as f64 / *total as f64) < 0.05;
            let bw = cw - p(24);
            d.fill(x + p(12), p(40), bw, p(4), LINE);
            let used = if *total > 0 { ((total - free) as f64 / *total as f64 * bw as f64) as i32 } else { 0 };
            d.fill(x + p(12), p(40), used, p(4), if low { RED } else { GLOW });
            d.hit(x, p(10), cw, ch, Act::Drive(i));
            x += cw + p(10);
        }

        // Reiter
        let ty = p(64);
        let (wn, ws) = g.wts.iter().fold((0, 0u64), |a, w| (a.0 + 1, a.1 + w.size));
        let (jn, js) = g.hogs.iter().filter(|h| h.tag.is_junk()).fold((0, 0u64), |a, h| (a.0 + 1, a.1 + h.size));
        let tabs = [
            (Tab::Folders, t("Ordner", "Folders").to_string()),
            (Tab::Worktrees, tf!("Worktrees   {} · {}", "Worktrees   {} · {}", wn, human(ws))),
            (Tab::Junk, tf!("Build-Müll   {} · {}", "Build junk   {} · {}", jn, human(js))),
        ];
        let mut tx = p(20);
        for (t, label) in tabs.iter() {
            let tw = p(if *t == Tab::Folders { 100 } else { 250 });
            let on = g.tab == *t;
            let hov = d.over(tx, ty, tw, p(38));
            d.text(label, tx, ty, tw, p(38), if on { INK } else if hov { SOFT } else { MUTED }, if on { fbd } else { fnm }, DT_LEFT);
            if on {
                d.fill(tx, ty + p(36), tw - p(20), p(2), GLOW);
            }
            d.hit(tx, ty, tw, p(38), Act::Tab(*t));
            tx += tw;
        }
        d.button(t("Neu scannen  F5", "Rescan  F5"), w - p(160), ty + p(4), p(140), p(30), 0, fs, Act::Rescan);
        d.fill(0, ty + p(39), w, 1, LINE);

        // Inhalt
        let (y0, y1) = (p(104), h - p(56));
        let rowh = p(30);
        g.tree_view = y1 - y0;
        IntersectClipRect(mem, 0, y0, w, y1);
        let mut y = y0 - g.scroll;
        let vis = |yy: i32, hh: i32| yy + hh > y0 && yy < y1;

        if g.scanning {
            let c = &g.counters;
            let done = c.bytes.load(Ordering::Relaxed);
            let secs = g.scan_start.elapsed().as_secs_f64();
            d.text(&tf!("Scanne {}", "Scanning {}", g.root_path.display()), 0, y0 + p(80), w, p(36), INK, fb, DT_CENTER);
            let (bw, bh) = (p(520).min(w - p(80)), p(10));
            let (bx, by) = ((w - bw) / 2, y0 + p(134));
            d.rr(bx, by, bw, bh, bh, LINE, None);
            let line = if g.scan_total > 0 {
                let frac = (done as f64 / g.scan_total as f64).min(0.99);
                d.rr(bx, by, ((bw as f64 * frac) as i32).max(bh), bh, bh, GLOW, None);
                let rest = if frac > 0.03 && secs > 1.5 {
                    let r = (secs * (1.0 - frac) / frac).ceil() as u64;
                    if r >= 60 { tf!("noch etwa {} min {} s", "about {} min {} s left", r / 60, r % 60) } else { tf!("noch etwa {} s", "about {} s left", r) }
                } else {
                    t("Restzeit wird berechnet", "estimating time left").to_string()
                };
                tf!("{:.0} %   ·   {}   ·   {} von {}", "{:.0} %   ·   {}   ·   {} of {}", frac * 100.0, rest, human(done), human(g.scan_total))
            } else {
                // Größe unbekannt: ein Stück läuft hin und her.
                let seg = bw / 4;
                let t = (secs * 0.7) % 2.0;
                let pos = if t < 1.0 { t } else { 2.0 - t };
                d.rr(bx + ((bw - seg) as f64 * pos) as i32, by, seg, bh, bh, GLOW, None);
                tf!("{}   ·   {:.0} s   ·   Ordnergröße vorher unbekannt", "{}   ·   {:.0} s   ·   folder size not known in advance", human(done), secs)
            };
            d.text(&line, 0, by + p(22), w, p(26), SOFT, fnm, DT_CENTER);
            d.text(&tf!("{} Dateien", "{} files", c.files.load(Ordering::Relaxed)), 0, by + p(48), w, p(24), MUTED, fs, DT_CENTER);
        } else if g.root.is_none() {
            d.text(t("Oben ein Laufwerk anklicken.", "Click a drive above."), 0, y0 + p(90), w, p(36), SOFT, fb, DT_CENTER);
            d.text(t("rustdisk zählt, was Platz frisst, und findet Git-Worktrees und Build-Ordner.", "rustdisk shows what takes up space and finds git worktrees and build folders."), 0, y0 + p(130), w, p(26), MUTED, fnm, DT_CENTER);
        } else if g.tab == Tab::Folders {
            let root = g.root.as_ref().unwrap();
            let lw = ((w as f32 * 0.42) as i32).max(p(430)).min(w - p(160));

            // Links: Verzeichnisbaum zum Aufklappen
            SelectClipRgn(mem, null_mut());
            IntersectClipRect(mem, 0, y0, lw, y1);
            let rows = g.flat();
            let start = (g.scroll / rowh).max(0) as usize;
            let end = rows.len().min(start + ((y1 - y0) / rowh) as usize + 2);
            let branch = g.branch();
            let tint = mix(PAPER, BRAND, 0.28);
            // Spalten von rechts: Größe, Balken, Etikett. Der Name bekommt den Rest.
            let (size_w, bar_w) = (p(76), p(54));
            let size_x = lw - p(14) - size_w;
            let bar_x = size_x - p(8) - bar_w;
            // Sehr tiefe Bäume rücken enger ein, damit Platz für die Namen bleibt.
            let deepest = rows.iter().map(|r| r.1).max().unwrap_or(0) as i32;
            let step = p(20).min((bar_x - p(180)) / (deepest + 1)).max(p(8));
            let indent = |k: usize| p(14) + k as i32 * step;
            for (off, (idx, depth)) in rows[start.min(end)..end].iter().enumerate() {
                let i = start.min(end) + off;
                let yy = y0 - g.scroll + i as i32 * rowh;
                let ch = node_at(root, idx);
                let parent = node_at(root, &idx[..idx.len() - 1]);
                let hov = d.over(0, yy, lw, rowh) && d.mouse.y >= y0 && d.mouse.y < y1;
                let inside = !branch.is_empty() && idx.len() > branch.len() && idx.starts_with(&branch);
                if inside {
                    d.fill(0, yy, lw, rowh, tint);
                }
                if *idx == g.sel {
                    d.rr(p(6), yy, lw - p(12), rowh, p(8), SURF2, Some(GLOW));
                } else if hov {
                    d.rr(p(6), yy, lw - p(12), rowh, p(8), if inside { SURF2 } else { SURF }, None);
                }
                // Führungslinien: eine je Ebene, die des geöffneten Ordners leuchtet.
                for k in 0..*depth {
                    let lit = inside && k + 1 == branch.len();
                    d.fill(indent(k) + p(5), yy, if lit { p(2) } else { 1 }, rowh, if lit { GLOW } else { mix(LINE, MUTED, 0.3) });
                }
                let col = tag_color(ch.tag);
                d.text(&human(ch.size), size_x, yy, size_w, rowh, INK, fbd, DT_RIGHT);
                d.fill(bar_x, yy + rowh / 2 - p(3), bar_w, p(6), LINE);
                let part = if parent.size > 0 { (ch.size as f64 / parent.size as f64 * bar_w as f64) as i32 } else { 0 };
                d.fill(bar_x, yy + rowh / 2 - p(3), part.max(1), p(6), if ch.tag == Tag::None || ch.tag == Tag::Small { GLOW } else { col });
                let ix = indent(*depth);
                let can_open = ch.is_dir && !ch.children.is_empty();
                let open = can_open && g.expanded.contains(&path_of(&g.root_path, root, idx));
                if can_open {
                    d.tri(ix + p(5), yy + rowh / 2, open, if hov || open { INK } else { MUTED });
                }
                let label = ch.tag.label();
                let tag_w = if label.is_empty() { 0 } else { d.text_w(label, fs) };
                let tag_x = bar_x - p(12) - tag_w;
                let name_x = ix + p(18);
                d.text(&ch.name, name_x, yy, tag_x - p(8) - name_x, rowh, if ch.tag == Tag::Small { MUTED } else { INK }, if open { fbd } else { fnm }, DT_LEFT | DT_END_ELLIPSIS);
                d.text(label, tag_x, yy, tag_w + p(2), rowh, col, fs, DT_LEFT);
                let top = yy.max(y0);
                d.hit(0, top, lw, (yy + rowh).min(y1) - top, Act::Row(idx.clone()));
            }
            y = y0 - g.scroll + rows.len() as i32 * rowh;
            SelectClipRgn(mem, null_mut());
            d.fill(lw, y0, 1, y1 - y0, LINE);

            // Rechts: Kacheln, Fläche = Größe
            let focus = g.focus();
            let fnode = node_at(root, &focus);
            let (ax, ay) = (lw + p(12), y0 + p(42));
            let (aw, ah) = (w - p(12) - ax, y1 - p(10) - ay);
            let mut hover_txt: Option<String> = None;
            if aw > p(40) && ah > p(40) {
                let sizes: Vec<u64> = fnode.children.iter().map(|c| c.size).collect();
                let rects = treemap(&sizes, ax as f64, ay as f64, aw as f64, ah as f64);
                let edge = |r: &(f64, f64, f64, f64)| {
                    let (x0, y0b) = (r.0.round() as i32, r.1.round() as i32);
                    (x0, y0b, (r.0 + r.2).round() as i32 - x0, (r.1 + r.3).round() as i32 - y0b)
                };
                for (i, r) in rects.iter().enumerate() {
                    let (bx, by, bw, bh) = edge(r);
                    if bw < 3 || bh < 3 {
                        continue;
                    }
                    let ch = &fnode.children[i];
                    let mut idx = focus.clone();
                    idx.push(i);
                    let nest = ch.is_dir && !ch.children.is_empty() && bw > p(64) && bh > p(48);
                    if nest {
                        let hov = d.over(bx, by, bw, bh);
                        d.fill(bx, by, bw - 1, bh - 1, if hov { 0x2C3242 } else { SURF2 });
                        let tc = if ch.tag == Tag::None { INK } else { tag_color(ch.tag) };
                        d.text(&format!("{}  ·  {}", ch.name, human(ch.size)), bx + p(6), by, bw - p(12), p(20), tc, fs, DT_LEFT | DT_END_ELLIPSIS);
                        d.hit(bx, by, bw, bh, Act::Box(idx.clone()));
                        if hov {
                            hover_txt = Some(format!("{}  ·  {}", ch.name, human(ch.size)));
                        }
                        let sizes2: Vec<u64> = ch.children.iter().map(|c| c.size).collect();
                        let rects2 = treemap(&sizes2, (bx + p(3)) as f64, (by + p(20)) as f64, (bw - 1 - p(6)) as f64, (bh - 1 - p(23)) as f64);
                        for (j, r2) in rects2.iter().enumerate() {
                            let (cx, cy, cw, chh) = edge(r2);
                            if cw < 3 || chh < 3 {
                                continue;
                            }
                            let gc = &ch.children[j];
                            let hov2 = d.over(cx, cy, cw, chh);
                            let base = box_color(gc.tag, gc.is_dir);
                            d.fill(cx, cy, cw - 1, chh - 1, if hov2 { lighten(base, 0.22) } else { base });
                            if cw > p(56) && chh > p(18) {
                                d.text(&gc.name, cx + p(5), cy + p(1), cw - p(10), p(18), INK, fs, DT_LEFT | DT_END_ELLIPSIS);
                                if chh > p(36) {
                                    d.text(&human(gc.size), cx + p(5), cy + p(17), cw - p(10), p(18), SOFT, fs, DT_LEFT);
                                }
                            }
                            let mut idx2 = idx.clone();
                            idx2.push(j);
                            if idx2 == g.sel || g.ctx == Some(Act::Box(idx2.clone())) {
                                d.frame(cx, cy, cw - 1, chh - 1, INK);
                            }
                            if hov2 {
                                hover_txt = Some(format!("{}\\{}  ·  {}", ch.name, gc.name, human(gc.size)));
                            }
                            d.hit(cx, cy, cw, chh, Act::Box(idx2));
                        }
                    } else {
                        let hov = d.over(bx, by, bw, bh);
                        let base = box_color(ch.tag, ch.is_dir);
                        d.fill(bx, by, bw - 1, bh - 1, if hov { lighten(base, 0.22) } else { base });
                        if bw > p(56) && bh > p(18) {
                            d.text(&ch.name, bx + p(5), by + p(1), bw - p(10), p(18), INK, fs, DT_LEFT | DT_END_ELLIPSIS);
                            if bh > p(36) {
                                d.text(&human(ch.size), bx + p(5), by + p(17), bw - p(10), p(18), SOFT, fs, DT_LEFT);
                            }
                        }
                        if hov {
                            hover_txt = Some(format!("{}  ·  {}", ch.name, human(ch.size)));
                        }
                        d.hit(bx, by, bw, bh, Act::Box(idx.clone()));
                    }
                    if idx == g.sel || g.ctx == Some(Act::Box(idx.clone())) {
                        d.frame(bx, by, bw - 1, bh - 1, INK);
                    }
                }
            }
            // Kopfzeile der Kacheln: wo bin ich, oder was liegt unter der Maus
            let mut hx = lw + p(12);
            if !focus.is_empty() {
                d.button(t("‹ Hoch", "‹ Up"), hx, y0 + p(8), p(76), p(26), 0, fs, Act::Up);
                hx += p(86);
            }
            match hover_txt {
                Some(t) => d.text(&t, hx, y0 + p(4), w - hx - p(12), p(34), GLOW, fbd, DT_LEFT | DT_END_ELLIPSIS),
                None => {
                    let fp = path_of(&g.root_path, root, &focus);
                    d.text(&format!("{}", fp.display()), hx, y0 + p(4), w - hx - p(150), p(34), INK, fbd, DT_LEFT | DT_PATH_ELLIPSIS);
                    d.text(&human(fnode.size), w - p(140), y0 + p(4), p(128), p(34), SOFT, fnm, DT_RIGHT);
                }
            }
        } else if g.tab == Tab::Worktrees {
            let groups = g.groups();
            if groups.is_empty() {
                d.text(t("Keine Git-Worktrees auf diesem Laufwerk gefunden.", "No git worktrees found on this drive."), 0, y0 + p(90), w, p(36), SOFT, fb, DT_CENTER);
            }
            for (repo, idxs, total) in groups.iter() {
                let gh = p(52);
                if vis(y, gh) {
                    let name = repo.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    d.text(&name, p(20), y + p(6), p(300), p(24), INK, fbd, DT_LEFT | DT_END_ELLIPSIS);
                    d.text(&tf!("{} Worktrees · {}   {}", "{} worktrees · {}   {}", idxs.len(), human(*total), repo.display()), p(20), y + p(28), w - p(600), p(20), MUTED, fs, DT_LEFT | DT_PATH_ELLIPSIS);
                    let by = y + p(12);
                    let mut bx = w - p(20);
                    for (label, bw, act) in [
                        (t("Auswahl leeren", "Clear selection"), 120, Act::WtNone(repo.clone())),
                        (t("5 behalten", "Keep 5"), 96, Act::Keep(repo.clone(), 5)),
                        (t("3 behalten", "Keep 3"), 96, Act::Keep(repo.clone(), 3)),
                        (t("Nur den neuesten behalten", "Keep newest only"), 190, Act::Keep(repo.clone(), 1)),
                    ] {
                        bx -= p(bw);
                        if by >= y0 && by + p(28) <= y1 {
                            d.button(label, bx, by, p(bw), p(28), 0, fs, act);
                        }
                        bx -= p(8);
                    }
                }
                y += gh;
                for (pos, &i) in idxs.iter().enumerate() {
                    let wt = &g.wts[i];
                    if vis(y, rowh) {
                        let hov = (d.over(0, y, w, rowh) && d.mouse.y >= y0 && d.mouse.y < y1) || g.ctx == Some(Act::WtToggle(i));
                        if wt.checked {
                            d.rr(p(10), y, w - p(20), rowh, p(8), 0x2A1B1E, Some(REDBG));
                        } else if hov {
                            d.rr(p(10), y, w - p(20), rowh, p(8), 0x12151C, None);
                        }
                        d.check(p(22), y + rowh / 2 - p(8), wt.checked, fs);
                        let name = wt.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                        d.text(&name, p(50), y, p(230), rowh, INK, fnm, DT_LEFT | DT_END_ELLIPSIS);
                        d.text(&wt.branch, p(290), y, p(250), rowh, SOFT, fnm, DT_LEFT | DT_END_ELLIPSIS);
                        d.text(&wt.when, p(550), y, p(130), rowh, MUTED, fs, DT_LEFT);
                        let (st, scol) = if !wt.loaded {
                            ("…".to_string(), MUTED)
                        } else {
                            match wt.dirty {
                                Some(0) => (t("sauber", "clean").to_string(), GREEN),
                                Some(n) => (tf!("{} nicht committet", "{} uncommitted", n), WARN),
                                None => (t("kein Git-Status", "no git status").to_string(), MUTED),
                            }
                        };
                        d.text(&st, p(690), y, p(150), rowh, scol, fs, DT_LEFT);
                        if pos == 0 && wt.loaded {
                            d.text(t("neuester", "newest"), p(846), y, p(70), rowh, GLOW, fs, DT_LEFT);
                        }
                        d.text(&human(wt.size), w - p(130), y, p(110), rowh, INK, fbd, DT_RIGHT);
                        let top = y.max(y0);
                        d.hit(0, top, w, (y + rowh).min(y1) - top, Act::WtToggle(i));
                    }
                    y += rowh;
                }
                y += p(10);
            }
        } else {
            let junk = g.junk();
            if junk.is_empty() {
                d.text(t("Keine node_modules, venvs oder Build-Ordner gefunden.", "No node_modules, venvs or build folders found."), 0, y0 + p(90), w, p(36), SOFT, fb, DT_CENTER);
            } else {
                d.text(t("Lässt sich alles neu erzeugen (npm install, cargo build, venv neu anlegen).", "All of this can be rebuilt (npm install, cargo build, a fresh venv)."), p(20), y, w - p(320), p(40), MUTED, fnm, DT_LEFT | DT_END_ELLIPSIS);
                if y + p(6) >= y0 {
                    d.button(t("Alle auswählen", "Select all"), w - p(280), y + p(6), p(124), p(28), 0, fs, Act::JunkAll);
                    d.button(t("Auswahl leeren", "Clear selection"), w - p(146), y + p(6), p(126), p(28), 0, fs, Act::JunkNone);
                }
                y += p(42);
                for &hi in junk.iter() {
                    let hg = &g.hogs[hi];
                    if vis(y, rowh) {
                        let on = g.junk_checked.contains(&hg.path);
                        let hov = (d.over(0, y, w, rowh) && d.mouse.y >= y0 && d.mouse.y < y1) || g.ctx == Some(Act::JunkToggle(hi));
                        if on {
                            d.rr(p(10), y, w - p(20), rowh, p(8), 0x2A1B1E, Some(REDBG));
                        } else if hov {
                            d.rr(p(10), y, w - p(20), rowh, p(8), 0x12151C, None);
                        }
                        d.check(p(22), y + rowh / 2 - p(8), on, fs);
                        d.text(hg.tag.label(), p(50), y, p(110), rowh, WARN, fs, DT_LEFT);
                        d.text(&format!("{}", hg.path.display()), p(164), y, w - p(164) - p(150), rowh, INK, fnm, DT_LEFT | DT_PATH_ELLIPSIS);
                        d.text(&human(hg.size), w - p(130), y, p(110), rowh, INK, fbd, DT_RIGHT);
                        let top = y.max(y0);
                        d.hit(0, top, w, (y + rowh).min(y1) - top, Act::JunkToggle(hi));
                    }
                    y += rowh;
                }
            }
        }
        let max_scroll = (y + g.scroll - y0 - (y1 - y0) + p(20)).max(0);
        SelectClipRgn(mem, null_mut());

        // Fuß
        d.fill(0, y1, w, 1, LINE);
        let fy = y1 + p(12);
        if g.root.is_some() && !g.scanning {
            if g.tab == Tab::Folders {
                d.button(t("Löschen  Entf", "Delete  Del"), w - p(150), fy, p(130), p(32), 2, fbd, Act::DeleteSel);
                d.button(t("Im Explorer öffnen", "Open in Explorer"), w - p(310), fy, p(150), p(32), 0, fs, Act::Explorer);
                d.text(&g.msg, p(20), fy, w - p(350), p(32), MUTED, fnm, DT_LEFT | DT_END_ELLIPSIS);
            } else {
                let items = g.checked_items();
                let sum: u64 = items.iter().map(|i| i.size).sum();
                let label = tf!("{} löschen · {}", "Delete {} · {}", items.len(), human(sum));
                d.button(&label, w - p(250), fy, p(230), p(32), if items.is_empty() { 0 } else { 2 }, fbd, Act::DeleteChecked);
                d.text(&g.msg, p(20), fy, w - p(290), p(32), MUTED, fnm, DT_LEFT | DT_END_ELLIPSIS);
            }
        } else {
            d.text(&g.msg, p(20), fy, w - p(40), p(32), MUTED, fnm, DT_LEFT | DT_END_ELLIPSIS);
        }

        // Rückfrage
        if let Some(m) = g.modal.as_ref() {
            d.live = true;
            d.hits.clear();
            let (mw, mh) = (p(660), p(330));
            let (mx, my) = ((w - mw) / 2, (h - mh) / 2);
            d.rr(mx - p(6), my - p(6), mw + p(12), mh + p(12), p(20), 0x05060A, None);
            d.rr(mx, my, mw, mh, p(16), SURF, Some(RED));
            let total: u64 = m.items.iter().map(|i| i.size).sum();
            let files: u64 = m.items.iter().map(|i| i.files).sum();
            if g.deleting {
                let done = g.del_prog.bytes.load(Ordering::Relaxed);
                let nfiles = g.del_prog.files.load(Ordering::Relaxed);
                let (n, cur) = g.del_cur.lock().unwrap().clone();
                let frac = if total > 0 { (done as f64 / total as f64).min(1.0) } else { 0.0 };
                let secs = g.del_start.elapsed().as_secs_f64();
                d.text(t("Lösche …", "Deleting …"), mx + p(24), my + p(16), mw - p(48), p(40), INK, fb, DT_LEFT);
                d.text(&tf!("Eintrag {} von {}", "Item {} of {}", n.max(1), m.items.len()), mx + p(24), my + p(70), mw - p(48), p(24), SOFT, fnm, DT_LEFT);
                d.text(&cur, mx + p(24), my + p(96), mw - p(48), p(24), INK, fnm, DT_LEFT | DT_PATH_ELLIPSIS);
                let (bx, by, bw, bh) = (mx + p(24), my + p(140), mw - p(48), p(12));
                d.rr(bx, by, bw, bh, bh, LINE, None);
                d.rr(bx, by, ((bw as f64 * frac) as i32).max(bh), bh, bh, RED, None);
                d.text(&format!("{:.0} %", frac * 100.0), bx, by + p(20), p(100), p(30), INK, fb, DT_LEFT);
                d.text(&tf!("{} von {} frei", "{} of {} freed", human(done), human(total)), bx + p(100), by + p(20), bw - p(100), p(30), SOFT, fnm, DT_RIGHT);
                let rest = if frac > 0.03 && secs > 1.0 {
                    let r = (secs * (1.0 - frac) / frac).ceil() as u64;
                    if r >= 60 { tf!("noch etwa {} min {} s", "about {} min {} s left", r / 60, r % 60) } else { tf!("noch etwa {} s", "about {} s left", r) }
                } else {
                    t("Restzeit wird berechnet", "estimating time left").to_string()
                };
                d.text(&tf!("{} von {} Dateien gelöscht", "{} of {} files deleted", nfiles, files), bx, by + p(56), bw, p(24), MUTED, fs, DT_LEFT);
                d.text(&rest, bx, by + p(56), bw, p(24), MUTED, fs, DT_RIGHT);
                d.text(t("Fenster bitte offen lassen, bis der Balken durch ist.", "Keep the window open until the bar is done."), bx, my + mh - p(44), bw, p(24), MUTED, fs, DT_LEFT);
            } else {
                d.text(t("Endgültig löschen?", "Delete permanently?"), mx + p(24), my + p(16), mw - p(48), p(40), INK, fb, DT_LEFT);
                d.text(&tf!("{} Einträge · {} · {} Dateien. Das geht nicht in den Papierkorb.", "{} items · {} · {} files. This does not go to the Recycle Bin.", m.items.len(), human(total), files), mx + p(24), my + p(56), mw - p(48), p(24), SOFT, fnm, DT_LEFT);
                let mut ly = my + p(90);
                for it in m.items.iter().take(5) {
                    d.text(&human(it.size), mx + p(24), ly, p(80), p(24), INK, fbd, DT_RIGHT);
                    d.text(&format!("{}", it.path.display()), mx + p(116), ly, mw - p(140), p(24), SOFT, fs, DT_LEFT | DT_PATH_ELLIPSIS);
                    ly += p(24);
                }
                if m.items.len() > 5 {
                    d.text(&tf!("und {} weitere", "and {} more", m.items.len() - 5), mx + p(116), ly, mw - p(140), p(24), MUTED, fs, DT_LEFT);
                }
                let warn = if m.dirty > 0 {
                    tf!("Achtung: {} nicht committete Änderungen gehen verloren.", "Warning: {} uncommitted changes will be lost.", m.dirty)
                } else if m.items.iter().any(|i| i.tag == Tag::Repo) {
                    t("Achtung: ein ganzes Projekt samt Git-Verlauf ist dabei.", "Warning: this includes a whole repository with its git history.").to_string()
                } else if m.items.iter().all(|i| i.tag == Tag::Worktree) {
                    t("Commits der Worktrees bleiben im Hauptrepo erhalten.", "Commits made in the worktrees stay in the main repository.").to_string()
                } else {
                    String::new()
                };
                d.text(&warn, mx + p(24), my + mh - p(96), mw - p(48), p(24), if m.dirty > 0 { WARN } else { MUTED }, fnm, DT_LEFT);
                d.button(t("Abbrechen  Esc", "Cancel  Esc"), mx + mw - p(400), my + mh - p(56), p(160), p(36), 0, fnm, Act::ModalCancel);
                d.button(t("Endgültig löschen", "Delete permanently"), mx + mw - p(224), my + mh - p(56), p(200), p(36), 2, fbd, Act::ModalOk);
            }
        }

        let hits = std::mem::take(&mut d.hits);
        g.hits = hits;
        g.max_scroll = max_scroll;
        BitBlt(win, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        DeleteObject(bmp);
        DeleteDC(mem);
    }
}

// ---------------------------------------------------------------- Fenster

/// Prüfhilfe: mit RUSTDISK_SHOT=<datei.bmp> speichert das Fenster sein eigenes Bild und beendet sich.
fn self_shot(g: &mut Gui, file: &str) {
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(g.hwnd, &mut rc);
        let (w, h) = (rc.right.max(1), rc.bottom.max(1));
        let win = GetDC(g.hwnd);
        let mem = CreateCompatibleDC(win);
        let bmp = CreateCompatibleBitmap(win, w, h);
        let old = SelectObject(mem, bmp);
        paint(g, mem);
        SelectObject(mem, old);
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut px = vec![0u8; (w * h * 4) as usize];
        GetDIBits(mem, bmp, 0, h as u32, px.as_mut_ptr() as *mut _, &mut bi, DIB_RGB_COLORS);
        let mut out = Vec::with_capacity(px.len() + 54);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&((px.len() + 54) as u32).to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&[0u8; 24]);
        out.extend_from_slice(&px);
        let _ = std::fs::write(file, out);
        DeleteObject(bmp);
        DeleteDC(mem);
        ReleaseDC(g.hwnd, win);
    }
}

/// Erfundene Daten für Screenshots: RUSTDISK_DEMO=1. Liest und löscht nichts.
fn load_demo(g: &mut Gui) {
    fn leaf(name: &str, mb: u64, tag: Tag, is_dir: bool) -> Node {
        Node { name: name.into(), size: mb << 20, files: if is_dir { mb * 7 + 3 } else { 1 }, is_dir, tag, children: Vec::new() }
    }
    fn dir(name: &str, tag: Tag, mut ch: Vec<Node>) -> Node {
        ch.sort_by(|a, b| b.size.cmp(&a.size));
        Node { name: name.into(), size: ch.iter().map(|c| c.size).sum(), files: ch.iter().map(|c| c.files).sum(), is_dir: true, tag, children: ch }
    }
    let d = |n: &str, mb: u64| leaf(n, mb, Tag::None, true);
    let f = |n: &str, mb: u64| leaf(n, mb, Tag::None, false);
    let wt = |n: &str, assets: u64| {
        dir(n, Tag::Worktree, vec![d("assets", assets), leaf("node_modules", 1900, Tag::NodeModules, true), d("src", 240), d("public", 310)])
    };
    let root = dir("C:\\", Tag::None, vec![
        dir("Users", Tag::None, vec![dir("dev", Tag::None, vec![
            dir("code", Tag::None, vec![
                dir("shop-app", Tag::Repo, vec![d(".git", 2100), d("assets", 3400), leaf("node_modules", 1900, Tag::NodeModules, true), d("src", 240), d("public", 310), leaf(".next", 880, Tag::BuildCache, true)]),
                wt("shop-app-redesign", 2900), wt("shop-app-checkout", 2800), wt("shop-app-perf", 2600), wt("shop-app-search", 2700), wt("shop-app-hotfix", 2500), wt("shop-app-i18n", 2400),
                dir("engine", Tag::Repo, vec![leaf("target", 14200, Tag::RustTarget, true), d(".git", 300), d("src", 90), d("benches", 40)]),
                dir("notebooks", Tag::None, vec![leaf(".venv", 5200, Tag::Venv, true), d("data", 2800), d("reports", 120)]),
            ]),
            dir("Videos", Tag::None, vec![f("talk-recording.mkv", 14800), f("screen-capture-03.mp4", 9200), f("screen-capture-02.mp4", 7600), f("screen-capture-01.mp4", 6400)]),
            dir("Downloads", Tag::None, vec![f("ubuntu-24.04.iso", 5900), f("dataset.tar.gz", 8700), d("installers", 4100), d("misc", 2300)]),
            dir("AppData", Tag::None, vec![d("Local", 26000), d("Roaming", 7000)]),
            d("Documents", 4200), d("Pictures", 11800),
        ])]),
        dir("Program Files", Tag::None, vec![d("Microsoft Visual Studio", 17500), d("Docker", 6200), d("Git", 480), d("Common Files", 2900), d("Blender", 5400), d("Steam", 8600)]),
        dir("Windows", Tag::None, vec![d("WinSxS", 11200), d("System32", 7800), d("Installer", 5400), d("SoftwareDistribution", 3900), d("Fonts", 700)]),
        d("ProgramData", 9000), f("pagefile.sys", 16000), f("hiberfil.sys", 6400),
    ]);
    fn collect(n: &Node, p: &Path, hogs: &mut Vec<Hog>) {
        for c in &n.children {
            let cp = p.join(&c.name);
            if c.tag != Tag::None && c.tag != Tag::Small {
                hogs.push(Hog { path: cp.clone(), size: c.size, files: c.files, tag: c.tag });
            }
            collect(c, &cp, hogs);
        }
    }
    let rp = PathBuf::from("C:\\");
    let mut hogs = Vec::new();
    collect(&root, &rp, &mut hogs);
    hogs.sort_by(|a, b| b.size.cmp(&a.size));
    let info = [("redesign", "08.03. 16:42", 6, Some(0)), ("checkout", "07.03. 11:05", 5, Some(4)), ("perf", "02.03. 09:30", 4, Some(0)), ("search", "21.02. 18:12", 3, Some(0)), ("hotfix", "14.02. 10:48", 2, Some(0)), ("i18n", "29.01. 15:20", 1, Some(0))];
    g.wts = hogs
        .iter()
        .filter(|h| h.tag == Tag::Worktree)
        .map(|h| {
            let name = h.path.file_name().unwrap().to_string_lossy().into_owned();
            let i = info.iter().find(|i| name.ends_with(i.0)).unwrap();
            Wt { path: h.path.clone(), repo: PathBuf::from("C:\\Users\\dev\\code\\shop-app"), size: h.size, files: h.files, branch: format!("feature/{}", i.0), when: if en() { format!("2026-{}-{} {}", &i.1[3..5], &i.1[0..2], &i.1[7..]) } else { i.1.replace(". ", ".2026 ") }, ct: i.2, dirty: i.3, loaded: true, checked: false }
        })
        .collect();
    let gb = 1u64 << 30;
    g.drives = vec![("C:\\".into(), 931 * gb, 58 * gb), ("D:\\".into(), 1863 * gb, 1120 * gb)];
    g.msg = tf!("{} Dateien, {}. 0 Ordner ohne Zugriff.", "{} files, {}. 0 folders without access.", root.files, human(root.size));
    g.root_path = rp;
    g.root = Some(root);
    g.hogs = hogs;
    g.demo = true;
}

fn tick(g: &mut Gui) -> bool {
    let mut dirty = g.scanning || g.deleting;
    if g.scanning {
        let done = g.result.lock().unwrap().take();
        if let Some((node, hogs)) = done {
            g.scan_done(node, hogs);
        }
    }
    let incoming: Vec<WtInfo> = std::mem::take(&mut *g.wt_in.lock().unwrap());
    for (path, branch, when, ct, d) in incoming {
        if let Some(w) = g.wts.iter_mut().find(|w| w.path == path) {
            w.branch = branch;
            w.when = when;
            w.ct = ct;
            w.dirty = d;
            w.loaded = true;
            dirty = true;
        }
    }
    if g.deleting {
        let done = g.del_out.lock().unwrap().take();
        if let Some(done) = done {
            g.delete_done(done);
        }
    }
    dirty
}

/// Rechtsklick oder Menütaste. at: Bildschirmposition, None bei Aufruf über die Tastatur.
fn context_menu(hwnd: HWND, at: Option<POINT>) {
    let g = app();
    if g.modal.is_some() || g.scanning {
        return;
    }
    unsafe {
        let hit = match at {
            Some(mut c) => {
                ScreenToClient(hwnd, &mut c);
                g.hits.iter().rev().find(|(r, _)| c.x >= r.left && c.x < r.right && c.y >= r.top && c.y < r.bottom)
            }
            None => g.hits.iter().find(|(_, a)| *a == Act::Row(g.sel.clone())),
        };
        let Some((rect, target)) = hit.cloned() else { return };
        let Some(item) = g.item_of(&target) else { return };
        let pos = at.unwrap_or_else(|| {
            let mut c = POINT { x: rect.left + (40.0 * g.scale) as i32, y: rect.bottom };
            ClientToScreen(hwnd, &mut c);
            c
        });
        // Im Baum wählt der Rechtsklick aus, ohne auf- oder zuzuklappen. Kacheln werden nur umrandet,
        // sonst spränge die Ansicht in den Ordner.
        let in_tree = if let Act::Row(idx) = &target {
            g.sel = idx.clone();
            true
        } else {
            false
        };
        g.ctx = Some(target);
        InvalidateRect(hwnd, null(), 0);

        let real = item.tag != Tag::Small;
        let deletable = real && item.path != g.root_path && !protected(&item.path);
        let is_file = item.path.is_file();
        let menu = CreatePopupMenu();
        // Kürzel gelten der Auswahl im Baum, deshalb stehen sie nur dort.
        let add = |id: u32, label: &str, key: &str, on: bool| {
            let text = if in_tree && !key.is_empty() { format!("{label}\t{key}") } else { label.to_string() };
            AppendMenuW(menu, MF_STRING | if on { 0 } else { MF_GRAYED }, id as usize, w16(&text).as_ptr());
        };
        let line = || {
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        };
        add(M_OPEN, t("Öffnen", "Open"), if is_file { t("Eingabe", "Enter") } else { "" }, real);
        add(M_REVEAL, t("Im Explorer anzeigen", "Show in Explorer"), "", real);
        add(M_TERMINAL, t("Terminal hier öffnen", "Open terminal here"), "", real);
        line();
        add(M_COPY_PATH, t("Pfad kopieren", "Copy path"), t("Strg+C", "Ctrl+C"), real);
        add(M_COPY_INFO, t("Name und Größe kopieren", "Copy name and size"), "", true);
        line();
        add(M_DELETE, t("Endgültig löschen …", "Delete permanently…"), t("Entf", "Del"), deletable);
        line();
        let more = shell::ShellMenu::new(hwnd, &item.path);
        AppendMenuW(menu, MF_POPUP | if real && !g.demo { 0 } else { MF_GRAYED }, more.popup as usize, w16(t("Weitere Windows-Optionen", "More Windows options")).as_ptr());
        add(M_PROPS, t("Eigenschaften", "Properties"), t("Alt+Eingabe", "Alt+Enter"), real);
        SetMenuDefaultItem(menu, M_OPEN, 0);

        SetForegroundWindow(hwnd);
        // Läuft bis das Menü zu ist, das Fenster zeichnet währenddessen weiter.
        let id = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pos.x, pos.y, hwnd, null()) as u32;
        let g = app();
        g.ctx = None;
        if id >= shell::SHELL_FIRST {
            if !more.invoke(id) {
                g.msg = tf!("Hat nicht geklappt: {}", "That did not work: {}", item.path.display());
            }
        } else if id != 0 {
            g.command(id, item);
        }
        DestroyMenu(menu);
        InvalidateRect(hwnd, null(), 0);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if APP.load(Ordering::Relaxed).is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let g = app();
    let redraw = || {
        InvalidateRect(hwnd, null(), 0);
    };
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint(g, hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_PRINTCLIENT => {
            paint(g, wp as HDC);
            0
        }
        WM_ERASEBKGND => 1,
        WM_TIMER => {
            if tick(g) {
                redraw();
            }
            if let Ok(file) = std::env::var("RUSTDISK_SHOT") {
                if std::env::var("RUSTDISK_SHOT_SCAN").is_ok() && g.scanning && g.scan_start.elapsed().as_secs() >= 6 {
                    self_shot(g, &file);
                    std::process::exit(0);
                }
                if g.root.is_some() && !g.scanning && g.wts.iter().all(|w| w.loaded) {
                    if let Ok(n) = std::env::var("RUSTDISK_SHOT_KEEP") {
                        if let (Some(grp), Ok(n)) = (g.groups().first().map(|x| x.0.clone()), n.parse()) {
                            g.act(Act::Keep(grp, n), false);
                        }
                    }
                    if let Ok(open) = std::env::var("RUSTDISK_SHOT_OPEN") {
                        let i = g.root.as_ref().and_then(|r| find_idx(r, &g.root_path, Path::new(&open)));
                        if let Some(i) = i {
                            g.select(i, false);
                        }
                    }
                    self_shot(g, &file);
                    PostQuitMessage(0);
                }
            }
            0
        }
        WM_MOUSEMOVE | WM_SIZE => {
            redraw();
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as i32;
            let step = (90.0 * g.scale) as i32;
            g.scroll = (g.scroll - delta * step / 120).clamp(0, g.max_scroll);
            redraw();
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let hit = g.hits.iter().rev().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(_, a)| a.clone());
            if let Some(a) = hit {
                g.act(a, msg == WM_LBUTTONDBLCLK);
                redraw();
            }
            0
        }
        WM_CONTEXTMENU => {
            let at = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            context_menu(hwnd, (lp != -1).then_some(at));
            0
        }
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => shell::menu_msg(msg, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp)),
        // Alt+Eingabe: Eigenschaften. WM_SYSCHAR schlucken, sonst piept Windows.
        WM_SYSKEYDOWN if wp as u16 == VK_RETURN => {
            if g.modal.is_none() && g.tab == Tab::Folders && !g.scanning {
                if let Some(item) = g.item_at(&g.sel) {
                    g.command(M_PROPS, item);
                }
            }
            redraw();
            0
        }
        WM_SYSCHAR if wp as u16 == VK_RETURN => 0,
        WM_KEYDOWN => {
            let k = wp as u16;
            if g.modal.is_some() {
                if k == VK_ESCAPE {
                    g.act(Act::ModalCancel, false);
                }
            } else if k == VK_F5 {
                g.act(Act::Rescan, false);
            } else if g.tab == Tab::Folders && g.root.is_some() && !g.scanning {
                let rows = g.flat();
                let pos = rows.iter().position(|r| r.0 == g.sel);
                match k {
                    VK_UP | VK_DOWN => {
                        let i = match (pos, k == VK_UP) {
                            (Some(i), true) => i.saturating_sub(1),
                            (Some(i), false) => (i + 1).min(rows.len().saturating_sub(1)),
                            (None, _) => 0,
                        };
                        if let Some(r) = rows.get(i) {
                            g.sel = r.0.clone();
                            g.scroll_to_sel();
                        }
                    }
                    VK_RETURN => match g.item_at(&g.sel) {
                        // lp-Bit 30: Taste wird gehalten. Eine Datei öffnet dann nicht mehrfach.
                        Some(item) if item.path.is_file() => {
                            if lp & (1 << 30) == 0 {
                                g.command(M_OPEN, item);
                            }
                        }
                        _ => {
                            let s = g.sel.clone();
                            g.select(s, true);
                        }
                    },
                    VK_C if GetKeyState(VK_CONTROL as i32) < 0 => {
                        if let Some(item) = g.item_at(&g.sel) {
                            g.command(M_COPY_PATH, item);
                        }
                    }
                    VK_RIGHT => {
                        let s = g.sel.clone();
                        g.select(s, false);
                    }
                    VK_LEFT => g.collapse_or_parent(),
                    VK_BACK => g.up(),
                    VK_DELETE => g.act(Act::DeleteSel, false),
                    _ => {}
                }
            }
            redraw();
            0
        }
        WM_DPICHANGED => {
            g.scale = (wp & 0xFFFF) as f32 / 96.0;
            g.make_fonts();
            let r = &*(lp as *const RECT);
            SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    // Ein Absturz landet als Text in %TEMP%\\rustdisk-crash.txt.
    std::panic::set_hook(Box::new(|info| {
        let _ = std::fs::write(std::env::temp_dir().join("rustdisk-crash.txt"), format!("{info}"));
    }));
    unsafe {
        init_lang();
        shell::init();
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst = GetModuleHandleW(null());
        let class = w16("rustdisk");
        let wc = WNDCLASSW {
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: inst,
            hIcon: LoadIconW(inst, 1 as *const u16),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let title = w16("rustdisk");
        let hwnd = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT, 1240, 800, null_mut(), null_mut(), inst, null());
        let dark: i32 = 1;
        DwmSetWindowAttribute(hwnd, 20, &dark as *const i32 as *const _, 4);
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;

        let gui = Box::new(Gui {
            hwnd,
            scale,
            f_big: null_mut(),
            f_norm: null_mut(),
            f_bold: null_mut(),
            f_small: null_mut(),
            tab: Tab::Folders,
            drives: drives(),
            root_path: PathBuf::new(),
            root: None,
            hogs: Vec::new(),
            sel: Vec::new(),
            expanded: HashSet::new(),
            tree_view: 400,
            scanning: false,
            scan_start: std::time::Instant::now(),
            scan_total: 0,
            counters: Arc::new(Counters::default()),
            result: Arc::new(Mutex::new(None)),
            wts: Vec::new(),
            wt_in: Arc::new(Mutex::new(Vec::new())),
            junk_checked: HashSet::new(),
            scroll: 0,
            max_scroll: 0,
            hits: Vec::new(),
            modal: None,
            deleting: false,
            del_prog: Arc::new(DelProg::default()),
            del_cur: Arc::new(Mutex::new((0, String::new()))),
            del_start: std::time::Instant::now(),
            del_out: Arc::new(Mutex::new(None)),
            msg: String::new(),
            demo: false,
            ctx: None,
        });
        let g = Box::leak(gui);
        g.make_fonts();
        APP.store(g, Ordering::Relaxed);

        // Start mit Pfad: rustdisk C:\Coding  (--tab worktrees|junk öffnet gleich den Reiter)
        if std::env::var("RUSTDISK_DEMO").is_ok() {
            load_demo(g);
        }
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--tab" {
                match args.get(i + 1).map(|s| s.as_str()) {
                    Some("worktrees") => g.tab = Tab::Worktrees,
                    Some("junk") => g.tab = Tab::Junk,
                    _ => {}
                }
                i += 2;
            } else {
                let p = PathBuf::from(&args[i]);
                let p = std::fs::canonicalize(&p)
                    .map(|c| {
                        let s = c.to_string_lossy().into_owned();
                        PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string())
                    })
                    .unwrap_or(p);
                g.start_scan(p);
                i += 1;
            }
        }

        SetWindowPos(hwnd, null_mut(), 0, 0, (1240.0 * scale) as i32, (800.0 * scale) as i32, SWP_NOMOVE | SWP_NOZORDER);
        // Im Prüfmodus bleibt das Fenster unsichtbar.
        if std::env::var("RUSTDISK_SHOT").is_err() {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }
        SetTimer(hwnd, 1, 120, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
