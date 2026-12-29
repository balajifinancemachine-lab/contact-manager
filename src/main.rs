#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;

use chrono::Local;
use eframe::egui::{self, Color32, Margin, RichText};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use theme::{accent_btn, apply_theme, card_frame, header_bar, nav_pill, stat_card, Palette};

struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Default)]
struct Contact {
    name: String,
    phone: String,
    norm_phone: String,
    phone_type: String,
    email: String,
    org: String,
    note: String,
}

enum BgMsg {
    Loaded { path: String, result: Result<Vec<Contact>, String> },
    Exported { kind: &'static str, result: Result<String, String> },
}

fn app_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            let Some(d) = cur else { break };
            if d.join("Cargo.toml").exists() {
                return d.to_path_buf();
            }
            cur = d.parent();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn norm_phone(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    // Preserve full country codes when longer than 10 digits and non-Indian, else keep 10-digit Indian tail.
    if digits.len() == 12 && digits.starts_with("91") {
        digits[2..].to_string()
    } else if digits.len() == 11 && digits.starts_with('0') {
        digits[1..].to_string()
    } else {
        digits
    }
}

fn decode_vcf_bytes(bytes: &[u8]) -> String {
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (cow, _, _) = enc.decode(&bytes[bom_len..]);
        return cow.into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }
    let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    cow.into_owned()
}

fn unfold_vcf_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let clean = raw.trim_end_matches('\r');
        if (clean.starts_with(' ') || clean.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(clean.trim_start());
            }
        } else if let Some(last) = lines.last_mut() {
            if last.to_ascii_uppercase().contains("QUOTED-PRINTABLE") && last.ends_with('=') {
                last.pop();
                last.push_str(clean);
                continue;
            }
            lines.push(clean.to_string());
        } else {
            lines.push(clean.to_string());
        }
    }
    lines
}

fn decode_vcard_value(params_upper: &str, raw_val: &str) -> String {
    let is_qp = params_upper.contains("ENCODING=QUOTED-PRINTABLE")
        || params_upper.contains(";QUOTED-PRINTABLE");
    let decoded = if is_qp {
        match quoted_printable::decode(raw_val, quoted_printable::ParseMode::Robust) {
            Ok(bytes) => {
                if params_upper.contains("WINDOWS-1252") || params_upper.contains("ISO-8859-1") {
                    encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned()
                } else {
                    String::from_utf8_lossy(&bytes).into_owned()
                }
            }
            Err(_) => raw_val.to_string(),
        }
    } else {
        raw_val.to_string()
    };
    decoded
        .replace(r"\,", ",")
        .replace(r"\;", ";")
        .replace(r"\n", " ")
        .replace(r"\N", " ")
        .trim()
        .to_string()
}

fn extract_tel_type(params_upper: &str) -> String {
    for part in params_upper.split(';').skip(1) {
        if let Some(v) = part.strip_prefix("TYPE=") {
            return v.trim().to_string();
        }
        if matches!(part.trim(), "CELL" | "MOBILE" | "HOME" | "WORK" | "MAIN" | "FAX") {
            return part.trim().to_string();
        }
    }
    String::new()
}

