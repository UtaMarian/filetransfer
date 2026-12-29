//! The transfer protocol: offer, resume negotiation, data stream, verification.
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::fsutil::*;
use crate::secure::{to_hex, Key, Reader, Writer};

pub(crate) mod msg {
    pub const HELLO: u8 = 1;
    pub const PAIR_RESPONDER: u8 = 2;
    pub const PAIR_INITIATOR: u8 = 3;
    pub const PAIR_OK: u8 = 4;
    pub const PAIR_FAIL: u8 = 5;
    pub const OFFER: u8 = 10;
    pub const ACCEPT: u8 = 11;
    pub const DECLINE: u8 = 12;
    pub const START: u8 = 20;
    pub const DATA: u8 = 21;
    pub const END: u8 = 22;
    pub const SKIP: u8 = 23;
    pub const FILE_FAIL: u8 = 24;
    pub const DONE: u8 = 25;
    pub const RESULT: u8 = 30;
    pub const CANCEL: u8 = 31;
}

const MAX_OFFER: usize = 256 << 20;
const MAX_CHUNK: usize = 1 << 20;
const QUEUE: usize = 8;
const MAX_ATTEMPTS: u32 = 3;
const VERIFY_THREADS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Status {
    Connecting,
    WaitingForAccept,
    Checking,
    Active,
    /// Connection lost; continues when the PCs see each other again.
    Interrupted,
    Done,
    DoneWithErrors,
    Declined(String),
    Failed(String),
    Cancelled(String),
}

impl Status {
    pub fn finished(&self) -> bool {
        use Status::*;
        matches!(self, Done | DoneWithErrors | Declined(_) | Failed(_) | Cancelled(_))
    }
}

struct Speed {
    at: Instant,
    bytes: u64,
    rate: f64,
}

/// Live state of one transfer, shared between the worker threads and the UI.
pub struct Transfer {
    pub id: u64,
    pub direction: Direction,
    pub peer: Mutex<String>,
    pub title: Mutex<String>,
    pub link: Mutex<String>,
    pub status: Mutex<Status>,
    pub current: Mutex<String>,
    pub errors: Mutex<Vec<String>>,
    pub folder: Mutex<Option<PathBuf>>,
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    moved: AtomicU64,
    speed: Mutex<Speed>,
    cancel: AtomicBool,
    sock: Mutex<Option<Arc<TcpStream>>>,
    parts: Mutex<HashSet<PathBuf>>,
    pub(crate) lost_at: Mutex<Option<Instant>>,
}

impl Transfer {
    pub(crate) fn new(id: u64, direction: Direction, peer: String, title: String) -> Arc<Self> {
        Arc::new(Transfer {
            id,
            direction,
            peer: Mutex::new(peer),
            title: Mutex::new(title),
            link: Mutex::default(),
            status: Mutex::new(Status::Connecting),
            current: Mutex::default(),
            errors: Mutex::default(),
            folder: Mutex::default(),
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            files_total: AtomicU64::new(0),
            files_done: AtomicU64::new(0),
            moved: AtomicU64::new(0),
            speed: Mutex::new(Speed { at: Instant::now(), bytes: 0, rate: 0.0 }),
            cancel: AtomicBool::new(false),
            sock: Mutex::default(),
            parts: Mutex::default(),
            lost_at: Mutex::default(),
        })
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub(crate) fn set_status(&self, s: Status) {
        *self.status.lock().unwrap() = s;
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }

    /// Smoothed bytes per second that actually crossed the link.
    pub fn speed(&self) -> f64 {
        let mut s = self.speed.lock().unwrap();
        let dt = s.at.elapsed().as_secs_f64();
        if dt >= 0.5 {
            let now = self.moved.load(Relaxed);
            let inst = now.saturating_sub(s.bytes) as f64 / dt;
            s.rate = if s.rate == 0.0 { inst } else { s.rate * 0.6 + inst * 0.4 };
            s.bytes = now;
            s.at = Instant::now();
        }
        s.rate
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
        let active = self.status() == Status::Active;
        if let Some(s) = self.sock.lock().unwrap().clone() {
            if active {
                // Leaves a moment to tell the other device before the line is cut.
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(2));
                    let _ = s.shutdown(Shutdown::Both);
                });
            } else {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }

    pub(crate) fn set_sock(&self, s: Option<Arc<TcpStream>>) {
        if let (true, Some(s)) = (self.cancelled(), &s) {
            let _ = s.shutdown(Shutdown::Both);
        }
        *self.sock.lock().unwrap() = s;
    }

