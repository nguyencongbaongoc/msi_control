use std::path::PathBuf;

fn main() {
    let out_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("msi_lite_qa_capture"));
    if let Err(err) = msi_ui::run_egui_capture(&out_dir) {
        eprintln!("Visual QA capture failed: {err}");
        std::process::exit(1);
    }
    println!("Captured 16 QA screenshots in {}", out_dir.display());
}
