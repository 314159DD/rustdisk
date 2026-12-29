// Alles, was mit der Windows-Shell spricht: öffnen, Zwischenablage, Eigenschaften, Kontextmenü.
use std::cell::Cell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::OleInitialize;
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::engine::wide;

/// Befehlsnummern der Shell-Einträge. Eigene Einträge liegen darunter.
pub const SHELL_FIRST: u32 = 0x1000;
const SHELL_LAST: u32 = 0x7FFF;

fn w16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Einmal beim Start: OLE für die Shell-Erweiterungen, dunkle Menüs passend zum Fenster.
pub fn init() {
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetNtVersionNumbers(major: *mut u32, minor: *mut u32, build: *mut u32);
    }
    unsafe {
        OleInitialize(null());
        // SetPreferredAppMode ist nur über die Ordnungszahl 135 erreichbar und erst ab Build 18362 diese Funktion.
        let (mut major, mut minor, mut build) = (0, 0, 0);
        RtlGetNtVersionNumbers(&mut major, &mut minor, &mut build);
        if (build & 0xFFFF) < 18362 {
            return;
        }
        let ux = LoadLibraryExW(w16("uxtheme.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if ux.is_null() {
            return;
        }
        if let Some(f) = GetProcAddress(ux, 135 as *const u8) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_mode(2); // ForceDark
        }
    }
}

fn execute(hwnd: HWND, file: &Path, params: Option<&str>, dir: Option<&Path>) -> bool {
    let (file, params, dir) = (wide(file), params.map(w16), dir.map(wide));
    let ptr = |v: &Option<Vec<u16>>| v.as_ref().map_or(null(), |v| v.as_ptr());
    unsafe { ShellExecuteW(hwnd, null(), file.as_ptr(), ptr(&params), ptr(&dir), SW_SHOWNORMAL) as isize > 32 }
}

/// Öffnet eine Datei mit ihrem Programm, einen Ordner im Explorer.
pub fn open(hwnd: HWND, p: &Path) -> bool {
    execute(hwnd, p, None, p.parent())
}

/// Windows Terminal, sonst die Eingabeaufforderung. Feste Programmpfade, damit nie eine
/// gleichnamige exe aus dem Zielordner startet.
pub fn terminal(hwnd: HWND, dir: &Path) -> bool {
    let wt = std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join(r"Microsoft\WindowsApps\wt.exe"));
    if wt.is_some_and(|wt| wt.symlink_metadata().is_ok() && execute(hwnd, &wt, Some("-d ."), Some(dir))) {
        return true;
    }
    let sys = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    execute(hwnd, &PathBuf::from(sys).join(r"System32\cmd.exe"), None, Some(dir))
}

pub fn properties(hwnd: HWND, p: &Path) -> bool {
    let (file, verb) = (wide(p), w16("properties"));
    unsafe {
        let mut i: SHELLEXECUTEINFOW = std::mem::zeroed();
        i.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        i.fMask = SEE_MASK_INVOKEIDLIST;
        i.hwnd = hwnd;
        i.lpVerb = verb.as_ptr();
        i.lpFile = file.as_ptr();
        i.nShow = SW_SHOWNORMAL;
        ShellExecuteExW(&mut i) != 0
    }
}

pub fn copy_text(hwnd: HWND, s: &str) -> bool {
    let text = w16(s);
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let mem = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2);
        let dst = GlobalLock(mem) as *mut u16;
        let mut ok = false;
        if !dst.is_null() {
            std::ptr::copy_nonoverlapping(text.as_ptr(), dst, text.len());
            GlobalUnlock(mem);
            ok = !SetClipboardData(13, mem).is_null(); // CF_UNICODETEXT
        }
        if !ok {
            GlobalFree(mem);
        }
        CloseClipboard();
        ok
    }
}

/// Shell-Adresse eines Pfads, gibt sich selbst frei.
struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn new(p: &Path) -> Option<Pidl> {
        let mut out = null_mut();
        let hr = unsafe { SHParseDisplayName(wide(p).as_ptr(), null_mut(), &mut out, 0, null_mut()) };
        (hr >= 0 && !out.is_null()).then_some(Pidl(out))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(self.0 as *const c_void) }
    }
}

/// Öffnet den übergeordneten Ordner und markiert den Eintrag darin.
pub fn reveal(p: &Path) -> bool {
    Pidl::new(p).is_some_and(|id| unsafe { SHOpenFolderAndSelectItems(id.0, 0, null(), 0) >= 0 })
}

