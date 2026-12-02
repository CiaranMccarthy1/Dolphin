use dolphin::ui::Dolphin;
use eframe::egui::ViewportBuilder;
use tracing_subscriber::EnvFilter;

fn main() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive("dolphin=info".parse().expect("valid default log filter"))
                .from_env_lossy(),
        )
        .init();
    tracing::info!("Starting Dolphin");

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_app_id("dolphin")
            .with_inner_size([960.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native("Dolphin", options, Box::new(|_| Ok(Box::new(Dolphin))))
}
