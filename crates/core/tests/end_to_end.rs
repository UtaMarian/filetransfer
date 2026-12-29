//! Two complete engines talk to each other over loopback, partly through a proxy
//! that damages, throttles or cuts the connection.
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ft_core::{Engine, Options, Prompt, Source, Status, Target, Transfer};

const MB: usize = 1 << 20;

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("ft-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut v = vec![0; len];
    blake3::Hasher::new().update(&seed.to_le_bytes()).finalize_xof().fill(&mut v);
    v
}

fn engine(dir: &Path, auto: bool) -> Arc<Engine> {
    let e = Engine::start(
        Options { data_dir: dir.join("data"), auto_accept: auto, bluetooth: false, port: 0, ..Default::default() },
        || {},
    )
    .unwrap();
    e.update_settings(|s| s.download_dir = dir.join("in")).unwrap();
    e
}

fn until<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timeout: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn finished(t: &Transfer) -> Status {
    until("transfer end", 60, || Some(t.status()).filter(Status::finished))
}

fn addr(e: &Engine) -> SocketAddr {
    ([127, 0, 0, 1], e.port).into()
}

/// Answers the pairing question of `a` with the code shown on `b`.
fn pair(a: &Engine, b: &Engine, alter: impl Fn(String) -> String) {
    let code = until("code shown", 10, || {
        b.prompts().into_iter().find_map(|p| match p {
            Prompt::ShowCode { code, .. } => Some(code),
            _ => None,
        })
    });
    let reply = until("code asked", 10, || {
        a.prompts().into_iter().find_map(|p| match p {
            Prompt::EnterCode { reply, .. } => Some(reply),
            _ => None,
        })
    });
    reply.send(Some(alter(code))).unwrap();
}

struct Proxy {
    addr: SocketAddr,
    bytes: Arc<AtomicU64>,
}

/// `cut` ends and `flip` damages the first connection at that byte; `rate` is bytes/s.
fn proxy(to: SocketAddr, cut: Option<u64>, flip: Option<u64>, rate: Option<u64>) -> Proxy {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let p = Proxy { addr: l.local_addr().unwrap(), bytes: Arc::default() };
    let (bytes, first) = (p.bytes.clone(), Arc::new(AtomicBool::new(true)));
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(c) = c else { return };
            let Ok(s) = TcpStream::connect(to) else { return };
            let is_first = first.swap(false, SeqCst);
            let (mut c2, mut s2) = (c.try_clone().unwrap(), s.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut s2, &mut c2);
                let _ = c2.shutdown(Shutdown::Both);
            });
            let bytes = bytes.clone();
            std::thread::spawn(move || {
                let (mut c, mut s, mut n, mut buf) = (c, s, 0u64, vec![0; 64 << 10]);
                while let Ok(k @ 1..) = c.read(&mut buf) {
                    if let Some(f) = flip.filter(|f| is_first && (n..n + k as u64).contains(f)) {
                        buf[(f - n) as usize] ^= 1;
                    }
                    n += k as u64;
                    bytes.fetch_add(k as u64, SeqCst);
                    if s.write_all(&buf[..k]).is_err() || cut.is_some_and(|x| is_first && n >= x) {
                        break;
                    }
                    if let Some(r) = rate {
                        std::thread::sleep(Duration::from_secs_f64(k as f64 / r as f64));
                    }
                }
                let _ = c.shutdown(Shutdown::Both);
                let _ = s.shutdown(Shutdown::Both);
            });
        }
    });
    p
}

fn leftovers(d: &Path) -> usize {
    walk(d).iter().filter(|p| p.to_string_lossy().ends_with(".ftpart")).count()
}

fn walk(d: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            v.extend(walk(&e.path()));
        } else {
            v.push(e.path());
        }
    }
    v
}

