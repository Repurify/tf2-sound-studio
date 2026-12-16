use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::mpsc::{channel, Receiver};
use std::path::{Path, PathBuf};

use crate::store::{self, Key};
use crate::vpk::{self, Entry};
use crate::wav;
use crate::mp3;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Filter {
    All,
    Modified,
    Original,
}


#[cfg(windows)]
fn shift_held() -> bool {
    extern "system" {
        fn GetAsyncKeyState(vk: i32) -> i16;
    }
    // VK_SHIFT
    unsafe { (GetAsyncKeyState(0x10) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
fn shift_held() -> bool {
    false
}

#[derive(Clone)]
enum Op {
    Gain(f32),
    Mute,
    Replace(Vec<u8>),
}

#[derive(Clone)]
enum UpdState {
    Idle,
    Available { version: String, url: String },
    Downloading { version: String },
    Ready,
    UpToDate(String),
    Failed(String),
}

enum UpdMsg {
    Checked(Option<(String, String)>),
    CheckFailed(String),
    Downloaded(Result<Vec<u8>, String>),
}

struct Meter {
    rms: Option<f32>,
    peak: Option<f32>,
    orig: Option<f32>,
    count: usize,
    silent: bool,
    note: Option<String>,
}

struct Job {
    label: String,
    targets: Vec<vpk::Entry>,
    op: Op,
    idx: usize,
    ok: usize,
    fail: usize,
    skipped: usize,
    logged_skip: usize,
}

pub struct App {
    tf_dir: Option<PathBuf>,
    dir_text: String,
    entries: Vec<Entry>,
    filtered: Vec<usize>,
    selected: HashSet<usize>,
    anchor: Option<usize>,
    shift_down: bool,
    job: Option<Job>,
    backup: HashMap<Key, Vec<u8>>,
    search: String,
    filter: Filter,
    gain: f32,
    replace_path: Option<PathBuf>,
    log: Vec<String>,
    writable: bool,
    load_error: Option<String>,
    meter: Option<Meter>,
    meter_sig: u64,
    gen: u64,
    upd: UpdState,
    upd_rx: Option<Receiver<UpdMsg>>,
}

impl App {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let detected = detect_tf_dir();
        let mut app = Self {
            tf_dir: None,
            dir_text: detected
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            entries: Vec::new(),
            filtered: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            shift_down: false,
            job: None,
            backup: HashMap::new(),
            search: String::new(),
            filter: Filter::All,
            gain: 1.5,
            replace_path: None,
            log: Vec::new(),
            writable: false,
            load_error: None,
            meter: None,
            meter_sig: 0,
            gen: 0,
            upd: UpdState::Idle,
            upd_rx: None,
        };
        if let Some(dir) = detected {
            app.load(dir);
        } else {
            app.push("TF2 install not found - paste the tf folder path and press Load");
        }
        if let Ok(cur) = std::env::current_exe() {
            let _ = std::fs::remove_file(cur.with_extension("exe.old"));
        }
        let ctx = _cc.egui_ctx.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let msg = match check_latest() {
                Ok(v) => UpdMsg::Checked(v),
                Err(e) => UpdMsg::CheckFailed(e),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
        app.upd_rx = Some(rx);
        app
    }

    fn poll_updater(&mut self, ctx: &egui::Context) {
        let mut msgs = Vec::new();
        if let Some(rx) = &self.upd_rx {
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            match m {
                UpdMsg::Checked(Some((version, url))) => {
                    self.upd_rx = None;
                    if is_newer(&version, env!("CARGO_PKG_VERSION")) {
                        self.upd = UpdState::Available { version, url };
                    } else {
                        self.upd = UpdState::UpToDate(version);
                    }
                }
                UpdMsg::Checked(None) => self.upd_rx = None,
                UpdMsg::CheckFailed(_) => self.upd_rx = None,
                UpdMsg::Downloaded(Ok(bytes)) => {
                    self.upd_rx = None;
                    match self.install_bytes(bytes) {
                        Ok(()) => self.upd = UpdState::Ready,
                        Err(e) => self.upd = UpdState::Failed(e),
                    }
                }
                UpdMsg::Downloaded(Err(e)) => {
                    self.upd_rx = None;
                    self.upd = UpdState::Failed(format!("download failed: {}", e));
                }
            }
        }
        let _ = ctx;
    }

    /// Replaces the running exe in place: the old one is renamed aside, the new bytes are
    /// written to the same path, then the new build is launched and this process exits.
    fn install_bytes(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        if bytes.len() < 512 * 1024 || bytes.get(0..2) != Some(b"MZ") {
            return Err("download is not a valid executable".into());
        }
        let cur = std::env::current_exe().map_err(|e| e.to_string())?;
        let old = cur.with_extension("exe.old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&cur, &old).map_err(|e| format!("cannot replace running exe: {}", e))?;
        if let Err(e) = std::fs::write(&cur, &bytes) {
            let _ = std::fs::rename(&old, &cur);
            return Err(format!("write failed: {}", e));
        }
        let _ = std::process::Command::new(&cur).spawn();
        std::process::exit(0);
    }

    fn start_download(&mut self, version: String, url: String, ctx: egui::Context) {
        let (tx, rx) = channel();
        self.upd_rx = Some(rx);
        self.upd = UpdState::Downloading { version };
        std::thread::spawn(move || {
            let res = (|| -> Result<Vec<u8>, String> {
                let resp = ureq::get(&url)
                    .set("User-Agent", "tf2-sound-studio")
                    .timeout(std::time::Duration::from_secs(30))
                    .call()
                    .map_err(|e| e.to_string())?;
                let mut v = Vec::new();
                resp.into_reader().read_to_end(&mut v).map_err(|e| e.to_string())?;
                Ok(v)
            })();
            let _ = tx.send(UpdMsg::Downloaded(res));
            ctx.request_repaint();
        });
    }

    fn push(&mut self, msg: impl Into<String>) {
        self.log.push(msg.into());
        if self.log.len() > 500 {
            self.log.remove(0);
        }
    }

    fn load(&mut self, dir: PathBuf) {
        self.entries.clear();
        self.selected.clear();
        self.load_error = None;
        for pack in [vpk::PACK_MISC, vpk::PACK_VO] {
            match vpk::index_pack(&dir, pack) {
                Ok(mut list) => self.entries.append(&mut list),
                Err(e) => self.load_error = Some(format!("{}: {}", dir.display(), e)),
            }
        }
        self.entries.sort_by(|a, b| a.path.cmp(&b.path));
        self.backup = store::load(&dir);
        {
            let n = store::import_legacy(&dir, &mut self.backup);
            if n > 0 {
                let _ = store::save(&dir, &self.backup);
                self.push(format!("recovered {} original waves from python backups", n));
            }
        }
        let pruned = self.prune_reset_backups(&dir);
        if pruned > 0 {
            let _ = store::save(&dir, &self.backup);
            self.push(format!(
                "{} stored originals dropped: game files were reset",
                pruned
            ));
        }
        self.tf_dir = Some(dir.clone());
        self.writable = vpk::can_write(&dir, vpk::PACK_MISC);
        self.push(format!(
            "loaded {} sounds | {} already modified",
            self.entries.len(),
            self.backup.len()
        ));
        self.refilter();
    }

    /// A game update (or Steam verify) restores the VPKs while the backup file still
    /// lists the old edits. Drop any stored original whose live bytes now match it,
    /// and any key that no longer exists, so "Modified" only shows real edits.
    fn prune_reset_backups(&mut self, dir: &Path) -> usize {
        let live: HashMap<Key, &Entry> = self.entries.iter().map(|e| (e.key(), e)).collect();
        let keys: Vec<Key> = self.backup.keys().cloned().collect();
        let mut pruned = 0usize;
        for k in keys {
            let Some(e) = live.get(&k) else {
                self.backup.remove(&k);
                pruned += 1;
                continue;
            };
            let Some(orig) = self.backup.get(&k) else { continue };
            if let Ok(cur) = vpk::read_entry(dir, e) {
                if cur == *orig {
                    self.backup.remove(&k);
                    pruned += 1;
                }
            }
        }
        pruned
    }

    fn refilter(&mut self) {
        self.anchor = None;
        let q = self.search.to_lowercase();
        self.filtered = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if !q.is_empty() && !e.path.to_lowercase().contains(&q) {
                    return false;
                }
                let modified = self.backup.contains_key(&e.key());
                match self.filter {
                    Filter::All => true,
                    Filter::Modified => modified,
                    Filter::Original => !modified,
                }
            })
            .map(|(i, _)| i)
            .collect();
    }

    fn selected_entries(&self) -> Vec<Entry> {
        let mut v: Vec<Entry> = self
            .selected
            .iter()
            .filter_map(|i| self.entries.get(*i).cloned())
            .collect();
        v.sort_by(|a, b| a.path.cmp(&b.path));
        v
    }

    fn start_job(&mut self, label: &str, op: Op) {
        if self.job.is_some() {
            self.push("still working on the previous batch");
            return;
        }
        let Some(dir) = self.tf_dir.clone() else {
            self.push("no tf folder loaded");
            return;
        };
        if !vpk::can_write(&dir, vpk::PACK_MISC) {
            self.push("cannot write: close Team Fortress 2 first");
            self.writable = false;
            return;
        }
        self.writable = true;
        let targets = self.selected_entries();
        if targets.is_empty() {
            self.push("nothing selected");
            return;
        }
        self.job = Some(Job {
            label: label.to_string(),
            targets,
            op,
            idx: 0,
            ok: 0,
            fail: 0,
            skipped: 0,
            logged_skip: 0,
        });
    }

    /// Small slice per frame keeps the window responsive during big batches.
    fn process_job(&mut self, ctx: &egui::Context) {
        let Some(mut job) = self.job.take() else { return };
        let Some(dir) = self.tf_dir.clone() else {
            self.job = None;
            return;
        };
        const PER_FRAME: usize = 12;
        let mut processed = 0usize;
        while processed < PER_FRAME && job.idx < job.targets.len() {
            let e = &job.targets[job.idx];
            job.idx += 1;
            processed += 1;

            let is_mp3 = e.path.to_ascii_lowercase().ends_with(".mp3");
            // mp3 replacement would change the entry length, which a VPK cannot do
            if is_mp3 && matches!(job.op, Op::Replace(_)) {
                job.skipped += 1;
                if job.logged_skip < 5 {
                    self.push(format!("{}: mp3 cannot be replaced, skipped", e.path));
                    job.logged_skip += 1;
                }
                continue;
            }
            let current = match vpk::read_entry(&dir, e) {
                Ok(d) => d,
                Err(err) => {
                    self.push(format!("read {} failed: {}", e.path, err));
                    job.fail += 1;
                    continue;
                }
            };
            let baseline = self
                .backup
                .get(&e.key())
                .cloned()
                .unwrap_or_else(|| current.clone());
            let new = if is_mp3 {
                match &job.op {
                    Op::Gain(g) => mp3::scale(&baseline, *g),
                    Op::Mute => mp3::silence(&baseline),
                    Op::Replace(_) => None,
                }
            } else {
                match &job.op {
                    Op::Gain(g) => wav::gain(&baseline, *g).map(|(d, _, _)| d),
                    Op::Mute => wav::silence(&baseline),
                    Op::Replace(bytes) => wav::replace_fit(&baseline, bytes),
                }
            };
            let new = match new {
                Some(n) => n,
                None => {
                    job.skipped += 1;
                    if job.logged_skip < 5 {
                        self.push(format!("{}: unsupported format, skipped", e.path));
                        job.logged_skip += 1;
                    }
                    continue;
                }
            };
            if new.len() != e.len as usize {
                self.push(format!("{}: length changed, skipped", e.path));
                job.fail += 1;
                continue;
            }
            if !self.backup.contains_key(&e.key()) {
                if let Err(err) = store::append(&dir, e.key(), &baseline) {
                    self.push(format!("backup write failed, aborting: {}", err));
                    job.fail += 1;
                    job.idx = job.targets.len();
                    break;
                }
                self.backup.insert(e.key(), baseline.clone());
            }
            match vpk::write_entry(&dir, e, &new) {
                Ok(_) => match vpk::read_entry(&dir, e) {
                    Ok(check) if check == new => job.ok += 1,
                    Ok(_) => {
                        self.push(format!("{}: write did not stick, skipped", e.path));
                        job.fail += 1;
                    }
                    Err(err) => {
                        self.push(format!("{}: verify failed: {}", e.path, err));
                        job.fail += 1;
                    }
                },
                Err(err) => {
                    self.push(format!("write {} failed: {}", e.path, err));
                    job.fail += 1;
                }
            }
        }

        if job.idx < job.targets.len() {
            self.job = Some(job);
            ctx.request_repaint();
        } else {
            self.push(format!(
                "{}: {} ok, {} failed, {} skipped (mp3/unsupported)",
                job.label, job.ok, job.fail, job.skipped
            ));
            self.job = None;
            self.gen += 1;
            self.refilter();
        }
    }

    fn restore_selected(&mut self) {
        let Some(dir) = self.tf_dir.clone() else { return };
        if !vpk::can_write(&dir, vpk::PACK_MISC) {
            self.push("cannot write: close Team Fortress 2 first");
            return;
        }
        let targets = self.selected_entries();
        let (mut ok, mut fail) = (0, 0);
        for e in &targets {
            if let Some(orig) = self.backup.remove(&e.key()) {
                if vpk::write_entry(&dir, e, &orig).is_ok() {
                    ok += 1;
                } else {
                    self.backup.insert(e.key(), orig);
                    fail += 1;
                }
            }
        }
        let _ = store::save(&dir, &self.backup);
        self.gen += 1;
        self.push(format!("restored {} files, {} failed", ok, fail));
        self.gain = 1.0;
        self.refilter();
    }

    fn restore_all(&mut self) {
        let Some(dir) = self.tf_dir.clone() else { return };
        if !vpk::can_write(&dir, vpk::PACK_MISC) {
            self.push("cannot write: close Team Fortress 2 first");
            return;
        }
        let keys: Vec<Key> = self.backup.keys().cloned().collect();
        let mut ok = 0;
        for k in keys {
            let e = Entry {
                path: String::new(),
                pack: k.0,
                arch: k.1,
                off: k.2,
                len: k.3,
            };
            if let Some(orig) = self.backup.get(&k) {
                if vpk::write_entry(&dir, &e, orig).is_ok() {
                    self.backup.remove(&k);
                    ok += 1;
                }
            }
        }
        let _ = store::save(&dir, &self.backup);
        self.push(format!("restored {} files total", ok));
        self.gain = 1.0;
        self.refilter();
    }

    fn db_label(gain: f32) -> String {
        let db = 20.0 * gain.log10();
        format!("{:+.1} dB", db)
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("TF2 Sound Studio");
            ui.label(egui::RichText::new("Team Fortress 2").weak());
            ui.separator();
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.dir_text)
                    .desired_width(430.0)
                    .hint_text(r"C:\Program Files (x86)\Steam\steamapps\common\Team Fortress 2\tf"),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let dir = PathBuf::from(self.dir_text.trim());
                self.load(dir);
            }
            if ui.button("Load").clicked() {
                let dir = PathBuf::from(self.dir_text.trim());
                self.load(dir);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (txt, col) = if self.writable {
                    ("VPK writable", egui::Color32::from_rgb(120, 200, 140))
                } else {
                    ("VPK locked (TF2 open)", egui::Color32::from_rgb(220, 140, 120))
                };
                ui.label(egui::RichText::new(txt).color(col).small());
            });
        });
    }

    fn meter_widget(&self, ui: &mut egui::Ui) {
        let Some(m) = &self.meter else { return };
        ui.add_space(6.0);
        let width = ui.available_width().min(190.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, egui::Rounding::same(4.0), egui::Color32::from_rgb(30, 34, 42));
        if let Some(rms) = m.rms.filter(|v| v.is_finite()) {
            let frac = ((rms + 60.0) / 60.0).clamp(0.0, 1.0);
            let fill = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * frac, rect.height()));
            p.rect_filled(fill, egui::Rounding::same(4.0), egui::Color32::from_rgb(121, 167, 255));
            if let Some(pk) = m.peak.filter(|v| v.is_finite()) {
                let pf = ((pk + 60.0) / 60.0).clamp(0.0, 1.0);
                let x = rect.min.x + rect.width() * pf;
                p.line_segment(
                    [egui::pos2(x, rect.min.y - 3.0), egui::pos2(x, rect.max.y + 3.0)],
                    egui::Stroke::new(1.5, egui::Color32::from_rgb(200, 171, 110)),
                );
            }
        }
        let label = if m.silent {
            "muted".to_string()
        } else if m.count == 1 {
            match (m.rms, m.peak) {
                (Some(rms), Some(pk)) if rms.is_finite() && pk.is_finite() => {
                    let mut s = format!("RMS {:.1} dBFS · peak {:.1}", rms, pk);
                    if let Some(o) = m.orig.filter(|v| v.is_finite()) {
                        if (o - rms).abs() > 0.3 {
                            s.push_str(&format!("  (was {:.1})", o));
                        }
                    }
                    s
                }
                _ => m.note.clone().unwrap_or_default(),
            }
        } else {
            match m.rms {
                Some(rms) if rms.is_finite() => {
                    format!("avg RMS {:.1} dBFS · {} selected", rms, m.count)
                }
                _ => m.note.clone().unwrap_or_default(),
            }
        };
        ui.label(egui::RichText::new(label).weak().small());
        if m.count > 1 {
            if let Some(n) = &m.note {
                if m.rms.is_some() {
                    ui.label(egui::RichText::new(n.clone()).weak().small());
                }
            }
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.heading("Actions");
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(format!("{} selected", self.selected.len()))
                .color(egui::Color32::from_rgb(150, 160, 180)),
        );
        if let Some(job) = &self.job {
            ui.label(
                egui::RichText::new(format!("working {}/{}", job.idx, job.targets.len()))
                    .color(egui::Color32::from_rgb(200, 170, 120)),
            );
        }
        ui.separator();

        ui.label("Amplify");
        ui.add(
            egui::Slider::new(&mut self.gain, 0.1..=4.0)
                .fixed_decimals(2)
                .suffix("x"),
        );
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(Self::db_label(self.gain)).weak());
            if ui.button("Apply gain").clicked() {
                let g = self.gain;
                self.start_job("gain", Op::Gain(g));
            }
        });
        self.meter_widget(ui);

        ui.add_space(8.0);
        ui.label("Mute");
        ui.horizontal(|ui| {
            if ui.button("Silence selected").clicked() {
                self.start_job("mute", Op::Mute);
            }
        });

        ui.add_space(8.0);
        ui.label("Replace");
        let pick = self
            .replace_path
            .as_ref()
            .map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string())
            .unwrap_or_else(|| "no file selected".into());
        ui.label(egui::RichText::new(pick).weak().small());
        if let Some(path) = self.replace_path.clone() {
            match std::fs::read(&path).ok().and_then(|d| wav::info(&d)) {
                Some(w) if wav::is_pcm16(&w) => {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} Hz | {} ch | {} bit | {:.2}s",
                            w.rate,
                            w.channels,
                            w.bits,
                            wav::duration(&std::fs::read(&path).unwrap_or_default())
                                .unwrap_or(0.0)
                        ))
                        .weak()
                        .small(),
                    );
                }
                Some(_) => {
                    ui.colored_label(
                        egui::Color32::from_rgb(230, 140, 120),
                        "unsupported wav (need 16-bit PCM)",
                    );
                }
                None => {
                    ui.colored_label(
                        egui::Color32::from_rgb(230, 140, 120),
                        "not a readable wav",
                    );
                }
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Browse").clicked() {
                if let Some(p) = rfd_pick() {
                    let ok = std::fs::read(&p)
                        .ok()
                        .and_then(|d| wav::info(&d))
                        .map(|w| wav::is_pcm16(&w))
                        .unwrap_or(false);
                    if ok {
                        self.push(format!("loaded {}", p.display()));
                        self.replace_path = Some(p);
                    } else {
                        self.push(format!("{} is not a 16-bit PCM wav", p.display()));
                    }
                }
            }
            if ui.button("Replace selected").clicked() {
                if let Some(src) = self.replace_path.clone() {
                    match std::fs::read(&src) {
                        Ok(src_bytes) => {
                            self.start_job("replace", Op::Replace(src_bytes));
                        }
                        Err(e) => self.push(format!("read {} failed: {}", src.display(), e)),
                    }
                } else {
                    self.push("pick a .wav first");
                }
            }
        });

        ui.add_space(12.0);
        ui.separator();
        ui.label("Restore");
        ui.horizontal(|ui| {
            if ui.button("Restore selected").clicked() {
                self.restore_selected();
            }
            if ui.button("Restore all").clicked() {
                self.restore_all();
            }
        });

        ui.add_space(10.0);
        ui.separator();
        ui.label(egui::RichText::new("Sound cache").weak().small());
        ui.horizontal(|ui| {
            if ui
                .button("Clear sound cache")
                .on_hover_text("Deletes *.sound.cache so the game reloads edited waves. Close TF2 first.")
                .clicked()
            {
                self.clear_sound_caches();
            }
        });

        ui.add_space(12.0);
        ui.separator();
        ui.label(egui::RichText::new("Log").weak().small());
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .max_height(180.0)
            .show(ui, |ui| {
                let start = self.log.len().saturating_sub(40);
                for line in &self.log[start..] {
                    ui.label(egui::RichText::new(line).monospace().small());
                }
            });

        let upd = self.upd.clone();
        let mut action: Option<(String, String)> = None;
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            match &upd {
                UpdState::Available { version, url } => {
                    ui.add_space(4.0);
                    if ui.button("Update & restart").clicked() {
                        action = Some((version.clone(), url.clone()));
                    }
                    ui.label(
                        egui::RichText::new(format!("Update {} available", version))
                            .color(egui::Color32::from_rgb(200, 171, 110)),
                    );
                }
                UpdState::Downloading { version } => {
                    ui.label(
                        egui::RichText::new(format!("Downloading {}...", version))
                            .color(egui::Color32::from_rgb(150, 160, 180)),
                    );
                }
                UpdState::Failed(e) => {
                    ui.label(
                        egui::RichText::new(e.clone())
                            .color(egui::Color32::from_rgb(220, 120, 120))
                            .small(),
                    );
                }
                UpdState::UpToDate(v) => {
                    ui.label(
                        egui::RichText::new(format!("up to date ({})", v))
                            .weak()
                            .small(),
                    );
                }
                _ => {}
            }
            ui.separator();
            ui.label(
                egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .weak()
                    .small(),
            );
        });
        if let Some((version, url)) = action {
            let ctx = ui.ctx().clone();
            self.start_download(version, url, ctx);
        }
    }

    /// TF2 caches wave lookups in `*.sound.cache` / `sound.cache`. A cache older
    /// than the edit makes the game play the old audio even when the VPK bytes are
    /// already silent, so this has to be reachable from the UI.
    fn clear_sound_caches(&mut self) {
        let Some(dir) = self.tf_dir.clone() else {
            self.push("no tf folder loaded");
            return;
        };
        if !vpk::can_write(&dir, vpk::PACK_MISC) {
            self.push("cannot clear the cache: close Team Fortress 2 first");
            self.writable = false;
            return;
        }
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(d) else { return };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    walk(&e.path(), out);
                } else if is_cache_name(&e.file_name().to_string_lossy()) {
                    out.push(e.path());
                }
            }
        }
        let mut files = Vec::new();
        walk(&dir, &mut files);
        let (mut removed, mut bytes, mut failed) = (0usize, 0u64, 0usize);
        for f in &files {
            let len = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
            match std::fs::remove_file(f) {
                Ok(_) => {
                    removed += 1;
                    bytes += len;
                }
                Err(_) => failed += 1,
            }
        }
        self.push(format!(
            "sound cache: {} removed ({} MB), {} failed; relaunch TF2",
            removed,
            bytes / (1024 * 1024),
            failed
        ));
    }

    /// Shared by the row body and the checkbox so both obey the same rules:
    /// shift extends from the anchor, ctrl/alt toggles, plain click selects one.
    fn handle_row_click(&mut self, row: usize, idx: usize, mods: egui::Modifiers) {
        if mods.shift || self.shift_down {
            // first shift+click sets the anchor, later ones extend from it
            let a = self.anchor.unwrap_or(row);
            self.anchor = Some(a);
            let (lo, hi) = if a <= row { (a, row) } else { (row, a) };
            if !mods.command {
                self.selected.clear();
            }
            for p in lo..=hi {
                self.selected.insert(self.filtered[p]);
            }
        } else if mods.command || mods.alt {
            if self.selected.contains(&idx) {
                self.selected.remove(&idx);
            } else {
                self.selected.insert(idx);
            }
            self.anchor = Some(row);
        } else {
            if self.selected.len() == 1 && self.selected.contains(&idx) {
                self.selected.clear();
            } else {
                self.selected.clear();
                self.selected.insert(idx);
            }
            self.anchor = Some(row);
        }
    }

    /// Recomputes the loudness meter only when the selection or the files changed.
    fn refresh_meter(&mut self) {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.gen.hash(&mut h);
        let mut keys: Vec<usize> = self.selected.iter().copied().collect();
        keys.sort_unstable();
        keys.hash(&mut h);
        let sig = h.finish();
        if sig == self.meter_sig {
            return;
        }
        self.meter_sig = sig;
        self.meter = self.measure();
    }

    fn measure(&self) -> Option<Meter> {
        let dir = self.tf_dir.as_ref()?;
        if self.selected.is_empty() {
            return None;
        }
        let mut keys: Vec<usize> = self.selected.iter().copied().collect();
        keys.sort_unstable();

        if keys.len() == 1 {
            let e = &self.entries[keys[0]];
            if e.path.to_ascii_lowercase().ends_with(".mp3") {
                return Some(Meter {
                    rms: None,
                    peak: None,
                    orig: None,
                    count: 1,
                    silent: false,
                    note: Some("mp3 — level meter unavailable".into()),
                });
            }
            let cur = vpk::read_entry(dir, e).ok()?;
            let Some((peak, rms)) = wav::levels(&cur) else {
                return Some(Meter {
                    rms: None,
                    peak: None,
                    orig: None,
                    count: 1,
                    silent: false,
                    note: Some("level meter unavailable for this format".into()),
                });
            };
            let orig = self
                .backup
                .get(&e.key())
                .and_then(|b| wav::levels(b))
                .map(|(_, r)| r);
            let silent = rms.is_infinite() && rms.is_sign_negative();
            return Some(Meter {
                rms: Some(rms),
                peak: Some(peak),
                orig,
                count: 1,
                silent,
                note: None,
            });
        }

        // multi-select: energy average over up to 64 wavs
        let mut sum_power = 0.0f64;
        let mut measured = 0usize;
        let mut peak_max = f32::NEG_INFINITY;
        let mut skipped = 0usize;
        for idx in keys.iter().take(64) {
            let e = &self.entries[*idx];
            if e.path.to_ascii_lowercase().ends_with(".mp3") {
                skipped += 1;
                continue;
            }
            let Ok(cur) = vpk::read_entry(dir, e) else {
                skipped += 1;
                continue;
            };
            let Some((pk, rms)) = wav::levels(&cur) else {
                skipped += 1;
                continue;
            };
            if rms.is_finite() {
                sum_power += 10f64.powf(rms as f64 / 10.0);
            }
            if pk > peak_max {
                peak_max = pk;
            }
            measured += 1;
        }
        if measured == 0 {
            return Some(Meter {
                rms: None,
                peak: None,
                orig: None,
                count: keys.len(),
                silent: false,
                note: Some(format!("{} selected — no wav level data", keys.len())),
            });
        }
        let avg = if sum_power > 0.0 {
            (10.0 * (sum_power / measured as f64).log10()) as f32
        } else {
            f32::NEG_INFINITY
        };
        Some(Meter {
            rms: Some(avg),
            peak: Some(peak_max),
            orig: None,
            count: keys.len(),
            silent: avg.is_infinite(),
            note: if skipped > 0 {
                Some(format!("{} skipped (mp3)", skipped))
            } else {
                None
            },
        })
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        // Windows reports wheel movement as a horizontal delta while shift is held,
        // which leaves the list frozen. Treat that as vertical so shift+scroll works.
        if self.shift_down {
            let (dx, dy) = ui.input(|i| (i.raw_scroll_delta.x, i.raw_scroll_delta.y));
            if dy == 0.0 && dx != 0.0 {
                ui.input_mut(|i| {
                    i.raw_scroll_delta = egui::vec2(0.0, dx);
                    i.smooth_scroll_delta = egui::vec2(0.0, dx);
                });
            }
        }
        let typing = ui.memory(|m| m.focused().is_some());
        if !typing && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)) {
            for i in &self.filtered {
                self.selected.insert(*i);
            }
        }
        if !typing && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::D)) {
            self.selected.clear();
            self.anchor = None;
        }
        ui.horizontal(|ui| {
            ui.label("Search");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(320.0)
                    .hint_text("revolver, footsteps, cart..."),
            );
            if resp.changed() {
                // stale selections must not survive a new search
                self.selected.clear();
                self.anchor = None;
                self.refilter();
            }
            egui::ComboBox::from_id_salt("filter")
                .selected_text(match self.filter {
                    Filter::All => "All",
                    Filter::Modified => "Modified",
                    Filter::Original => "Original",
                })
                .show_ui(ui, |ui| {
                    for f in [Filter::All, Filter::Modified, Filter::Original] {
                        let name = match f {
                            Filter::All => "All",
                            Filter::Modified => "Modified",
                            Filter::Original => "Original",
                                };
                        if ui.selectable_label(self.filter == f, name).clicked() {
                            if self.filter != f {
                                self.selected.clear();
                            }
                            self.filter = f;
                            self.refilter();
                        }
                    }
                });
            if ui.button("Select visible").clicked() {
                for i in &self.filtered {
                    self.selected.insert(*i);
                }
            }
            if ui.button("Clear").clicked() {
                self.selected.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{} shown / {} total",
                        self.filtered.len(),
                        self.entries.len()
                    ))
                    .weak()
                    .small(),
                );
            });
        });
        if let Some(err) = &self.load_error {
            ui.colored_label(egui::Color32::from_rgb(230, 130, 120), err);
        }
        ui.label(
            egui::RichText::new(
                "click = select one · ctrl/alt+click = add or remove · shift+click = range · ctrl+a all · ctrl+d none",
            )
            .weak()
            .small(),
        );
        ui.separator();

        let row_h = 20.0;
        let total = self.filtered.len();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, row_h, total, |ui, range| {
                for row in range {
                    let idx = self.filtered[row];
                    let key = self.entries[idx].key();
                    let modified = self.backup.contains_key(&key);
                    let path = self.entries[idx].path.clone();
                    let len = self.entries[idx].len;
                    let selected_now = self.selected.contains(&idx);

                    let row_resp = ui
                        .horizontal(|ui| {
                            let mut sel = selected_now;
                            let cb = ui.add(egui::Checkbox::without_text(&mut sel));
                            if cb.clicked() {
                                let mods = ui.input(|i| i.modifiers);
                                if mods.shift || self.shift_down {
                                    // shift on the tick works like shift on the row: range, no toggle
                                    self.handle_row_click(row, idx, mods);
                                } else {
                                    if sel {
                                        self.selected.insert(idx);
                                    } else {
                                        self.selected.remove(&idx);
                                    }
                                    self.anchor = Some(row);
                                }
                            }
                            let tag = if modified { "M " } else { "   " };
                            let color = if modified {
                                egui::Color32::from_rgb(200, 170, 120)
                            } else {
                                egui::Color32::from_rgb(190, 195, 205)
                            };
                            ui.label(egui::RichText::new(tag).monospace().color(color));
                            let short = path.strip_prefix("sound/").unwrap_or(&path);
                            ui.add(
                                egui::Label::new(egui::RichText::new(short).monospace().color(color))
                                    .selectable(false),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:.1} kB", len as f32 / 1024.0))
                                            .weak()
                                            .small(),
                                    );
                                },
                            );
                        })
                        .response;

                    // the whole row is clickable, not just the text; the checkbox keeps its own hit area
                    let mut hit = row_resp.rect;
                    hit.min.x += 26.0;
                    let click = ui.interact(hit, egui::Id::new(("row", idx)), egui::Sense::click());
                    if click.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if click.clicked() {
                        // winit can miss shift when the click arrives without key events
                        let mods = ui.input(|i| i.modifiers);
                        self.handle_row_click(row, idx, mods);
                    }
                }
            });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.shift_down = shift_held();
        self.process_job(ctx);
        self.refresh_meter();
        self.poll_updater(ctx);
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });
        egui::SidePanel::right("side")
            .resizable(false)
            .exact_width(320.0)
            .show(ctx, |ui| self.side_panel(ui));
        egui::CentralPanel::default().show(ctx, |ui| self.table(ui));
    }
}

