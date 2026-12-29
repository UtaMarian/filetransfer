//! Connects the Android app (Kotlin) to the engine. State travels as JSON.
#![cfg(target_os = "android")]
use std::fs::File;
use std::io;
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, OnceLock};

use ft_core::secure::{key_from_hex, to_hex};
use ft_core::{Direction, Engine, Options, Prompt, Source, Status, Target};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jlong, jstring};
use jni::{JNIEnv, JavaVM};
use serde_json::{json, Value};

static ENGINE: OnceLock<Arc<Engine>> = OnceLock::new();

struct Bridge {
    vm: JavaVM,
    object: GlobalRef,
}

impl Bridge {
    fn wake(&self) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(&self.object, "wake", "()V", &[]);
            let _ = env.exception_clear();
        }
    }

    /// Asks Android to open a shared file; we own the returned descriptor.
    fn open(&self, uri: &str) -> io::Result<File> {
        let mut env = self.vm.attach_current_thread().map_err(io::Error::other)?;
        let fd = (|| {
            let uri = env.new_string(uri)?;
            env.call_method(&self.object, "openFd", "(Ljava/lang/String;)I", &[JValue::Object(&uri)])?.i()
        })();
        let _ = env.exception_clear();
        match fd {
            Ok(fd) if fd >= 0 => Ok(unsafe { File::from_raw_fd(fd) }),
            _ => Err(io::Error::other("Android no longer allows access to this file; choose it again")),
        }
    }
}

fn text(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}

