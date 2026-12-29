#![windows_subsystem = "windows"]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke, Ui};
use ft_core::wifi_direct::{Host, Joined};
use ft_core::{Direction, Engine, Options, PeerView, Prompt, Status, Target, Transfer};

const TITLE: &str = "FileTransfer";
const ACCENT: Color32 = Color32::from_rgb(37, 99, 235);
const GREEN: Color32 = Color32::from_rgb(22, 163, 74);
const RED: Color32 = Color32::from_rgb(220, 38, 38);

fn main() -> eframe::Result {
    let mut opts = Options::default();
    let mut files = vec![];
    let mut args = std::env::args_os().skip(1);
    let mut separate = false;
    while let Some(a) = args.next() {
        if a == "--data" {
            // A second, independent copy for testing on one PC.
            opts.data_dir = args.next().unwrap_or_default().into();
            separate = true;
        } else {
            files.push(PathBuf::from(a));
        }
    }
    if !separate && !ft_core::single::first_instance(TITLE) {
        return Ok(());
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size([940.0, 660.0])
        .with_min_inner_size([720.0, 480.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../../installer/app.png")) {
        viewport = viewport.with_icon(icon);
    }
    let native = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        TITLE,
        native,
        Box::new(move |cc| {
            style(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let engine = Engine::start(opts, move || ctx.request_repaint());
            let engine = match engine {
                Ok(e) => e,
                Err(e) => {
                    rfd::MessageDialog::new()
                        .set_title(TITLE)
                        .set_level(rfd::MessageLevel::Error)
                        .set_description(format!("FileTransfer cannot start: {e}"))
                        .show();
                    return Err(e.into());
                }
            };
            Ok(Box::new(App::new(engine, files)))
        }),
    )
}

fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts");
    // Segoe UI first, then fonts that cover Chinese, Japanese and Korean file names.
    for (i, f) in ["segoeui.ttf", "msyh.ttc", "malgun.ttf"].iter().enumerate() {
        if let Ok(data) = std::fs::read(dir.join(f)) {
            fonts.font_data.insert(f.to_string(), Arc::new(egui::FontData::from_owned(data)));
            let list = fonts.families.entry(egui::FontFamily::Proportional).or_default();
            if i == 0 { list.insert(0, f.to_string()) } else { list.push(f.to_string()) }
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::ThemePreference::System);
    ctx.all_styles_mut(|s| {
        for (style, font) in s.text_styles.iter_mut() {
            font.size = match style {
                egui::TextStyle::Heading => 19.0,
                egui::TextStyle::Small => 12.0,
                _ => 14.5,
            };
        }
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        let r = CornerRadius::same(7);
        let v = &mut s.visuals;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = r;
        }
        v.selection.bg_fill = if v.dark_mode { Color32::from_rgb(30, 64, 150) } else { Color32::from_rgb(200, 219, 255) };
    });
}

#[derive(PartialEq)]
enum Dialog {
    None,
    Settings,
    History,
    Direct,
}

enum Direct {
    Off,
    Busy(&'static str),
    Hosting(Host),
    Joined(Joined),
}

enum Event {
    Files(Vec<PathBuf>),
    Folder(PathBuf),
    OfferFolder(u64, PathBuf),
    Direct(Result<Direct, String>),
}

struct App {
    engine: Arc<Engine>,
    files: Vec<PathBuf>,
    target: Option<Target>,
    address: String,
    address_error: bool,
    codes: HashMap<u64, String>,
    folders: HashMap<u64, PathBuf>,
    last_prompt: u64,
    dialog: Dialog,
    name: String,
    folder: PathBuf,
    settings_error: String,
    direct: Direct,
    direct_error: String,
    ssid: String,
    password: String,
    closing: bool,
    tx: Sender<Event>,
    rx: Receiver<Event>,
}

fn size(b: u64) -> String {
    let (mut v, mut u) = (b as f64, 0);
    while v >= 1000.0 && u < 4 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 { format!("{b} B") } else { format!("{v:.1} {}", ["B", "KB", "MB", "GB", "TB"][u]) }
}

fn duration(s: f64) -> String {
    match s as u64 {
        s @ 0..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min {} s", s / 60, s % 60),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

fn plural(n: u64, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

fn primary(ui: &mut Ui, enabled: bool, text: &str) -> bool {
    let b = egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(ACCENT);
    ui.add_enabled(enabled, b).clicked()
}

fn card(ui: &Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(11))
}

fn open_folder(p: &Path) {
    let _ = std::process::Command::new("explorer.exe").arg(p).spawn();
}

fn modal<T>(ctx: &egui::Context, id: &str, title: &str, width: f32, add: impl FnOnce(&mut Ui) -> T) -> egui::ModalResponse<T> {
    egui::Modal::new(egui::Id::unique(id)).show(ctx, |ui| {
        ui.set_width(width);
        ui.heading(title);
        ui.add_space(4.0);
        add(ui)
    })
}

impl App {
    fn new(engine: Arc<Engine>, files: Vec<PathBuf>) -> App {
        let s = engine.settings();
        let (tx, rx) = channel();
        App {
            engine,
            files,
            target: None,
            address: String::new(),
            address_error: false,
            codes: HashMap::new(),
            folders: HashMap::new(),
            last_prompt: 0,
            dialog: Dialog::None,
            name: s.name,
            folder: s.download_dir,
            settings_error: String::new(),
            direct: Direct::Off,
            direct_error: String::new(),
            ssid: "FileTransfer-".into(),
            password: String::new(),
            closing: false,
            tx,
            rx,
        }
    }

    /// Runs something slow (dialogs, Wi-Fi) without freezing the window.
    fn background(&self, ctx: &egui::Context, f: impl FnOnce() -> Option<Event> + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some(e) = f() {
                let _ = tx.send(e);
                ctx.request_repaint();
            }
        });
    }

    fn add(&mut self, list: Vec<PathBuf>) {
        for p in list {
            if !p.as_os_str().is_empty() && !self.files.contains(&p) {
                self.files.push(p);
            }
        }
    }

    fn events(&mut self) {
        while let Ok(e) = self.rx.try_recv() {
            match e {
                Event::Files(f) => self.add(f),
                Event::Folder(f) => self.folder = f,
                Event::OfferFolder(id, f) => {
                    self.folders.insert(id, f);
                }
                Event::Direct(Ok(d)) => {
                    self.direct = d;
                    self.direct_error.clear();
                }
                Event::Direct(Err(e)) => {
                    self.direct = Direct::Off;
                    self.direct_error = e;
                }
            }
        }
    }

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(TITLE).size(20.0).strong());
            ui.weak(format!("This PC: {}", self.engine.settings().name));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    let s = self.engine.settings();
                    (self.name, self.folder) = (s.name, s.download_dir);
                    self.settings_error.clear();
                    self.dialog = Dialog::Settings;
                }
                if ui.button("History").clicked() {
                    self.dialog = Dialog::History;
                }
                if ui.button("Received files").clicked() {
                    let dir = self.engine.settings().download_dir;
                    let _ = std::fs::create_dir_all(&dir);
                    open_folder(&dir);
                }
            });
        });
    }

    fn devices(&mut self, ui: &mut Ui, peers: &[PeerView]) {
        ui.heading("Send to");
        egui::ScrollArea::vertical().max_height((ui.available_height() - 190.0).max(80.0)).show(ui, |ui| {
            if peers.is_empty() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Looking for devices…");
                });
                ui.weak("Open FileTransfer on the other PC or phone. Both must be on the same Wi-Fi or connected by a network cable.");
            }
            for p in peers {
                let selected = self.target.as_ref() == Some(&p.target);
                let state = if p.trusted { format!("{} · paired", p.link) } else { p.link.clone() };
                let mut f = card(ui);
                if selected {
                    f = f.fill(ui.visuals().selection.bg_fill).stroke(Stroke::new(1.5, ACCENT));
                }
                let r = f
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(&p.name).strong()).truncate().selectable(false));
                        ui.add(egui::Label::new(RichText::new(state).small()).selectable(false));
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, &p.name));
                if r.clicked() {
                    self.target = Some(p.target.clone());
                    self.address.clear();
                }
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            let ips: Vec<String> = self.engine.my_addresses().iter().take(4).map(|a| a.to_string()).collect();
            ui.add(egui::Label::new(RichText::new(format!("Your addresses: {}", ips.join(", "))).small().weak()).wrap());
            let r = ui.add(egui::TextEdit::singleline(&mut self.address).hint_text("192.168.1.20").desired_width(f32::INFINITY));
            if r.changed() {
                let text = self.address.trim();
                let port = ft_core::engine::TCP_PORT;
                let a = text.parse().ok().or_else(|| text.parse().ok().map(|ip: std::net::IpAddr| (ip, port).into()));
                self.address_error = a.is_none() && !text.is_empty();
                self.target = a.map(Target::Addr);
            }
            if self.address_error && !self.address.is_empty() {
                ui.colored_label(RED, RichText::new("Not a complete address").small());
            }
            ui.label(RichText::new("Not listed? Enter its address").small());
            let text = match &self.direct {
                Direct::Off => "Connect without a router…".to_string(),
                Direct::Busy(_) => "Connecting…".to_string(),
                Direct::Hosting(h) => format!("Direct Wi-Fi: {}", h.ssid),
                Direct::Joined(j) => format!("Joined {}", j.ssid),
            };
            if ui.add_sized([ui.available_width(), 32.0], egui::Button::new(text)).clicked() {
                self.dialog = Dialog::Direct;
            }
        });
    }

    fn picker(&mut self, ui: &mut Ui, peers: &[PeerView]) {
        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let ctx = ui.ctx().clone();
        let mut f = card(ui);
        if hovering {
            f = f.stroke(Stroke::new(2.0, ACCENT));
        }
        f.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if self.files.is_empty() {
                    ui.label(RichText::new("Drop files or folders here").size(16.0));
                } else {
                    ui.label(RichText::new(format!("{} selected", plural(self.files.len() as u64, "item"))).size(16.0));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Add folder").clicked() {
                        self.background(&ctx, || rfd::FileDialog::new().pick_folders().map(Event::Files));
                    }
                    if ui.button("Add files").clicked() {
                        self.background(&ctx, || rfd::FileDialog::new().pick_files().map(Event::Files));
                    }
                    if !self.files.is_empty() && ui.button("Clear").clicked() {
                        self.files.clear();
                    }
                });
            });
            let mut remove = None;
            egui::ScrollArea::vertical().id_salt("files").max_height(130.0).show(ui, |ui| {
                for (i, p) in self.files.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.small_button("×").on_hover_text("Remove from the list").clicked() {
                            remove = Some(i);
                        }
                        ui.add(egui::Label::new(p.to_string_lossy()).truncate());
                    });
                }
            });
            if let Some(i) = remove {
                self.files.remove(i);
            }
            ui.separator();
            let name = self.target.as_ref().map(|t| match t {
                Target::Addr(a) => a.ip().to_string(),
                t => peers.iter().find(|p| p.target == *t).map(|p| p.name.clone()).unwrap_or_default(),
            });
            let ready = !self.files.is_empty() && name.as_ref().is_some_and(|n| !n.is_empty());
            ui.horizontal(|ui| {
                let label = match &name {
                    Some(n) if !n.is_empty() => format!("Send to {n}"),
                    _ => "Send".into(),
                };
                if primary(ui, ready, &label) {
                    let files = std::mem::take(&mut self.files);
                    self.engine.send(self.target.clone().unwrap(), name.unwrap(), files);
                } else if !ready {
                    ui.weak(if self.files.is_empty() { "Add files first" } else { "Choose a device on the left" });
                }
            });
        });
    }

    fn transfers(&mut self, ui: &mut Ui) {
        let list = self.engine.transfers();
        if list.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading("Transfers");
            if list.iter().any(|t| t.status().finished()) {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Clear finished").clicked() {
                        self.engine.clear_finished();
                    }
                });
            }
        });
        egui::ScrollArea::vertical().id_salt("transfers").auto_shrink([false, true]).show(ui, |ui| {
            for t in list.iter().rev() {
                ui.push_id(t.id, |ui| self.transfer(ui, t));
            }
        });
    }

    fn transfer(&self, ui: &mut Ui, t: &Arc<Transfer>) {
        let status = t.status();
        let (total, done) = (t.total.load(Relaxed), t.done.load(Relaxed));
        let sending = t.direction == Direction::Send;
        let peer = t.peer.lock().unwrap().clone();
        card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !status.finished() {
                        if ui.button("Cancel").clicked() {
                            self.engine.cancel(t);
                        }
                    } else if !sending && matches!(status, Status::Done | Status::DoneWithErrors) {
                        if let (true, Some(f)) = (ui.button("Open folder").clicked(), t.folder.lock().unwrap().clone()) {
                            open_folder(&f);
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = t.title.lock().unwrap().clone();
                        let title = if title.is_empty() { "Preparing…".into() } else { title };
                        let dir = if sending { "to" } else { "from" };
                        ui.add(egui::Label::new(RichText::new(format!("{title}  {dir} {peer}")).strong()).truncate());
                    });
                });
            });
            let files = plural(t.files_total.load(Relaxed), "file");
            match &status {
                Status::Active => {
                    let part = if total == 0 { 1.0 } else { done as f32 / total as f32 };
                    ui.add(egui::ProgressBar::new(part).fill(ACCENT).desired_height(9.0));
                    let speed = t.speed();
                    let line = if done >= total {
                        format!("Checking that every file is identical… {} of {files}", t.files_done.load(Relaxed))
                    } else {
                        let left = if speed > 1000.0 { format!(" · {} left", duration((total - done) as f64 / speed)) } else { String::new() };
                        format!("{} of {} · {}/s{left} · {}", size(done), size(total), size(speed as u64), t.link.lock().unwrap())
                    };
                    ui.label(RichText::new(line).small());
                    ui.add(egui::Label::new(RichText::new(t.current.lock().unwrap().as_str()).small().weak()).truncate());
                }
                Status::Connecting => _ = ui.weak("Connecting…"),
                Status::WaitingForAccept => _ = ui.weak(format!("Waiting for {peer} to accept…")),
                Status::Checking => _ = ui.weak("Checking what is already here…"),
                Status::Interrupted => _ = ui.colored_label(Color32::from_rgb(202, 118, 4), "Connection lost. Continues automatically when the devices reconnect."),
                Status::Done => _ = ui.colored_label(GREEN, format!("Done, verified identical · {files}, {}", size(total))),
                Status::DoneWithErrors => {
                    let n = t.errors.lock().unwrap().len() as u64;
                    ui.colored_label(RED, format!("{} not transferred", plural(n, "item")));
                }
                Status::Declined(w) if w.is_empty() => _ = ui.colored_label(RED, format!("{peer} declined")),
                Status::Cancelled(w) if w.is_empty() => _ = ui.weak("Cancelled"),
                Status::Declined(w) | Status::Failed(w) | Status::Cancelled(w) => _ = ui.colored_label(RED, w),
            }
            let errors = t.errors.lock().unwrap();
            if !errors.is_empty() {
                ui.collapsing("Details", |ui| {
                    for e in errors.iter().take(100) {
                        ui.label(RichText::new(e).small());
                    }
                });
            }
        });
    }

    fn prompts(&mut self, ctx: &egui::Context) {
        let prompts = self.engine.prompts();
        self.codes.retain(|id, _| prompts.iter().any(|p| p.id() == *id));
        self.folders.retain(|id, _| prompts.iter().any(|p| p.id() == *id));
        let Some(p) = prompts.into_iter().next() else { return };
        let fresh = p.id() != self.last_prompt;
        if fresh {
            self.last_prompt = p.id();
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical));
        }
        match p {
            Prompt::ShowCode { peer, code, .. } => {
                modal(ctx, "show-code", "Pair with a new device", 360.0, |ui| {
                    ui.label(format!("\"{peer}\" wants to connect. Type this code there:"));
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(format!("{} {}", &code[..3], &code[3..])).size(42.0).strong().color(ACCENT));
                    });
                    ui.weak("Not you? Ignore this. Without the code nobody can connect.");
                });
            }
            Prompt::EnterCode { id, peer, reply } => {
                let code = self.codes.entry(id).or_default();
                modal(ctx, "enter-code", "Pair with a new device", 360.0, |ui| {
                    ui.label(format!("Type the 6-digit code shown on \"{peer}\". You only do this once."));
                    let r = ui.add(egui::TextEdit::singleline(code).font(egui::FontId::proportional(28.0)).desired_width(170.0));
                    if fresh {
                        r.request_focus();
                    }
                    let ok = code.chars().filter(char::is_ascii_digit).count() == 6;
                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if primary(ui, ok, "Pair") || (ok && enter) {
                            let _ = reply.send(Some(code.clone()));
                        }
                        if ui.button("Cancel").clicked() {
                            let _ = reply.send(None);
                        }
                    });
                });
            }
            Prompt::Offer { id, peer, title, files, bytes, reply } => {
                let dest = self.folders.get(&id).cloned().unwrap_or_else(|| self.engine.settings().download_dir);
                modal(ctx, "offer", &format!("{peer} wants to send you files"), 420.0, |ui| {
                    ui.label(RichText::new(&title).strong());
                    ui.label(format!("{}, {}", plural(files as u64, "file"), size(bytes)));
                    ui.horizontal(|ui| {
                        if ui.button("Change…").clicked() {
                            let from = dest.clone();
                            self.background(ctx, move || {
                                rfd::FileDialog::new().set_directory(from).pick_folder().map(|f| Event::OfferFolder(id, f))
                            });
                        }
                        ui.add(egui::Label::new(format!("Save in {}", dest.display())).truncate());
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if primary(ui, true, "Accept") {
                            let _ = reply.send(Some(dest.clone()));
                        }
                        if ui.button("Decline").clicked() {
                            let _ = reply.send(None);
                        }
                    });
                });
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let mut close = false;
        match self.dialog {
            Dialog::None => return,
            Dialog::Settings => {
                let r = modal(ctx, "settings", "Settings", 460.0, |ui| {
                    ui.label("Name of this PC, as others see it");
                    ui.add(egui::TextEdit::singleline(&mut self.name).char_limit(40).desired_width(f32::INFINITY));
                    ui.label("Save received files in");
                    ui.horizontal(|ui| {
                        if ui.button("Change…").clicked() {
                            let from = self.folder.clone();
                            self.background(ctx, move || rfd::FileDialog::new().set_directory(from).pick_folder().map(Event::Folder));
                        }
                        ui.add(egui::Label::new(self.folder.to_string_lossy()).truncate());
                    });
                    ui.separator();
                    ui.label("Paired devices");
                    let trusted = self.engine.settings().trusted;
                    if trusted.is_empty() {
                        ui.weak("None yet. Pairing happens the first time you send.");
                    }
                    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                        for t in trusted {
                            ui.horizontal(|ui| {
                                if ui.button("Remove").clicked() {
                                    let r = self.engine.update_settings(|s| s.trusted.retain(|x| x.key != t.key));
                                    self.settings_error = r.err().map(|e| e.to_string()).unwrap_or_default();
                                }
                                ui.label(&t.name);
                            });
                        }
                    });
                    ui.separator();
                    if !self.settings_error.is_empty() {
                        ui.colored_label(RED, &self.settings_error);
                    }
                    ui.horizontal(|ui| {
                        if primary(ui, true, "Save") {
                            let r = self.engine.update_settings(|s| {
                                s.name = self.name.clone();
                                s.download_dir = self.folder.clone();
                            });
                            match r {
                                Ok(()) => close = true,
                                Err(e) => self.settings_error = format!("Could not save: {e}"),
                            }
                        }
                        close |= ui.button("Cancel").clicked();
                    });
                });
                close |= r.should_close();
            }
            Dialog::History => {
                let r = modal(ctx, "history", "History", 560.0, |ui| {
                    let h = self.engine.history();
                    if h.is_empty() {
                        ui.weak("No transfers yet.");
                    }
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for e in &h {
                            ui.label(RichText::new(format!("{}  {} {}", e.title, if e.sent { "to" } else { "from" }, e.peer)).strong());
                            ui.label(RichText::new(format!("{} · {} · {}", ago(e.time), size(e.bytes), e.result)).small());
                            ui.separator();
                        }
                    });
                    ui.horizontal(|ui| {
                        close |= ui.button("Close").clicked();
                        if !h.is_empty() && ui.button("Clear history").clicked() {
                            self.engine.clear_history();
                        }
                    });
                });
                close |= r.should_close();
            }
            Dialog::Direct => {
                let r = modal(ctx, "direct", "Connect without a router", 460.0, |ui| {
                    self.direct_dialog(ui);
                    ui.separator();
                    close |= ui.button("Close").clicked();
                });
                close |= r.should_close();
            }
        }
        if close {
            self.dialog = Dialog::None;
        }
    }

    fn direct_dialog(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut stop = false;
        match &self.direct {
            Direct::Busy(what) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(*what);
                });
            }
            Direct::Hosting(h) => {
                ui.label("On the other PC or phone, open this window and enter:");
                egui::Grid::new("wifi").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                    ui.label("Network");
                    ui.label(RichText::new(&h.ssid).size(20.0).strong());
                    ui.end_row();
                    ui.label("Password");
                    ui.label(RichText::new(&h.password).size(20.0).strong());
                    ui.end_row();
                });
                ui.weak("The other device then appears in the list. Keep the app open.");
                stop = ui.button("Turn off direct Wi-Fi").clicked();
            }
            Direct::Joined(j) => {
                ui.label(format!("Joining {}. The other PC should appear in the list within 20 seconds.", j.ssid));
                ui.weak("If it does not, check the password and try again.");
                stop = ui.button("Leave and return to normal Wi-Fi").clicked();
            }
            Direct::Off => {
                ui.label(RichText::new("Fastest: a network cable").strong());
                ui.label("Plug one cable into both PCs. They find each other by themselves.");
                ui.separator();
                ui.label(RichText::new("Direct Wi-Fi, on the first PC").strong());
                if primary(ui, true, "Create a direct network") {
                    self.direct = Direct::Busy("Starting…");
                    self.direct_error.clear();
                    self.background(&ctx, || Some(Event::Direct(Host::start().map(Direct::Hosting))));
                    return;
                }
                ui.add_space(4.0);
                ui.label(RichText::new("Direct Wi-Fi, on the second PC or phone").strong());
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.ssid).hint_text("Network").desired_width(160.0));
                    ui.add(egui::TextEdit::singleline(&mut self.password).hint_text("Password").desired_width(150.0));
                    if ui.button("Join").clicked() {
                        let (s, p) = (self.ssid.clone(), self.password.clone());
                        self.direct = Direct::Busy("Joining…");
                        self.direct_error.clear();
                        self.background(&ctx, move || Some(Event::Direct(Joined::join(&s, &p).map(Direct::Joined))));
                    }
                });
                ui.weak("Joining replaces this PC's current Wi-Fi until you leave.");
                ui.separator();
                ui.label(RichText::new("Bluetooth, for small files").strong());
                ui.label("Pair both PCs in Windows Settings > Bluetooth. They then appear in the list.");
                if !self.direct_error.is_empty() {
                    ui.colored_label(RED, &self.direct_error);
                }
            }
        }
        if stop {
            self.direct = Direct::Off;
        }
    }

    fn close_check(&mut self, ctx: &egui::Context, running: bool) {
        if ctx.input(|i| i.viewport().close_requested()) && running && !self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.closing = true;
        }
        if !self.closing {
            return;
        }
        modal(ctx, "closing", "A transfer is still running", 380.0, |ui| {
            ui.label("If you close now it stops. Sending the same files again continues where it stopped.");
            ui.horizontal(|ui| {
                if primary(ui, true, "Keep running") {
                    self.closing = false;
                }
                if ui.button("Close anyway").clicked() {
                    self.direct = Direct::Off; // restores the normal Wi-Fi
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }
}

fn ago(t: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match now.saturating_sub(t) {
        0..60 => "just now".into(),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86400 => format!("{} h ago", s / 3600),
        s => format!("{} ago", plural(s / 86400, "day")),
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.events();
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        self.add(dropped);
        let running = self.engine.transfers().iter().any(|t| !t.status().finished());
        let peers = self.engine.peers();

        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(6.0);
            self.header(ui);
            ui.add_space(6.0);
        });
        egui::Panel::left("devices").exact_size(250.0).show(ui, |ui| {
            ui.add_space(8.0);
            self.devices(ui, &peers);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            self.picker(ui, &peers);
            self.transfers(ui);
        });
        self.dialogs(&ctx);
        self.prompts(&ctx);
        self.close_check(&ctx, running);
        ctx.request_repaint_after(Duration::from_millis(if running { 150 } else { 1000 }));
    }
}
