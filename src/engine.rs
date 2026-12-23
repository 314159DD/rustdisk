// Kern von rustdisk: Scan, Erkennung, Löschen. Keine Oberfläche.
#![allow(dead_code)]

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use rayon::prelude::*;

/// git ohne aufblitzendes Konsolenfenster.
pub fn git() -> Command {
    let mut c = Command::new("git");
    c.creation_flags(0x0800_0000);
    c
}

/// Dateien unter dieser Größe werden pro Ordner zu einer Zeile zusammengefasst.
pub const MIN_FILE: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    None,
    Small,
    Repo,
    Worktree,
    NodeModules,
    RustTarget,
    Venv,
    BuildCache,
}

impl Tag {
    pub fn label(self) -> &'static str {
        match self {
            Tag::Repo => t("PROJEKT", "REPO"),
            Tag::Worktree => "WORKTREE",
            Tag::NodeModules => "node_modules",
            Tag::RustTarget => "rust-target",
            Tag::Venv => "venv",
            Tag::BuildCache => "build-cache",
            _ => "",
        }
    }
    pub fn is_junk(self) -> bool {
        matches!(self, Tag::NodeModules | Tag::RustTarget | Tag::Venv | Tag::BuildCache)
    }
}

pub struct Node {
    pub name: String,
    pub size: u64,
    pub files: u64,
    pub is_dir: bool,
    pub tag: Tag,
    pub children: Vec<Node>,
}

pub struct Hog {
    pub path: PathBuf,
    pub size: u64,
    pub files: u64,
    pub tag: Tag,
}

#[derive(Default)]
pub struct Counters {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub errors: AtomicU64,
}

// ---------------------------------------------------------------- Scan

pub fn is_linked_worktree(dir: &Path) -> bool {
    // Ein verknüpfter Worktree hat eine Datei ".git" mit "gitdir: .../.git/worktrees/<name>".
    match fs::read_to_string(dir.join(".git")) {
        Ok(s) => s.replace('\\', "/").contains("/worktrees/"),
        Err(_) => false,
    }
}

/// Was im Elternordner liegt. Nur daneben zählt ein Ordner als Build-Müll.
#[derive(Clone, Copy, Default)]
pub struct Marks {
    pub node: bool,  // package.json
    pub cargo: bool, // Cargo.toml
    pub py: bool,    // pyproject.toml, requirements*.txt, setup.py, Pipfile, *.py, *.ipynb
}

/// Orte, an denen installierte Programme liegen: dort ist nichts Build-Müll.
/// AppData, Program Files, ProgramData, Windows und Punkt-Ordner direkt im Benutzerordner
/// (.vscode, .cargo, .local und ähnliche). Globale npm-Pakete und pipx-Werkzeuge liegen genau dort.
pub fn installed_location(p: &Path) -> bool {
    let parts: Vec<String> = p
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    if parts.iter().any(|s| matches!(s.as_str(), "appdata" | "program files" | "program files (x86)" | "programdata" | "windows" | "$recycle.bin")) {
        return true;
    }
    parts.len() >= 3 && parts[0] == "users" && parts[2].starts_with('.')
}

