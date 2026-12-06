mod app;
mod bridge;
mod engine;
mod model;
mod priority;
mod probe;
mod tuning;
fn main() {
    // A long-running terminal may retain a stale GNOME Xwayland auth path after relogin.
    if std::env::var_os("XAUTHORITY").is_some_and(|p| !std::path::Path::new(&p).is_file()) {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            if let Ok(entries) = std::fs::read_dir(dir) {
                if let Some(path) = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name().is_some_and(|n| {
                            n.to_string_lossy().starts_with(".mutter-Xwaylandauth.")
                        })
                    })
                    .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
                {
                    std::env::set_var("XAUTHORITY", path);
                }
            }
        }
    }
    bridge::init();
    let result = if std::env::args().any(|s| s == "--audio-test" || s == "--long-audio-test") {
        probe::audio()
    } else if std::env::args().any(|s| s == "--editor-probe") {
        probe::editor()
    } else if std::env::args().any(|s| s == "--probe" || s == "--tuning-only") {
        probe::run()
    } else {
        eframe::run_native(
            "OPS7 ×8 — FM Performance Rack",
            eframe::NativeOptions {
                viewport: eframe::egui::ViewportBuilder::default()
                    .with_inner_size([1180., 760.])
                    .with_min_inner_size([1080., 700.]),
                ..Default::default()
            },
            Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
        )
        .map_err(|e| e.to_string())
    };
    bridge::shutdown();
    if let Err(e) = result {
        eprintln!("OPS7 x8: {e}");
        std::process::exit(1);
    }
}