fn parse_vcf(text: &str) -> Vec<Contact> {
    let mut out = Vec::new();
    let mut in_card = false;
    let mut name = String::new();
    let mut n_fallback = String::new();
    let mut email = String::new();
    let mut org = String::new();
    let mut note = String::new();
    let mut phones: Vec<(String, String)> = Vec::new();

    let flush = |out: &mut Vec<Contact>,
                 name: &mut String,
                 n_fallback: &mut String,
                 email: &mut String,
                 org: &mut String,
                 note: &mut String,
                 phones: &mut Vec<(String, String)>| {
        let display = if !name.trim().is_empty() {
            name.trim().to_string()
        } else if !n_fallback.trim().is_empty() {
            n_fallback.trim().to_string()
        } else {
            "Unnamed".to_string()
        };
        if phones.is_empty() && (!name.trim().is_empty() || !n_fallback.trim().is_empty() || !email.trim().is_empty()) {
            out.push(Contact {
                name: display,
                phone: String::new(),
                norm_phone: String::new(),
                phone_type: String::new(),
                email: email.clone(),
                org: org.clone(),
                note: note.clone(),
            });
        } else {
            for (p, ptype) in phones.drain(..) {
                out.push(Contact {
                    name: display.clone(),
                    norm_phone: norm_phone(&p),
                    phone: p,
                    phone_type: ptype,
                    email: email.clone(),
                    org: org.clone(),
                    note: note.clone(),
                });
            }
        }
        name.clear();
        n_fallback.clear();
        email.clear();
        org.clear();
        note.clear();
        phones.clear();
    };

    for raw in unfold_vcf_lines(text) {
        let l = raw.trim();
        let upper = l.to_ascii_uppercase();
        if upper == "BEGIN:VCARD" {
            if in_card {
                flush(&mut out, &mut name, &mut n_fallback, &mut email, &mut org, &mut note, &mut phones);
            }
            in_card = true;
            name.clear();
            n_fallback.clear();
            email.clear();
            org.clear();
            note.clear();
            phones.clear();
        } else if upper == "END:VCARD" {
            flush(&mut out, &mut name, &mut n_fallback, &mut email, &mut org, &mut note, &mut phones);
            in_card = false;
        } else if let Some((key, val)) = l.split_once(':') {
            let key_upper = key.trim().to_ascii_uppercase();
            let k_head_raw = key_upper.split(';').next().unwrap_or(&key_upper).trim();
            let k_head = k_head_raw.rsplit_once('.').map(|(_, t)| t).unwrap_or(k_head_raw);
            let v = decode_vcard_value(&key_upper, val);
            if !in_card || v.is_empty() {
                continue;
            }
            match k_head {
                "FN" => name = v,
                "N" if n_fallback.is_empty() => {
                    let parts: Vec<&str> = v.split(';').map(str::trim).filter(|s| !s.is_empty()).collect();
                    if parts.len() >= 2 {
                        n_fallback = format!("{} {}", parts[1], parts[0]);
                    } else if let Some(first) = parts.first() {
                        n_fallback = (*first).to_string();
                    }
                }
                "EMAIL" if email.is_empty() => email = v,
                "ORG" if org.is_empty() => org = v.replace(';', " ").trim().to_string(),
                "NOTE" if note.is_empty() => note = v,
                "TEL" => {
                    let cleaned = if v.len() >= 4 && v[..4].eq_ignore_ascii_case("tel:") {
                        v[4..].trim().to_string()
                    } else {
                        v
                    };
                    if !cleaned.is_empty() {
                        phones.push((cleaned, extract_tel_type(&key_upper)));
                    }
                }
                _ => {}
            }
        }
    }
    if in_card {
        flush(&mut out, &mut name, &mut n_fallback, &mut email, &mut org, &mut note, &mut phones);
    }
    out
}

fn dedupe_contacts(list: &[Contact]) -> (Vec<Contact>, usize) {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut dupes = 0;
    for c in list {
        if c.norm_phone.is_empty() || seen.insert(c.norm_phone.clone()) {
            out.push(c.clone());
        } else {
            dupes += 1;
        }
    }
    (out, dupes)
}

fn find_first_vcf(root: &Path) -> Option<PathBuf> {
    for dir in [root.to_path_buf(), root.join("imports")] {
        if let Ok(ents) = fs::read_dir(&dir) {
            let mut found: Vec<PathBuf> = ents
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.eq_ignore_ascii_case("vcf"))
                            .unwrap_or(false)
                })
                .collect();
            found.sort();
            if let Some(p) = found.into_iter().next() {
                return Some(p);
            }
        }
    }
    None
}

fn is_plain_phone_literal(s: &str) -> bool {
    let t = s.trim();
    t.starts_with('+')
        && t.len() >= 7
        && t.len() <= 20
        && t[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ' ' | '-' | '(' | ')'))
}

