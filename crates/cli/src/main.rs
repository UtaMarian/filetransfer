//! Command line version, for testing and scripts.
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use ft_core::{Engine, Options, Prompt, Status, Target};

const HELP: &str = "FileTransfer command line

  ft-cli list                               show PCs nearby
  ft-cli receive [--dir FOLDER]             accept files from paired PCs until stopped
  ft-cli send --to NAME|IP[:PORT] FILES...  send files and folders

  --data FOLDER   use separate settings
  --port PORT     listen on another port";

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else { return println!("{HELP}") };
    let mut opts = Options { auto_accept: true, ..Default::default() };
    let (mut dir, mut to, mut files) = (None, None, vec![]);
    while let Some(a) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| fail(&format!("{a} needs a value")));
        match a.as_str() {
            "--dir" => dir = Some(PathBuf::from(value())),
            "--to" => to = Some(value()),
            "--data" => opts.data_dir = value().into(),
            "--port" => opts.port = value().parse().unwrap_or_else(|_| fail("invalid port")),
            _ => files.push(std::path::absolute(&a).unwrap_or_else(|e| fail(&e.to_string()))),
        }
    }
    let e = Engine::start(opts, || {}).unwrap_or_else(|e| fail(&e.to_string()));
    match cmd.as_str() {
        "list" => {
            println!("This PC: {} port {}", e.settings().name, e.port);
            std::thread::sleep(Duration::from_secs(5));
            for p in e.peers() {
                println!("{}  [{}]{}", p.name, p.link, if p.trusted { "  paired" } else { "" });
            }
        }
        "receive" => {
            if let Some(d) = dir {
                let d = std::path::absolute(d).unwrap_or_else(|e| fail(&e.to_string()));
                e.update_settings(|s| s.download_dir = d).unwrap_or_else(|e| fail(&e.to_string()));
            }
            println!("Receiving into {}", e.settings().download_dir.display());
            let mut shown = 0;
            loop {
                for p in e.prompts() {
                    if let Prompt::ShowCode { id, peer, code } = p {
                        if id > shown {
                            shown = id;
                            println!("Code for {peer}: {code}");
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        "send" => {
            let to = to.unwrap_or_else(|| fail("--to is missing"));
            let addr = to.parse().ok().or_else(|| to.parse().ok().map(|ip: std::net::IpAddr| (ip, ft_core::engine::TCP_PORT).into()));
            let target = match addr {
                Some(a) => Target::Addr(a),
                None => {
                    let end = Instant::now() + Duration::from_secs(8);
                    loop {
                        if let Some(p) = e.peers().into_iter().find(|p| p.name.eq_ignore_ascii_case(&to)) {
                            break p.target;
                        }
                        if Instant::now() > end {
                            fail("that PC was not found");
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            };
            let start = Instant::now();
            let t = e.send(target, to, files);
            while !t.status().finished() {
                for p in e.prompts() {
                    if let Prompt::EnterCode { peer, reply, .. } = p {
                        print!("Code shown on {peer}: ");
                        let _ = std::io::stdout().flush();
                        let mut s = String::new();
                        let _ = std::io::stdin().read_line(&mut s);
                        let _ = reply.send(Some(s));
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            for e in t.errors.lock().unwrap().iter() {
                eprintln!("{e}");
            }
            let (secs, bytes) = (start.elapsed().as_secs_f64(), t.done.load(Relaxed) as f64);
            println!("{:?}: {:.1} MB in {secs:.2} s, {:.0} MB/s", t.status(), bytes / 1e6, bytes / 1e6 / secs);
            if t.status() != Status::Done {
                std::process::exit(1);
            }
        }
        _ => println!("{HELP}"),
    }
}

fn fail(why: &str) -> ! {
    eprintln!("{why}");
    std::process::exit(2)
}