#[test]
fn folder_arrives_identical_and_nothing_is_overwritten() {
    let (da, db) = (Dir::new("folder-a"), Dir::new("folder-b"));
    let (a, b) = (engine(&da.0, false), engine(&db.0, true));
    let src = da.0.join("Übung 文件");
    std::fs::create_dir_all(src.join("deep/er")).unwrap();
    std::fs::create_dir_all(src.join("empty dir")).unwrap();
    std::fs::write(src.join("zero.bin"), b"").unwrap();
    std::fs::write(src.join("big.bin"), noise(20 * MB + 12345, 1)).unwrap();
    for i in 0..300 {
        std::fs::write(src.join(format!("deep/er/{i}.txt")), noise(i * 7, i as u64)).unwrap();
    }
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    std::fs::File::options().write(true).open(src.join("big.bin")).unwrap().set_modified(old).unwrap();

    let t = a.send(Target::Addr(addr(&b)), "b".into(), vec![src.clone()]);
    pair(&a, &b, |c| c);
    assert_eq!(finished(&t), Status::Done, "{:?}", t.errors.lock().unwrap());
    let dst = db.0.join("in").join("Übung 文件");
    let compare = |dst: &Path| {
        let files = walk(&src);
        assert_eq!(files.len(), 302);
        for f in files {
            let other = dst.join(f.strip_prefix(&src).unwrap());
            assert!(std::fs::read(&f).unwrap() == std::fs::read(&other).unwrap(), "{other:?} differs");
        }
    };
    compare(&dst);
    assert!(dst.join("empty dir").is_dir());
    assert_eq!(std::fs::metadata(dst.join("big.bin")).unwrap().modified().unwrap(), old);
    assert_eq!(leftovers(&db.0), 0);

    // Sent again: already paired, everything recognised, no duplicates made.
    let t = a.send(Target::Addr(addr(&b)), "b".into(), vec![src.clone()]);
    assert_eq!(finished(&t), Status::Done);
    assert_eq!(walk(&dst).len(), 302);

    // A different file with the same name is kept next to the new one.
    std::fs::write(dst.join("zero.bin"), b"precious").unwrap();
    let t = a.send(Target::Addr(addr(&b)), "b".into(), vec![src.clone()]);
    assert_eq!(finished(&t), Status::Done);
    assert_eq!(std::fs::read(dst.join("zero.bin")).unwrap(), b"precious");
    assert_eq!(std::fs::read(dst.join("zero (1).bin")).unwrap(), b"");
}

fn broken_link(name: &str, cut: Option<u64>, flip: Option<u64>) {
    let (da, db) = (Dir::new(&format!("{name}-a")), Dir::new(&format!("{name}-b")));
    let (a, b) = (engine(&da.0, false), engine(&db.0, true));
    let file = da.0.join("data.bin");
    let data = noise(64 * MB, 2);
    std::fs::write(&file, &data).unwrap();
    let p = proxy(addr(&b), cut, flip, None);
    let t = a.send(Target::Addr(p.addr), "b".into(), vec![file]);
    pair(&a, &b, |c| c);
    assert_eq!(finished(&t), Status::Done, "{:?}", t.errors.lock().unwrap());
    assert!(std::fs::read(db.0.join("in/data.bin")).unwrap() == data);
    let sent = p.bytes.load(SeqCst) as usize;
    assert!(sent > 64 * MB && sent < 90 * MB, "did not resume: {} MB crossed the link", sent / MB);
    assert_eq!(leftovers(&db.0), 0);
}

#[test]
fn lost_connection_resumes() {
    broken_link("cut", Some(40 * MB as u64), None);
}

#[test]
fn damaged_byte_on_the_wire_is_caught_and_resumed() {
    broken_link("flip", None, Some(40 * MB as u64));
}

#[test]
fn damage_on_the_disk_is_caught_and_sent_again() {
    let (da, db) = (Dir::new("disk-a"), Dir::new("disk-b"));
    let (a, b) = (engine(&da.0, false), engine(&db.0, true));
    let file = da.0.join("data.bin");
    let data = noise(24 * MB, 3);
    std::fs::write(&file, &data).unwrap();
    let p = proxy(addr(&b), None, None, Some(30 * MB as u64));
    let t = a.send(Target::Addr(p.addr), "b".into(), vec![file]);
    pair(&a, &b, |c| c);
    let part = until("part file", 10, || {
        walk(&db.0.join("in")).into_iter().find(|p| p.metadata().is_ok_and(|m| m.len() > 2 * MB as u64))
    });
    std::fs::File::options().write(true).open(part).unwrap().write_all(&[data[0] ^ 1]).unwrap();
    assert_eq!(finished(&t), Status::Done);
    assert!(std::fs::read(db.0.join("in/data.bin")).unwrap() == data);
    assert!(p.bytes.load(SeqCst) as usize > 48 * MB, "the damaged file was not sent again");
}