    /// Cuts a connection that has been replaced by a newer one.
    pub(crate) fn kick(&self) {
        if let Some(s) = self.sock.lock().unwrap().as_ref() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    /// Removes unfinished `.ftpart` files. Only ever touches files this transfer created.
    pub(crate) fn delete_parts(&self) {
        for p in self.parts.lock().unwrap().drain() {
            let _ = std::fs::remove_file(p);
        }
    }

    fn error(&self, file: &str, why: impl std::fmt::Display) {
        let mut e = self.errors.lock().unwrap();
        let line = format!("{file}: {why}");
        if e.len() < 1000 && !e.contains(&line) {
            e.push(line);
        }
    }

    fn progress(&self, n: usize) {
        self.done.fetch_add(n as u64, Relaxed);
        self.moved.fetch_add(n as u64, Relaxed);
    }

    fn reset(&self) {
        self.done.store(0, Relaxed);
        self.files_done.store(0, Relaxed);
    }
}

#[derive(Debug)]
pub(crate) enum Fail {
    /// The connection broke; trying again can help.
    Net(String),
    Fatal(String),
    Declined(String),
    Cancelled(String),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Net(e.to_string())
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct FileItem {
    pub path: String,
    pub size: u64,
    pub mtime: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Offer {
    pub id: u128,
    pub title: String,
    pub files: Vec<FileItem>,
    pub dirs: Vec<String>,
}

/// Data the receiver already has, with its hash so the sender can confirm it.
#[derive(Serialize, Deserialize, Clone)]
struct Have {
    idx: u32,
    len: u64,
    hash: String,
    complete: bool,
}

type Opener = Arc<dyn Fn() -> io::Result<File> + Send + Sync>;

/// Something to send.
#[derive(Clone)]
pub enum Source {
    /// A file, or a folder with everything in it.
    Path(PathBuf),
    /// A file without a usable path, as Android hands them out. `name` may contain
    /// folders separated by `/`; `open` must return a regular file every time.
    External { name: String, open: Opener },
    /// A folder to create, for `External` files.
    Folder(String),
}

impl Source {
    fn open(&self) -> io::Result<(File, bool)> {
        match self {
            Source::Path(p) => open_source(p),
            Source::External { open, .. } => Ok((open()?, false)),
            Source::Folder(_) => Err(io::ErrorKind::InvalidInput.into()),
        }
    }
}

pub(crate) struct Outgoing {
    pub offer: Offer,
    pub sources: Vec<Source>,
}

fn portable_path(name: &str) -> String {
    name.split('/').filter(|p| !p.is_empty()).map(portable_name).collect::<Vec<_>>().join("/")
}

/// Lists everything below the chosen files and folders.
pub(crate) fn build_offer(items: &[Source], t: &Transfer) -> Result<Outgoing, Fail> {
    let mut offer = Offer { id: 0, title: String::new(), files: vec![], dirs: vec![] };
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).map_err(|e| Fail::Fatal(e.to_string()))?;
    offer.id = u128::from_le_bytes(id);
    let mut sources = vec![];
    let mut tops = HashSet::new();
    let mut names = HashSet::new();
    for item in items {
        if t.cancelled() {
            return Err(Fail::Cancelled(String::new()));
        }
        let p = match item {
            Source::Path(p) => p,
            Source::Folder(name) => {
                let rel = portable_path(name);
                if !rel.is_empty() {
                    tops.insert(rel.split('/').next().unwrap_or_default().to_lowercase());
                    offer.dirs.push(rel);
                }
                continue;
            }
            Source::External { name, .. } => {
                let base = portable_path(name);
                let mut rel = base.clone();
                let mut n = 1;
                while rel.is_empty() || !names.insert(rel.to_lowercase()) {
                    n += 1;
                    rel = match base.rsplit_once('/') {
                        Some((dir, file)) => format!("{dir}/{}", numbered(Path::new(file), n).to_string_lossy()),
                        None => numbered(Path::new(&base), n).to_string_lossy().into_owned(),
                    };
                }
                match item.open().and_then(|(f, _)| f.metadata()) {
                    Ok(m) if m.is_file() => {
                        let top = rel.split('/').next().unwrap_or_default();
                        tops.insert(top.to_lowercase());
                        if offer.title.is_empty() {
                            offer.title = top.into();
                        }
                        offer.files.push(FileItem { path: rel, size: m.len(), mtime: mtime_ns(&m) });
                        sources.push(item.clone());
                    }
                    Ok(_) => t.error(name, "not a regular file"),
                    Err(e) => t.error(name, e),
                }
                continue;
            }
        };
        let base = match p.file_name() {
            Some(n) => n.to_string_lossy().into_owned(),
            None => format!("Drive {}", p.to_string_lossy().chars().next().unwrap_or('X')),
        };
        let mut top = base.clone();
        let mut n = 1;
        while !tops.insert(top.to_lowercase()) {
            n += 1;
            top = numbered(Path::new(&base), n).to_string_lossy().into_owned();
        }
        if offer.title.is_empty() {
            offer.title = top.clone();
        }
        for entry in walkdir::WalkDir::new(p).follow_links(false) {
            if t.cancelled() {
                return Err(Fail::Cancelled(String::new()));
            }
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    t.error(&p.to_string_lossy(), e);
                    continue;
                }
            };
            let mut rel = top.clone();
            for c in entry.path().strip_prefix(p).unwrap_or(Path::new("")).components() {
                rel.push('/');
                rel.push_str(&c.as_os_str().to_string_lossy());
            }
            let kind = entry.file_type();
            if kind.is_symlink() && entry.depth() > 0 {
                t.error(&rel, "link skipped");
                continue;
            }
            match std::fs::metadata(entry.path()) {
                Ok(m) if m.is_dir() => offer.dirs.push(rel),
                Ok(m) => {
                    offer.files.push(FileItem { path: rel, size: m.len(), mtime: mtime_ns(&m) });
                    sources.push(Source::Path(entry.path().to_path_buf()));
                }
                Err(e) => t.error(&rel, e),
            }
        }
    }
    if offer.files.is_empty() && offer.dirs.is_empty() {
        let why = t.errors.lock().unwrap().first().cloned().unwrap_or_default();
        return Err(Fail::Fatal(format!("Nothing to send. {why}").trim_end().into()));
    }
    if offer.title.is_empty() {
        offer.title = offer.dirs[0].split('/').next().unwrap_or_default().into();
    }
    if tops.len() > 1 {
        offer.title = format!("{} and {} more", offer.title, tops.len() - 1);
    }
    t.total.store(offer.files.iter().map(|f| f.size).sum(), Relaxed);
    t.files_total.store(offer.files.len() as u64, Relaxed);
    *t.title.lock().unwrap() = offer.title.clone();
    Ok(Outgoing { offer, sources })
}

