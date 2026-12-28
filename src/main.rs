#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;

use chrono::Local;
use eframe::egui::{self, Color32, Margin, RichText};
use egui_extras::{Column, TableBuilder};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use theme::{accent_btn, apply_theme, card_frame, header_bar, nav_pill, stat_card, Palette};

#[derive(Debug, Clone)]
struct Contact { name: String, phone: String, norm_phone: String }

fn app_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            let Some(d) = cur else { break };
            if d.join("Cargo.toml").exists() { return d.to_path_buf(); }
            cur = d.parent();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn norm_phone(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() > 10 { digits[digits.len() - 10..].to_string() } else { digits }
}

fn parse_vcf(text: &str) -> Vec<Contact> {
    let mut out = Vec::new();
    let mut name = String::new();
    let mut phones = Vec::new();
    for raw in text.lines() {
        let l = raw.trim();
        if l.eq_ignore_ascii_case("BEGIN:VCARD") {
            name.clear();
            phones.clear();
        } else if l.starts_with("FN:") {
            name = l[3..].trim().to_string();
        } else if l.to_ascii_uppercase().starts_with("TEL") {
            if let Some((_, val)) = l.split_once(':') {
                let v = val.trim().to_string();
                if !v.is_empty() { phones.push(v); }
            }
        } else if l.eq_ignore_ascii_case("END:VCARD") {
            for p in &phones {
                out.push(Contact {
                    name: if name.is_empty() { "Unnamed".to_string() } else { name.clone() },
                    phone: p.clone(),
                    norm_phone: norm_phone(p),
                });
            }
        }
    }
    out
}

fn dedupe_contacts(list: &[Contact]) -> (Vec<Contact>, usize) {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut dupes = 0;
    for c in list {
        if c.norm_phone.is_empty() || seen.insert(c.norm_phone.clone()) { out.push(c.clone()); } else { dupes += 1; }
    }
    (out, dupes)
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
    logs: Vec<String>,
    status: String,
    dark: bool,
}

impl ContactsApp {
    fn new() -> Self {
        let root = app_dir();
        let mut default_file = String::new();
        if let Ok(ents) = fs::read_dir(&root) {
            for e in ents.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("vcf")).unwrap_or(false) {
                    default_file = p.to_string_lossy().to_string();
                    break;
                }
            }
        }
        let mut app = Self {
            root,
            tab: Tab::Contacts,
            file_path: default_file,
            contacts: Vec::new(),
            search: String::new(),
            dupes_removed: 0,
            logs: Vec::new(),
            status: "Ready".to_string(),
            dark: false,
        };
        app.log("Contact Manager Pro (Native Rust) started");
        if !app.file_path.is_empty() { app.load_file(); }
        app
    }
    fn log(&mut self, msg: impl Into<String>) {
        self.logs.push(format!("[{}] {}", Local::now().format("%H:%M:%S"), msg.into()));
    }
    fn load_file(&mut self) {
        let p = self.file_path.trim().to_string();
        match fs::read_to_string(&p) {
            Ok(txt) => {
                self.contacts = parse_vcf(&txt);
                self.dupes_removed = 0;
                self.status = format!("Loaded {}", self.contacts.len());
                self.log(format!("Loaded {} contact(s) from {p}", self.contacts.len()));
            }
            Err(e) => { self.status = "Read error".to_string(); self.log(format!("Failed reading {p}: {e}")); }
        }
    }
    fn export_clean_vcf(&mut self) {
        let out = rfd::FileDialog::new()
            .set_directory(&self.root)
            .set_file_name("contacts_clean.vcf")
            .add_filter("vCard", &["vcf"])
            .save_file()
            .unwrap_or_else(|| self.root.join("contacts_clean.vcf"));
        let mut by_phone: BTreeMap<String, &Contact> = BTreeMap::new();
        for c in &self.contacts { by_phone.entry(c.norm_phone.clone()).or_insert(c); }
        let mut s = String::new();
        for c in by_phone.values() {
            s.push_str(&format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{}\r\nTEL:{}\r\nEND:VCARD\r\n", c.name, c.phone));
        }
        match fs::write(&out, s) {
            Ok(()) => { self.status = "Exported VCF".to_string(); self.log(format!("Exported {}", out.display())); }
            Err(e) => self.log(format!("Export VCF error: {e}")),
        }
    }
    fn export_csv(&mut self) {
        let out = rfd::FileDialog::new()
            .set_directory(&self.root)
            .set_file_name("contacts_clean.csv")
            .add_filter("CSV", &["csv"])
            .save_file()
            .unwrap_or_else(|| self.root.join("contacts_clean.csv"));
        match csv::Writer::from_path(&out).and_then(|mut wtr| {
            wtr.write_record(["Name", "Phone", "Normalized"])?;
            for c in &self.contacts { wtr.write_record([&c.name, &c.phone, &c.norm_phone])?; }
            wtr.flush().map_err(Into::into)
        }) {
            Ok(()) => { self.status = "Exported CSV".to_string(); self.log(format!("Exported {}", out.display())); }
            Err(e) => self.log(format!("Export CSV error: {e}")),
        }
    }
}

