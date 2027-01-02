//! EchoBook for Android (and, after the iOS spike, iOS). The screens are `echobook-ui`, shared
//! with the desktop app.
//!
//! On Android this is a NativeActivity (`packaging/android`). [`android`] talks to the small Java
//! shim there: system bar and keyboard insets, the system file picker, the Back button, and the
//! background playback service.

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "android", test))]
mod ime;

use echobook_core::features::Entitlements;
use std::path::PathBuf;

use echobook_ui::{EchoBookUi, Platform, Services};

struct App {
    ui: EchoBookUi,
    #[cfg(target_os = "android")]
    device: Device,
}

/// What the app last told Android, so it's only told about changes.
#[cfg(target_os = "android")]
struct Device {
    media: std::sync::Arc<android::MediaBridge>,
    /// When the keyboard should be up, and what the shim was last told (None: hidden, else
    /// whether it's for a password).
    ime: ime::Keyboard,
    /// The keyboard's height while it closes.
    closing: ime::Closing,
    keyboard: Option<bool>,
    light_bars: Option<bool>,
    insets: [f32; 5],
    data_dir: Option<PathBuf>,
}

impl eframe::App for App {
    #[cfg(target_os = "android")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // Android draws the app edge to edge: keep the content clear of the status bar, the
        // navigation bar or gesture area, a display cutout and the on-screen keyboard.
        let insets = android::insets();
        if insets != self.device.insets {
            log::info!("insets (px, left top right bottom keyboard): {insets:?}");
            self.device.insets = insets;
        }
        let [left, top, right, bottom, keyboard] = insets;
        while let Some(m) = android::take_text_input() {
            raw_input.events.extend(ime::to_events(&m));
        }
        let ppp = ctx.pixels_per_point();
        raw_input.safe_area_insets = Some(egui::SafeAreaInsets(egui::epaint::MarginF32 {
            left: left / ppp,
            top: top / ppp,
            right: right / ppp,
            bottom: bottom.max(keyboard) / ppp,
        }));
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        // What shows behind the system bars.
        echobook_ui::theme::scheme(visuals.dark_mode)
            .surface
            .to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let back = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::BrowserBack));
        if back && !self.ui.back() {
            #[cfg(target_os = "android")]
            android::move_to_back();
        }
        self.ui.show(ui);
        #[cfg(target_os = "android")]
        self.sync_device(ui.ctx());
    }
}

#[cfg(target_os = "android")]
impl App {
    fn sync_device(&mut self, ctx: &egui::Context) {
        // egui asks for text input while a text field has focus. Only the shim acts on it.
        let keyboard = self.device.ime.update(ctx, self.device.insets[4]);
        if keyboard != self.device.keyboard {
            self.device.keyboard = keyboard;
            android::show_keyboard(keyboard.is_some(), keyboard == Some(true));
        }
        // The keyboard is going away. Android doesn't wake egui when it has, so look again soon
        // to give its space back to the app, but only while its height is still changing.
        let now = ctx.input(|i| i.time);
        if let Some(after) =
            self.device
                .closing
                .poll_after(keyboard.is_some(), self.device.insets[4], now)
        {
            ctx.request_repaint_after(after);
        }
        let light = ctx.theme() == egui::Theme::Light;
        if self.device.light_bars != Some(light) {
            self.device.light_bars = Some(light);
            android::set_light_bars(light);
        }
        self.device
            .media
            .set(self.ui.audio.as_ref().map(|a| android::MediaHandle {
                engine: a.player.shared(),
                title: a.book.title.clone(),
                key: a.key.clone(),
                narration: matches!(self.ui.viewer, Some(echobook_ui::Viewer::Epub(_))),
                data_dir: self.device.data_dir.clone(),
                ctx: ctx.clone(),
            }));
    }
}

/// `data_dir` holds the saved accounts (and, only if the Android Keystore can't be used, the
/// encrypted sign-in file).
fn run(
    options: eframe::NativeOptions,
    data_dir: Option<PathBuf>,
    pick_files: Option<echobook_ui::FilePicker>,
) -> eframe::Result {
    eframe::run_native(
        "EchoBook",
        options,
        Box::new(move |cc| {
            EchoBookUi::setup(&cc.egui_ctx);
            let platform = echobook_core::meta::Platform::Mobile;
            let mut services = match &data_dir {
                Some(dir) => Services::open(platform, dir),
                None => Services::in_memory(platform),
            };
            services.pick_files = pick_files;
            #[cfg(target_os = "android")]
            {
                services.metered = std::sync::Arc::new(android::is_metered);
            }
            let ui = EchoBookUi::new(Platform::Mobile, Entitlements::free(), None, services);
            Ok(Box::new(App {
                ui,
                #[cfg(target_os = "android")]
                device: Device {
                    media: android::MediaBridge::start(),
                    ime: ime::Keyboard::default(),
                    closing: ime::Closing::default(),
                    keyboard: None,
                    light_bars: None,
                    insets: [0.0; 5],
                    data_dir: data_dir.clone(),
                },
            }))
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
    run(options, echobook_core::accounts::default_data_dir(), None)
}

/// Android entry point: NativeActivity loads libechobook_mobile.so and calls this.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android::init(&app);
    // The app's private internal storage (/data/data/<package>/files).
    let data_dir = app.internal_data_path();
    log::info!("EchoBook {} starting", env!("CARGO_PKG_VERSION"));
    // Picked files are copied here, so they open by path and reopen from recent items.
    let picker = data_dir.as_ref().map(|d| {
        let books = d.join("books");
        echobook_ui::FilePicker::Background(std::sync::Arc::new(move || {
            android::pick_files(&books)
        }))
    });
    let options = eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    };
    if let Err(e) = run(options, data_dir, picker) {
        log::error!("EchoBook exited with an error: {e}");
    }
}