// ---------------------------------------------------------------- COM, nur die benutzten Methoden

const IID_SHELL_FOLDER: GUID = GUID::from_u128(0x000214E6_0000_0000_C000_000000000046);
const IID_CONTEXT_MENU: GUID = GUID::from_u128(0x000214E4_0000_0000_C000_000000000046);
const IID_CONTEXT_MENU2: GUID = GUID::from_u128(0x000214F4_0000_0000_C000_000000000046);
const IID_CONTEXT_MENU3: GUID = GUID::from_u128(0xBCFCE0A0_EC17_11D0_8D10_00A0C90F2719);

#[repr(C)]
struct Unknown {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct FolderVtbl {
    base: Unknown,
    skipped: [usize; 7], // ParseDisplayName bis GetAttributesOf
    get_ui_object: unsafe extern "system" fn(*mut c_void, HWND, u32, *const *const ITEMIDLIST, *const GUID, *mut u32, *mut *mut c_void) -> HRESULT,
}

/// IContextMenu, IContextMenu2 und IContextMenu3. Die letzten beiden Methoden gibt es nur in 2 und 3.
#[repr(C)]
struct MenuVtbl {
    base: Unknown,
    query_menu: unsafe extern "system" fn(*mut c_void, HMENU, u32, u32, u32, u32) -> HRESULT,
    invoke: unsafe extern "system" fn(*mut c_void, *const CMINVOKECOMMANDINFOEX) -> HRESULT,
    command_string: unsafe extern "system" fn(*mut c_void, usize, u32, *mut u32, *mut u16, u32) -> HRESULT,
    handle2: unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM) -> HRESULT,
    handle3: unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM, *mut LRESULT) -> HRESULT,
}

/// Besitzt eine COM-Referenz.
struct Com(*mut c_void);

impl Com {
    unsafe fn vtbl<T>(&self) -> &T {
        &**(self.0 as *mut *mut T)
    }
    fn query(&self, iid: &GUID) -> Option<Com> {
        let mut out = null_mut();
        let hr = unsafe { (self.vtbl::<Unknown>().query)(self.0, iid, &mut out) };
        (hr >= 0 && !out.is_null()).then_some(Com(out))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { (self.vtbl::<Unknown>().release)(self.0) };
    }
}

fn context_menu(hwnd: HWND, p: &Path) -> Option<Com> {
    let id = Pidl::new(p)?;
    unsafe {
        let (mut folder, mut child) = (null_mut(), null_mut());
        if SHBindToParent(id.0, &IID_SHELL_FOLDER, &mut folder, &mut child) < 0 {
            return None;
        }
        let folder = Com(folder);
        let child = child as *const ITEMIDLIST;
        let mut menu = null_mut();
        let hr = (folder.vtbl::<FolderVtbl>().get_ui_object)(folder.0, hwnd, 1, &child, &IID_CONTEXT_MENU, null_mut(), &mut menu);
        (hr >= 0 && !menu.is_null()).then_some(Com(menu))
    }
}

/// Untermenü mit den Einträgen von Windows und installierten Programmen.
/// Wird erst beim Aufklappen gefüllt, weil manche Erweiterungen langsam laden.
pub struct ShellMenu {
    hwnd: HWND,
    path: PathBuf,
    pub popup: HMENU,
    menu: std::cell::OnceCell<Option<Com>>,
    menu2: std::cell::OnceCell<Com>,
    menu3: std::cell::OnceCell<Com>,
}

thread_local! {
    /// Das offene Untermenü, für die Nachrichten während TrackPopupMenuEx.
    static ACTIVE: Cell<*const ShellMenu> = const { Cell::new(null()) };
}

impl ShellMenu {
    pub fn new(hwnd: HWND, path: &Path) -> Box<ShellMenu> {
        let popup = unsafe {
            let m = CreatePopupMenu();
            AppendMenuW(m, MF_STRING | MF_GRAYED, 0, w16("…").as_ptr());
            m
        };
        let m = Box::new(ShellMenu { hwnd, path: path.to_path_buf(), popup, menu: Default::default(), menu2: Default::default(), menu3: Default::default() });
        ACTIVE.set(&*m);
        m
    }

