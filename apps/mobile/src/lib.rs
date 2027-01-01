//! EchoBook for Android (and, after the iOS spike, iOS). The screens are `echobook-ui`, shared
//! with the desktop app.

use echobook_core::features::Entitlements;
use std::path::PathBuf;

use echobook_ui::{EchoBookUi, Platform, Services};

struct App(EchoBookUi);

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.show(ui);
    }
}

/// `data_dir` holds the saved accounts (and, only if the Android Keystore can't be used, the
/// encrypted sign-in file).
fn run(options: eframe::NativeOptions, data_dir: Option<PathBuf>) -> eframe::Result {
    eframe::run_native(
        "EchoBook",
        options,
        Box::new(move |cc| {
            EchoBookUi::setup(&cc.egui_ctx);
            let platform = echobook_core::meta::Platform::Mobile;
            let services = match &data_dir {
                Some(dir) => Services::open(platform, dir),
                None => Services::in_memory(platform),
            };
            Ok(Box::new(App(EchoBookUi::new(
                Platform::Mobile,
                Entitlements::free(),
                None,
                services,
            ))))
        }),
    )
}

/// Run the mobile UI in a desktop window (for trying it out on a computer).
#[cfg(not(target_os = "android"))]
pub fn run_on_desktop() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([400.0, 800.0]),
        ..Default::default()
    };
    run(options, echobook_core::accounts::default_data_dir())
}

/// Android entry point: NativeActivity loads libechobook_mobile.so and calls this.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    // The app's private internal storage (/data/data/<package>/files).
    let data_dir = app.internal_data_path();
    let options = eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    };
    if let Err(e) = run(options, data_dir) {
        eprintln!("EchoBook exited with an error: {e}");
    }
}
