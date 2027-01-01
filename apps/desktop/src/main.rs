use echobook_core::features::Entitlements;
use echobook_ui::{EchoBookUi, Platform};

struct App(EchoBookUi);

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.show(ui);
    }
}

fn main() -> eframe::Result {
    // Until sign-in exists (M6), the licence key and account email can come from the environment.
    // Later the server stores the key on the account and every device fetches it.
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
            let ui = EchoBookUi::new(
                Platform::Desktop,
                entitlements,
                problem.map(|p| p.to_string()),
            );
            Ok(Box::new(App(ui)))
        }),
    )
}
