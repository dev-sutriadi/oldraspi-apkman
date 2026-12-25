//! The window: tabs, search, package list, details, and the dialogs drawn on top of them.

use crate::data::{self, bytes, steps, Data, Pkg, Step};
use crate::draw::*;
use crate::helper;
use crate::tr;
use crate::x::{Res, X};
use ruztpi_dialog::{sudo, PasswordDialog, PasswordOutcome, Secret};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;

const TITLE: &str = "Ruztpi APK Manager";
const SIZE: (i32, i32) = (640, 440);
const MIN: (i32, i32) = (480, 330);
const ROW: i32 = 17;
const BAR: i32 = 16;
/// Width of the column with the check boxes.
const CHECK: i32 = 21;
const DISABLED: u32 = SHADOW;
const BERRY: u32 = 0xb8143c;
/// Lines of apk output that the progress dialog keeps.
const MAX_LOG: usize = 200;
/// Endings of packages that only support another one.
const SUPPORT: [&str; 9] = [
    "-doc", "-dev", "-dbg", "-static", "-lang", "-pyc", "-bash-completion", "-zsh-completion", "-fish-completion",
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    Char(char),
    Backspace,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Tab,
    BackTab,
    Enter,
    Escape,
    Refresh,
    /// Check or uncheck the selected package.
    Mark,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tab {
    Ruztpi,
    Alpine,
    Installed,
    Upgrades,
}
const TABS: [Tab; 4] = [Tab::Ruztpi, Tab::Alpine, Tab::Installed, Tab::Upgrades];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Id {
    Tab(Tab),
    Update,
    Support,
    Install,
    Remove,
    UpgradeAll,
    Close,
    Ok,
    Cancel,
}

struct Button {
    id: Id,
    r: Rect,
    text: String,
    on: bool,
}

type Request = Vec<String>;

enum Dialog {
    Message { text: String },
    /// What a request will change.
    Confirm { req: Request, text: String },
    /// The question that all Ruztpi applications share.
    Password { req: Request, ask: Box<PasswordDialog> },
    /// Output of the running request, and whether it worked once it ended.
    Progress { log: Vec<String>, done: Option<bool> },
}

enum Msg {
    Loaded(Data),
    Simulated(Request, Result<String, String>),
    Line(String),
    /// The helper ended. `None`: sudo did not start it.
    Done(Request, Option<bool>, String),
}

/// Sends results of threads and wakes the event loop.
#[derive(Clone)]
struct Mailer {
    tx: Sender<Msg>,
    wake: Arc<File>,
}

impl Mailer {
    fn send(&self, m: Msg) {
        if self.tx.send(m).is_ok() {
            // A full pipe already wakes the loop.
            let _ = (&*self.wake).write(&[1]);
        }
    }
}

pub struct App {
    x: X,
    win: Window,
    f: Fonts,
    canvas: Canvas,
    /// What the X server shows.
    shown: Option<Canvas>,
    data: Data,
    loading: bool,
    /// A simulation runs.
    asking: bool,
    tab: Tab,
    query: String,
    support: bool,
    /// Names of the checked packages, also those that the current tab or search hides.
    marked: BTreeSet<String>,
    /// Indexes of `data.pkgs` in the order of the list.
    list: Vec<u32>,
    stale: bool,
    sel: usize,
    top: usize,
    dialog: Option<Dialog>,
    /// The password, when the user chose to keep it until the window closes. Only ever in memory.
    secret: Option<Arc<Secret>>,
    held: Option<Id>,
    over: bool,
    /// Distance from the top of the scroll thumb to the pointer that drags it.
    drag: Option<i32>,
    mail: Mailer,
    inbox: Receiver<Msg>,
    wake: File,
    keys: Vec<[Keysym; 2]>,
    first_key: Keycode,
    quit: bool,
}

/// How well a package matches: 0 is best. Letters are compared without case, `q` is lower case.
fn rank(p: &Pkg, q: &str) -> Option<u8> {
    let has = |s: &str| s.as_bytes().windows(q.len()).any(|w| w.eq_ignore_ascii_case(q.as_bytes()));
    if q.is_empty() || p.name.eq_ignore_ascii_case(q) {
        Some(0)
    } else if p.name.get(..q.len()).is_some_and(|s| s.eq_ignore_ascii_case(q)) {
        Some(1)
    } else if has(&p.name) {
        Some(2)
    } else if has(&p.desc) {
        Some(3)
    } else {
        None
    }
}

fn select(pkgs: &[Pkg], tab: Tab, query: &str, support: bool) -> Vec<u32> {
    let q = query.trim().to_lowercase();
    // Someone who types such an ending wants to see it.
    let support = support || SUPPORT.iter().any(|s| q.ends_with(s));
    let mut v: Vec<(u8, u32)> = pkgs
        .iter()
        .enumerate()
        .filter(|(_, p)| match tab {
            Tab::Ruztpi => p.ruztpi,
            Tab::Alpine => p.offered && !p.ruztpi && (support || !SUPPORT.iter().any(|s| p.name.ends_with(s))),
            Tab::Installed => p.installed.is_some(),
            Tab::Upgrades => p.upgrade,
        })
        .filter_map(|(i, p)| Some((rank(p, &q)?, i as u32)))
        .collect();
    // The packages are sorted by name already.
    v.sort_by_key(|v| v.0);
    v.into_iter().map(|v| v.1).collect()
}

/// At most `max` names, separated by commas.
fn join(names: &[&str], max: usize) -> String {
    let more = if names.len() > max { ", ..." } else { "" };
    format!("{}{more}", names[..names.len().min(max)].join(", "))
}

/// Requested packages that `apk del` keeps, with the packages that need them.
fn kept(names: &[String], out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().split_once(": "))
        .filter(|(n, _)| names.iter().any(|r| r == n))
        .map(|(n, users)| format!("{n} {} {users}", tr("masih dipakai oleh:", "is still used by:")))
        .collect()
}