fn csv_safe_cell(s: &str) -> String {
    if is_plain_phone_literal(s) {
        return s.to_string();
    }
    let trimmed = s.trim_start();
    if trimmed
        .chars()
        .next()
        .is_some_and(|ch| matches!(ch, '=' | '+' | '-' | '@' | '\t' | '\r' | '\n'))
        || s.starts_with(['\t', '\r', '\n'])
    {
        format!("'{s}")
    } else {
        s.to_string()
    }
}

fn vcard_clean_value(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_string()
}

#[derive(PartialEq)]
enum Tab { Contacts, Logs }

struct ContactsApp {
    root: PathBuf,
    tab: Tab,
    file_path: String,
    contacts: Vec<Contact>,
    search: String,
    dupes_removed: usize,
    logs: VecDeque<String>,
    status: String,
    busy: Arc<AtomicBool>,
    dark: bool,
    tx: Sender<BgMsg>,
    rx: Receiver<BgMsg>,
}

impl ContactsApp {
    fn new(ctx: &egui::Context) -> Self {
        let root = app_dir();
        let default_file = find_first_vcf(&root)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            root,
            tab: Tab::Contacts,
            file_path: default_file,
            contacts: Vec::new(),
            search: String::new(),
            dupes_removed: 0,
            logs: VecDeque::new(),
            status: "Ready".to_string(),
            busy: Arc::new(AtomicBool::new(false)),
            dark: false,
            tx,
            rx,
        };
        app.log("Contact Manager Pro (Native Rust) started");
        if !app.file_path.is_empty() {
            app.load_file(ctx);
        }
        app
    }
    fn log(&mut self, msg: impl Into<String>) {
        self.logs.push_back(format!("[{}] {}", Local::now().format("%H:%M:%S"), msg.into()));
        while self.logs.len() > 300 {
            self.logs.pop_front();
        }
    }
    fn load_file(&mut self, ctx: &egui::Context) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let p = self.file_path.trim().to_string();
        if p.is_empty() {
            self.busy.store(false, Ordering::SeqCst);
            self.status = "No file".to_string();
            return;
        }
        self.status = "Loading VCF...".to_string();
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        let busy_flag = Arc::clone(&self.busy);
        thread::spawn(move || {
            let _guard = BusyGuard(busy_flag);
            let result = fs::read(&p)
                .map(|bytes| parse_vcf(&decode_vcf_bytes(&bytes)))
                .map_err(|e| format!("Failed reading {p}: {e}"));
            let _ = tx.send(BgMsg::Loaded { path: p, result });
            ctx_c.request_repaint();
        });
    }
    fn export_clean_vcf(&mut self, ctx: &egui::Context) {
        if self.busy.load(Ordering::SeqCst) || self.contacts.is_empty() {
            return;
        }
        let Some(out) = rfd::FileDialog::new()
            .set_directory(&self.root)
            .set_file_name("contacts_clean.vcf")
            .add_filter("vCard", &["vcf"])
            .save_file()
        else {
            self.status = "Export cancelled".to_string();
            return;
        };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let list = self.contacts.clone();
        self.status = "Exporting VCF...".to_string();
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        let busy_flag = Arc::clone(&self.busy);
        thread::spawn(move || {
            let _guard = BusyGuard(busy_flag);
            let mut s = String::new();
            for c in &list {
                s.push_str(&format!(
                    "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{}\r\n",
                    vcard_clean_value(&c.name)
                ));
                if !c.phone.is_empty() {
                    let tp = if c.phone_type.is_empty() {
                        String::new()
                    } else {
                        format!(";TYPE={}", vcard_clean_value(&c.phone_type))
                    };
                    s.push_str(&format!("TEL{tp}:{}\r\n", vcard_clean_value(&c.phone)));
                }
                if !c.email.is_empty() {
                    s.push_str(&format!("EMAIL:{}\r\n", vcard_clean_value(&c.email)));
                }
                if !c.org.is_empty() {
                    s.push_str(&format!("ORG:{}\r\n", vcard_clean_value(&c.org)));
                }
                if !c.note.is_empty() {
                    s.push_str(&format!("NOTE:{}\r\n", vcard_clean_value(&c.note)));
                }
                s.push_str("END:VCARD\r\n");
            }
            let result = (|| -> Result<String, String> {
                let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
                tmp.write_all(s.as_bytes()).map_err(|e| e.to_string())?;
                let _ = tmp.as_file().sync_all();
                tmp.persist(&out).map_err(|pe| pe.error.to_string())?;
                Ok(format!("Exported {} contact(s) to {}", list.len(), out.display()))
            })()
            .map_err(|e| format!("Export VCF error: {e}"));
            let _ = tx.send(BgMsg::Exported { kind: "VCF", result });
            ctx_c.request_repaint();
        });
    }
    fn export_csv(&mut self, ctx: &egui::Context) {
        if self.busy.load(Ordering::SeqCst) || self.contacts.is_empty() {
            return;
        }
        let Some(out) = rfd::FileDialog::new()
            .set_directory(&self.root)
            .set_file_name("contacts_clean.csv")
            .add_filter("CSV", &["csv"])
            .save_file()
        else {
            self.status = "Export cancelled".to_string();
            return;
        };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let list = self.contacts.clone();
        self.status = "Exporting CSV...".to_string();
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        let busy_flag = Arc::clone(&self.busy);
        thread::spawn(move || {
            let _guard = BusyGuard(busy_flag);
            let result = (|| -> Result<String, String> {
                let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                let mut buf = Vec::with_capacity(list.len() * 64 + 64);
                {
                    let mut wtr = csv::Writer::from_writer(&mut buf);
                    wtr.write_record(["Name", "Phone", "Type", "Normalized", "Email", "Org", "Note"])
                        .map_err(|e| e.to_string())?;
                    for c in &list {
                        wtr.write_record([
                            csv_safe_cell(&c.name),
                            csv_safe_cell(&c.phone),
                            csv_safe_cell(&c.phone_type),
                            csv_safe_cell(&c.norm_phone),
                            csv_safe_cell(&c.email),
                            csv_safe_cell(&c.org),
                            csv_safe_cell(&c.note),
                        ])
                        .map_err(|e| e.to_string())?;
                    }
                    wtr.flush().map_err(|e| e.to_string())?;
                }
                let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
                tmp.write_all(&buf).map_err(|e| e.to_string())?;
                let _ = tmp.as_file().sync_all();
                tmp.persist(&out).map_err(|pe| pe.error.to_string())?;
                Ok(format!("Exported {} contact(s) to {}", list.len(), out.display()))
            })()
            .map_err(|e| format!("Export CSV error: {e}"));
            let _ = tx.send(BgMsg::Exported { kind: "CSV", result });
            ctx_c.request_repaint();
        });
    }
    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.busy.store(false, Ordering::SeqCst);
            match msg {
                BgMsg::Loaded { path, result } => match result {
                    Ok(list) => {
                        self.dupes_removed = 0;
                        self.status = format!("Loaded {}", list.len());
                        self.log(format!("Loaded {} contact(s) from {path}", list.len()));
                        self.contacts = list;
                    }
                    Err(e) => {
                        self.status = "Read error".to_string();
                        self.log(e);
                    }
                },
                BgMsg::Exported { kind, result } => match result {
                    Ok(m) => {
                        self.status = format!("Exported {kind}");
                        self.log(m);
                    }
                    Err(e) => {
                        self.status = format!("{kind} error");
                        self.log(e);
                    }
                },
            }
        }
    }
}