// ---------------------------------------------------------------- sending

enum Item {
    Start(u32, u64),
    Data(Vec<u8>),
    End([u8; 32]),
    Skip(u32),
    Fail(u32, String),
    Done,
}

struct FileResult {
    idx: u32,
    code: u8,
    why: String,
}

const RES_OK: u8 = 0;
const RES_RETRY: u8 = 1;
const RES_FAILED: u8 = 2;

fn idx_msg(idx: u32, rest: &[u8]) -> Vec<u8> {
    [&idx.to_le_bytes()[..], rest].concat()
}

fn parse_idx(b: &[u8]) -> Result<(u32, &[u8]), Fail> {
    if b.len() < 4 {
        return Err(Fail::Fatal("The other device sent invalid data".into()));
    }
    Ok((u32::from_le_bytes(b[..4].try_into().unwrap()), &b[4..]))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(&b[..b.len().min(500)]).chars().filter(|c| !c.is_control()).collect()
}

pub(crate) fn send(
    t: &Transfer,
    out: &Outgoing,
    mut r: Reader,
    mut w: Writer,
    sock: &TcpStream,
    chunk: usize,
) -> Result<(), Fail> {
    t.reset();
    t.set_status(Status::WaitingForAccept);
    w.send_now(msg::OFFER, &serde_json::to_vec(&out.offer).map_err(|e| Fail::Fatal(e.to_string()))?)?;
    let mut buf = Vec::new();
    let have: Vec<Have> = match r.recv(&mut buf, MAX_OFFER)? {
        msg::ACCEPT => serde_json::from_slice(&buf).map_err(|e| Fail::Fatal(e.to_string()))?,
        msg::DECLINE => return Err(Fail::Declined(text(&buf))),
        msg::CANCEL => return Err(Fail::Cancelled(text(&buf))),
        _ => return Err(Fail::Fatal("Unexpected answer from the other device".into())),
    };
    t.set_status(Status::Active);

    std::thread::scope(|s| {
        let (item_tx, item_rx) = sync_channel::<Item>(QUEUE);
        let (recycle_tx, recycle_rx) = channel::<Vec<u8>>();
        let (res_tx, res_rx) = channel::<FileResult>();
        s.spawn(move || {
            Producer { t, out, tx: item_tx, recycle: recycle_rx, results: res_rx, chunk }.run(have);
        });
        let control = s.spawn(move || -> Result<(), Fail> {
            let mut buf = Vec::new();
            let end = loop {
                match r.recv(&mut buf, 64 << 10) {
                    Ok(msg::RESULT) => match parse_idx(&buf) {
                        Ok((idx, rest)) if !rest.is_empty() => {
                            let _ = res_tx.send(FileResult { idx, code: rest[0], why: text(&rest[1..]) });
                        }
                        _ => break Err(Fail::Fatal("Invalid data from the other device".into())),
                    },
                    Ok(msg::DONE) => break Ok(()),
                    Ok(msg::CANCEL) => break Err(Fail::Cancelled(text(&buf))),
                    Ok(_) => break Err(Fail::Fatal("Invalid data from the other device".into())),
                    Err(e) => break Err(e.into()),
                }
            };
            if end.is_err() {
                let _ = sock.shutdown(Shutdown::Both);
            }
            end
        });
        let written = write_items(t, &mut w, item_rx, recycle_tx);
        if !matches!(written, Ok(true)) {
            let _ = sock.shutdown(Shutdown::Both);
        }
        let control = control.join().unwrap_or_else(|_| Err(Fail::Fatal("internal error".into())));
        if t.cancelled() {
            return Err(Fail::Cancelled(String::new()));
        }
        // What the other device said is more useful than "connection closed".
        control?;
        match written? {
            true => Ok(()),
            false => Err(Fail::Net("connection closed early".into())),
        }
    })
}