pub fn scan(path: &Path, name: String, inside: bool, par: Marks, c: &Counters, hogs: &Mutex<Vec<Hog>>) -> Node {
    let mut node = Node { name, size: 0, files: 0, is_dir: true, tag: Tag::None, children: Vec::new() };
    let rd = match fs::read_dir(path) {
        Ok(rd) => rd,
        Err(_) => {
            c.errors.fetch_add(1, Ordering::Relaxed);
            return node;
        }
    };
    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
    let (mut small_size, mut small_count) = (0u64, 0u64);
    let (mut git_file, mut git_dir, mut cachedir, mut pyvenv) = (false, false, false, false);
    let mut own = Marks::default();

    for e in rd.flatten() {
        let ft = match e.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        // Verknüpfungen und Junctions nicht verfolgen, sonst wird doppelt gezählt.
        if ft.is_symlink() {
            continue;
        }
        let fname = e.file_name().to_string_lossy().into_owned();
        if ft.is_dir() {
            if fname == ".git" {
                git_dir = true;
            }
            subdirs.push((e.path(), fname));
        } else {
            match fname.as_str() {
                ".git" => git_file = true,
                "CACHEDIR.TAG" | ".rustc_info.json" => cachedir = true,
                "pyvenv.cfg" => pyvenv = true,
                "package.json" => own.node = true,
                "Cargo.toml" => own.cargo = true,
                "pyproject.toml" | "setup.py" | "setup.cfg" | "Pipfile" => own.py = true,
                f if f.ends_with(".py") || f.ends_with(".ipynb") || (f.starts_with("requirements") && f.ends_with(".txt")) => own.py = true,
                _ => {}
            }
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            c.files.fetch_add(1, Ordering::Relaxed);
            c.bytes.fetch_add(len, Ordering::Relaxed);
            node.size += len;
            node.files += 1;
            if len >= MIN_FILE {
                node.children.push(Node { name: fname, size: len, files: 1, is_dir: false, tag: Tag::None, children: Vec::new() });
            } else {
                small_size += len;
                small_count += 1;
            }
        }
    }

    if !inside {
        let lower = node.name.to_lowercase();
        // Build-Müll nur neben der Projektdatei, die ihn wieder erzeugen kann,
        // und nie dort, wo installierte Programme liegen.
        let junk = match lower.as_str() {
            "node_modules" if par.node => Tag::NodeModules,
            "target" if cachedir && par.cargo => Tag::RustTarget,
            ".venv" | "venv" | "env" if pyvenv && par.py => Tag::Venv,
            ".next" | ".nuxt" | ".turbo" | ".parcel-cache" if par.node => Tag::BuildCache,
            _ => Tag::None,
        };
        node.tag = match junk {
            t if t != Tag::None && !installed_location(path) => t,
            _ if git_file && is_linked_worktree(path) => Tag::Worktree,
            _ if git_dir => Tag::Repo,
            _ => Tag::None,
        };
    }
    let child_inside = inside || node.tag.is_junk();

    let dirs: Vec<Node> = subdirs
        .into_par_iter()
        .map(|(p, n)| scan(&p, n, child_inside, own, c, hogs))
        .collect();
    for d in dirs {
        node.size += d.size;
        node.files += d.files;
        node.children.push(d);
    }
    if small_count > 0 {
        node.children.push(Node {
            name: if en() { format!("<{} small files>", small_count) } else { format!("<{} kleine Dateien>", small_count) },
            size: small_size,
            files: small_count,
            is_dir: false,
            tag: Tag::Small,
            children: Vec::new(),
        });
    }
    node.children.sort_unstable_by(|a, b| b.size.cmp(&a.size));

    if node.tag != Tag::None {
        hogs.lock().unwrap().push(Hog { path: path.to_path_buf(), size: node.size, files: node.files, tag: node.tag });
    }
    node
}

pub fn run_scan(root: &Path, c: &Counters) -> (Node, Vec<Hog>) {
    let hogs = Mutex::new(Vec::new());
    let node = scan(root, root.to_string_lossy().into_owned(), false, Marks::default(), c, &hogs);
    let mut hogs = hogs.into_inner().unwrap();
    hogs.sort_unstable_by(|a, b| b.size.cmp(&a.size));
    (node, hogs)
}

// ---------------------------------------------------------------- Windows

#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDiskFreeSpaceExW(dir: *const u16, free_avail: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
}

#[repr(C)]
pub struct ShFileOp {
    pub hwnd: isize,
    pub func: u32,
    pub from: *const u16,
    pub to: *const u16,
    pub flags: u16,
    pub aborted: i32,
    pub name_map: *mut core::ffi::c_void,
    pub title: *const u16,
}

#[link(name = "shell32")]
extern "system" {
    fn SHFileOperationW(op: *mut ShFileOp) -> i32;
}

pub fn wide(s: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_os_str().encode_wide().chain([0, 0]).collect()
}