    fn fill(&self) {
        self.menu.get_or_init(|| unsafe {
            let m = context_menu(self.hwnd, &self.path)?;
            let v = m.vtbl::<MenuVtbl>();
            RemoveMenu(self.popup, 0, MF_BYPOSITION);
            (v.query_menu)(m.0, self.popup, 0, SHELL_FIRST, SHELL_LAST, CMF_NORMAL);
            // Löschen gibt es nur über rustdisk: mit Rückfrage, Schutz und aktualisiertem Baum.
            for pos in (0..GetMenuItemCount(self.popup)).rev() {
                let id = GetMenuItemID(self.popup, pos);
                if !(SHELL_FIRST..=SHELL_LAST).contains(&id) {
                    continue;
                }
                let mut verb = [0u16; 64];
                let hr = (v.command_string)(m.0, (id - SHELL_FIRST) as usize, GCS_VERBW, null_mut(), verb.as_mut_ptr(), 63);
                let len = verb.iter().position(|&c| c == 0).unwrap_or(0);
                if hr >= 0 && String::from_utf16_lossy(&verb[..len]).eq_ignore_ascii_case("delete") {
                    DeleteMenu(self.popup, pos as u32, MF_BYPOSITION);
                }
            }
            if let Some(c) = m.query(&IID_CONTEXT_MENU2) {
                let _ = self.menu2.set(c);
            }
            if let Some(c) = m.query(&IID_CONTEXT_MENU3) {
                let _ = self.menu3.set(c);
            }
            Some(m)
        });
    }

    pub fn invoke(&self, id: u32) -> bool {
        let Some(Some(m)) = self.menu.get() else { return false };
        let dir = wide(self.path.parent().unwrap_or(&self.path));
        let verb = (id - SHELL_FIRST) as usize;
        unsafe {
            let mut i: CMINVOKECOMMANDINFOEX = std::mem::zeroed();
            i.cbSize = std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32;
            i.fMask = SEE_MASK_UNICODE;
            i.hwnd = self.hwnd;
            i.lpVerb = verb as *const u8;
            i.lpVerbW = verb as *const u16;
            i.lpDirectoryW = dir.as_ptr();
            i.nShow = SW_SHOWNORMAL;
            (m.vtbl::<MenuVtbl>().invoke)(m.0, &i) >= 0
        }
    }
}

impl Drop for ShellMenu {
    fn drop(&mut self) {
        ACTIVE.set(null());
    }
}

/// Menünachrichten an das Untermenü. None: nicht zuständig, normal weiterbehandeln.
pub fn menu_msg(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let m = unsafe { ACTIVE.get().as_ref()? };
    if msg == WM_INITMENUPOPUP && wp as HMENU == m.popup && m.menu.get().is_none() {
        m.fill();
        return Some(0);
    }
    unsafe {
        if let Some(c) = m.menu3.get() {
            let mut r = 0;
            return ((c.vtbl::<MenuVtbl>().handle3)(c.0, msg, wp, lp, &mut r) >= 0).then_some(r);
        }
        if msg == WM_MENUCHAR {
            return None;
        }
        let c = m.menu2.get()?;
        ((c.vtbl::<MenuVtbl>().handle2)(c.0, msg, wp, lp) >= 0).then_some(if msg == WM_INITMENUPOPUP { 0 } else { 1 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_menu_lists_windows_entries_without_delete() {
        init();
        let dir = std::env::temp_dir().join(format!("rustdisk test ä {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = ShellMenu::new(null_mut(), &dir);
        menu_msg(WM_INITMENUPOPUP, m.popup as WPARAM, 0);
        let mut verbs = Vec::new();
        unsafe {
            let com = m.menu.get().unwrap().as_ref().expect("no shell menu");
            for pos in 0..GetMenuItemCount(m.popup) {
                let id = GetMenuItemID(m.popup, pos);
                if (SHELL_FIRST..=SHELL_LAST).contains(&id) {
                    let mut verb = [0u16; 64];
                    if (com.vtbl::<MenuVtbl>().command_string)(com.0, (id - SHELL_FIRST) as usize, GCS_VERBW, null_mut(), verb.as_mut_ptr(), 63) >= 0 {
                        verbs.push(String::from_utf16_lossy(&verb).trim_end_matches('\0').to_lowercase());
                    }
                }
            }
            DestroyMenu(m.popup);
        }
        std::fs::remove_dir(&dir).unwrap();
        assert!(verbs.iter().any(|v| v == "properties"), "{verbs:?}");
        assert!(!verbs.iter().any(|v| v == "delete"), "{verbs:?}");
    }
}