/// Returns true once everything including the final marker was written.
fn write_items(t: &Transfer, w: &mut Writer, rx: Receiver<Item>, recycle: Sender<Vec<u8>>) -> io::Result<bool> {
    loop {
        if t.cancelled() {
            let _ = w.send_now(msg::CANCEL, b"");
            return Ok(false);
        }
        let item = match rx.try_recv() {
            Ok(i) => i,
            Err(_) => {
                // Nothing queued: push out what we have rather than letting it wait.
                w.flush()?;
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(i) => i,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return Ok(false),
                }
            }
        };
        match item {
            Item::Start(i, off) => w.send(msg::START, &idx_msg(i, &off.to_le_bytes()))?,
            Item::Data(d) => {
                w.send(msg::DATA, &d)?;
                t.progress(d.len());
                let _ = recycle.send(d);
            }
            Item::End(h) => w.send(msg::END, &h)?,
            Item::Skip(i) => w.send(msg::SKIP, &idx_msg(i, b""))?,
            Item::Fail(i, why) => w.send(msg::FILE_FAIL, &idx_msg(i, why.as_bytes()))?,
            Item::Done => {
                w.send_now(msg::DONE, b"")?;
                return Ok(true);
            }
        }
    }
}

struct Closed;

struct Producer<'a> {
    t: &'a Transfer,
    out: &'a Outgoing,
    tx: SyncSender<Item>,
    recycle: Receiver<Vec<u8>>,
    results: Receiver<FileResult>,
    chunk: usize,
}

