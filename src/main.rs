#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chrono::Local;
use eframe::egui;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone)]
struct Contact {
    name: String,
    phone: String,
    norm_phone: String,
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
    if digits.len() > 10 {
        digits[digits.len() - 10..].to_string()
    } else {
        digits
    }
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
                if !v.is_empty() {
                    phones.push(v);
                }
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
        if c.norm_phone.is_empty() || seen.insert(c.norm_phone.clone()) {
            out.push(c.clone());
        } else {
            dupes += 1;
        }
    }
    (out, dupes)
}

#[derive(PartialEq)]
enum Tab {
    Contacts,
    Logs,
}

struct ContactsApp {
    root: PathBuf,
    tab: Tab,
    file_path: String,
    contacts: Vec<Contact>,
    search: String,
    dupes_removed: usize,
    logs: Vec<String>,
    status: String,
}

impl ContactsApp {
    fn new() -> Self {
        let root = app_dir();
        let mut default_file = String::new();
        if let Ok(ents) = fs::read_dir(&root) {
            for e in ents.flatten() {
                let p = e.path();
                if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
                    if ext.eq_ignore_ascii_case("vcf") {
                        default_file = p.to_string_lossy().to_string();
                        break;
                    }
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
        };
        app.log("Contact Manager Pro (Native Rust) started");
        if !app.file_path.is_empty() {
            app.load_file();
        }
        app
    }

    fn log(&mut self, msg: impl Into<String>) {
        let ts = Local::now().format("%H:%M:%S");
        self.logs.push(format!("[{ts}] {}", msg.into()));
    }

    fn load_file(&mut self) {
        let p = self.file_path.trim().to_string();
        match fs::read_to_string(&p) {
            Ok(txt) => {
                self.contacts = parse_vcf(&txt);
                self.dupes_removed = 0;
                self.status = format!("Loaded {} contact(s)", self.contacts.len());
                self.log(self.status.clone());
            }
            Err(e) => {
                self.status = "Read error".to_string();
                self.log(format!("Failed reading {p}: {e}"));
            }
        }
    }

    fn export_clean_vcf(&mut self) {
        let out = self.root.join("contacts_clean.vcf");
        let mut by_phone: BTreeMap<String, &Contact> = BTreeMap::new();
        for c in &self.contacts {
            by_phone.entry(c.norm_phone.clone()).or_insert(c);
        }
        let mut s = String::new();
        for c in by_phone.values() {
            s.push_str(&format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{}\r\nTEL:{}\r\nEND:VCARD\r\n", c.name, c.phone));
        }
        match fs::write(&out, s) {
            Ok(()) => {
                self.status = format!("Exported {}", out.display());
                self.log(self.status.clone());
            }
            Err(e) => self.log(format!("Export VCF error: {e}")),
        }
    }
}

impl eframe::App for ContactsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Contact Manager Pro");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Contacts, "Contacts & Dedupe");
                ui.selectable_value(&mut self.tab, Tab::Logs, "Logs");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(&self.status).strong().color(egui::Color32::from_rgb(16, 198, 138)));
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Contacts => {
                ui.horizontal(|ui| {
                    ui.label("VCF File:");
                    ui.add(egui::TextEdit::singleline(&mut self.file_path).desired_width(480.0));
                    if ui.button("Load VCF").clicked() {
                        self.load_file();
                    }
                    if ui.button("Deduplicate").clicked() {
                        let (clean, dupes) = dedupe_contacts(&self.contacts);
                        self.contacts = clean;
                        self.dupes_removed += dupes;
                        self.status = format!("Removed {dupes} duplicate(s); {} remain", self.contacts.len());
                        self.log(self.status.clone());
                    }
                    if ui.button("Export Clean VCF").clicked() {
                        self.export_clean_vcf();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Search:");
                    ui.text_edit_singleline(&mut self.search);
                });
                ui.separator();
                let q = self.search.to_lowercase();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    egui::Grid::new("ct_grid").striped(true).num_columns(3).show(ui, |ui| {
                        ui.strong("Name");
                        ui.strong("Phone");
                        ui.strong("Normalized (10d)");
                        ui.end_row();
                        for c in self.contacts.iter().take(500) {
                            if !q.is_empty() && !c.name.to_lowercase().contains(&q) && !c.phone.contains(&q) {
                                continue;
                            }
                            ui.label(&c.name);
                            ui.label(&c.phone);
                            ui.monospace(&c.norm_phone);
                            ui.end_row();
                        }
                    });
                });
            }
            Tab::Logs => {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for l in &self.logs {
                        ui.monospace(l);
                    }
                });
            }
        });
    }
}

fn main() -> eframe::Result<()> {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1120.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Contact Manager Pro (Rust)",
        opts,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(ContactsApp::new()))
        }),
    )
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