fn rfd_pick() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("Wave audio", &["wav"])
        .add_filter("All files", &["*"])
        .set_title("Choose a replacement .wav")
        .pick_file()
}

pub fn detect_tf_dir() -> Option<PathBuf> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let mut libs: Vec<PathBuf> = Vec::new();
    if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Valve\Steam") {
        if let Ok(steam) = key.get_value::<String, _>("SteamPath") {
            libs.push(PathBuf::from(steam.replace('/', "\\")));
        }
    }
    let mut all = libs.clone();
    for lib in &libs {
        let vdf = lib.join("steamapps").join("libraryfolders.vdf");
        if let Ok(txt) = std::fs::read_to_string(&vdf) {
            for line in txt.lines() {
                if let Some(pos) = line.find("\"path\"") {
                    let rest = &line[pos + 6..];
                    if let Some(a) = rest.find('"') {
                        if let Some(b) = rest[a + 1..].find('"') {
                            let p = rest[a + 1..a + 1 + b].replace("\\\\", "\\");
                            all.push(PathBuf::from(p));
                        }
                    }
                }
            }
        }
    }
    for lib in all {
        let tf = lib
            .join("steamapps")
            .join("common")
            .join("Team Fortress 2")
            .join("tf");
        if tf.join("tf2_sound_misc_dir.vpk").exists() {
            return Some(tf);
        }
    }
    None
}

