//! Encrypted, authenticated message stream (Noise XX) and code-based pairing (SPAKE2).
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use snow::StatelessTransportState;
use spake2::{Ed25519Group, Identity, Password, Spake2};

const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"FileTransfer/1";
const TAG: usize = 16;
const MAX_PLAIN: usize = 65535 - TAG;

pub type Key = [u8; 32];

/// A shared socket that can be read and written from different threads.
#[derive(Clone)]
pub struct Sock(pub Arc<TcpStream>);

impl Read for Sock {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(b)
    }
}
impl Write for Sock {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        (&*self.0).write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn crypto(e: snow::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("encryption error: {e}"))
}

pub fn generate_keypair() -> (Key, Key) {
    let kp = snow::Builder::new(PATTERN.parse().unwrap()).generate_keypair().expect("system random generator");
    (kp.private.try_into().unwrap(), kp.public.try_into().unwrap())
}

pub struct Writer {
    out: BufWriter<Sock>,
    state: Arc<StatelessTransportState>,
    nonce: u64,
    plain: Vec<u8>,
    cipher: Vec<u8>,
}

impl Writer {
    /// Queues one message. Nothing is guaranteed to leave until `flush`.
    pub fn send(&mut self, kind: u8, payload: &[u8]) -> io::Result<()> {
        let mut head = [0u8; 5];
        head[0] = kind;
        let len = u32::try_from(payload.len()).map_err(|_| io::Error::other("message too large"))?;
        head[1..].copy_from_slice(&len.to_le_bytes());
        self.push(&head)?;
        self.push(payload)
    }

    fn push(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let n = data.len().min(MAX_PLAIN - self.plain.len());
            self.plain.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.plain.len() == MAX_PLAIN {
                self.seal()?;
            }
        }
        Ok(())
    }

    fn seal(&mut self) -> io::Result<()> {
        let n = self.state.write_message(self.nonce, &self.plain, &mut self.cipher[2..]).map_err(crypto)?;
        self.nonce += 1;
        self.cipher[..2].copy_from_slice(&(n as u16).to_be_bytes());
        self.plain.clear();
        self.out.write_all(&self.cipher[..n + 2])
    }

    pub fn flush(&mut self) -> io::Result<()> {
        if !self.plain.is_empty() {
            self.seal()?;
        }
        self.out.flush()
    }

    pub fn send_now(&mut self, kind: u8, payload: &[u8]) -> io::Result<()> {
        self.send(kind, payload)?;
        self.flush()
    }
}

pub struct Reader {
    inp: BufReader<Sock>,
    state: Arc<StatelessTransportState>,
    nonce: u64,
    cipher: Vec<u8>,
    plain: Vec<u8>,
    pos: usize,
    len: usize,
}

impl Reader {
    fn fill(&mut self) -> io::Result<()> {
        let mut l = [0u8; 2];
        self.inp.read_exact(&mut l)?;
        let n = u16::from_be_bytes(l) as usize;
        self.inp.read_exact(&mut self.cipher[..n])?;
        // Fails if even one bit was changed, dropped, repeated or reordered on the way.
        self.len = self.state.read_message(self.nonce, &self.cipher[..n], &mut self.plain).map_err(crypto)?;
        self.nonce += 1;
        self.pos = 0;
        Ok(())
    }

    fn read_exact(&mut self, mut out: &mut [u8]) -> io::Result<()> {
        while !out.is_empty() {
            if self.pos == self.len {
                self.fill()?;
                continue;
            }
            let n = out.len().min(self.len - self.pos);
            let (a, b) = out.split_at_mut(n);
            a.copy_from_slice(&self.plain[self.pos..self.pos + n]);
            self.pos += n;
            out = b;
        }
        Ok(())
    }

    /// Reads one message into `buf` and returns its type.
    pub fn recv(&mut self, buf: &mut Vec<u8>, max: usize) -> io::Result<u8> {
        let mut head = [0u8; 5];
        self.read_exact(&mut head)?;
        let len = u32::from_le_bytes(head[1..].try_into().unwrap()) as usize;
        if len > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
        }
        buf.resize(len, 0);
        self.read_exact(buf)?;
        Ok(head[0])
    }
}

pub struct Secure {
    pub reader: Reader,
    pub writer: Writer,
    pub peer_key: Key,
    /// Unique per connection; both ends only agree on it if nobody sits in between.
    pub channel_hash: Vec<u8>,
}