fn java(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// Returns an error message, or an empty string.
#[no_mangle]
extern "system" fn Java_app_filetransfer_Native_start(
    mut env: JNIEnv,
    _: JClass,
    data_dir: JString,
    name: JString,
    downloads: JString,
    bridge: JObject,
) -> jstring {
    if ENGINE.get().is_some() {
        return java(&mut env, "");
    }
    let opts = Options {
        data_dir: text(&mut env, &data_dir).into(),
        device_name: Some(text(&mut env, &name)),
        download_dir: Some(PathBuf::from(text(&mut env, &downloads))),
        bluetooth: false,
        ..Default::default()
    };
    let started = (|| -> Result<(), String> {
        let bridge = Bridge {
            vm: env.get_java_vm().map_err(|e| e.to_string())?,
            object: env.new_global_ref(bridge).map_err(|e| e.to_string())?,
        };
        let bridge = BRIDGE.get_or_init(|| bridge);
        let e = Engine::start(opts, || bridge.wake()).map_err(|e| e.to_string())?;
        let _ = ENGINE.set(e);
        Ok(())
    })();
    java(&mut env, &started.err().unwrap_or_default())
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

fn target_id(t: &Target) -> String {
    match t {
        Target::Peer(k) => format!("peer:{}", to_hex(k)),
        Target::Addr(a) => format!("addr:{a}"),
        Target::Bluetooth(..) => String::new(),
    }
}

fn parse_target(s: &str) -> Option<Target> {
    if let Some(k) = s.strip_prefix("peer:") {
        return key_from_hex(k).map(Target::Peer);
    }
    let a = s.strip_prefix("addr:")?.trim();
    let with_port = a.parse().ok();
    with_port.or_else(|| a.parse::<std::net::IpAddr>().ok().map(|ip| (ip, ft_core::engine::TCP_PORT).into())).map(Target::Addr)
}

fn state(e: &Engine) -> Value {
    let settings = e.settings();
    let transfers: Vec<Value> = e
        .transfers()
        .iter()
        .rev()
        .map(|t| {
            let (status, why) = match t.status() {
                Status::Connecting => ("connecting", String::new()),
                Status::WaitingForAccept => ("waiting", String::new()),
                Status::Checking => ("checking", String::new()),
                Status::Active => ("active", String::new()),
                Status::Interrupted => ("interrupted", String::new()),
                Status::Done => ("done", String::new()),
                Status::DoneWithErrors => ("errors", String::new()),
                Status::Declined(w) => ("declined", w),
                Status::Failed(w) => ("failed", w),
                Status::Cancelled(w) => ("cancelled", w),
            };
            let errors: Vec<String> = t.errors.lock().unwrap().iter().take(50).cloned().collect();
            json!({
                "id": t.id, "sending": t.direction == Direction::Send, "status": status, "why": why,
                "finished": t.status().finished(), "peer": *t.peer.lock().unwrap(), "title": *t.title.lock().unwrap(),
                "link": *t.link.lock().unwrap(), "current": *t.current.lock().unwrap(), "errors": errors,
                "total": t.total.load(Relaxed), "done": t.done.load(Relaxed), "speed": t.speed() as u64,
                "files": t.files_total.load(Relaxed), "filesDone": t.files_done.load(Relaxed),
            })
        })
        .collect();
    let prompts: Vec<Value> = e
        .prompts()
        .iter()
        .map(|p| match p {
            Prompt::ShowCode { id, peer, code } => json!({"id": id, "kind": "show", "peer": peer, "code": code}),
            Prompt::EnterCode { id, peer, .. } => json!({"id": id, "kind": "enter", "peer": peer}),
            Prompt::Offer { id, peer, title, files, bytes, .. } => {
                json!({"id": id, "kind": "offer", "peer": peer, "title": title, "files": files, "bytes": bytes})
            }
        })
        .collect();
    let peers: Vec<Value> = e
        .peers()
        .iter()
        .map(|p| json!({"id": target_id(&p.target), "name": p.name, "link": p.link, "trusted": p.trusted}))
        .collect();
    let trusted: Vec<Value> = settings.trusted.iter().map(|t| json!({"name": t.name, "key": t.key})).collect();
    let addresses: Vec<String> = e.my_addresses().iter().map(|a| a.to_string()).collect();
    json!({
        "name": settings.name, "addresses": addresses, "peers": peers, "prompts": prompts,
        "transfers": transfers, "trusted": trusted, "history": e.history(),
    })
}

#[no_mangle]
extern "system" fn Java_app_filetransfer_Native_state(mut env: JNIEnv, _: JClass) -> jstring {
    let s = ENGINE.get().map(|e| state(e).to_string()).unwrap_or_else(|| "{}".into());
    java(&mut env, &s)
}

/// `items` is a JSON list of {name, uri}; an empty uri means "create this folder".
#[no_mangle]
extern "system" fn Java_app_filetransfer_Native_send(
    mut env: JNIEnv,
    _: JClass,
    target: JString,
    name: JString,
    items: JString,
) -> jboolean {
    let (target, name, items) = (text(&mut env, &target), text(&mut env, &name), text(&mut env, &items));
    let (Some(e), Some(target)) = (ENGINE.get(), parse_target(&target)) else { return 0 };
    let Ok(items) = serde_json::from_str::<Vec<Value>>(&items) else { return 0 };
    let sources = items
        .iter()
        .map(|i| {
            let (name, uri) = (i["name"].as_str().unwrap_or_default(), i["uri"].as_str().unwrap_or_default());
            if uri.is_empty() {
                return Source::Folder(name.into());
            }
            let uri = uri.to_string();
            let open = move || match BRIDGE.get() {
                Some(b) => b.open(&uri),
                None => Err(io::ErrorKind::NotConnected.into()),
            };
            Source::External { name: name.into(), open: Arc::new(open) }
        })
        .collect();
    e.send_sources(target, name, sources);
    1
}

/// Answers a question; for a code `answer` is the code, for an offer "yes". Null means no.
#[no_mangle]
extern "system" fn Java_app_filetransfer_Native_answer(mut env: JNIEnv, _: JClass, id: jlong, answer: JString) {
    let answer = (!answer.is_null()).then(|| text(&mut env, &answer));
    let Some(e) = ENGINE.get() else { return };
    for p in e.prompts().into_iter().filter(|p| p.id() == id as u64) {
        match p {
            Prompt::EnterCode { reply, .. } => _ = reply.send(answer.clone()),
            Prompt::Offer { reply, .. } => _ = reply.send(answer.as_ref().map(|_| e.settings().download_dir)),
            Prompt::ShowCode { .. } => {}
        }
    }
}

/// Small actions: cancel (id), clear, clearHistory, rename (name), untrust (key).
#[no_mangle]
extern "system" fn Java_app_filetransfer_Native_action(mut env: JNIEnv, _: JClass, what: JString, arg: JString) {
    let (what, arg) = (text(&mut env, &what), text(&mut env, &arg));
    let Some(e) = ENGINE.get() else { return };
    match what.as_str() {
        "cancel" => e.transfers().iter().filter(|t| t.id.to_string() == arg).for_each(|t| e.cancel(t)),
        "clear" => e.clear_finished(),
        "clearHistory" => e.clear_history(),
        "rename" => _ = e.update_settings(|s| s.name = arg),
        "untrust" => _ = e.update_settings(|s| s.trusted.retain(|t| t.key != arg)),
        _ => {}
    }
}
