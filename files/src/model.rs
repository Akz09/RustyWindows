//! Folder contents, sorting, renaming and text editing: everything testable without a window.
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::Storage::FileSystem::*;
use ui::windows::Win32::UI::Shell::*;

#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub hidden: bool,
    /// Bytes; for a drive, its capacity.
    pub size: u64,
    /// Free bytes, drives only.
    pub free: u64,
    /// FILETIME of the last change.
    pub time: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum SortBy {
    Name,
    Date,
    Kind,
    Size,
}

const PICTURES: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "tif", "tiff", "mp4", "mkv", "mov", "avi", "webm", "pdf",
];
/// Files whose icon differs from file to file.
const OWN_ICON: &[&str] = &["exe", "lnk", "ico", "url", "cur", "ani", "msi", "scr", "appref-ms"];

impl Entry {
    pub fn ext(&self) -> String {
        if self.is_dir {
            return String::new();
        }
        self.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
    }
    pub fn kind(&self) -> String {
        match self.ext() {
            _ if self.is_dir => "Folder".into(),
            e if e.is_empty() => "File".into(),
            e if e == "lnk" => "Shortcut".into(),
            e => format!("{} file", e.to_uppercase()),
        }
    }
    pub fn icon_key(&self, thumbs: bool) -> String {
        let (p, e) = (self.path.to_string_lossy(), self.ext());
        if thumbs && PICTURES.contains(&e.as_str()) {
            format!("thumb:{p}")
        } else if self.is_dir || OWN_ICON.contains(&e.as_str()) {
            p.to_string()
        } else {
            format!("ext:{e}|{p}")
        }
    }
}

pub fn list(dir: &Path) -> std::io::Result<Vec<Entry>> {
    use std::os::windows::fs::MetadataExt;
    let mut v = vec![];
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        let Ok(m) = e.metadata() else { continue };
        let attr = m.file_attributes();
        if attr & 6 == 6 {
            continue; // hidden system files, as Explorer does by default
        }
        // A junction or folder symlink is not a "dir" to Rust, but the attribute says it is one.
        v.push(Entry {
            name: e.file_name().to_string_lossy().to_string(),
            path: e.path(),
            is_dir: attr & 16 != 0,
            hidden: attr & 2 != 0,
            size: m.len(),
            free: 0,
            time: m.last_write_time(),
        });
    }
    Ok(v)
}

pub fn drives() -> Vec<Entry> {
    let mut v = vec![];
    unsafe {
        let bits = GetLogicalDrives();
        for i in 0..26u8 {
            if bits & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i) as char;
            let root = format!("{letter}:\\");
            let r = HSTRING::from(&root);
            let (mut total, mut free) = (0u64, 0u64);
            let _ = GetDiskFreeSpaceExW(&r, Some(&mut free), Some(&mut total), None);
            let mut label = [0u16; 64];
            let _ = GetVolumeInformationW(&r, Some(&mut label), None, None, None, None);
            let n = label.iter().position(|c| *c == 0).unwrap_or(0);
            let mut name = String::from_utf16_lossy(&label[..n]);
            if name.is_empty() {
                name = match GetDriveTypeW(&r) {
                    2 => "Removable drive",
                    4 => "Network drive",
                    5 => "Disc drive",
                    _ => "Local disk",
                }
                .into();
            }
            v.push(Entry {
                name: format!("{name} ({letter}:)"),
                path: root.into(),
                is_dir: true,
                size: total,
                free,
                ..Default::default()
            });
        }
    }
    v
}

fn natural(a: &str, b: &str) -> Ordering {
    unsafe { StrCmpLogicalW(&HSTRING::from(a), &HSTRING::from(b)) }.cmp(&0)
}

pub fn arrange(all: &[Entry], filter: &str, by: SortBy, desc: bool) -> Vec<usize> {
    let q = filter.trim().to_lowercase();
    let mut v: Vec<usize> =
        (0..all.len()).filter(|i| q.is_empty() || all[*i].name.to_lowercase().contains(&q)).collect();
    v.sort_by(|a, b| {
        let (a, b) = (&all[*a], &all[*b]);
        let o = match by {
            SortBy::Name => Ordering::Equal,
            SortBy::Date => a.time.cmp(&b.time),
            SortBy::Kind => a.ext().cmp(&b.ext()),
            SortBy::Size => a.size.cmp(&b.size),
        };
        let o = o.then_with(|| natural(&a.name, &b.name));
        // Folders stay on top whichever way the rest is sorted.
        b.is_dir.cmp(&a.is_dir).then(if desc { o.reverse() } else { o })
    });
    v
}