pub fn disk_space(p: &Path) -> Option<(u64, u64)> {
    let mut comps = p.components();
    let prefix = comps.next()?;
    let root = PathBuf::from(format!("{}\\", prefix.as_os_str().to_string_lossy()));
    let w = wide(&root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 { Some((total, free)) } else { None }
}

pub fn drives() -> Vec<(String, u64, u64)> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) != 0 {
            let name = format!("{}:\\", (b'A' + i as u8) as char);
            if let Some((total, free)) = disk_space(Path::new(&name)) {
                out.push((name, total, free));
            }
        }
    }
    out
}

pub fn recycle(p: &Path) -> bool {
    let w = wide(p);
    let mut op = ShFileOp {
        hwnd: 0,
        func: 3,                        // FO_DELETE
        from: w.as_ptr(),
        to: std::ptr::null(),
        flags: 0x40 | 0x10 | 0x4 | 0x400, // ALLOWUNDO | NOCONFIRMATION | SILENT | NOERRORUI
        aborted: 0,
        name_map: std::ptr::null_mut(),
        title: std::ptr::null(),
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    r == 0 && op.aborted == 0
}

// ---------------------------------------------------------------- Löschen

/// Löscht rekursiv, folgt keinen Verknüpfungen, hebt Schreibschutz auf. Gibt die Zahl der Fehler zurück.
/// Fortschritt eines Löschlaufs, wird vom Fenster mitgelesen.
#[derive(Default)]
pub struct DelProg {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
}

pub fn rm_all(p: &Path) -> u64 {
    rm_all_p(p, &DelProg::default())
}

pub fn rm_all_p(p: &Path, pr: &DelProg) -> u64 {
    let md = match fs::symlink_metadata(p) {
        Ok(md) => md,
        Err(_) => return 1,
    };
    let ft = md.file_type();
    if ft.is_symlink() {
        return if fs::remove_dir(p).is_ok() || fs::remove_file(p).is_ok() { 0 } else { 1 };
    }
    if ft.is_dir() {
        let mut errs = 0;
        match fs::read_dir(p) {
            Ok(rd) => {
                let entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                errs += entries.par_iter().map(|e| rm_all_p(e, pr)).sum::<u64>();
            }
            Err(_) => return 1,
        }
        if fs::remove_dir(p).is_err() {
            unlock(p, &md);
            if fs::remove_dir(p).is_err() {
                errs += 1;
            }
        }
        errs
    } else {
        let mut ok = fs::remove_file(p).is_ok();
        if !ok {
            unlock(p, &md);
            ok = fs::remove_file(p).is_ok();
        }
        if ok {
            pr.files.fetch_add(1, Ordering::Relaxed);
            pr.bytes.fetch_add(md.len(), Ordering::Relaxed);
            0
        } else {
            1
        }
    }
}

pub fn unlock(p: &Path, md: &fs::Metadata) {
    let mut perm = md.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    let _ = fs::set_permissions(p, perm);
}

/// Hauptrepo eines Worktrees: aus ".git" den Pfad bis vor "/worktrees/" lesen.
pub fn main_gitdir(worktree: &Path) -> Option<PathBuf> {
    let s = fs::read_to_string(worktree.join(".git")).ok()?;
    let line = s.lines().find(|l| l.starts_with("gitdir:"))?;
    let g = line["gitdir:".len()..].trim().replace('\\', "/");
    let idx = g.find("/worktrees/")?;
    Some(PathBuf::from(&g[..idx]))
}

pub fn dirty_count(worktree: &Path) -> Option<usize> {
    let out = git().arg("-C").arg(worktree).args(["status", "--porcelain"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).count())
}

pub fn protected(p: &Path) -> bool {
    let s = p.to_string_lossy().to_lowercase();
    let s = s.trim_end_matches('\\');
    if p.components().count() <= 2 && p.parent().map(|x| x.parent().is_none()).unwrap_or(true) && s.len() <= 3 {
        return true;
    }
    let tail = if s.len() > 2 { &s[2..] } else { "" };
    tail.is_empty()
        || tail == "\\windows"
        || tail.starts_with("\\windows\\")
        || tail == "\\users"
        || tail == "\\program files"
        || tail == "\\program files (x86)"
        || tail == "\\programdata"
}

// ---------------------------------------------------------------- Baum

pub fn node_at<'a>(root: &'a Node, idx: &[usize]) -> &'a Node {
    let mut n = root;
    for &i in idx {
        n = &n.children[i];
    }
    n
}