impl Producer<'_> {
    fn put(&self, i: Item) -> Result<(), Closed> {
        self.tx.send(i).map_err(|_| Closed)
    }

    fn run(self, have: Vec<Have>) {
        let _ = self.try_run(have);
    }

    fn try_run(&self, have: Vec<Have>) -> Result<(), Closed> {
        let files = &self.out.offer.files;
        let have: HashMap<u32, Have> = have.into_iter().map(|h| (h.idx, h)).collect();
        let mut attempts = vec![0u32; files.len()];
        let mut waiting = 0usize;
        for i in 0..files.len() as u32 {
            waiting += self.send_file(i, have.get(&i))? as usize;
        }
        while waiting > 0 {
            let r = self.results.recv().map_err(|_| Closed)?;
            let Some(f) = files.get(r.idx as usize) else { return Err(Closed) };
            let tries = &mut attempts[r.idx as usize];
            *tries += 1;
            waiting -= 1;
            if r.code == RES_OK {
                self.t.files_done.fetch_add(1, Relaxed);
            } else if r.code == RES_RETRY && *tries < MAX_ATTEMPTS {
                self.t.done.fetch_sub(f.size, Relaxed);
                waiting += self.send_file(r.idx, None)? as usize;
            } else {
                self.t.error(&f.path, r.why);
            }
        }
        self.put(Item::Done)
    }

    /// Returns whether the receiver will report a result for this file.
    fn send_file(&self, idx: u32, have: Option<&Have>) -> Result<bool, Closed> {
        let f = &self.out.offer.files[idx as usize];
        *self.t.current.lock().unwrap() = f.path.clone();
        match self.stream_file(idx, f, have)? {
            Ok(sent) => Ok(sent),
            Err(why) => {
                self.t.error(&f.path, &why);
                self.put(Item::Fail(idx, why))?;
                Ok(false)
            }
        }
    }

    fn stream_file(&self, idx: u32, f: &FileItem, have: Option<&Have>) -> Result<Result<bool, String>, Closed> {
        macro_rules! tryf {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => return Ok(Err(e.to_string())),
                }
            };
        }
        let unchanged = |file: &File| {
            file.metadata().is_ok_and(|m| m.len() == f.size && mtime_ns(&m) == f.mtime)
        };
        const CHANGED: &str = "the file was changed while sending; send it again";
        let (mut file, locked) = tryf!(self.out.sources[idx as usize].open());
        if !unchanged(&file) {
            return Ok(Err(CHANGED.into()));
        }
        let mut hasher = blake3::Hasher::new();
        let mut offset = 0;
        if let Some(h) = have.filter(|h| h.len <= f.size) {
            let n = tryf!(hash_prefix(&mut file, h.len, &mut hasher, &|| self.t.cancelled()));
            if n == h.len && to_hex(hasher.finalize().as_bytes()) == h.hash {
                if h.complete && h.len == f.size {
                    self.t.done.fetch_add(f.size, Relaxed);
                    self.t.files_done.fetch_add(1, Relaxed);
                    self.put(Item::Skip(idx))?;
                    return Ok(Ok(false));
                }
                if !h.complete {
                    offset = h.len;
                }
            }
            if offset == 0 {
                hasher.reset();
                tryf!(file.seek(SeekFrom::Start(0)));
            }
        }
        self.t.done.fetch_add(offset, Relaxed);
        self.put(Item::Start(idx, offset))?;
        let mut left = f.size - offset;
        while left > 0 {
            let want = left.min(self.chunk as u64) as usize;
            let mut buf = self.recycle.try_recv().unwrap_or_default();
            buf.resize(want, 0);
            tryf!(file.read_exact(&mut buf));
            hasher.update(&buf);
            left -= want as u64;
            self.put(Item::Data(buf))?;
        }
        if !locked && !unchanged(&file) {
            return Ok(Err(CHANGED.into()));
        }
        self.put(Item::End(*hasher.finalize().as_bytes()))?;
        Ok(Ok(true))
    }
}

// -------------------------------------------------------------- receiving

pub(crate) fn read_offer(r: &mut Reader) -> Result<Option<Offer>, Fail> {
    let mut buf = Vec::new();
    match r.recv(&mut buf, MAX_OFFER) {
        Ok(msg::OFFER) => {}
        // The other device only wanted to pair, or changed its mind.
        Ok(_) | Err(_) => return Ok(None),
    }
    let mut o: Offer = serde_json::from_slice(&buf).map_err(|_| Fail::Fatal("Invalid offer".into()))?;
    if o.files.len() > u32::MAX as usize {
        return Err(Fail::Fatal("Too many files".into()));
    }
    let mut total = 0u64;
    for f in &o.files {
        safe_join(Path::new(""), &f.path).map_err(Fail::Fatal)?;
        total = total.checked_add(f.size).ok_or_else(|| Fail::Fatal("Invalid sizes".into()))?;
    }
    for d in &o.dirs {
        safe_join(Path::new(""), d).map_err(Fail::Fatal)?;
    }
    o.title = text(o.title.as_bytes());
    Ok(Some(o))
}

/// Where a file is collected until verified. The name depends on the sender and the
/// exact file version, so leftovers of a different version are never continued.
fn part_path(target: &Path, peer: &Key, f: &FileItem) -> PathBuf {
    let mut h = blake3::Hasher::new();
    h.update(peer);
    h.update(&f.size.to_le_bytes());
    h.update(&f.mtime.unwrap_or(i64::MIN).to_le_bytes());
    h.update(f.path.as_bytes());
    target.with_file_name(format!("~{}.ftpart", &h.finalize().to_hex()[..24]))
}