pub fn size_text(n: u64) -> String {
    const U: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i < 5 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} bytes")
    } else if v < 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.0} {}", U[i])
    }
}

pub fn date_text(t: u64) -> String {
    use ui::windows::Win32::Globalization::*;
    use ui::windows::Win32::System::Time::*;
    if t == 0 {
        return String::new();
    }
    unsafe {
        let f = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        let (mut utc, mut st) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        if FileTimeToSystemTime(&f, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut st).is_err() {
            return String::new();
        }
        let (mut d, mut c) = ([0u16; 64], [0u16; 64]);
        let n = GetDateFormatEx(None, DATE_SHORTDATE, Some(&st), None, Some(&mut d), None).max(1) as usize;
        let m = GetTimeFormatEx(None, TIME_NOSECONDS, Some(&st), None, Some(&mut c)).max(1) as usize;
        format!("{} {}", String::from_utf16_lossy(&d[..n - 1]), String::from_utf16_lossy(&c[..m - 1]))
    }
}

pub fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

pub fn crumb(p: &Path) -> String {
    let n = name_of(p);
    if n.is_empty() {
        p.display().to_string().trim_end_matches('\\').to_string()
    } else {
        n
    }
}

/// Renames without ever replacing another file (plain `fs::rename` would).
pub fn rename(from: &Path, to: &str) -> std::result::Result<(), String> {
    let to = to.trim().trim_end_matches('.');
    if to.is_empty() {
        return Err("A name cannot be empty.".into());
    }
    if to.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
        return Err("A name cannot contain any of these: \\ / : * ? \" < > |".into());
    }
    let old = name_of(from);
    if old == to {
        return Ok(());
    }
    let dest = from.with_file_name(to);
    let only_case = old.to_lowercase() == to.to_lowercase();
    if !only_case && dest.symlink_metadata().is_ok() {
        return Err(format!("There is already an item named \"{to}\" in this folder."));
    }
    // MoveFileEx without REPLACE_EXISTING also covers a file that appears at this very moment.
    unsafe {
        MoveFileExW(&HSTRING::from(from.as_os_str()), &HSTRING::from(dest.as_os_str()), MOVE_FILE_FLAGS(0))
            .map_err(|e| format!("The item could not be renamed: {}", e.message()))
    }
}

#[derive(Clone, PartialEq)]
pub struct Place {
    pub name: String,
    pub path: Option<PathBuf>,
    pub glyph: u32,
    /// Leaves a gap above.
    pub gap: bool,
}

pub fn places() -> Vec<Place> {
    let mut v = vec![Place { name: "Home".into(), path: None, glyph: 0xE80F, gap: false }];
    let ids = [
        ("Desktop", &FOLDERID_Desktop),
        ("Downloads", &FOLDERID_Downloads),
        ("Documents", &FOLDERID_Documents),
        ("Pictures", &FOLDERID_Pictures),
        ("Music", &FOLDERID_Music),
        ("Videos", &FOLDERID_Videos),
    ];
    for (i, (n, id)) in ids.into_iter().enumerate() {
        if let Some(p) = ui::os::known(id) {
            v.push(Place { name: n.into(), path: Some(p), glyph: 0xE8B7, gap: i == 0 });
        }
    }
    for (i, d) in drives().into_iter().enumerate() {
        v.push(Place { name: d.name, path: Some(d.path), glyph: 0xEDA2, gap: i == 0 });
    }
    v
}

pub fn clip_text(hwnd: HWND) -> String {
    use ui::windows::Win32::System::DataExchange::*;
    use ui::windows::Win32::System::Memory::*;
    let mut out = String::new();
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return out;
        }
        if let Ok(h) = GetClipboardData(13) {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if !p.is_null() {
                let max = GlobalSize(g) / 2;
                let s = std::slice::from_raw_parts(p, max);
                let n = s.iter().position(|c| *c == 0).unwrap_or(max);
                out = String::from_utf16_lossy(&s[..n]).replace(['\r', '\n'], " ");
                let _ = GlobalUnlock(g);
            }
        }
        let _ = CloseClipboard();
    }
    out
}

/// A one-line text box. Positions count characters, not bytes.
#[derive(Default)]
pub struct Edit {
    chars: Vec<char>,
    pub caret: usize,
    anchor: usize,
    /// Where the text was last drawn, for placing the caret with the mouse.
    pub x: f32,
}