pub fn path_of(root_path: &Path, root: &Node, idx: &[usize]) -> PathBuf {
    let mut p = root_path.to_path_buf();
    let mut n = root;
    for &i in idx {
        n = &n.children[i];
        p.push(&n.name);
    }
    p
}

pub fn remove_at(root: &mut Node, idx: &[usize]) -> (u64, u64) {
    if idx.len() == 1 {
        let gone = root.children.remove(idx[0]);
        root.size -= gone.size;
        root.files -= gone.files;
        return (gone.size, gone.files);
    }
    let (s, f) = remove_at(&mut root.children[idx[0]], &idx[1..]);
    root.size -= s;
    root.files -= f;
    root.children.sort_by(|a, b| b.size.cmp(&a.size));
    (s, f)
}

pub fn find_idx(root: &Node, root_path: &Path, target: &Path) -> Option<Vec<usize>> {
    let rel = target.strip_prefix(root_path).ok()?;
    let mut n = root;
    let mut idx = Vec::new();
    for comp in rel.components() {
        let name = comp.as_os_str().to_string_lossy();
        let i = n.children.iter().position(|c| c.name == name)?;
        idx.push(i);
        n = &n.children[i];
    }
    Some(idx)
}

// ---------------------------------------------------------------- Sprache

static EN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// Deutsch auf einem deutschen Windows, sonst Englisch. RUSTDISK_LANG=de oder en erzwingt es.
pub fn init_lang() {
    let en = match std::env::var("RUSTDISK_LANG").as_deref() {
        Ok("de") => false,
        Ok("en") => true,
        _ => (unsafe { GetUserDefaultUILanguage() } & 0x3ff) != 0x07,
    };
    EN.store(en, Ordering::Relaxed);
}

pub fn en() -> bool {
    EN.load(Ordering::Relaxed)
}

pub fn t(de: &'static str, en_text: &'static str) -> &'static str {
    if en() { en_text } else { de }
}

pub fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{} B", b) } else { format!("{:.1} {}", v, U[i]) }
}

pub fn bar(part: u64, whole: u64, width: usize) -> String {
    let filled = if whole == 0 { 0 } else { ((part as f64 / whole as f64) * width as f64).round() as usize };
    let filled = filled.min(width);
    format!("{}{}", "#".repeat(filled), ".".repeat(width - filled))
}