fn installable(p: &Pkg) -> bool {
    p.offered && (p.installed.is_none() || p.upgrade)
}

/// The question before a change, or why nothing will happen.
fn explain(req: &[String], out: &str, pkgs: &[Pkg]) -> Result<String, String> {
    let names = &req[1..];
    let what = match names {
        [n] => n.clone(),
        _ => format!("{} {}", names.len(), tr("paket", "packages")),
    };
    let kept = if req[0] == "del" { kept(names, out) } else { Vec::new() };
    if let Some(n) = helper::vital(out) {
        return Err(format!("{n}: {}", tr("paket ini dibutuhkan sistem, jadi tidak dihapus.", "the system needs this package, so it stays.")));
    }
    let steps = steps(out);
    if steps.is_empty() {
        return Err(match req[0].as_str() {
            "del" => kept.join("\n"),
            "upgrade" => tr("Semua paket sudah versi terbaru.", "All packages are up to date.").into(),
            _ => format!("{what} {}", tr("sudah terpasang dengan versi terbaru.", "is already installed and up to date.")),
        });
    }
    let find = |n: &str| pkgs.binary_search_by(|p| p.name.as_str().cmp(n)).ok().map(|i| &pkgs[i]);
    let mut text = match req[0].as_str() {
        "del" => format!("{} {what}?", tr("Hapus", "Remove")),
        "upgrade" => tr("Perbarui semua paket?", "Upgrade all packages?").into(),
        _ => format!("{} {what}?", tr("Pasang", "Install")),
    };
    text.push('\n');
    for (step, head) in [
        (Step::Install, tr("Dipasang", "Install")),
        (Step::Upgrade, tr("Diperbarui", "Upgrade")),
        (Step::Remove, tr("Dihapus", "Remove")),
    ] {
        let names: Vec<&str> = steps.iter().filter(|s| s.0 == step).map(|s| s.1.as_str()).collect();
        if !names.is_empty() {
            text += &format!("\n{head} ({}): {}", names.len(), join(&names, 24));
        }
    }
    if !kept.is_empty() {
        text += &format!("\n\n{}\n{}", tr("Tidak dihapus:", "Not removed:"), kept.join("\n"));
    }
    let load: u64 = steps.iter().filter(|s| s.0 != Step::Remove).filter_map(|s| find(&s.1)).map(|p| p.size).sum();
    if load > 0 {
        text += &format!("\n\n{} {}", tr("Ukuran unduhan:", "Download size:"), bytes(load));
    }
    Ok(text)
}

/// Run a request as root and report its output line by line.
fn launch(req: Request, password: Option<Arc<Secret>>, mail: Mailer) {
    std::thread::spawn(move || {
        let fail = |e: String| mail.send(Msg::Done(req.clone(), Some(false), e));
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => return fail(e.to_string()),
        };
        let mut c = match password {
            Some(_) => sudo(&exe),
            None => Command::new(exe),
        };
        c.arg("--helper").args(&req).env("LC_ALL", "C");
        let mut child = match c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => return fail(format!("sudo: {e}")),
        };
        // The password goes through standard input so that it shows up nowhere.
        if let (Some(p), Some(mut pipe)) = (password, child.stdin.take()) {
            // Fails only when sudo already gave up, which the exit reports.
            let _ = p.send(&mut pipe);
        }
        let mut started = false;
        if let Some(out) = child.stdout.take() {
            for l in BufReader::new(out).split(b'\n').map_while(Result::ok) {
                let l = String::from_utf8_lossy(&l).trim_end().to_string();
                if !started && l == helper::STARTED {
                    started = true;
                } else {
                    mail.send(Msg::Line(l));
                }
            }
        }
        let mut err = String::new();
        if let Some(e) = child.stderr.take() {
            let _ = e.take(2048).read_to_string(&mut err);
        }
        let ok = child.wait().is_ok_and(|s| s.success());
        if started {
            // The helper reports on standard output; this is only the greeting of sudo.
            err.clear();
        }
        mail.send(Msg::Done(req, started.then_some(ok), err.trim().to_string()));
    });
}

impl App {
    pub fn new() -> Res<Self> {
        let f = Fonts::load()?;
        let x = X::open()?;
        let screen = x.screen_size()?;
        let (w, h) = (SIZE.0.min(screen.0), SIZE.1.min(screen.1 - 50).max(MIN.1));
        let win = x.window(w, h, TITLE, &crate::ruztpi::net_wm_icon(), MIN)?;
        let mut fds = [0; 2];
        // SAFETY: room for two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: both descriptors were just created and have no other owner.
        let (wake, end) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
        let (tx, inbox) = channel();
        let mut a = App {
            x,
            win,
            f,
            canvas: Canvas::new(w, h),
            shown: None,
            data: Data::default(),
            loading: false,
            asking: false,
            tab: Tab::Ruztpi,
            query: String::new(),
            support: false,
            marked: BTreeSet::new(),
            list: Vec::new(),
            stale: true,
            sel: 0,
            top: 0,
            dialog: None,
            secret: None,
            held: None,
            over: false,
            drag: None,
            mail: Mailer { tx, wake: end.into() },
            inbox,
            wake,
            keys: Vec::new(),
            first_key: 0,
            quit: false,
        };
        a.load_keys()?;
        a.load();
        Ok(a)
    }

    fn load(&mut self) {
        self.loading = true;
        let mail = self.mail.clone();
        std::thread::spawn(move || mail.send(Msg::Loaded(data::load())));
    }

    fn load_keys(&mut self) -> Res<()> {
        let s = self.x.conn.setup();
        let (min, max) = (s.min_keycode, s.max_keycode);
        let m = self.x.conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = m.keysyms_per_keycode.max(1) as usize;
        self.first_key = min;
        self.keys = m.keysyms.chunks(per).map(|c| [c[0], c.get(1).copied().unwrap_or(0)]).collect();
        Ok(())
    }