impl Edit {
    pub fn new(s: &str) -> Self {
        let chars: Vec<char> = s.chars().collect();
        Self { caret: chars.len(), anchor: 0, chars, x: 0.0 }
    }
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }
    pub fn len(&self) -> usize {
        self.chars.len()
    }
    pub fn slice(&self, a: usize, b: usize) -> String {
        self.chars[a.min(self.len())..b.min(self.len())].iter().collect()
    }
    pub fn range(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }
    pub fn select(&mut self, a: usize, b: usize) {
        (self.anchor, self.caret) = (a.min(self.len()), b.min(self.len()));
    }
    fn cut(&mut self) -> bool {
        let (a, b) = self.range();
        self.chars.drain(a..b);
        (self.caret, self.anchor) = (a, a);
        a != b
    }
    pub fn insert(&mut self, s: &str) {
        self.cut();
        for c in s.chars() {
            self.chars.insert(self.caret, c);
            self.caret += 1;
        }
        self.anchor = self.caret;
    }
    pub fn backspace(&mut self) {
        if !self.cut() && self.caret > 0 {
            self.caret -= 1;
            self.anchor = self.caret;
            self.chars.remove(self.caret);
        }
    }
    pub fn delete(&mut self) {
        if !self.cut() && self.caret < self.len() {
            self.chars.remove(self.caret);
        }
    }
    pub fn arrow(&mut self, d: i32, keep: bool) {
        let (a, b) = self.range();
        self.caret = if !keep && a != b && d.abs() == 1 {
            if d < 0 { a } else { b }
        } else {
            (self.caret as i64 + d as i64).clamp(0, self.len() as i64) as usize
        };
        if !keep {
            self.anchor = self.caret;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, is_dir: bool, size: u64) -> Entry {
        Entry { name: name.into(), path: name.into(), is_dir, size, time: size, ..Default::default() }
    }

    #[test]
    fn sorting_and_filtering() {
        let all = [e("file10.txt", false, 5), e("file2.txt", false, 9), e("zeta", true, 0), e("Alpha", true, 0)];
        let names = |f, by, d| arrange(&all, f, by, d).iter().map(|i| all[*i].name.clone()).collect::<Vec<_>>();
        assert_eq!(names("", SortBy::Name, false), ["Alpha", "zeta", "file2.txt", "file10.txt"]);
        assert_eq!(names("", SortBy::Size, true)[2..], ["file2.txt", "file10.txt"]);
        assert_eq!(names("FILE1", SortBy::Name, false), ["file10.txt"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(50 << 30), "50 GB");
        assert!(size_text(u64::MAX).ends_with("PB"));
    }

    #[test]
    fn rename_never_overwrites() {
        let d = std::env::temp_dir().join(format!("ferro-files-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "a").unwrap();
        std::fs::write(d.join("b.txt"), "b").unwrap();
        assert!(rename(&d.join("a.txt"), "b.txt").is_err());
        assert_eq!(std::fs::read_to_string(d.join("b.txt")).unwrap(), "b");
        assert!(rename(&d.join("a.txt"), "x/y").is_err());
        assert!(rename(&d.join("a.txt"), "  ").is_err());
        rename(&d.join("a.txt"), "A.txt").unwrap();
        rename(&d.join("A.txt"), "c.txt").unwrap();
        let v = list(&d).unwrap();
        assert_eq!(v.len(), 2);
        assert!(v.iter().any(|e| e.name == "c.txt" && e.size == 1));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn text_box() {
        let mut t = Edit::new("héllo");
        t.insert("new"); // everything starts selected
        assert_eq!(t.text(), "new");
        t.arrow(-1, false);
        t.backspace();
        assert_eq!(t.text(), "nw");
        t.arrow(i32::MIN, false);
        t.backspace();
        t.delete();
        assert_eq!(t.text(), "w");
        t.arrow(i32::MAX, true);
        t.insert("é");
        assert_eq!((t.text().as_str(), t.caret), ("é", 1));
    }

    #[test]
    fn icon_keys() {
        assert_eq!(e("a.txt", false, 0).icon_key(true), "ext:txt|a.txt");
        assert_eq!(e("a.PNG", false, 0).icon_key(true), "thumb:a.PNG");
        assert_eq!(e("a.exe", false, 0).icon_key(false), "a.exe");
        assert_eq!(e("dir.x", true, 0).icon_key(true), "dir.x");
    }
}