pub fn handshake(sock: Arc<TcpStream>, private: &Key, initiator: bool) -> io::Result<Secure> {
    let builder = snow::Builder::new(PATTERN.parse().unwrap())
        .local_private_key(private)
        .and_then(|b| b.prologue(PROLOGUE))
        .map_err(crypto)?;
    let mut hs = if initiator { builder.build_initiator() } else { builder.build_responder() }.map_err(crypto)?;
    let mut s = Sock(sock);
    let (mut msg, mut payload) = (vec![0u8; 1024], vec![0u8; 1024]);
    while !hs.is_handshake_finished() {
        if hs.is_my_turn() {
            let n = hs.write_message(&[], &mut msg[2..]).map_err(crypto)?;
            msg[..2].copy_from_slice(&(n as u16).to_be_bytes());
            s.write_all(&msg[..n + 2])?;
        } else {
            let mut l = [0u8; 2];
            s.read_exact(&mut l)?;
            let n = u16::from_be_bytes(l) as usize;
            if n > msg.len() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "not a FileTransfer connection"));
            }
            s.read_exact(&mut msg[..n])?;
            hs.read_message(&msg[..n], &mut payload).map_err(crypto)?;
        }
    }
    let peer_key: Key = hs
        .get_remote_static()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| io::Error::other("peer sent no identity"))?;
    let channel_hash = hs.get_handshake_hash().to_vec();
    let state = Arc::new(hs.into_stateless_transport_mode().map_err(crypto)?);
    Ok(Secure {
        reader: Reader {
            inp: BufReader::with_capacity(256 << 10, s.clone()),
            state: state.clone(),
            nonce: 0,
            cipher: vec![0; 65535],
            plain: vec![0; 65535],
            pos: 0,
            len: 0,
        },
        writer: Writer {
            out: BufWriter::with_capacity(256 << 10, s),
            state,
            nonce: 0,
            plain: Vec::with_capacity(MAX_PLAIN),
            cipher: vec![0; 65537],
        },
        peer_key,
        channel_hash,
    })
}

pub fn random_code() -> String {
    // Rejection sampling keeps every code equally likely.
    loop {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).expect("system random generator");
        let v = u32::from_le_bytes(b);
        if v < 4_294_000_000 {
            return format!("{:06}", v % 1_000_000);
        }
    }
}

/// One side of a pairing. The code itself is never sent, and a wrong guess
/// reveals nothing that would allow trying other codes offline.
pub struct Pairing {
    state: Spake2<Ed25519Group>,
    pub message: Vec<u8>,
}

impl Pairing {
    pub fn new(code: &str, initiator: bool) -> Self {
        let (pw, a, b) = (Password::new(code), Identity::new(b"ft-initiator"), Identity::new(b"ft-responder"));
        let (state, message) = if initiator {
            Spake2::<Ed25519Group>::start_a(&pw, &a, &b)
        } else {
            Spake2::<Ed25519Group>::start_b(&pw, &a, &b)
        };
        Pairing { state, message }
    }

    /// Returns the confirmations of the initiator and of the responder.
    pub fn finish(self, peer_message: &[u8], channel_hash: &[u8]) -> io::Result<(blake3::Hash, blake3::Hash)> {
        let secret = self.state.finish(peer_message).map_err(|_| io::Error::other("pairing failed"))?;
        let key = blake3::derive_key("FileTransfer 2026 pairing confirmation v1", &secret);
        let tag = |role: &[u8]| blake3::keyed_hash(&key, &[role, channel_hash].concat());
        Ok((tag(b"initiator"), tag(b"responder")))
    }
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn key_from_hex(s: &str) -> Option<Key> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_needs_same_code_and_same_channel() {
        let run = |ca: &str, cb: &str, ha: &[u8], hb: &[u8]| {
            let (a, b) = (Pairing::new(ca, true), Pairing::new(cb, false));
            let (ma, mb) = (a.message.clone(), b.message.clone());
            (a.finish(&mb, ha).unwrap(), b.finish(&ma, hb).unwrap())
        };
        let (a, b) = run("123456", "123456", b"h", b"h");
        assert_eq!(a, b);
        let (a, b) = run("123456", "123457", b"h", b"h");
        assert!(a.0 != b.0 && a.1 != b.1);
        // Someone in the middle causes two different channel hashes.
        let (a, b) = run("123456", "123456", b"h1", b"h2");
        assert!(a.0 != b.0 && a.1 != b.1);
    }

    #[test]
    fn flipped_bit_is_detected() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let s = Arc::new(l.accept().unwrap().0);
            let mut sec = handshake(s, &generate_keypair().0, false).unwrap();
            let mut buf = Vec::new();
            assert_eq!(sec.reader.recv(&mut buf, 100).unwrap(), 7);
            assert_eq!(buf, b"good");
            sec.reader.recv(&mut buf, 100)
        });
        let s = Arc::new(TcpStream::connect(addr).unwrap());
        let mut sec = handshake(s.clone(), &generate_keypair().0, true).unwrap();
        sec.writer.send_now(7, b"good").unwrap();
        sec.writer.push(b"\x07\x04\0\0\0evil").unwrap();
        let n = sec.writer.state.write_message(1, &sec.writer.plain, &mut sec.writer.cipher[2..]).unwrap();
        sec.writer.cipher[..2].copy_from_slice(&(n as u16).to_be_bytes());
        sec.writer.cipher[6] ^= 1;
        (&*s).write_all(&sec.writer.cipher[..n + 2]).unwrap();
        assert!(t.join().unwrap().is_err());
    }
}
