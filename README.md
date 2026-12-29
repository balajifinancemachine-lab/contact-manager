# Contact Manager Pro

Native **Rust (`eframe`/`egui`)** desktop application for deduplicating, cleaning, and exporting `.vcf` and `.csv` contact archives.

## Build & Run
```powershell
cargo test --release
cargo build --release
.\target\release\contact_manager.exe
```

## Features
- Async RFC vCard loading with folded-line unfolding and normalization
- Exact duplicate detection and filtered table view (`egui_extras`)
- Safe CSV export (with formula-injection escaping) and `.vcf` export