struct Place {
    target: PathBuf,
    part: PathBuf,
}

enum Disk {
    Start(u32, u64),
    Data(Vec<u8>),
    End([u8; 32]),
    Fail(u32, String),
}

struct Verify {
    idx: u32,
    file: File,
    hash: [u8; 32],
}

fn hash_existing(p: &Path, limit: u64, t: &Transfer) -> Option<(u64, String)> {
    let mut f = File::open(p).ok()?;
    let mut h = blake3::Hasher::new();
    let n = hash_prefix(&mut f, limit, &mut h, &|| t.cancelled()).ok()?;
    Some((n, to_hex(h.finalize().as_bytes())))
}

fn find_existing(offer: &Offer, places: &[Place], t: &Transfer) -> Vec<Have> {
    let mut have = vec![];
    for (i, (f, p)) in offer.files.iter().zip(places).enumerate() {
        if t.cancelled() {
            break;
        }
        let idx = i as u32;
        if let Ok(m) = std::fs::metadata(&p.part) {
            t.parts.lock().unwrap().insert(p.part.clone());
            if m.len() > 0 && m.len() <= f.size {
                if let Some((len, hash)) = hash_existing(&p.part, f.size, t) {
                    have.push(Have { idx, len, hash, complete: false });
                }
            }
            continue;
        }
        let Ok(m) = std::fs::metadata(&p.target) else { continue };
        let same_time = match (mtime_ns(&m), f.mtime) {
            (Some(a), Some(b)) => a.abs_diff(b) <= 2_000_000_000, // FAT stores 2 s steps
            _ => false,
        };
        if m.is_file() && m.len() == f.size && same_time {
            if let Some((len, hash)) = hash_existing(&p.target, f.size, t) {
                have.push(Have { idx, len, hash, complete: true });
            }
        }
    }
    have
}

