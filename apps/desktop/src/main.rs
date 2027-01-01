use echobook_core::features::Entitlements;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let window = AppWindow::new()?;
    window.set_version(env!("CARGO_PKG_VERSION").into());

    // Until sign-in exists (M6), the licence key and account email can come from the environment.
    // Later the server stores the key on the account and every device fetches it.
    let key = std::env::var("ECHOBOOK_LICENSE_KEY").ok();
    let email = std::env::var("ECHOBOOK_ACCOUNT_EMAIL").unwrap_or_default();
    let (entitlements, problem) = Entitlements::from_license_or_free(key.as_deref(), &email);
    if let Some(problem) = problem {
        eprintln!("licence: {problem}");
    }
    let tier = if entitlements.is_supporter() {
        "Supporter"
    } else {
        "Free"
    };
    window.set_tier(tier.into());
    window.run()
}
