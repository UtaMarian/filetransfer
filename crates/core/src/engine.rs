//! Ties everything together: finds PCs, accepts connections, runs transfers.
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::bluetooth;
use crate::config::*;
use crate::net::{self, Adapter};
use crate::secure::*;
use crate::sys::StayAwake;
use crate::transfer::{self, msg, Direction, Fail, Offer, Source, Status, Transfer};

pub const TCP_PORT: u16 = 47821;
const UDP_PORT: u16 = 47820;
const BEACON_EVERY: Duration = Duration::from_secs(2);
const PEER_TIMEOUT: Duration = Duration::from_secs(9);
const PAIR_TIMEOUT: Duration = Duration::from_secs(120);
const RECONNECT_FOR: Duration = Duration::from_secs(90);
const MAX_NEW_CONNECTIONS: usize = 16;
const MAX_PAIR_FAILURES: u32 = 5;

pub struct Options {
    pub data_dir: PathBuf,
    /// Accept everything from paired PCs without asking (used by the command line tool).
    pub auto_accept: bool,
    pub bluetooth: bool,
    pub port: u16,
    /// Used when the app starts for the first time.
    pub device_name: Option<String>,
    pub download_dir: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Options { data_dir: default_data_dir(), auto_accept: false, bluetooth: true, port: TCP_PORT, device_name: None, download_dir: None }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    Peer(Key),
    Addr(SocketAddr),
    Bluetooth(u64, String),
}

#[derive(Clone)]
pub struct PeerView {
    pub target: Target,
    pub name: String,
    pub link: String,
    pub trusted: bool,
}

/// A question or notice the user interface has to show.
#[derive(Clone)]
pub enum Prompt {
    ShowCode { id: u64, peer: String, code: String },
    EnterCode { id: u64, peer: String, reply: Sender<Option<String>> },
    Offer { id: u64, peer: String, title: String, files: usize, bytes: u64, reply: Sender<Option<PathBuf>> },
}

impl Prompt {
    pub fn id(&self) -> u64 {
        match self {
            Prompt::ShowCode { id, .. } | Prompt::EnterCode { id, .. } | Prompt::Offer { id, .. } => *id,
        }
    }
}

struct Peer {
    name: String,
    addrs: HashMap<SocketAddr, (Instant, u64, &'static str)>,
}

#[derive(Default)]
struct State {
    peers: HashMap<Key, Peer>,
    bluetooth: Vec<(u64, String)>,
    prompts: Vec<Prompt>,
    transfers: Vec<Arc<Transfer>>,
    /// Transfers the user agreed to, so they can continue after a lost connection.
    accepted: HashMap<(Key, u128), (PathBuf, Arc<Transfer>)>,
    adapters: Vec<Adapter>,
    history: Vec<HistoryEntry>,
}

#[derive(Serialize, Deserialize)]
struct Beacon {
    app: String,
    name: String,
    key: String,
    port: u16,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    name: String,
    trusted: bool,
}

pub struct Engine {
    opts: Options,
    private: Key,
    pub public: Key,
    pub port: u16,
    settings: Mutex<Settings>,
    state: Mutex<State>,
    next_id: AtomicU64,
    new_connections: AtomicUsize,
    pairing: Mutex<()>,
    pair_failures: AtomicU32,
    pair_locked_until: Mutex<Option<Instant>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

struct Session {
    reader: Reader,
    writer: Writer,
    key: Key,
    name: String,
    sock: Arc<TcpStream>,
}

/// Removes a prompt from the screen however the surrounding code ends.
struct PromptGuard<'a>(&'a Engine, u64);
impl Drop for PromptGuard<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().prompts.retain(|p| p.id() != self.1);
        (self.0.wake)();
    }
}

struct CountGuard<'a>(&'a AtomicUsize);
impl Drop for CountGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

fn clean_name(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(40).collect();
    if s.trim().is_empty() { "Unnamed device".into() } else { s }
}

