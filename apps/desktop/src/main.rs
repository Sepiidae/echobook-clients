use echobook_core::features::Entitlements;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let window = AppWindow::new()?;
    window.set_version(env!("CARGO_PKG_VERSION").into());
    let tier = if Entitlements::free().user.is_some() {
        "Supporter"
    } else {
        "Free"
    };
    window.set_tier(tier.into());
    window.run()
}