pub(crate) fn receive(
    t: &Transfer,
    offer: &Offer,
    dest: &Path,
    peer: &Key,
    mut r: Reader,
    mut w: Writer,
    sock: &TcpStream,
) -> Result<(), Fail> {
    t.reset();
    t.set_status(Status::Checking);
    let local = |e: &dyn std::fmt::Display| Fail::Fatal(format!("Cannot write to {}: {e}", dest.display()));
    let prepared = (|| -> Result<(Vec<Place>, Vec<Have>), Fail> {
        std::fs::create_dir_all(dest).map_err(|e| local(&e))?;
        let base = dest.canonicalize().map_err(|e| local(&e))?; // also allows paths over 260 characters
        for d in &offer.dirs {
            std::fs::create_dir_all(safe_join(&base, d).map_err(Fail::Fatal)?).map_err(|e| local(&e))?;
        }
        let mut places = Vec::with_capacity(offer.files.len());
        for f in &offer.files {
            let target = safe_join(&base, &f.path).map_err(Fail::Fatal)?;
            places.push(Place { part: part_path(&target, peer, f), target });
        }
        let have = find_existing(offer, &places, t);
        let total: u64 = offer.files.iter().map(|f| f.size).sum();
        let need = total.saturating_sub(have.iter().map(|h| h.len).sum());
        let free = free_space(&base).unwrap_or(u64::MAX);
        if need > free {
            return Err(Fail::Fatal(format!(
                "Not enough disk space: {:.1} GB needed, {:.1} GB free",
                need as f64 / 1e9,
                free as f64 / 1e9
            )));
        }
        Ok((places, have))
    })();
    let (places, have) = match prepared {
        Ok(p) => p,
        Err(e) => {
            if let Fail::Fatal(why) = &e {
                let _ = w.send_now(msg::DECLINE, why.as_bytes());
            }
            return Err(e);
        }
    };
    w.send_now(msg::ACCEPT, &serde_json::to_vec(&have).map_err(|e| Fail::Fatal(e.to_string()))?)?;
    t.set_status(Status::Active);

    let w = Mutex::new(w);
    let fatal: Mutex<Option<String>> = Mutex::new(None);
    let report = |idx: u32, code: u8, why: &str| {
        let mut body = vec![code];
        body.extend_from_slice(why.as_bytes());
        // A lost connection is noticed by the reading side.
        let _ = w.lock().unwrap().send_now(msg::RESULT, &idx_msg(idx, &body));
    };
    let ctx = RecvCtx { t, offer, places: &places, have: &have, report: &report, failed: Mutex::default(), mismatches: Mutex::default() };

    let received = std::thread::scope(|s| {
        let (disk_tx, disk_rx) = sync_channel::<Disk>(QUEUE);
        let (recycle_tx, recycle_rx) = channel::<Vec<u8>>();
        let (ver_tx, ver_rx) = sync_channel::<Verify>(64);
        let ver_rx = Arc::new(Mutex::new(ver_rx));
        let (ctx, w, fatal) = (&ctx, &w, &fatal);
        for _ in 0..VERIFY_THREADS {
            let rx = ver_rx.clone();
            s.spawn(move || loop {
                let job = rx.lock().unwrap().recv();
                match job {
                    Ok(v) => ctx.verify(v),
                    Err(_) => break,
                }
            });
        }
        s.spawn(move || {
            if let Err(why) = ctx.write_disk(disk_rx, recycle_tx, ver_tx) {
                *fatal.lock().unwrap() = Some(why.clone());
                let _ = w.lock().unwrap().send_now(msg::CANCEL, why.as_bytes());
            }
        });
        let mut buf = Vec::new();
        loop {
            let kind = r.recv(&mut buf, MAX_CHUNK)?;
            if t.cancelled() {
                let _ = w.lock().unwrap().send_now(msg::CANCEL, b"");
                // Keep reading so the notice is not lost in a connection reset.
                while r.recv(&mut buf, MAX_CHUNK).is_ok() {}
                return Err(Fail::Cancelled(String::new()));
            }
            let item = match kind {
                msg::DATA => {
                    t.progress(buf.len());
                    Disk::Data(std::mem::replace(&mut buf, recycle_rx.try_recv().unwrap_or_default()))
                }
                msg::START => {
                    let (idx, rest) = parse_idx(&buf)?;
                    let off = u64::from_le_bytes(
                        rest.try_into().map_err(|_| Fail::Fatal("Invalid data from the other device".into()))?,
                    );
                    Disk::Start(idx, off)
                }
                msg::END => Disk::End(
                    buf[..].try_into().map_err(|_| Fail::Fatal("Invalid data from the other device".into()))?,
                ),
                msg::SKIP => {
                    let (idx, _) = parse_idx(&buf)?;
                    if !have.iter().any(|h| h.idx == idx && h.complete) {
                        return Err(Fail::Fatal("Invalid data from the other device".into()));
                    }
                    t.done.fetch_add(offer.files[idx as usize].size, Relaxed);
                    t.files_done.fetch_add(1, Relaxed);
                    continue;
                }
                msg::FILE_FAIL => {
                    let (idx, why) = parse_idx(&buf)?;
                    Disk::Fail(idx, text(why))
                }
                msg::DONE => return Ok(()),
                msg::CANCEL => return Err(Fail::Cancelled(text(&buf))),
                _ => return Err(Fail::Fatal("Invalid data from the other device".into())),
            };
            if disk_tx.send(item).is_err() {
                // The writer stopped; it already told the other device why.
                while r.recv(&mut buf, MAX_CHUNK).is_ok() {}
                return Err(Fail::Net("write error".into()));
            }
        }
    });
    if let Some(why) = fatal.into_inner().unwrap() {
        return Err(Fail::Fatal(why));
    }
    if t.cancelled() {
        return Err(Fail::Cancelled(String::new()));
    }
    received?;
    let accounted = t.files_done.load(Relaxed) as usize + ctx.failed.lock().unwrap().len();
    if accounted < offer.files.len() {
        return Err(Fail::Fatal("The other device stopped before all files were sent".into()));
    }
    let _ = w.lock().unwrap().send_now(msg::DONE, b"");
    let _ = sock.shutdown(Shutdown::Write);
    Ok(())
}

struct RecvCtx<'a> {
    t: &'a Transfer,
    offer: &'a Offer,
    places: &'a [Place],
    have: &'a [Have],
    report: &'a (dyn Fn(u32, u8, &str) + Sync),
    failed: Mutex<HashSet<u32>>,
    mismatches: Mutex<HashMap<u32, u32>>,
}