pub fn clip(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        s.to_string()
    } else if w > 1 {
        let mut out: String = s.chars().take(w - 1).collect();
        out.push('…');
        out
    } else {
        String::new()
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        // Nicht im Temp-Ordner: der liegt unter AppData und gilt als Ort für installierte Programme.
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("rustdisk-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn scan_tags_and_sizes() {
        let t = tmp("scan");
        fs::create_dir_all(t.join("proj/.git")).unwrap();
        fs::create_dir_all(t.join("proj/node_modules/a/node_modules")).unwrap();
        fs::write(t.join("proj/package.json"), "{}").unwrap();
        // Wie ein global installiertes Paket: kein package.json daneben, also kein Build-Müll.
        fs::create_dir_all(t.join("global/node_modules/tool")).unwrap();
        fs::write(t.join("global/node_modules/tool/cli.js"), vec![0u8; 500]).unwrap();
        // venv ohne Projekt daneben (pipx-artig) und eins im Projekt
        fs::create_dir_all(t.join("tools/venv")).unwrap();
        fs::write(t.join("tools/venv/pyvenv.cfg"), "x").unwrap();
        fs::create_dir_all(t.join("proj/.venv")).unwrap();
        fs::write(t.join("proj/.venv/pyvenv.cfg"), "x").unwrap();
        fs::write(t.join("proj/requirements.txt"), "x").unwrap();
        fs::write(t.join("proj/node_modules/a/x.bin"), vec![0u8; 3000]).unwrap();
        fs::create_dir_all(t.join("wt")).unwrap();
        fs::write(t.join("wt/.git"), "gitdir: C:/x/proj/.git/worktrees/wt\n").unwrap();
        fs::write(t.join("wt/big.bin"), vec![0u8; 2 << 20]).unwrap();
        fs::create_dir_all(t.join("sub")).unwrap();
        fs::write(t.join("sub/.git"), "gitdir: ../.git/modules/sub\n").unwrap();

        let c = Counters::default();
        let (root, hogs) = run_scan(&t, &c);
        assert_eq!(root.children[0].name, "wt");
        assert!(root.children[0].tag == Tag::Worktree);
        assert_eq!(root.size, (2 << 20) + 3000 + 36 + 28 + 2 + 500 + 1 + 1 + 1);
        let tags: Vec<&str> = hogs.iter().map(|h| h.tag.label()).collect();
        assert_eq!(tags.iter().filter(|t| **t == "WORKTREE").count(), 1, "submodule must not count as worktree");
        assert_eq!(tags.iter().filter(|t| **t == "node_modules").count(), 1, "only the project's node_modules, once");
        assert_eq!(tags.iter().filter(|t| **t == "venv").count(), 1, "only the venv beside a project file");
        assert!(!hogs.iter().any(|h| h.path.starts_with(t.join("global")) || h.path.starts_with(t.join("tools"))));
        assert_eq!(tags.iter().filter(|t| **t == "PROJEKT").count(), 1);
        assert_eq!(main_gitdir(&t.join("wt")).unwrap(), PathBuf::from("C:/x/proj/.git"));

        let mut root = root;
        let idx = find_idx(&root, &t, &t.join("proj").join("node_modules")).unwrap();
        let before = root.size;
        let (s, _) = remove_at(&mut root, &idx);
        assert_eq!(s, 3000);
        assert_eq!(root.size, before - 3000);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn rm_all_handles_readonly_and_keeps_link_targets() {
        let t = tmp("rm");
        let keep = t.join("keep");
        let victim = t.join("victim");
        fs::create_dir_all(keep.join("inner")).unwrap();
        fs::write(keep.join("inner/data.txt"), "bleibt").unwrap();
        fs::create_dir_all(victim.join("deep/er")).unwrap();
        let ro = victim.join("deep/er/ro.txt");
        fs::write(&ro, "x").unwrap();
        let mut perm = fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&ro, perm).unwrap();
        // Junction in den Ordner, der bleiben soll.
        let st = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(victim.join("link"))
            .arg(&keep)
            .output()
            .unwrap();
        assert!(st.status.success(), "mklink failed");

        assert_eq!(rm_all(&victim), 0);
        assert!(!victim.exists());
        assert!(keep.join("inner/data.txt").exists(), "target of junction must survive");
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn installed_locations_are_never_junk() {
        for p in [
            "C:\\Users\\dev\\AppData\\Roaming\\npm\\node_modules",
            "C:\\Users\\dev\\AppData\\Roaming\\fnm\\node-versions\\v24\\installation\\node_modules",
            "C:\\Program Files\\nodejs\\node_modules",
            "C:\\Users\\dev\\.vscode\\extensions\\x\\node_modules",
            "C:\\Users\\dev\\.local\\pipx\\venvs\\tool",
            "D:\\ProgramData\\x\\node_modules",
        ] {
            assert!(installed_location(Path::new(p)), "{p}");
        }
        for p in ["C:\\code\\shop\\node_modules", "C:\\Users\\dev\\code\\shop\\node_modules", "D:\\work\\api\\.venv"] {
            assert!(!installed_location(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn protected_paths() {
        assert!(protected(Path::new("C:\\")));
        assert!(protected(Path::new("C:\\Windows")));
        assert!(protected(Path::new("C:\\Windows\\System32")));
        assert!(protected(Path::new("C:\\Users")));
        assert!(protected(Path::new("D:\\Program Files")));
        assert!(!protected(Path::new("C:\\Coding\\projekt\\node_modules")));
        assert!(!protected(Path::new("C:\\Users\\dev\\Downloads\\alt")));
    }
}