fn is_cache_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("sound.cache") || name.to_ascii_lowercase().ends_with(".sound.cache")
}

#[cfg(test)]
mod app_tests {
    use super::is_cache_name;

    #[test]
    fn cache_names() {
        assert!(is_cache_name("sound.cache"));
        assert!(is_cache_name("tf2_sound_misc.vpk.sound.cache"));
        assert!(is_cache_name("TF2_SOUND_MISC.VPK.SOUND.CACHE"));
        assert!(!is_cache_name("modelsounds.cache"));
        assert!(!is_cache_name("soundcache.txt"));
    }
}

fn parse_ver(s: &str) -> Vec<u32> {
    s.trim_start_matches('v')
        .split('.')
        .map(|p| {
            p.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

fn is_newer(latest: &str, current: &str) -> bool {
    let a = parse_ver(latest);
    let b = parse_ver(current);
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

/// Latest GitHub release: (version without the leading v, direct .exe download url).
fn check_latest() -> Result<Option<(String, String)>, String> {
    let resp = ureq::get("https://api.github.com/repos/Repurify/tf2-sound-studio/releases/latest")
        .set("User-Agent", "tf2-sound-studio")
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(8))
        .call()
        .map_err(|e| e.to_string())?;
    let body = resp.into_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim_start_matches('v')
        .to_string();
    if tag.is_empty() {
        return Ok(None);
    }
    let url = v
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|x| {
                    x.get("name")
                        .and_then(|n| n.as_str())
                        .map_or(false, |n| n.ends_with(".exe"))
                })
                .and_then(|x| x.get("browser_download_url"))
                .and_then(|u| u.as_str())
        })
        .map(|s| s.to_string());
    Ok(url.map(|u| (tag, u)))
}

#[cfg(test)]
mod updater_tests {
    use super::is_newer;

    #[test]
    fn version_compare() {
        assert!(is_newer("1.1.0", "1.0.9"));
        assert!(is_newer("v1.2.0", "1.1.9"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("1.0.9", "1.1.0"));
        assert!(!is_newer("1.1.0", "1.1.0-beta"));
    }
}