impl RecvCtx<'_> {
    fn write_disk(
        &self,
        rx: Receiver<Disk>,
        recycle: Sender<Vec<u8>>,
        verify: SyncSender<Verify>,
    ) -> Result<(), String> {
        // Current file; `None` for the handle means it failed and its data is ignored.
        let mut cur: Option<(u32, Option<File>, u64)> = None;
        const BAD: &str = "Invalid data from the other device";
        for item in rx {
            match item {
                Disk::Start(idx, off) => {
                    let f = self.offer.files.get(idx as usize).ok_or(BAD)?;
                    let known = |h: &Have| h.idx == idx && !h.complete && h.len == off;
                    if cur.is_some() || (off != 0 && !self.have.iter().any(known)) {
                        return Err(BAD.into());
                    }
                    *self.t.current.lock().unwrap() = f.path.clone();
                    self.t.done.fetch_add(off, Relaxed);
                    let file = match self.open_part(idx, off) {
                        Ok(f) => Some(f),
                        Err(e) => {
                            self.fail(idx, &e);
                            (self.report)(idx, RES_FAILED, &format!("the other device could not create it: {e}"));
                            None
                        }
                    };
                    cur = Some((idx, file, off));
                }
                Disk::Data(d) => {
                    let (idx, file, pos) = cur.as_mut().ok_or(BAD)?;
                    *pos += d.len() as u64;
                    if *pos > self.offer.files[*idx as usize].size {
                        return Err(BAD.into());
                    }
                    if let Some(f) = file {
                        f.write_all(&d).map_err(|e| format!("Cannot write to disk: {e}"))?;
                    }
                    let _ = recycle.send(d);
                }
                Disk::End(hash) => {
                    let (idx, file, pos) = cur.take().ok_or(BAD)?;
                    if pos != self.offer.files[idx as usize].size {
                        return Err(BAD.into());
                    }
                    if let Some(file) = file {
                        verify.send(Verify { idx, file, hash }).map_err(|_| "internal error")?;
                    }
                }
                Disk::Fail(idx, why) => {
                    self.offer.files.get(idx as usize).ok_or(BAD)?;
                    cur = None;
                    self.fail(idx, why);
                    self.drop_part(idx);
                }
            }
        }
        Ok(())
    }

    fn open_part(&self, idx: u32, off: u64) -> io::Result<File> {
        let p = &self.places[idx as usize];
        if let Some(dir) = p.part.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&p.part)?;
        self.t.parts.lock().unwrap().insert(p.part.clone());
        f.set_len(off)?;
        f.seek(SeekFrom::Start(off))?;
        Ok(f)
    }

    fn fail(&self, idx: u32, why: impl std::fmt::Display) {
        self.t.error(&self.offer.files[idx as usize].path, why);
        self.failed.lock().unwrap().insert(idx);
    }

    fn drop_part(&self, idx: u32) {
        let part = &self.places[idx as usize].part;
        let _ = std::fs::remove_file(part);
        self.t.parts.lock().unwrap().remove(part);
    }

    /// The file becomes visible under its real name only if the bytes read back
    /// from the disk have the hash the sender computed from the original.
    fn verify(&self, v: Verify) {
        let item = &self.offer.files[v.idx as usize];
        let place = &self.places[v.idx as usize];
        let result = (|| -> io::Result<bool> {
            v.file.sync_all()?;
            if hash_from_disk(&place.part)? != blake3::Hash::from_bytes(v.hash) {
                return Ok(false);
            }
            if let Some(time) = item.mtime.and_then(system_time) {
                let _ = v.file.set_modified(time);
            }
            drop(v.file);
            move_no_overwrite(&place.part, &place.target)?;
            Ok(true)
        })();
        match result {
            Ok(true) => {
                self.t.parts.lock().unwrap().remove(&place.part);
                self.t.files_done.fetch_add(1, Relaxed);
                (self.report)(v.idx, RES_OK, "");
            }
            Ok(false) => {
                self.drop_part(v.idx);
                self.t.done.fetch_sub(item.size, Relaxed);
                const WHY: &str = "did not match the original after 3 attempts";
                let n = {
                    let mut m = self.mismatches.lock().unwrap();
                    let n = m.entry(v.idx).or_insert(0);
                    *n += 1;
                    *n
                };
                if n >= MAX_ATTEMPTS {
                    self.fail(v.idx, WHY);
                }
                (self.report)(v.idx, RES_RETRY, WHY);
            }
            Err(e) => {
                self.fail(v.idx, &e);
                self.drop_part(v.idx);
                (self.report)(v.idx, RES_FAILED, &format!("the other device could not save it: {e}"));
            }
        }
    }
}
