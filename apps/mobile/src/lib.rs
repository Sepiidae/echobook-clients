//! EchoBook for Android (and, after the iOS spike, iOS). The screens are `echobook-ui`, shared
//! with the desktop app.

use echobook_core::features::Entitlements;
use echobook_ui::{EchoBookUi, Platform};

struct App(EchoBookUi);

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.show(ui);
    }
}

fn run(options: eframe::NativeOptions) -> eframe::Result {
    eframe::run_native(
        "EchoBook",
        options,
        Box::new(|cc| {
            EchoBookUi::setup(&cc.egui_ctx);
            Ok(Box::new(App(EchoBookUi::new(
                Platform::Mobile,
                Entitlements::free(),
                None,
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
    run(options)
}

/// Android entry point: NativeActivity loads libechobook_mobile.so and calls this.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    let options = eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    };
    if let Err(e) = run(options) {
        eprintln!("EchoBook exited with an error: {e}");
    }
}
