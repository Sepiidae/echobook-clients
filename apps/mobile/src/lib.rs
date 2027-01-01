//! EchoBook for Android and iOS. The UI shares `echobook-core` with the desktop app.

slint::include_modules!();

pub fn run() -> Result<(), slint::PlatformError> {
    let window = AppWindow::new()?;
    window.set_version(
        format!(
            "{} · API v{}",
            env!("CARGO_PKG_VERSION"),
            echobook_core::SUPPORTED_API
        )
        .into(),
    );
    window.run()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    slint::android::init(app).expect("initialise Slint on Android");
    run().expect("run EchoBook");
}
