use echobook_core::accounts::default_data_dir;
use echobook_core::features::Entitlements;
use std::path::PathBuf;
use std::sync::Arc;

use echobook_ui::{EchoBookUi, FilePicker, Platform, Services};

struct App(EchoBookUi);

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.show(ui);
    }
}

fn main() -> eframe::Result {
    // `echobook --version` prints and exits without opening a window (used to smoke-test packages).
    if std::env::args()
        .nth(1)
        .is_some_and(|a| a == "--version" || a == "-V")
    {
        println!("echobook {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // The licence key and account email still come from the environment. Later the server stores
    // the key on the account and every device fetches it.
    let key = std::env::var("ECHOBOOK_LICENSE_KEY").ok();
    let email = std::env::var("ECHOBOOK_ACCOUNT_EMAIL").unwrap_or_default();
    let (entitlements, problem) = Entitlements::from_license_or_free(key.as_deref(), &email);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("EchoBook")
            .with_inner_size([1000.0, 700.0])
            .with_min_inner_size([360.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "EchoBook",
        options,
        Box::new(move |cc| {
            EchoBookUi::setup(&cc.egui_ctx);
            let platform = echobook_core::meta::Platform::Desktop;
            let mut services = match default_data_dir() {
                Some(dir) => Services::open(platform, &dir),
                None => Services::in_memory(platform),
            };
            services.pick_files = Some(FilePicker::Blocking(Arc::new(pick_files)));
            let ui = EchoBookUi::new(
                Platform::Desktop,
                entitlements,
                problem.map(|p| p.to_string()),
                services,
            );
            Ok(Box::new(App(ui)))
        }),
    )
}

/// The system's open-file dialog. Several audio files can be chosen at once (one per chapter).
fn pick_files() -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Open a book")
        .add_filter(
            "Books and audiobooks",
            &[
                "epub", "cbz", "pdf", "mp3", "m4b", "m4a", "flac", "ogg", "opus",
            ],
        )
        .add_filter("All files", &["*"])
        .pick_files()
        .unwrap_or_default()
}