fn socket_closed(s: &TcpStream) -> bool {
    if s.set_nonblocking(true).is_err() {
        return true;
    }
    let r = s.peek(&mut [0u8; 1]);
    let _ = s.set_nonblocking(false);
    // While we wait nothing should arrive, so data means "cancelled" as well.
    !matches!(r, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

impl Engine {
    pub fn start(opts: Options, wake: impl Fn() + Send + Sync + 'static) -> std::io::Result<Arc<Engine>> {
        let settings = Settings::load(&opts.data_dir, opts.device_name.clone(), opts.download_dir.clone())?;
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, opts.port))
            .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)))?;
        let e = Arc::new(Engine {
            private: key_from_hex(&settings.private_key).unwrap(),
            public: key_from_hex(&settings.public_key).unwrap(),
            port: listener.local_addr()?.port(),
            state: Mutex::new(State { history: load_history(&opts.data_dir), ..Default::default() }),
            settings: Mutex::new(settings),
            opts,
            next_id: AtomicU64::new(1),
            new_connections: AtomicUsize::new(0),
            pairing: Mutex::new(()),
            pair_failures: AtomicU32::new(0),
            pair_locked_until: Mutex::new(None),
            wake: Box::new(wake),
        });
        let me = e.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                match s {
                    Ok(s) => {
                        net::tune(&s);
                        let link = match s.peer_addr().map(|a| a.ip()) {
                            Ok(IpAddr::V4(ip)) => me.link_for(ip).1,
                            _ => "Network",
                        };
                        me.clone().incoming(s, link);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
        let me = e.clone();
        std::thread::spawn(move || me.discovery());
        if e.opts.bluetooth {
            let me = e.clone();
            std::thread::spawn(move || loop {
                // Returns when Bluetooth is off or gets switched off.
                bluetooth::serve(&|s| me.clone().incoming(s, "Bluetooth"));
                std::thread::sleep(Duration::from_secs(15));
            });
            let me = e.clone();
            std::thread::spawn(move || loop {
                let found = bluetooth::paired_computers();
                me.state.lock().unwrap().bluetooth = found;
                std::thread::sleep(Duration::from_secs(10));
            });
        }
        Ok(e)
    }

    // ------------------------------------------------------- UI interface

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) -> std::io::Result<()> {
        let mut s = self.settings.lock().unwrap();
        f(&mut s);
        s.name = clean_name(&s.name);
        s.save(&self.opts.data_dir)
    }

    pub fn is_trusted(&self, key: &Key) -> bool {
        let hex = to_hex(key);
        self.settings.lock().unwrap().trusted.iter().any(|t| t.key == hex)
    }

    pub fn peers(&self) -> Vec<PeerView> {
        let st = self.state.lock().unwrap();
        let mut v: Vec<PeerView> = st
            .peers
            .iter()
            .map(|(k, p)| PeerView {
                target: Target::Peer(*k),
                name: p.name.clone(),
                link: p.addrs.values().max_by_key(|a| a.1).map_or("Network", |a| a.2).into(),
                trusted: false,
            })
            .collect();
        let bt = st.bluetooth.clone();
        drop(st);
        for p in &mut v {
            if let Target::Peer(k) = &p.target {
                p.trusted = self.is_trusted(k);
            }
        }
        v.sort_by_key(|p| p.name.to_lowercase());
        v.extend(bt.into_iter().map(|(a, name)| PeerView {
            target: Target::Bluetooth(a, name.clone()),
            name,
            link: "Bluetooth (slow)".into(),
            trusted: false,
        }));
        v
    }

    pub fn prompts(&self) -> Vec<Prompt> {
        self.state.lock().unwrap().prompts.clone()
    }

    pub fn transfers(&self) -> Vec<Arc<Transfer>> {
        self.state.lock().unwrap().transfers.clone()
    }

    pub fn history(&self) -> Vec<HistoryEntry> {
        self.state.lock().unwrap().history.clone()
    }

    pub fn clear_history(&self) {
        let mut st = self.state.lock().unwrap();
        st.history.clear();
        let _ = save_history(&self.opts.data_dir, &st.history);
    }

    pub fn clear_finished(&self) {
        self.state.lock().unwrap().transfers.retain(|t| !t.status().finished());
    }

    pub fn my_addresses(&self) -> Vec<Ipv4Addr> {
        self.state.lock().unwrap().adapters.iter().map(|a| a.ip).collect()
    }

    pub fn cancel(&self, t: &Arc<Transfer>) {
        let waiting = t.status() == Status::Interrupted && t.direction == Direction::Receive;
        t.cancel();
        if waiting {
            self.state.lock().unwrap().accepted.retain(|_, (_, x)| x.id != t.id);
            t.delete_parts();
            self.finish(t, Status::Cancelled(String::new()));
        }
    }

    pub fn send(self: &Arc<Self>, target: Target, name: String, paths: Vec<PathBuf>) -> Arc<Transfer> {
        self.send_sources(target, name, paths.into_iter().map(Source::Path).collect())
    }

    pub fn send_sources(self: &Arc<Self>, target: Target, name: String, sources: Vec<Source>) -> Arc<Transfer> {
        let t = Transfer::new(self.id(), Direction::Send, name, String::new());
        self.state.lock().unwrap().transfers.push(t.clone());
        let (me, t2) = (self.clone(), t.clone());
        std::thread::spawn(move || {
            let _awake = StayAwake::new();
            let status = match me.run_send(&t2, &target, &sources) {
                Ok(()) if t2.errors.lock().unwrap().is_empty() => Status::Done,
                Ok(()) => Status::DoneWithErrors,
                Err(Fail::Cancelled(w)) => Status::Cancelled(w),
                Err(Fail::Declined(w)) => Status::Declined(w),
                Err(Fail::Fatal(w)) | Err(Fail::Net(w)) => Status::Failed(w),
            };
            me.finish(&t2, status);
        });
        t
    }

    // ---------------------------------------------------------- internals

    fn id(&self) -> u64 {
        self.next_id.fetch_add(1, Relaxed)
    }

    fn prompt(&self, p: Prompt) -> PromptGuard<'_> {
        let id = p.id();
        self.state.lock().unwrap().prompts.push(p);
        (self.wake)();
        PromptGuard(self, id)
    }

    fn finish(&self, t: &Transfer, s: Status) {
        t.set_sock(None);
        let result = match &s {
            Status::Done => "Completed".into(),
            Status::DoneWithErrors => format!("{} not transferred", t.errors.lock().unwrap().len()),
            Status::Declined(w) if w.is_empty() => "Declined".into(),
            Status::Cancelled(w) if w.is_empty() => "Cancelled".into(),
            Status::Declined(w) | Status::Cancelled(w) | Status::Failed(w) => w.clone(),
            _ => String::new(),
        };
        let entry = HistoryEntry {
            time: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            sent: t.direction == Direction::Send,
            peer: t.peer.lock().unwrap().clone(),
            title: t.title.lock().unwrap().clone(),
            bytes: t.total.load(Relaxed),
            result,
        };
        t.set_status(s);
        let mut st = self.state.lock().unwrap();
        st.history.insert(0, entry);
        st.history.truncate(200);
        let _ = save_history(&self.opts.data_dir, &st.history);
        drop(st);
        (self.wake)();
    }

    fn link_for(&self, ip: Ipv4Addr) -> (u64, &'static str) {
        if ip.is_loopback() {
            return (0, "This device");
        }
        let st = self.state.lock().unwrap();
        st.adapters.iter().filter(|a| a.contains(ip)).max_by_key(|a| a.prefix).map_or((1, "Network"), |a| (a.score(), a.label()))
    }

    fn trust(&self, key: &Key, name: &str) {
        let key = to_hex(key);
        let _ = self.update_settings(|s| {
            s.trusted.retain(|t| t.key != key);
            s.trusted.push(Trusted { name: name.into(), key });
        });
    }

    fn discovery(&self) {
        let sock = loop {
            match Self::discovery_socket() {
                Ok(s) => break s,
                Err(_) => std::thread::sleep(Duration::from_secs(5)),
            }
        };
        let my_key = to_hex(&self.public);
        let mut next = Instant::now();
        let mut buf = [0u8; 1024];
        loop {
            if Instant::now() >= next {
                next = Instant::now() + BEACON_EVERY;
                let adapters = net::adapters();
                let beacon = Beacon { app: "FT1".into(), name: self.settings().name, key: my_key.clone(), port: self.port };
                let data = serde_json::to_vec(&beacon).unwrap();
                for a in &adapters {
                    // One socket per adapter, otherwise Windows uses only its favourite one.
                    if let Ok(s) = UdpSocket::bind((a.ip, 0)) {
                        let _ = s.set_broadcast(true);
                        let _ = s.send_to(&data, (a.broadcast(), UDP_PORT));
                    }
                }
                let mut st = self.state.lock().unwrap();
                st.adapters = adapters;
                st.peers.retain(|_, p| {
                    p.addrs.retain(|_, a| a.0.elapsed() < PEER_TIMEOUT);
                    !p.addrs.is_empty()
                });
                drop(st);
                self.expire_interrupted();
            }
            let Ok((n, SocketAddr::V4(from))) = sock.recv_from(&mut buf) else { continue };
            let Ok(b) = serde_json::from_slice::<Beacon>(&buf[..n]) else { continue };
            let Some(key) = key_from_hex(&b.key) else { continue };
            if b.app != "FT1" || key == self.public || b.port == 0 {
                continue;
            }
            let (score, label) = self.link_for(*from.ip());
            let mut st = self.state.lock().unwrap();
            if st.peers.len() >= 200 && !st.peers.contains_key(&key) {
                continue;
            }
            let p = st.peers.entry(key).or_insert_with(|| Peer { name: String::new(), addrs: HashMap::new() });
            p.name = clean_name(&b.name);
            if p.addrs.len() < 16 {
                p.addrs.insert(SocketAddrV4::new(*from.ip(), b.port).into(), (Instant::now(), score, label));
            }
        }
    }

    /// The sender gives up after a while; do not show "waiting" forever.
    fn expire_interrupted(&self) {
        let old: Vec<_> = {
            let mut st = self.state.lock().unwrap();
            let expired = |t: &Transfer| {
                t.status() == Status::Interrupted && t.lost_at.lock().unwrap().is_some_and(|x| x.elapsed() > RECONNECT_FOR * 2)
            };
            let old = st.accepted.values().filter(|(_, t)| expired(t)).map(|(_, t)| t.clone()).collect::<Vec<_>>();
            st.accepted.retain(|_, (_, t)| !old.iter().any(|o| o.id == t.id));
            old
        };
        for t in old {
            self.finish(&t, Status::Failed("Connection lost. Send again to continue where it stopped.".into()));
        }
    }

    fn discovery_socket() -> std::io::Result<UdpSocket> {
        use socket2::{Domain, Socket, Type};
        let s = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
        s.set_reuse_address(true)?;
        s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, UDP_PORT)).into())?;
        s.set_read_timeout(Some(Duration::from_millis(500)))?;
        Ok(s.into())
    }

    // --------------------------------------------------------- connecting

    fn connect(&self, target: &Target) -> Result<(TcpStream, &'static str), Fail> {
        let addrs: Vec<(SocketAddr, &'static str)> = match target {
            Target::Bluetooth(addr, _) => {
                return bluetooth::connect(*addr).map(|s| (s, "Bluetooth")).map_err(|e| {
                    Fail::Net(format!("Bluetooth connection failed. Is FileTransfer open on the other device? ({e})"))
                })
            }
            Target::Addr(SocketAddr::V4(a)) => vec![((*a).into(), self.link_for(*a.ip()).1)],
            Target::Addr(a) => vec![(*a, "Network")],
            Target::Peer(k) => {
                let st = self.state.lock().unwrap();
                let mut v: Vec<_> = st
                    .peers
                    .get(k)
                    .map(|p| p.addrs.iter().map(|(a, i)| (*a, i.1, i.2)).collect())
                    .unwrap_or_default();
                v.sort_by_key(|a: &(SocketAddr, u64, &'static str)| std::cmp::Reverse(a.1)); // fastest first
                v.into_iter().map(|a| (a.0, a.2)).collect()
            }
        };
        let mut last = "The other device is not visible right now".to_string();
        for (a, link) in addrs {
            match net::connect(a) {
                Ok(s) => return Ok((s, link)),
                Err(e) => last = format!("Cannot reach {a}: {e}"),
            }
        }
        Err(Fail::Net(last))
    }

    fn open_session(&self, sock: Arc<TcpStream>, initiator: bool, expect: Option<Key>) -> Result<Session, Fail> {
        let _ = sock.set_read_timeout(Some(Duration::from_secs(15)));
        let Secure { mut reader, mut writer, peer_key, channel_hash } = handshake(sock.clone(), &self.private, initiator)?;
        if peer_key == self.public {
            return Err(Fail::Fatal("This is the same device".into()));
        }
        if expect.is_some_and(|k| k != peer_key) {
            return Err(Fail::Fatal("The device at this address is not the one you selected".into()));
        }
        let trusted = self.is_trusted(&peer_key);
        let hello = Hello { name: self.settings().name, trusted };
        writer.send_now(msg::HELLO, &serde_json::to_vec(&hello).unwrap())?;
        let mut buf = Vec::new();
        if reader.recv(&mut buf, 4096)? != msg::HELLO {
            return Err(Fail::Fatal("Unexpected answer from the other device".into()));
        }
        let peer: Hello = serde_json::from_slice(&buf).map_err(|_| Fail::Fatal("Invalid answer from the other device".into()))?;
        let mut s = Session { reader, writer, key: peer_key, name: clean_name(&peer.name), sock };
        if !(trusted && peer.trusted) {
            let _ = s.sock.set_read_timeout(Some(PAIR_TIMEOUT));
            if initiator {
                self.pair_initiator(&mut s, &channel_hash)?;
            } else {
                self.pair_responder(&mut s, &channel_hash)?;
            }
            self.trust(&s.key, &s.name);
        }
        let _ = s.sock.set_read_timeout(None);
        Ok(s)
    }

    /// The receiving PC shows the code.
    fn pair_responder(&self, s: &mut Session, channel: &[u8]) -> Result<(), Fail> {
        let refuse = |s: &mut Session, why: &str| {
            let _ = s.writer.send_now(msg::PAIR_FAIL, why.as_bytes());
            Err(Fail::Fatal(why.into()))
        };
        let Ok(_one_at_a_time) = self.pairing.try_lock() else {
            return refuse(s, "The other device is busy pairing");
        };
        if self.pair_locked_until.lock().unwrap().is_some_and(|t| t > Instant::now()) {
            return refuse(s, "Too many wrong codes. Try again in 5 minutes");
        }
        let code = random_code();
        let _shown = self.prompt(Prompt::ShowCode { id: self.id(), peer: s.name.clone(), code: code.clone() });
        let pairing = Pairing::new(&code, false);
        s.writer.send_now(msg::PAIR_RESPONDER, &pairing.message)?;
        let mut buf = Vec::new();
        if s.reader.recv(&mut buf, 1024)? != msg::PAIR_INITIATOR || buf.len() < 33 {
            return Err(Fail::Cancelled("Pairing cancelled".into()));
        }
        let (confirm, their_msg) = buf.split_at(32);
        let (want, mine) = pairing.finish(their_msg, channel)?;
        let got = blake3::Hash::from_bytes(confirm.try_into().unwrap());
        if got != want {
            // Every code allows a single guess; repeated failures lock pairing.
            if self.pair_failures.fetch_add(1, Relaxed) + 1 >= MAX_PAIR_FAILURES {
                self.pair_failures.store(0, Relaxed);
                *self.pair_locked_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(300));
            }
            return refuse(s, "Wrong code");
        }
        self.pair_failures.store(0, Relaxed);
        s.writer.send_now(msg::PAIR_OK, mine.as_bytes())?;
        Ok(())
    }

    fn pair_initiator(&self, s: &mut Session, channel: &[u8]) -> Result<(), Fail> {
        let mut buf = Vec::new();
        match s.reader.recv(&mut buf, 1024)? {
            msg::PAIR_RESPONDER => {}
            _ => return Err(Fail::Fatal(String::from_utf8_lossy(&buf).into_owned())),
        }
        let (tx, rx) = channel_pair();
        let prompt = self.prompt(Prompt::EnterCode { id: self.id(), peer: s.name.clone(), reply: tx });
        let code = wait(&rx, &s.sock).flatten();
        drop(prompt);
        let Some(code) = code else { return Err(Fail::Cancelled("Pairing cancelled".into())) };
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        let pairing = Pairing::new(&code, true);
        let message = pairing.message.clone();
        let (mine, want) = pairing.finish(&buf, channel)?;
        s.writer.send_now(msg::PAIR_INITIATOR, &[mine.as_bytes(), &message[..]].concat())?;
        match s.reader.recv(&mut buf, 1024)? {
            msg::PAIR_OK if buf.len() == 32 && blake3::Hash::from_bytes(buf[..].try_into().unwrap()) == want => Ok(()),
            msg::PAIR_FAIL => Err(Fail::Fatal(String::from_utf8_lossy(&buf).into_owned())),
            _ => Err(Fail::Fatal("Pairing failed: the other device could not prove it knows the code".into())),
        }
    }

    // ------------------------------------------------------------ sending

    fn run_send(&self, t: &Arc<Transfer>, target: &Target, sources: &[Source]) -> Result<(), Fail> {
        let out = transfer::build_offer(sources, t)?;
        let mut target = target.clone();
        let mut started = false;
        let mut lost_at = Instant::now();
        loop {
            let before = t.done.load(Relaxed);
            let r = self.send_once(t, &mut target, &out, &mut started);
            if t.cancelled() {
                return Err(Fail::Cancelled(String::new()));
            }
            match r {
                Err(Fail::Net(e)) if started => {
                    if t.status() == Status::Active || t.done.load(Relaxed) != before {
                        lost_at = Instant::now();
                    }
                    if lost_at.elapsed() > RECONNECT_FOR {
                        return Err(Fail::Net(format!("Connection lost ({e}). Send again to continue where it stopped.")));
                    }
                    t.set_status(Status::Interrupted);
                    for _ in 0..20 {
                        if t.cancelled() {
                            return Err(Fail::Cancelled(String::new()));
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                other => return other,
            }
        }
    }

    fn send_once(&self, t: &Arc<Transfer>, target: &mut Target, out: &transfer::Outgoing, started: &mut bool) -> Result<(), Fail> {
        let expect = if let Target::Peer(k) = target { Some(*k) } else { None };
        let (sock, link) = self.connect(target)?;
        let sock = Arc::new(sock);
        t.set_sock(Some(sock.clone()));
        *t.link.lock().unwrap() = link.into();
        let s = self.open_session(sock, true, expect)?;
        *t.peer.lock().unwrap() = s.name.clone();
        let chunk = if link == "Bluetooth" { 32 << 10 } else { 1 << 20 };
        let r = transfer::send(t, out, s.reader, s.writer, &s.sock, chunk);
        if t.status() == Status::Active {
            *started = true;
        }
        r
    }

    // ---------------------------------------------------------- receiving

    fn incoming(self: Arc<Self>, sock: TcpStream, link: &'static str) {
        if self.new_connections.fetch_add(1, Relaxed) >= MAX_NEW_CONNECTIONS {
            self.new_connections.fetch_sub(1, Relaxed);
            return;
        }
        std::thread::spawn(move || {
            let sock = Arc::new(sock);
            let session = {
                let _count = CountGuard(&self.new_connections);
                self.open_session(sock, false, None)
            };
            if let Ok(s) = session {
                self.receive(s, link);
            }
        });
    }

    fn receive(&self, mut s: Session, link: &str) {
        let offer = match transfer::read_offer(&mut s.reader) {
            Ok(Some(o)) => o,
            Ok(None) => return,
            Err(e) => {
                if let Fail::Fatal(why) = e {
                    let _ = s.writer.send_now(msg::DECLINE, why.as_bytes());
                }
                return;
            }
        };
        let id = (s.key, offer.id);
        let known = self.state.lock().unwrap().accepted.get(&id).cloned();
        let (dest, t) = match known {
            Some((dest, t)) => {
                // The old connection may not have noticed yet that it is dead.
                let deadline = Instant::now() + Duration::from_secs(10);
                while t.status() != Status::Interrupted {
                    t.kick();
                    if Instant::now() > deadline || t.status().finished() {
                        let _ = s.sock.shutdown(Shutdown::Both);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                (dest, t)
            }
            None => {
                let Some(dest) = self.ask(&s, &offer) else {
                    let _ = s.writer.send_now(msg::DECLINE, b"");
                    return;
                };
                let t = Transfer::new(self.id(), Direction::Receive, s.name.clone(), offer.title.clone());
                t.total.store(offer.files.iter().map(|f| f.size).sum(), Relaxed);
                t.files_total.store(offer.files.len() as u64, Relaxed);
                *t.folder.lock().unwrap() = Some(dest.clone());
                let mut st = self.state.lock().unwrap();
                st.transfers.push(t.clone());
                st.accepted.insert(id, (dest.clone(), t.clone()));
                (dest, t)
            }
        };
        *t.link.lock().unwrap() = link.into();
        let _awake = StayAwake::new();
        t.set_sock(Some(s.sock.clone()));
        t.errors.lock().unwrap().clear();
        let r = transfer::receive(&t, &offer, &dest, &s.key, s.reader, s.writer, &s.sock);
        let status = match r {
            Ok(()) if t.errors.lock().unwrap().is_empty() => Status::Done,
            Ok(()) => Status::DoneWithErrors,
            Err(Fail::Net(_)) if !t.cancelled() => {
                // Keep the partial files; the sender reconnects by itself.
                t.set_sock(None);
                *t.lost_at.lock().unwrap() = Some(Instant::now());
                t.set_status(Status::Interrupted);
                (self.wake)();
                return;
            }
            Err(Fail::Fatal(w)) => Status::Failed(w),
            Err(Fail::Cancelled(w)) => {
                t.delete_parts();
                Status::Cancelled(w)
            }
            Err(Fail::Net(_)) | Err(Fail::Declined(_)) => {
                t.delete_parts();
                Status::Cancelled(String::new())
            }
        };
        self.state.lock().unwrap().accepted.remove(&id);
        self.finish(&t, status);
    }

    fn ask(&self, s: &Session, offer: &Offer) -> Option<PathBuf> {
        if self.opts.auto_accept {
            return Some(self.settings().download_dir);
        }
        let (tx, rx) = channel_pair();
        let _shown = self.prompt(Prompt::Offer {
            id: self.id(),
            peer: s.name.clone(),
            title: offer.title.clone(),
            files: offer.files.len(),
            bytes: offer.files.iter().map(|f| f.size).sum(),
            reply: tx,
        });
        wait(&rx, &s.sock).flatten()
    }
}

fn channel_pair<T>() -> (Sender<T>, Receiver<T>) {
    channel()
}

/// Waits for the user's answer, giving up when the other device disconnects.
fn wait<T>(rx: &Receiver<T>, sock: &TcpStream) -> Option<T> {
    loop {
        match rx.recv_timeout(Duration::from_millis(400)) {
            Ok(v) => return Some(v),
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) if socket_closed(sock) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}