    /// The symbol of a key with Shift, Caps Lock and Num Lock applied.
    fn symbol(&self, e: &KeyPressEvent) -> Option<Keysym> {
        let [plain, shifted] = *self.keys.get(e.detail.checked_sub(self.first_key)? as usize)?;
        let has = |m: ModMask| u16::from(e.state) & u16::from(m) != 0;
        let shift = has(ModMask::SHIFT);
        let letter = (0x61..=0x7a).contains(&plain);
        let upper = match plain {
            // Numeric keypad: digits and the decimal point need Num Lock or Shift.
            0xff80..=0xffbf => has(ModMask::M2) != shift,
            _ => shift != (letter && has(ModMask::LOCK)),
        };
        Some(match (upper, shifted) {
            (true, 0) if letter => plain - 32,
            (true, s) if s != 0 => s,
            _ => plain,
        })
    }

    fn translate(&self, e: &KeyPressEvent) -> Option<Key> {
        let has = |m: ModMask| u16::from(e.state) & u16::from(m) != 0;
        Some(match self.symbol(e)? {
            0xff08 => Key::Backspace,
            0xff52 => Key::Up,
            0xff54 => Key::Down,
            0xff55 => Key::PageUp,
            0xff56 => Key::PageDown,
            0xff50 => Key::Home,
            0xff57 => Key::End,
            0xff09 | 0xfe20 if has(ModMask::SHIFT) => Key::BackTab,
            0xff09 => Key::Tab,
            0xff0d | 0xff8d => Key::Enter,
            0xff1b => Key::Escape,
            0xffc2 => Key::Refresh,
            0xff63 => Key::Mark,
            _ if has(ModMask::CONTROL) || has(ModMask::M1) => return None,
            sym @ 0xffaa..=0xffb9 => Key::Char((sym - 0xff80) as u8 as char),
            0xff95 => Key::Home,
            0xff97 => Key::Up,
            0xff99 => Key::Down,
            0xff9a => Key::PageUp,
            0xff9b => Key::PageDown,
            0xff9c => Key::End,
            sym => Key::Char(char::from_u32(sym).filter(|c| (' '..='~').contains(c))?),
        })
    }

    pub fn run(&mut self) -> Res<()> {
        let mut next = None;
        while !self.quit {
            // Drain everything first so that bursts of changes cost one redraw, and keep only the
            // last of a row of pointer moves.
            let mut moved = None;
            while let Some(ev) = match next.take() {
                Some(ev) => Some(ev),
                None => self.x.conn.poll_for_event()?,
            } {
                if let Event::MotionNotify(e) = ev {
                    moved = Some(e);
                    continue;
                }
                if let Some(e) = moved.take() {
                    self.motion(e.event_x as i32, e.event_y as i32);
                }
                self.event(ev)?;
            }
            if let Some(e) = moved {
                self.motion(e.event_x as i32, e.event_y as i32);
            }
            let mut junk = [0; 256];
            let _ = self.wake.read(&mut junk);
            while let Ok(m) = self.inbox.try_recv() {
                self.receive(m);
            }
            self.present()?;
            self.x.conn.flush()?;
            // Requests above may have queued events that poll() cannot see.
            next = self.x.conn.poll_for_event()?;
            if next.is_none() && !self.quit {
                self.wait()?;
            }
        }
        Ok(())
    }