impl eframe::App for ContactsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        let p = Palette::new(self.dark);
        egui::TopBottomPanel::top("top").frame(egui::Frame::new().fill(p.bg).inner_margin(Margin::symmetric(14, 10))).show(ctx, |ui| {
            header_bar(ui, &p, "CT", p.violet, "Contact Manager Pro", "vCard parser, deduplicator & CSV/VCF exporter", &self.status, &mut self.dark);
            ui.add_space(6.0);
            card_frame(&p).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if nav_pill(ui, &p, self.tab == Tab::Contacts, "Contacts & Dedupe").clicked() { self.tab = Tab::Contacts; }
                    if nav_pill(ui, &p, self.tab == Tab::Logs, "Logs").clicked() { self.tab = Tab::Logs; }
                });
            });
        });

        let is_busy = self.busy.load(Ordering::SeqCst);
        let q = self.search.to_lowercase();
        let q_digits: String = self.search.chars().filter(|c| c.is_ascii_digit()).collect();
        let filtered_idx: Vec<usize> = self
            .contacts
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let hit = q.is_empty()
                    || c.name.to_lowercase().contains(&q)
                    || c.phone.contains(&q)
                    || c.email.to_lowercase().contains(&q)
                    || c.org.to_lowercase().contains(&q)
                    || (!q_digits.is_empty() && c.norm_phone.contains(&q_digits));
                hit.then_some(i)
            })
            .collect();
        let shown_count = filtered_idx.len();

        egui::CentralPanel::default().frame(egui::Frame::new().fill(p.bg).inner_margin(Margin::symmetric(14, 6))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                stat_card(ui, &p, Color32::from_rgb(224, 231, 255), p.indigo, "T", &format!("{}", self.contacts.len()), "Total Contacts");
                stat_card(ui, &p, Color32::from_rgb(224, 242, 254), p.sky, "S", &format!("{shown_count}"), "Shown");
                stat_card(ui, &p, Color32::from_rgb(255, 228, 230), p.rose, "D", &format!("{}", self.dupes_removed), "Dupes Removed");
            });
            ui.add_space(8.0);

            match self.tab {
                Tab::Contacts => {
                    card_frame(&p).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("VCF:").strong().color(p.muted));
                            ui.add(egui::TextEdit::singleline(&mut self.file_path).desired_width(340.0).hint_text("Select a .vcf file..."));
                            if ui.add_enabled(!is_busy, egui::Button::new(RichText::new("Browse...").strong().color(Color32::WHITE)).fill(p.sky)).clicked() {
                                if let Some(path) = rfd::FileDialog::new().add_filter("vCard", &["vcf"]).pick_file() {
                                    self.file_path = path.to_string_lossy().to_string();
                                    self.load_file(ctx);
                                }
                            }
                            if ui.add_enabled(!is_busy, egui::Button::new(RichText::new("Load").strong().color(Color32::WHITE)).fill(p.indigo)).clicked() {
                                self.load_file(ctx);
                            }
                            if ui.add_enabled(!is_busy && !self.contacts.is_empty(), egui::Button::new(RichText::new("Deduplicate").strong().color(Color32::WHITE)).fill(p.amber)).clicked() {
                                let (clean, dupes) = dedupe_contacts(&self.contacts);
                                self.contacts = clean;
                                self.dupes_removed += dupes;
                                self.status = format!("Removed {dupes} dupes");
                                self.log(format!("Removed {dupes} duplicate(s); {} remain", self.contacts.len()));
                            }
                            if accent_btn(ui, "Export VCF", p.emerald).clicked() { self.export_clean_vcf(ctx); }
                            if accent_btn(ui, "Export CSV", p.violet).clicked() { self.export_csv(ctx); }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Search:").strong().color(p.muted));
                            ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(300.0).hint_text("Filter by name, phone, email, org..."));
                        });
                    });
                    ui.add_space(8.0);
                    card_frame(&p).show(ui, |ui| {
                        ui.set_min_height(320.0);
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Contacts Table").size(14.0).strong().color(p.text));
                            ui.add_space(4.0);
                            if self.contacts.is_empty() {
                                ui.label(RichText::new("No contacts loaded yet. Click Browse... above to open a .vcf file.").color(p.muted));
                            } else {
                                TableBuilder::new(ui)
                                    .striped(true)
                                    .max_scroll_height(300.0)
                                    .column(Column::initial(220.0).resizable(true))
                                    .column(Column::initial(160.0).resizable(true))
                                    .column(Column::initial(80.0).resizable(true))
                                    .column(Column::initial(180.0).resizable(true))
                                    .column(Column::remainder())
                                    .header(26.0, |mut h| {
                                        for lbl in ["Name", "Phone", "Type", "Email", "Org"] {
                                            h.col(|ui| { ui.label(RichText::new(lbl).strong().color(p.text)); });
                                        }
                                    })
                                    .body(|body| {
                                        body.rows(24.0, filtered_idx.len(), |mut row| {
                                            let c = &self.contacts[filtered_idx[row.index()]];
                                            row.col(|ui| { ui.label(&c.name); });
                                            row.col(|ui| { ui.label(&c.phone); });
                                            row.col(|ui| { ui.label(&c.phone_type); });
                                            row.col(|ui| { ui.label(&c.email); });
                                            row.col(|ui| { ui.label(&c.org); });
                                        });
                                    });
                            }
                        });
                    });
                }
                Tab::Logs => {
                    card_frame(&p).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Activity Log").size(14.0).strong().color(p.text));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Copy").clicked() {
                                    let joined = self.logs.iter().cloned().collect::<Vec<_>>().join("\n");
                                    match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(joined)) {
                                        Ok(()) => self.status = "Logs copied".to_string(),
                                        Err(e) => self.status = format!("Copy failed: {e}"),
                                    }
                                }
                            });
                        });
                        egui::ScrollArea::vertical().stick_to_bottom(true).max_height(340.0).show(ui, |ui| {
                            for l in &self.logs { ui.monospace(l); }
                        });
                    });
                }
            }
        });
    }
}

