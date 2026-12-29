#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;

use chrono::Local;
use eframe::egui::{self, Color32, Margin, RichText};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use theme::{accent_btn, apply_theme, card_frame, header_bar, nav_pill, stat_card, Palette};

#[derive(Debug, Clone)]
struct Contact {
    name: String,
    phone: String,
    norm_phone: String,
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

fn unfold_vcf_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let clean = raw.trim_end_matches('\r');
        if (clean.starts_with(' ') || clean.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(clean.trim_start());
            }
        } else {
            lines.push(clean.to_string());
        }
    }
    lines
}

fn parse_vcf(text: &str) -> Vec<Contact> {
    let mut out = Vec::new();
    let mut in_card = false;
    let mut name = String::new();
    let mut phones: Vec<String> = Vec::new();

    let flush = |out: &mut Vec<Contact>, name: &mut String, phones: &mut Vec<String>| {
        let display = if name.trim().is_empty() {
            "Unnamed".to_string()
        } else {
            name.trim().to_string()
        };
        if phones.is_empty() && !name.trim().is_empty() {
            out.push(Contact {
                name: display,
                phone: String::new(),
                norm_phone: String::new(),
            });
        } else {
            for p in phones.drain(..) {
                out.push(Contact {
                    name: display.clone(),
                    norm_phone: norm_phone(&p),
                    phone: p,
                });
            }
        }
        name.clear();
        phones.clear();
    };

    for raw in unfold_vcf_lines(text) {
        let l = raw.trim();
        let upper = l.to_ascii_uppercase();
        if upper == "BEGIN:VCARD" {
            if in_card {
                flush(&mut out, &mut name, &mut phones);
            }
            in_card = true;
            name.clear();
            phones.clear();
        } else if upper == "END:VCARD" {
            flush(&mut out, &mut name, &mut phones);
            in_card = false;
        } else if let Some((key, val)) = l.split_once(':') {
            let k_head_raw = key.split(';').next().unwrap_or(key).trim().to_ascii_uppercase();
            let k_head = k_head_raw.rsplit_once('.').map(|(_, t)| t).unwrap_or(&k_head_raw);
            let v = val.trim();
            if in_card && k_head == "FN" && !v.is_empty() {
                name = v.to_string();
            } else if in_card && k_head == "TEL" && !v.is_empty() {
                let cleaned = if v.len() >= 4 && v[..4].eq_ignore_ascii_case("tel:") {
                    v[4..].trim()
                } else {
                    v
                };
                if !cleaned.is_empty() {
                    phones.push(cleaned.to_string());
                }
            }
        }
    }
    if in_card {
        flush(&mut out, &mut name, &mut phones);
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
    busy: bool,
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
            busy: false,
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
        if self.busy {
            return;
        }
        let p = self.file_path.trim().to_string();
        if p.is_empty() {
            self.status = "No file".to_string();
            return;
        }
        self.busy = true;
        self.status = "Loading VCF...".to_string();
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        thread::spawn(move || {
            let result = fs::read_to_string(&p)
                .map(|txt| parse_vcf(&txt))
                .map_err(|e| format!("Failed reading {p}: {e}"));
            let _ = tx.send(BgMsg::Loaded { path: p, result });
            ctx_c.request_repaint();
        });
    }
    fn export_clean_vcf(&mut self, ctx: &egui::Context) {
        if self.busy || self.contacts.is_empty() {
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
        let list = self.contacts.clone();
        self.busy = true;
        self.status = "Exporting VCF...".to_string();
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        thread::spawn(move || {
            let mut s = String::new();
            for c in &list {
                s.push_str(&format!(
                    "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{}\r\n",
                    vcard_clean_value(&c.name)
                ));
                if !c.phone.is_empty() {
                    s.push_str(&format!("TEL:{}\r\n", vcard_clean_value(&c.phone)));
                }
                s.push_str("END:VCARD\r\n");
            }
            let result = fs::write(&out, s)
                .map(|()| format!("Exported {} contact(s) to {}", list.len(), out.display()))
                .map_err(|e| format!("Export VCF error: {e}"));
            let _ = tx.send(BgMsg::Exported { kind: "VCF", result });
            ctx_c.request_repaint();
        });
    }
    fn export_csv(&mut self, ctx: &egui::Context) {
        if self.busy || self.contacts.is_empty() {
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
        let list = self.contacts.clone();
        self.busy = true;
        self.status = "Exporting CSV...".to_string();
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        thread::spawn(move || {
            let result = csv::Writer::from_path(&out)
                .and_then(|mut wtr| {
                    wtr.write_record(["Name", "Phone", "Normalized"])?;
                    for c in &list {
                        wtr.write_record([
                            csv_safe_cell(&c.name),
                            csv_safe_cell(&c.phone),
                            csv_safe_cell(&c.norm_phone),
                        ])?;
                    }
                    wtr.flush().map_err(Into::into)
                })
                .map(|()| format!("Exported {} contact(s) to {}", list.len(), out.display()))
                .map_err(|e| format!("Export CSV error: {e}"));
            let _ = tx.send(BgMsg::Exported { kind: "CSV", result });
            ctx_c.request_repaint();
        });
    }
    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.busy = false;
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

        let q = self.search.to_lowercase();
        let q_digits: String = self.search.chars().filter(|c| c.is_ascii_digit()).collect();
        let matches = |c: &&Contact| {
            q.is_empty()
                || c.name.to_lowercase().contains(&q)
                || c.phone.contains(&q)
                || (!q_digits.is_empty() && c.norm_phone.contains(&q_digits))
        };
        let shown_count = self.contacts.iter().filter(matches).count();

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
                            if ui.add_enabled(!self.busy, egui::Button::new(RichText::new("Browse...").strong().color(Color32::WHITE)).fill(p.sky)).clicked() {
                                if let Some(path) = rfd::FileDialog::new().add_filter("vCard", &["vcf"]).pick_file() {
                                    self.file_path = path.to_string_lossy().to_string();
                                    self.load_file(ctx);
                                }
                            }
                            if ui.add_enabled(!self.busy, egui::Button::new(RichText::new("Load").strong().color(Color32::WHITE)).fill(p.indigo)).clicked() {
                                self.load_file(ctx);
                            }
                            if ui.add_enabled(!self.busy && !self.contacts.is_empty(), egui::Button::new(RichText::new("Deduplicate").strong().color(Color32::WHITE)).fill(p.amber)).clicked() {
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
                            ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(300.0).hint_text("Filter by name or phone..."));
                            if shown_count > 500 {
                                ui.label(RichText::new(format!("Showing first 500 of {shown_count} (export includes all)")).size(11.5).color(p.amber));
                            }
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
                                    .column(Column::initial(260.0).resizable(true))
                                    .column(Column::initial(200.0).resizable(true))
                                    .column(Column::remainder())
                                    .header(26.0, |mut h| {
                                        h.col(|ui| { ui.label(RichText::new("Name").strong().color(p.text)); });
                                        h.col(|ui| { ui.label(RichText::new("Phone").strong().color(p.text)); });
                                        h.col(|ui| { ui.label(RichText::new("Normalized").strong().color(p.text)); });
                                    })
                                    .body(|mut body| {
                                        for c in self.contacts.iter().filter(matches).take(500) {
                                            body.row(24.0, |mut row| {
                                                row.col(|ui| { ui.label(&c.name); });
                                                row.col(|ui| { ui.label(&c.phone); });
                                                row.col(|ui| { ui.monospace(&c.norm_phone); });
                                            });
                                        }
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
        let sample = "BEGIN:VCARD\nFN;CHARSET=UTF-8:Alice\nTEL;TYPE=CELL:tel:+91 98765-43210\nEND:VCARD\nBEGIN:VCARD\nFN:Alice Dup\nTEL:9876543210\nEND:VCARD\nBEGIN:VCARD\nFN:No Phone\n";
        let list = parse_vcf(sample);
        assert_eq!(list.len(), 3);
        let (clean, dupes) = dedupe_contacts(&list);
        assert_eq!(clean.len(), 2);
        assert_eq!(dupes, 1);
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