    fn wait(&self) -> Res<()> {
        let p = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut p = [p(self.x.conn.stream().as_raw_fd()), p(self.wake.as_raw_fd())];
        // SAFETY: two valid pollfds are passed.
        if unsafe { libc::poll(p.as_mut_ptr(), 2, -1) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e.into());
            }
        }
        Ok(())
    }

    fn event(&mut self, ev: Event) -> Res<()> {
        match ev {
            Event::Expose(e) if e.count == 0 => self.shown = None,
            Event::ConfigureNotify(e) if e.window == self.win => {
                let (w, h) = (e.width as i32, e.height as i32);
                if (w, h) != (self.canvas.w, self.canvas.h) {
                    self.canvas = Canvas::new(w, h);
                    self.shown = None;
                }
            }
            Event::MappingNotify(e) if e.request != Mapping::POINTER => self.load_keys()?,
            Event::ClientMessage(e) if e.data.as_data32()[0] == self.x.a.WM_DELETE_WINDOW => self.close(),
            Event::ButtonPress(e) => self.press(e.event_x as i32, e.event_y as i32, e.detail),
            Event::ButtonRelease(e) if e.detail == 1 => {
                let at = self.password_at();
                if let (Some(Dialog::Password { ask, .. }), Some(r)) = (&mut self.dialog, at) {
                    let o = ask.release(e.event_x as i32 - r.x, e.event_y as i32 - r.y);
                    self.password(o);
                    return Ok(());
                }
                self.drag = None;
                if let Some(id) = self.held.take().filter(|_| self.over) {
                    self.click(id);
                }
            }
            Event::KeyPress(e) => {
                let sym = self.symbol(&e);
                if let Some(Dialog::Password { ask, .. }) = &mut self.dialog {
                    let ctrl = u16::from(e.state) & u16::from(ModMask::CONTROL) != 0;
                    if let Some(sym) = sym {
                        let o = ask.key(sym, ctrl);
                        self.password(o);
                    }
                    return Ok(());
                }
                if let Some(k) = self.translate(&e) {
                    self.key(k);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Where the contents of the password question are in the window.
    fn password_at(&self) -> Option<Rect> {
        let Some(Dialog::Password { ask, .. }) = &self.dialog else { return None };
        let (w, h) = ask.size();
        // Room for the frame and the title above.
        Some(Rect::new((self.canvas.w - w) / 2, ((self.canvas.h - h) / 2).max(24), w, h))
    }

    fn password(&mut self, o: PasswordOutcome) {
        if o == PasswordOutcome::Stay {
            return;
        }
        if let (Some(Dialog::Password { req, ask }), PasswordOutcome::Accept(p)) = (self.dialog.take(), o) {
            let p = Arc::new(p);
            // Forgotten again when sudo refuses it.
            self.secret = ask.remember().then(|| p.clone());
            self.start(req, Some(p));
        }
    }

    /// Leave, unless apk is changing the system.
    fn close(&mut self) {
        self.quit = !matches!(self.dialog, Some(Dialog::Progress { done: None, .. }));
    }

    fn receive(&mut self, m: Msg) {
        match m {
            Msg::Loaded(d) => {
                let name = self.current().map(|p| p.name.clone());
                (self.data, self.loading) = (d, false);
                let pkgs = &self.data.pkgs;
                self.marked.retain(|n| pkgs.binary_search_by(|p| p.name.cmp(n)).is_ok());
                self.refilter();
                if let Some(i) = name.and_then(|n| self.list.iter().position(|&i| self.data.pkgs[i as usize].name == n)) {
                    self.sel = i;
                    self.reveal();
                }
            }
            Msg::Simulated(req, r) => {
                self.asking = false;
                self.dialog = Some(match r.and_then(|out| explain(&req, &out, &self.data.pkgs)) {
                    Ok(text) => Dialog::Confirm { req, text },
                    Err(text) => Dialog::Message { text },
                });
            }
            Msg::Line(l) => {
                if let Some(Dialog::Progress { log, .. }) = &mut self.dialog {
                    if log.len() >= MAX_LOG {
                        log.remove(0);
                    }
                    log.push(l);
                }
            }
            Msg::Done(req, None, err) => {
                self.secret = None;
                // sudo says "incorrect password" or why this account may not use it.
                let refused = err.contains("sudoers") || err.contains("not allowed");
                self.dialog = Some(if refused {
                    Dialog::Message { text: err }
                } else {
                    Dialog::Password { req, ask: PasswordDialog::wrong().into() }
                });
            }
            Msg::Done(req, Some(ok), err) => {
                if ok && req[0] != "update" {
                    self.marked.clear();
                }
                if let Some(Dialog::Progress { log, done }) = &mut self.dialog {
                    log.extend(err.lines().map(String::from));
                    *done = Some(ok);
                }
                self.load();
            }
        }
    }

    fn current(&self) -> Option<&Pkg> {
        self.list.get(self.sel).and_then(|&i| self.data.pkgs.get(i as usize))
    }

    /// What a button acts on: the checked packages, or the selected one when none is checked.
    fn targets(&self, fits: fn(&Pkg) -> bool) -> Vec<&Pkg> {
        if self.marked.is_empty() {
            return self.current().into_iter().filter(|p| fits(p)).collect();
        }
        let find = |n: &String| self.data.pkgs.binary_search_by(|p| p.name.cmp(n)).ok();
        self.marked.iter().filter_map(|n| Some(&self.data.pkgs[find(n)?])).filter(|p| fits(p)).collect()
    }

    fn toggle(&mut self) {
        if let Some(n) = self.current().map(|p| p.name.clone()) {
            if !self.marked.remove(&n) {
                self.marked.insert(n);
            }
        }
    }

    fn refilter(&mut self) {
        self.stale = false;
        self.list = select(&self.data.pkgs, self.tab, &self.query, self.support);
        (self.sel, self.top) = (0, 0);
    }

    // Layout

    fn list_rect(&self) -> Rect {
        Rect::new(6, 62, self.canvas.w - 12, self.canvas.h - 62 - 150)
    }

    fn rows(&self) -> usize {
        ((self.list_rect().h - 4 - ROW) / ROW).max(1) as usize
    }

    fn track(&self) -> Rect {
        let r = self.list_rect();
        Rect::new(r.x + r.w - 2 - BAR, r.y + 2, BAR, r.h - 4)
    }

    fn max_top(&self) -> usize {
        self.list.len().saturating_sub(self.rows())
    }

    fn thumb(&self) -> Option<Rect> {
        let (t, max) = (self.track(), self.max_top());
        if max == 0 {
            return None;
        }
        let h = (t.h * self.rows() as i32 / self.list.len() as i32).max(20);
        let y = (t.h - h) as i64 * self.top.min(max) as i64 / max as i64;
        Some(Rect::new(t.x, t.y + y as i32, t.w, h))
    }

    fn reveal(&mut self) {
        let rows = self.rows();
        self.sel = self.sel.min(self.list.len().saturating_sub(1));
        self.top = self.top.clamp((self.sel + 1).saturating_sub(rows), self.sel).min(self.max_top());
    }

    fn idle(&self) -> bool {
        !self.loading && !self.asking
    }

    fn buttons(&self) -> Vec<Button> {
        let (w, h) = (self.canvas.w, self.canvas.h);
        let b = |id, r: (i32, i32, i32, i32), text: &str, on| Button { id, r: Rect::new(r.0, r.1, r.2, r.3), text: text.into(), on };
        let mut v = Vec::new();
        for (i, t) in TABS.into_iter().enumerate() {
            let text = match t {
                Tab::Ruztpi => "Ruztpi".to_string(),
                Tab::Alpine => "Alpine".into(),
                Tab::Installed => tr("Terpasang", "Installed").into(),
                Tab::Upgrades => {
                    let n = self.data.pkgs.iter().filter(|p| p.upgrade).count();
                    let t = tr("Pembaruan", "Upgrades");
                    if n > 0 { format!("{t} ({n})") } else { t.into() }
                }
            };
            v.push(b(Id::Tab(t), (6 + i as i32 * 88, 6, if i == 3 { 108 } else { 86 }, 24), &text, true));
        }
        v.push(b(Id::Update, (w - 112, 6, 106, 24), tr("Perbarui daftar", "Refresh lists"), self.idle()));
        v.push(b(Id::Support, (w - 158, 37, 152, 18), tr("Paket pendukung", "Support packages"), self.tab == Tab::Alpine));
        let y = h - 50;
        let (add, del) = (self.targets(installable), self.targets(|p| p.installed.is_some()));
        // The number tells that the button is about the checked packages.
        let count = |t: &str, n: usize| if self.marked.is_empty() || n == 0 { t.to_string() } else { format!("{t} ({n})") };
        let upgrade = !add.is_empty() && add.iter().all(|p| p.upgrade);
        let label = if upgrade { tr("Perbarui", "Upgrade") } else { tr("Pasang", "Install") };
        v.push(b(Id::Install, (6, y, 104, 24), &count(label, add.len()), self.idle() && !add.is_empty()));
        v.push(b(Id::Remove, (114, y, 104, 24), &count(tr("Hapus", "Remove"), del.len()), self.idle() && !del.is_empty()));
        let any = self.data.pkgs.iter().any(|p| p.upgrade);
        v.push(b(Id::UpgradeAll, (222, y, 116, 24), tr("Perbarui semua", "Upgrade all"), self.idle() && any));
        v.push(b(Id::Close, (w - 82, y, 76, 24), tr("Tutup", "Close"), true));
        v
    }

    /// Frame of the dialog, its lines and its buttons.
    fn dialog_parts(&mut self) -> Option<(Rect, Vec<String>, Vec<Button>)> {
        if matches!(self.dialog, Some(Dialog::Password { .. })) {
            // Draws itself.
            return None;
        }
        let w = (self.canvas.w - 40).min(440);
        let progress = matches!(self.dialog, Some(Dialog::Progress { .. }));
        let max_lines = ((self.canvas.h - 130) / (LINE_H + 1)).max(4) as usize;
        let (lines, two, on) = match self.dialog.as_ref()? {
            Dialog::Message { text } => (self.f.wrap(text, w - 28), false, true),
            Dialog::Confirm { text, .. } => (self.f.wrap(text, w - 28), true, true),
            Dialog::Password { .. } => return None,
            Dialog::Progress { log, done } => {
                let from = log.len().saturating_sub(max_lines);
                let l = log[from..].iter().map(|l| self.f.fit(l, false, w - 36)).collect();
                (l, false, done.is_some())
            }
        };
        let mut lines: Vec<String> = lines;
        if lines.len() > max_lines {
            lines.truncate(max_lines - 1);
            lines.push("...".into());
        }
        let count = if progress { max_lines.min(12).max(lines.len()) } else { lines.len() };
        if progress && lines.len() > count {
            lines.drain(..lines.len() - count);
        }
        let extra = if progress { 28 } else { 0 };
        let h = 24 + 12 + count as i32 * (LINE_H + 1) + extra + 12 + 24 + 10;
        let r = Rect::new((self.canvas.w - w) / 2, ((self.canvas.h - h) / 2).max(0), w, h);
        let y = r.y + r.h - 36;
        let b = |id, x, text: &str, on| Button { id, r: Rect::new(x, y, 76, 24), text: text.into(), on };
        let mid = r.x + r.w / 2;
        let buttons = if two {
            vec![b(Id::Ok, mid - 79, "OK", on), b(Id::Cancel, mid + 3, tr("Batal", "Cancel"), on)]
        } else {
            vec![b(Id::Ok, mid - 38, if progress { tr("Tutup", "Close") } else { "OK" }, on)]
        };
        Some((r, lines, buttons))
    }

    /// The buttons that can be pressed now.
    fn live_buttons(&mut self) -> Vec<Button> {
        match self.dialog_parts() {
            Some(d) => d.2,
            None => self.buttons(),
        }
    }

    // Input

    fn press(&mut self, x: i32, y: i32, button: u8) {
        let at = self.password_at();
        if let (Some(Dialog::Password { ask, .. }), Some(r)) = (&mut self.dialog, at) {
            if button == 1 {
                ask.press(x - r.x, y - r.y);
            }
            return;
        }
        if button == 1 {
            if let Some(b) = self.live_buttons().into_iter().find(|b| b.on && b.r.contains(x, y)) {
                (self.held, self.over) = (Some(b.id), true);
                return;
            }
        }
        if self.dialog.is_some() {
            return;
        }
        let r = self.list_rect();
        match button {
            4 => self.top = self.top.saturating_sub(3),
            5 => self.top = (self.top + 3).min(self.max_top()),
            1 if self.track().contains(x, y) => {
                if let Some(t) = self.thumb() {
                    if t.contains(x, y) {
                        self.drag = Some(y - t.y);
                    } else if y < t.y {
                        self.top = self.top.saturating_sub(self.rows());
                    } else {
                        self.top = (self.top + self.rows()).min(self.max_top());
                    }
                }
            }
            1 if r.contains(x, y) && y >= r.y + 2 + ROW => {
                let i = self.top + ((y - r.y - 2 - ROW) / ROW) as usize;
                if i < self.list.len() && i < self.top + self.rows() {
                    self.sel = i;
                    if x < r.x + 2 + CHECK {
                        self.toggle();
                    }
                }
            }
            // The box in the header unchecks everything.
            1 if r.contains(x, y) && x < r.x + 2 + CHECK => self.marked.clear(),
            _ => {}
        }
    }

    fn motion(&mut self, x: i32, y: i32) {
        if let Some(id) = self.held {
            self.over = self.live_buttons().iter().any(|b| b.id == id && b.r.contains(x, y));
        }
        if let (Some(grab), Some(t)) = (self.drag, self.thumb()) {
            let track = self.track();
            let room = (track.h - t.h).max(1) as i64;
            let at = ((y - grab - track.y) as i64).clamp(0, room);
            self.top = (at * self.max_top() as i64 / room) as usize;
        }
    }

    fn key(&mut self, k: Key) {
        match &mut self.dialog {
            Some(Dialog::Progress { done: None, .. }) => {}
            Some(_) => match k {
                Key::Enter => self.click(Id::Ok),
                Key::Escape => self.click(Id::Cancel),
                _ => {}
            },
            None => self.main_key(k),
        }
    }

    fn main_key(&mut self, k: Key) {
        let page = self.rows();
        match k {
            Key::Mark => self.mark_next(),
            // No search starts with a space.
            Key::Char(' ') if self.query.is_empty() => self.mark_next(),
            Key::Char(c) => {
                self.query.push(c);
                self.stale = true;
            }
            Key::Backspace => self.stale |= self.query.pop().is_some(),
            Key::Escape if self.query.is_empty() && !self.marked.is_empty() => self.marked.clear(),
            Key::Escape if self.query.is_empty() => self.close(),
            Key::Escape => {
                self.query.clear();
                self.stale = true;
            }
            Key::Refresh => self.click(Id::Update),
            Key::Tab | Key::BackTab => {
                let i = TABS.iter().position(|t| *t == self.tab).unwrap_or(0);
                self.click(Id::Tab(TABS[(i + if k == Key::Tab { 1 } else { 3 }) % 4]));
            }
            Key::Enter => {
                if self.buttons().iter().any(|b| b.id == Id::Install && b.on) {
                    self.click(Id::Install);
                }
            }
            _ => {
                if self.stale {
                    self.refilter();
                }
                self.sel = match k {
                    Key::Up => self.sel.saturating_sub(1),
                    Key::Down => self.sel + 1,
                    Key::PageUp => self.sel.saturating_sub(page),
                    Key::PageDown => self.sel + page,
                    Key::Home => 0,
                    _ => usize::MAX - 1,
                };
                self.reveal();
            }
        }
    }

    /// Check the selected package and go to the next one.
    fn mark_next(&mut self) {
        if self.stale {
            self.refilter();
        }
        self.toggle();
        self.sel += 1;
        self.reveal();
    }

    fn click(&mut self, id: Id) {
        if let Some(d) = self.dialog.take() {
            if let (Dialog::Confirm { req, .. }, Id::Ok) = (d, id) {
                self.authorize(req);
            }
            return;
        }
        let named = |verb: &str, t: Vec<&Pkg>| {
            let names = t.iter().map(|p| p.name.clone());
            (!t.is_empty()).then(|| std::iter::once(verb.to_string()).chain(names).collect())
        };
        match id {
            Id::Tab(t) => {
                self.tab = t;
                self.stale = true;
            }
            Id::Support => {
                self.support = !self.support;
                self.stale = true;
            }
            Id::Update if self.idle() => self.authorize(vec!["update".into()]),
            Id::Install => self.ask(named("add", self.targets(installable))),
            Id::Remove => self.ask(named("del", self.targets(|p| p.installed.is_some()))),
            Id::UpgradeAll => self.ask(Some(vec!["upgrade".into()])),
            Id::Close => self.close(),
            _ => {}
        }
    }

    /// Find out what a request changes before the user confirms it.
    fn ask(&mut self, req: Option<Request>) {
        let Some(req) = req.filter(|_| self.idle()) else { return };
        self.asking = true;
        let mail = self.mail.clone();
        std::thread::spawn(move || {
            let r = helper::simulate(&req);
            mail.send(Msg::Simulated(req, r));
        });
    }

    fn authorize(&mut self, req: Request) {
        // SAFETY: plain libc call.
        if unsafe { libc::geteuid() } == 0 {
            self.start(req, None);
        } else if let Some(p) = self.secret.clone() {
            self.start(req, Some(p));
        } else {
            self.dialog = Some(Dialog::Password { req, ask: PasswordDialog::new().into() });
        }
    }

    fn start(&mut self, req: Request, password: Option<Arc<Secret>>) {
        self.dialog = Some(Dialog::Progress { log: Vec::new(), done: None });
        launch(req, password, self.mail.clone());
    }

    // Drawing

    fn present(&mut self) -> Res<()> {
        if self.stale {
            self.refilter();
        }
        self.top = self.top.min(self.max_top());
        self.draw();
        let c = &self.canvas;
        let mut r = Rect::new(0, 0, c.w, c.h);
        if let Some(old) = &self.shown {
            // Send only the rows that changed.
            let w = c.w as usize;
            let differs = |(a, b): (&[u32], &[u32])| a != b;
            let rows = || c.px.chunks(w).zip(old.px.chunks(w));
            let Some(first) = rows().position(differs) else { return Ok(()) };
            let last = rows().rposition(differs).unwrap_or(first);
            r = Rect::new(0, first as i32, c.w, (last - first + 1) as i32);
        }
        self.x.put(self.win, c, r)?;
        match &mut self.shown {
            Some(old) => old.px.copy_from_slice(&c.px),
            None => self.shown = Some(c.clone()),
        }
        Ok(())
    }

    fn button(&mut self, b: &Button) {
        let (c, f) = (&mut self.canvas, &mut self.f);
        let down = self.held == Some(b.id) && self.over;
        let color = if b.on { DARK } else { DISABLED };
        if b.id == Id::Support {
            c.check(b.r.x, b.r.y + 2, self.support, if b.on && !down { LIGHT } else { FACE }, color);
            return f.text(c, b.r.x + 18, b.r.y + 2, &b.text, false, color);
        }
        let on_tab = b.id == Id::Tab(self.tab);
        c.fill(b.r, FACE);
        if down || on_tab {
            c.pressed(b.r);
        } else {
            c.raised(b.r);
        }
        let shift = i32::from(down || on_tab);
        let x = b.r.x + (b.r.w - f.width(&b.text, on_tab)) / 2 + shift;
        if !b.on {
            f.text(c, x + 1, b.r.y + 6, &b.text, false, LIGHT);
        }
        f.text(c, x, b.r.y + 5 + shift, &b.text, on_tab, color);
    }

    fn draw(&mut self) {
        let (w, h) = (self.canvas.w, self.canvas.h);
        self.canvas.fill(Rect::new(0, 0, w, h), FACE);
        for b in self.buttons() {
            self.button(&b);
        }
        let label = tr("Cari:", "Find:");
        self.f.text(&mut self.canvas, 8, 40, label, false, DARK);
        let e = Rect::new(42, 35, w - 42 - 168, 22);
        self.canvas.field(e, LIGHT);
        // The end of a long text stays visible.
        let mut q = self.query.as_str();
        while self.f.width(q, false) > e.w - 14 {
            q = &q[1..];
        }
        self.f.text(&mut self.canvas, e.x + 5, e.y + 4, q, false, DARK);
        if self.dialog.is_none() {
            let x = e.x + 5 + self.f.width(q, false);
            self.canvas.fill(Rect::new(x, e.y + 4, 1, 14), DARK);
        }
        self.draw_list();
        self.draw_details();
        let status = if self.loading {
            tr("Membaca daftar paket...", "Reading package lists...").to_string()
        } else if self.asking {
            tr("Menghitung perubahan...", "Working out the changes...").into()
        } else {
            let n = self.data.pkgs.iter().filter(|p| p.installed.is_some()).count();
            let mut t = format!("{} {}, {n} {}", self.list.len(), tr("paket ditampilkan", "packages shown"), tr("terpasang", "installed"));
            if !self.marked.is_empty() {
                let names: Vec<&str> = self.marked.iter().map(String::as_str).collect();
                t += &format!(", {} {}: {}", names.len(), tr("dicentang", "checked"), names.join(", "));
            }
            t
        };
        let r = Rect::new(6, h - 21, w - 12, 18);
        self.canvas.sunken(r);
        let status = self.f.fit(&status, false, r.w - 10);
        self.f.text(&mut self.canvas, r.x + 5, r.y + 2, &status, false, DARK);
        self.draw_dialog();
    }

    fn draw_list(&mut self) {
        let r = self.list_rect();
        let track = self.track();
        self.canvas.field(r, LIGHT);
        let right = track.x;
        // Name, version, state and description.
        let x = [r.x + 2 + CHECK, r.x + 172, r.x + 278, r.x + 370, right];
        let q = Rect::new(r.x + 2, r.y + 2, CHECK, ROW);
        self.canvas.fill(q, FACE);
        self.canvas.raised(q);
        let any = !self.marked.is_empty();
        self.canvas.check(q.x + 4, q.y + 2, any, if any { LIGHT } else { FACE }, SHADOW);
        let heads = [tr("Nama", "Name"), tr("Versi", "Version"), "Status", tr("Keterangan", "Description")];
        for (i, t) in heads.into_iter().enumerate() {
            let q = Rect::new(x[i], r.y + 2, x[i + 1] - x[i], ROW);
            self.canvas.fill(q, FACE);
            self.canvas.raised(q);
            self.f.text(&mut self.canvas, q.x + 5, q.y + 1, t, false, DARK);
        }
        let rows = self.rows();
        for (n, &i) in self.list.iter().enumerate().skip(self.top).take(rows) {
            let p = &self.data.pkgs[i as usize];
            let y = r.y + 2 + ROW + (n - self.top) as i32 * ROW;
            let on = n == self.sel;
            if on {
                self.canvas.fill(Rect::new(x[0], y, right - x[0], ROW), HILITE);
            }
            self.canvas.check(r.x + 6, y + 2, self.marked.contains(&p.name), LIGHT, DARK);
            let (state, color) = match (&p.installed, p.upgrade) {
                (Some(_), true) => (tr("Versi baru", "Upgradable"), BERRY),
                (Some(_), _) => (tr("Terpasang", "Installed"), HILITE),
                _ => ("", DARK),
            };
            for (j, (t, c)) in [(p.name.as_str(), DARK), (&p.version, DARK), (state, color), (&p.desc, DARK)].into_iter().enumerate() {
                let t = self.f.fit(t, false, x[j + 1] - x[j] - 8);
                self.f.text(&mut self.canvas, x[j] + 5, y + 1, &t, false, if on { LIGHT } else { c });
            }
        }
        if self.list.is_empty() && !self.loading {
            let t = if !self.data.has_index {
                tr("Belum ada daftar paket. Tekan \"Perbarui daftar\".", "No package lists yet. Press \"Refresh lists\".")
            } else if self.tab == Tab::Ruztpi && !self.data.has_ruztpi && self.data.ruztpi_enabled {
                tr("Daftar paket Ruztpi belum diambil. Tekan \"Perbarui daftar\".", "The Ruztpi package list is not downloaded yet. Press \"Refresh lists\".")
            } else if self.tab == Tab::Ruztpi && !self.data.has_ruztpi {
                tr("Repo Ruztpi belum dipasang. Lihat https://apkrepo.sutriadi.com", "The Ruztpi repository is not set up. See https://apkrepo.sutriadi.com")
            } else if self.tab == Tab::Upgrades && self.query.is_empty() {
                tr("Semua paket sudah versi terbaru.", "All packages are up to date.")
            } else {
                tr("Tidak ada paket yang cocok.", "No matching packages.")
            };
            self.f.text(&mut self.canvas, r.x + 12, r.y + ROW + 14, t, false, DARK);
        }
        self.canvas.fill(track, 0xe6ebe1);
        if let Some(t) = self.thumb() {
            self.canvas.fill(t, FACE);
            self.canvas.raised(t);
        }
    }

    fn draw_details(&mut self) {
        let (w, h) = (self.canvas.w, self.canvas.h);
        let r = Rect::new(6, h - 144, w - 12, 88);
        self.canvas.sunken(r);
        let Some(p) = self.current() else { return };
        let mut head = format!("{} {}", p.name, p.version);
        if let Some(i) = p.installed.as_ref().filter(|i| **i != p.version) {
            head += &format!("  ({} {i})", tr("terpasang", "installed"));
        }
        let source = if p.ruztpi {
            "Ruztpi"
        } else if p.offered {
            "Alpine"
        } else {
            tr("tidak ada di repo", "not in a repository")
        };
        let mut facts = format!("{}: {source}   {}: {}", tr("Sumber", "Source"), tr("Lisensi", "License"), p.license);
        if p.size > 0 {
            facts += &format!("   {}: {}", tr("Unduhan", "Download"), bytes(p.size));
        }
        facts += &format!("   {}: {}", tr("Di disk", "On disk"), bytes(p.installed_size));
        if p.installed.is_some() && !p.wanted {
            facts += tr("   (dipasang oleh paket lain)", "   (installed by another package)");
        }
        // Libraries are listed as so:libc.musl-armhf.so.1; the names of packages say more.
        let needs: Vec<&str> = p.depends.split(' ').filter(|d| !d.is_empty() && !d.starts_with('!')).collect();
        let needs = format!("{}: {}", tr("Butuh", "Needs"), if needs.is_empty() { "-".into() } else { needs.join(", ") });
        let lines = [(head, true), (p.desc.clone(), false), (facts, false), (p.url.clone(), false), (needs, false)];
        for (i, (t, bold)) in lines.into_iter().enumerate() {
            let t = self.f.fit(&t, bold, r.w - 14);
            self.f.text(&mut self.canvas, r.x + 7, r.y + 5 + i as i32 * 16, &t, bold, DARK);
        }
    }

    fn draw_password(&mut self) {
        let at = self.password_at();
        let (Some(Dialog::Password { ask, .. }), Some(r)) = (&mut self.dialog, at) else { return };
        let c = &mut self.canvas;
        c.fill(Rect::new(r.x - 3, r.y - 24, r.w + 6, r.h + 27), FACE);
        c.raised(Rect::new(r.x - 3, r.y - 24, r.w + 6, r.h + 27));
        c.fill(Rect::new(r.x, r.y - 21, r.w, 18), HILITE);
        self.f.text(c, r.x + 5, r.y - 19, ask.title(), true, LIGHT);
        c.paste(r, ask.render());
    }

    fn draw_dialog(&mut self) {
        self.draw_password();
        let Some((r, lines, buttons)) = self.dialog_parts() else { return };
        self.canvas.fill(r, FACE);
        self.canvas.raised(r);
        let title = Rect::new(r.x + 3, r.y + 3, r.w - 6, 18);
        self.canvas.fill(title, HILITE);
        let text = match self.dialog {
            Some(Dialog::Confirm { .. }) => tr("Konfirmasi", "Confirm"),
            Some(Dialog::Progress { .. }) => tr("Menjalankan apk", "Running apk"),
            _ => TITLE,
        };
        self.f.text(&mut self.canvas, title.x + 5, title.y + 2, text, true, LIGHT);
        let mut y = r.y + 34;
        if let Some(Dialog::Progress { done, .. }) = &self.dialog {
            let (t, c) = match done {
                None => (tr("Sedang bekerja, jangan matikan Pi...", "Working, do not switch off the Pi..."), DARK),
                Some(true) => (tr("Selesai.", "Done."), HILITE),
                Some(false) => (tr("Gagal. Lihat pesan di bawah.", "Failed. See the messages below."), BERRY),
            };
            self.f.text(&mut self.canvas, r.x + 14, r.y + 29, t, true, c);
            let q = Rect::new(r.x + 10, r.y + 48, r.w - 20, r.h - 48 - 44);
            self.canvas.field(q, LIGHT);
            y = q.y + 4;
        }
        for l in &lines {
            self.f.text(&mut self.canvas, r.x + 16, y, l, false, DARK);
            y += LINE_H + 1;
        }
        for b in &buttons {
            self.button(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, desc: &str, ruztpi: bool) -> Pkg {
        Pkg { name: name.into(), desc: desc.into(), ruztpi, offered: true, size: 1 << 20, ..Default::default() }
    }

    fn names(pkgs: &[Pkg], tab: Tab, q: &str, support: bool) -> Vec<String> {
        select(pkgs, tab, q, support).into_iter().map(|i| pkgs[i as usize].name.clone()).collect()
    }

    #[test]
    fn tabs_search_and_order() {
        let p = [
            pkg("gnumeric", "Sheet, not NANO", false),
            pkg("libnano", "", false),
            pkg("nano", "Editor", false),
            pkg("nano-doc", "Editor (documentation)", false),
            pkg("rpad", "Editor teks", true),
        ];
        assert_eq!(names(&p, Tab::Ruztpi, "", false), ["rpad"]);
        assert_eq!(names(&p, Tab::Alpine, "Nano", false), ["nano", "libnano", "gnumeric"]);
        assert_eq!(names(&p, Tab::Alpine, "nano", true), ["nano", "nano-doc", "libnano", "gnumeric"]);
        assert_eq!(names(&p, Tab::Alpine, "nano-doc", false), ["nano-doc"]);
        assert!(names(&p, Tab::Upgrades, "", false).is_empty());
        // A search text that is longer than the name or cuts a character must not panic.
        assert_eq!(rank(&pkg("é", "ü", false), "abc"), None);
        assert_eq!(rank(&pkg("é", "ü", false), "a"), None);
    }

    #[test]
    fn explains_changes() {
        let p = [pkg("nano", "", false)];
        let req = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        let ok = explain(&req("add nano"), "(1/1) Installing nano (9.4-r0)\n", &p).unwrap();
        assert!(ok.contains("(1): nano") && ok.contains("1.0 MB"), "{ok}");
        let used = "World updated, but the following packages are not removed due to:\n  musl: busybox nano\n\nOK: 1 MiB\n";
        assert!(explain(&req("del musl"), used, &p).unwrap_err().ends_with("busybox nano"));
        assert!(explain(&req("del nano"), "(1/2) Purging musl (1-r0)\n", &p).is_err());
        let two = "(1/2) Purging nano (9-r0)\n(2/2) Purging lsof (4-r0)\n  musl: busybox\n";
        let t = explain(&req("del nano musl"), two, &p).unwrap();
        assert!(t.contains("(2): nano, lsof") && t.ends_with("busybox"), "{t}");
        assert!(explain(&req("upgrade"), "OK: 10 MiB\n", &p).is_err());
    }
}