impl eframe::App for ContactsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let p = Palette::new(self.dark);
        egui::TopBottomPanel::top("top").frame(egui::Frame::new().fill(p.bg).inner_margin(Margin::symmetric(14, 10))).show(ctx, |ui| {
            header_bar(ui, &p, "CT", p.violet, "Contact Manager Pro", "vCard parser, 10-digit deduplicator & CSV/VCF exporter", &self.status, &mut self.dark);
            ui.add_space(6.0);
            card_frame(&p).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if nav_pill(ui, &p, self.tab == Tab::Contacts, "Contacts & Dedupe").clicked() { self.tab = Tab::Contacts; }
                    if nav_pill(ui, &p, self.tab == Tab::Logs, "Logs").clicked() { self.tab = Tab::Logs; }
                });
            });
        });

        let p = Palette::new(self.dark);
        let q = self.search.to_lowercase();
        let shown_count = self.contacts.iter()
            .filter(|c| q.is_empty() || c.name.to_lowercase().contains(&q) || c.phone.contains(&q))
            .count();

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
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("VCF:").strong().color(p.muted));
                            ui.add(egui::TextEdit::singleline(&mut self.file_path).desired_width(340.0).hint_text("Select a .vcf file..."));
                            if accent_btn(ui, "Browse...", p.sky).clicked() {
                                if let Some(path) = rfd::FileDialog::new().add_filter("vCard", &["vcf"]).pick_file() {
                                    self.file_path = path.to_string_lossy().to_string();
                                    self.load_file();
                                }
                            }
                            if accent_btn(ui, "Load", p.indigo).clicked() { self.load_file(); }
                            if accent_btn(ui, "Deduplicate", p.amber).clicked() {
                                let (clean, dupes) = dedupe_contacts(&self.contacts);
                                self.contacts = clean;
                                self.dupes_removed += dupes;
                                self.status = format!("Removed {dupes} dupes");
                                self.log(format!("Removed {dupes} duplicate(s); {} remain", self.contacts.len()));
                            }
                            if accent_btn(ui, "Export VCF", p.emerald).clicked() { self.export_clean_vcf(); }
                            if accent_btn(ui, "Export CSV", p.violet).clicked() { self.export_csv(); }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Search:").strong().color(p.muted));
                            ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(300.0).hint_text("Filter by name or phone..."));
                        });
                    });
                    ui.add_space(8.0);
                    card_frame(&p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.set_min_height(320.0);
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Contacts Table").size(14.0).strong().color(p.text));
                            ui.add_space(4.0);
                            if self.contacts.is_empty() {
                                ui.label(RichText::new("No contacts loaded yet. Click Browse... above to open a .vcf file.").color(p.muted));
                            } else {
                                TableBuilder::new(ui)
                                    .striped(true)
                                    .max_scroll_height(280.0)
                                    .column(Column::initial(260.0).resizable(true))
                                    .column(Column::initial(200.0).resizable(true))
                                    .column(Column::remainder())
                                    .header(26.0, |mut h| {
                                        h.col(|ui| { ui.label(RichText::new("Name").strong().color(p.text)); });
                                        h.col(|ui| { ui.label(RichText::new("Phone").strong().color(p.text)); });
                                        h.col(|ui| { ui.label(RichText::new("Normalized (10d)").strong().color(p.text)); });
                                    })
                                    .body(|mut body| {
                                        for c in self.contacts.iter().filter(|c| q.is_empty() || c.name.to_lowercase().contains(&q) || c.phone.contains(&q)).take(500) {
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
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Activity Log").size(14.0).strong().color(p.text));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Copy").clicked() {
                                    if let Ok(mut cb) = arboard::Clipboard::new() { let _ = cb.set_text(self.logs.join("\n")); }
                                }
                            });
                        });
                        egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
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
        Ok(Box::new(ContactsApp::new()))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_vcf_and_dedupe() {
        let sample = "BEGIN:VCARD\nFN:Alice\nTEL:+91 98765-43210\nEND:VCARD\nBEGIN:VCARD\nFN:Alice Dup\nTEL:9876543210\nEND:VCARD\n";
        let list = parse_vcf(sample);
        assert_eq!(list.len(), 2);
        let (clean, dupes) = dedupe_contacts(&list);
        assert_eq!(clean.len(), 1);
        assert_eq!(dupes, 1);
    }
}