fn main() -> eframe::Result<()> {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1160.0, 740.0]),
        ..Default::default()
    };
    eframe::run_native("Contact Manager Pro", opts, Box::new(|cc| {
        apply_theme(&cc.egui_ctx, false);
        Ok(Box::new(ContactsApp::new(&cc.egui_ctx)))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_vcf_and_dedupe() {
        let sample = "BEGIN:VCARD\nFN;CHARSET=UTF-8:Alice\nTEL;TYPE=CELL:tel:+91 98765-43210\nEMAIL:alice@example.com\nORG:Balaji\nEND:VCARD\nBEGIN:VCARD\nFN:Alice Dup\nTEL:9876543210\nEND:VCARD\nBEGIN:VCARD\nN:Doe;Jane;;;\nFN;ENCODING=QUOTED-PRINTABLE:=4A=61=6E=65\n";
        let list = parse_vcf(sample);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].email, "alice@example.com");
        assert_eq!(list[0].org, "Balaji");
        assert_eq!(list[0].phone_type, "CELL");
        assert_eq!(list[2].name, "Jane");
        let (clean, dupes) = dedupe_contacts(&list);
        assert_eq!(clean.len(), 2);
        assert_eq!(dupes, 1);

        // UTF-16LE BOM decode test via encoding_rs
        let mut utf16 = vec![0xFF, 0xFE];
        for cu in "BEGIN:VCARD\r\nFN:नमस्ते\r\nEND:VCARD".encode_utf16() {
            utf16.extend_from_slice(&cu.to_le_bytes());
        }
        let decoded = decode_vcf_bytes(&utf16);
        assert_eq!(parse_vcf(&decoded)[0].name, "नमस्ते");
    }
    #[test]
    fn test_norm_phone_preserves_intl_codes() {
        assert_eq!(norm_phone("+91 98765-43210"), "9876543210");
        assert_eq!(norm_phone("+1 415 555 2671"), "14155552671");
    }
    #[test]
    fn test_csv_safe_cell() {
        assert_eq!(csv_safe_cell("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(csv_safe_cell("+919876543210"), "+919876543210");
    }
}