#[test]
fn wrong_code_is_refused() {
    let (da, db) = (Dir::new("code-a"), Dir::new("code-b"));
    let (a, b) = (engine(&da.0, false), engine(&db.0, true));
    let file = da.0.join("x.txt");
    std::fs::write(&file, b"secret").unwrap();
    let t = a.send(Target::Addr(addr(&b)), "b".into(), vec![file]);
    pair(&a, &b, |c| format!("{:06}", (c.parse::<u32>().unwrap() + 1) % 1_000_000));
    assert_eq!(finished(&t), Status::Failed("Wrong code".into()));
    assert!(!a.is_trusted(&b.public) && !b.is_trusted(&a.public));
    assert!(walk(&db.0.join("in")).is_empty());
}

#[test]
fn receiver_decides_and_can_cancel() {
    let (da, db) = (Dir::new("ask-a"), Dir::new("ask-b"));
    let (a, b) = (engine(&da.0, false), engine(&db.0, false));
    let file = da.0.join("data.bin");
    std::fs::write(&file, noise(32 * MB, 4)).unwrap();
    let p = proxy(addr(&b), None, None, Some(8 * MB as u64));
    let answer = |to: Option<PathBuf>| {
        let reply = until("offer", 10, || {
            b.prompts().into_iter().find_map(|p| match p {
                Prompt::Offer { reply, .. } => Some(reply),
                _ => None,
            })
        });
        reply.send(to).unwrap();
    };
    let t = a.send(Target::Addr(p.addr), "b".into(), vec![file.clone()]);
    pair(&a, &b, |c| c);
    answer(None);
    assert_eq!(finished(&t), Status::Declined(String::new()));

    for by_receiver in [true, false] {
        let t = a.send(Target::Addr(p.addr), "b".into(), vec![file.clone()]);
        answer(Some(db.0.join("in")));
        let rt = until("receiving", 10, || b.transfers().into_iter().find(|t| !t.status().finished()));
        until("data", 10, || (rt.done.load(SeqCst) > MB as u64).then_some(()));
        if by_receiver { b.cancel(&rt) } else { a.cancel(&t) }
        assert!(matches!(finished(&t), Status::Cancelled(_)), "{:?}", t.status());
        assert!(matches!(finished(&rt), Status::Cancelled(_)), "{:?}", rt.status());
        assert!(walk(&db.0.join("in")).is_empty(), "leftovers after cancel");
    }
}

#[test]
fn slow_answers_are_fine() {
    let (da, db) = (Dir::new("slow-a"), Dir::new("slow-b"));
    let (a, b) = (engine(&da.0, false), engine(&db.0, false));
    let file = da.0.join("x.txt");
    std::fs::write(&file, b"hello").unwrap();
    let t = a.send(Target::Addr(addr(&b)), "b".into(), vec![file]);
    pair(&a, &b, |c| {
        std::thread::sleep(Duration::from_secs(4));
        c
    });
    let reply = until("offer", 10, || {
        b.prompts().into_iter().find_map(|p| match p {
            Prompt::Offer { reply, .. } => Some(reply),
            _ => None,
        })
    });
    std::thread::sleep(Duration::from_secs(4));
    reply.send(Some(db.0.join("in"))).unwrap();
    assert_eq!(finished(&t), Status::Done);
    assert_eq!(std::fs::read(db.0.join("in/x.txt")).unwrap(), b"hello");
}

#[test]
fn files_without_a_path_arrive() {
    let (da, db) = (Dir::new("ext-a"), Dir::new("ext-b"));
    let (a, b) = (engine(&da.0, false), engine(&db.0, true));
    let ext = |name: &str, i: u64| {
        let p = da.0.join(format!("src{i}"));
        std::fs::write(&p, noise(3 * MB + i as usize, i)).unwrap();
        Source::External { name: name.into(), open: Arc::new(move || std::fs::File::open(&p)) }
    };
    let list = vec![
        ext("IMG 12:30.jpg", 1),
        ext("IMG 12?30.jpg", 2), // the same once made valid
        ext("Trip/day 1/a.jpg", 3),
        Source::Folder("Trip/empty".into()),
    ];
    let t = a.send_sources(Target::Addr(addr(&b)), "b".into(), list);
    pair(&a, &b, |c| c);
    assert_eq!(finished(&t), Status::Done, "{:?}", t.errors.lock().unwrap());
    assert_eq!(*t.title.lock().unwrap(), "IMG 12_30.jpg and 2 more");
    for (name, i) in [("IMG 12_30.jpg", 1), ("IMG 12_30 (2).jpg", 2), ("Trip/day 1/a.jpg", 3)] {
        assert!(std::fs::read(db.0.join("in").join(name)).unwrap() == noise(3 * MB + i as usize, i), "{name}");
    }
    assert!(db.0.join("in/Trip/empty").is_dir());
}
