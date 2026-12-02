use dolphin::ui::Dolphin;
use eframe::egui::ViewportBuilder;
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive("dolphin=info".parse().expect("valid default log filter"))
                .from_env_lossy(),
        )
        .init();
    tracing::info!("Starting Dolphin");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let handle = runtime.handle().clone();
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_app_id("dolphin")
            .with_inner_size([960.0, 640.0]),
        ..Default::default()
    };
    let (done, finished) = tokio::sync::oneshot::channel();
    let result = eframe::run_native(
        "Dolphin",
        options,
        Box::new(move |cc| Ok(Box::new(Dolphin::new(cc, &handle, done)))),
    );
    runtime.block_on(async {
        if tokio::time::timeout(std::time::Duration::from_secs(10), finished)
            .await
            .is_err()
        {
            tracing::error!("Timed out while closing the editor workspace");
        }
    });
    runtime.shutdown_background();
    result.map_err(|error| anyhow::anyhow!("{error}"))
}
