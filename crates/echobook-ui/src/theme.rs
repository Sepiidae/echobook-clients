//! Material 3 look for egui: the baseline purple scheme in light and dark, rounded shapes and
//! Material spacing. egui has no built-in Material style, so this maps Material 3 colour roles
//! onto egui's `Visuals`.

use egui::{Color32, CornerRadius, Stroke, Visuals};

/// Material 3 colour roles (baseline scheme, seed #6750A4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scheme {
    pub primary: Color32,
    pub on_primary: Color32,
    pub primary_container: Color32,
    pub on_primary_container: Color32,
    pub secondary_container: Color32,
    /// A second accent, amber beside `primary`'s purple so the two stay apart with colour
    /// blindness too (the reading bar under the listening one).
    pub tertiary: Color32,
    pub surface: Color32,
    pub surface_container: Color32,
    pub surface_container_high: Color32,
    pub on_surface: Color32,
    pub on_surface_variant: Color32,
    pub outline: Color32,
    pub outline_variant: Color32,
    pub error: Color32,
}

pub const LIGHT: Scheme = Scheme {
    primary: Color32::from_rgb(0x67, 0x50, 0xA4),
    on_primary: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    primary_container: Color32::from_rgb(0xEA, 0xDD, 0xFF),
    on_primary_container: Color32::from_rgb(0x21, 0x00, 0x5D),
    secondary_container: Color32::from_rgb(0xE8, 0xDE, 0xF8),
    tertiary: Color32::from_rgb(0x8B, 0x50, 0x00),
    surface: Color32::from_rgb(0xFE, 0xF7, 0xFF),
    surface_container: Color32::from_rgb(0xF3, 0xED, 0xF7),
    surface_container_high: Color32::from_rgb(0xEC, 0xE6, 0xF0),
    on_surface: Color32::from_rgb(0x1D, 0x1B, 0x20),
    on_surface_variant: Color32::from_rgb(0x49, 0x45, 0x4F),
    outline: Color32::from_rgb(0x79, 0x74, 0x7E),
    outline_variant: Color32::from_rgb(0xCA, 0xC4, 0xD0),
    error: Color32::from_rgb(0xB3, 0x26, 0x1E),
};

pub const DARK: Scheme = Scheme {
    primary: Color32::from_rgb(0xD0, 0xBC, 0xFF),
    on_primary: Color32::from_rgb(0x38, 0x1E, 0x72),
    primary_container: Color32::from_rgb(0x4F, 0x37, 0x8B),
    on_primary_container: Color32::from_rgb(0xEA, 0xDD, 0xFF),
    secondary_container: Color32::from_rgb(0x4A, 0x44, 0x58),
    tertiary: Color32::from_rgb(0xFF, 0xB8, 0x70),
    surface: Color32::from_rgb(0x14, 0x12, 0x18),
    surface_container: Color32::from_rgb(0x21, 0x1F, 0x26),
    surface_container_high: Color32::from_rgb(0x2B, 0x29, 0x30),
    on_surface: Color32::from_rgb(0xE6, 0xE0, 0xE9),
    on_surface_variant: Color32::from_rgb(0xCA, 0xC4, 0xD0),
    outline: Color32::from_rgb(0x93, 0x8F, 0x99),
    outline_variant: Color32::from_rgb(0x49, 0x45, 0x4F),
    error: Color32::from_rgb(0xF2, 0xB8, 0xB5),
};

pub fn scheme(dark: bool) -> &'static Scheme {
    if dark { &DARK } else { &LIGHT }
}

/// Page colours for the reader (light, dark and sepia). Free, like the font size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub background: Color32,
    pub text: Color32,
    /// Headings, bold text.
    pub strong: Color32,
    pub link: Color32,
    /// Behind the sentence being read aloud.
    pub highlight: Color32,
    pub muted: Color32,
}

pub const PAGE_LIGHT: Page = Page {
    background: Color32::from_rgb(0xFF, 0xFB, 0xFE),
    text: Color32::from_rgb(0x1D, 0x1B, 0x20),
    strong: Color32::from_rgb(0x00, 0x00, 0x00),
    link: Color32::from_rgb(0x67, 0x50, 0xA4),
    highlight: Color32::from_rgb(0xFF, 0xE0, 0x8A),
    muted: Color32::from_rgb(0x49, 0x45, 0x4F),
};

pub const PAGE_DARK: Page = Page {
    background: Color32::from_rgb(0x14, 0x12, 0x18),
    text: Color32::from_rgb(0xE6, 0xE0, 0xE9),
    strong: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    link: Color32::from_rgb(0xD0, 0xBC, 0xFF),
    highlight: Color32::from_rgb(0x4F, 0x37, 0x8B),
    muted: Color32::from_rgb(0xCA, 0xC4, 0xD0),
};

pub const PAGE_SEPIA: Page = Page {
    background: Color32::from_rgb(0xF4, 0xEC, 0xD8),
    text: Color32::from_rgb(0x3B, 0x2F, 0x20),
    strong: Color32::from_rgb(0x24, 0x1C, 0x12),
    link: Color32::from_rgb(0x7A, 0x4A, 0x12),
    highlight: Color32::from_rgb(0xE8, 0xC8, 0x72),
    muted: Color32::from_rgb(0x5C, 0x4B, 0x37),
};

pub fn page(theme: echobook_core::recents::PageTheme) -> &'static Page {
    use echobook_core::recents::PageTheme;
    match theme {
        PageTheme::Light => &PAGE_LIGHT,
        PageTheme::Dark => &PAGE_DARK,
        PageTheme::Sepia => &PAGE_SEPIA,
    }
}

/// egui visuals for a Material scheme.
pub fn visuals(dark: bool) -> Visuals {
    let s = scheme(dark);
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let small = CornerRadius::same(8);
    let full = CornerRadius::same(20); // Material buttons are fully rounded

    v.override_text_color = Some(s.on_surface);
    v.panel_fill = s.surface;
    v.window_fill = s.surface_container_high;
    v.extreme_bg_color = s.surface_container;
    v.faint_bg_color = s.surface_container;
    v.window_corner_radius = CornerRadius::same(28);
    v.menu_corner_radius = CornerRadius::same(12);
    v.window_stroke = Stroke::new(1.0, s.outline_variant);
    v.hyperlink_color = s.primary;
    v.error_fg_color = s.error;
    v.selection.bg_fill = s.primary_container;
    v.selection.stroke = Stroke::new(1.0, s.on_primary_container);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = s.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, s.outline_variant);
    w.noninteractive.fg_stroke = Stroke::new(1.0, s.on_surface_variant);
    w.noninteractive.corner_radius = small;
    for (state, fill) in [
        (&mut w.inactive, s.surface_container_high),
        (&mut w.hovered, s.secondary_container),
        (&mut w.active, s.primary_container),
        (&mut w.open, s.secondary_container),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = full;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.0, s.on_surface);
    }
    w.hovered.bg_stroke = Stroke::new(1.0, s.outline);
    v
}

/// egui's setting for the app theme chosen in Settings.
pub fn preference(theme: echobook_core::recents::AppTheme) -> egui::ThemePreference {
    use echobook_core::recents::AppTheme;
    match theme {
        AppTheme::System => egui::ThemePreference::System,
        AppTheme::Light => egui::ThemePreference::Light,
        AppTheme::Dark => egui::ThemePreference::Dark,
    }
}

/// Apply Material visuals and spacing to both of egui's themes, so either keeps the Material
/// look.
pub fn install(ctx: &egui::Context) {
    // Dark until the saved choice is applied (`EchoBookUi` does, on its first frame).
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals_of(egui::Theme::Light, visuals(false));
    ctx.set_visuals_of(egui::Theme::Dark, visuals(true));
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(12.0, 12.0);
        style.spacing.button_padding = egui::vec2(24.0, 10.0);
        style.spacing.interact_size.y = 40.0; // Material's minimum touch height
        style.spacing.window_margin = egui::Margin::same(24);
        use egui::{FontId, TextStyle};
        style
            .text_styles
            .insert(TextStyle::Heading, FontId::proportional(28.0));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(16.0));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(15.0));
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(12.0));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f32 {
        let f = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (hi, lo) = {
            let (x, y) = (luminance(a), luminance(b));
            if x > y { (x, y) } else { (y, x) }
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn text_meets_wcag_aa_in_both_schemes() {
        for s in [&LIGHT, &DARK] {
            assert!(contrast(s.on_surface, s.surface) >= 4.5);
            assert!(contrast(s.on_surface_variant, s.surface) >= 4.5);
            assert!(contrast(s.on_primary, s.primary) >= 4.5);
            assert!(contrast(s.on_primary_container, s.primary_container) >= 4.5);
            assert!(contrast(s.error, s.surface_container) >= 4.5);
        }
    }

    #[test]
    fn reader_pages_meet_wcag_aa() {
        for p in [&PAGE_LIGHT, &PAGE_DARK, &PAGE_SEPIA] {
            assert!(contrast(p.text, p.background) >= 7.0);
            assert!(contrast(p.strong, p.background) >= 7.0);
            assert!(contrast(p.link, p.background) >= 4.5);
            assert!(contrast(p.muted, p.background) >= 4.5);
            assert!(contrast(p.text, p.highlight) >= 4.5);
            assert!(contrast(p.link, p.highlight) >= 3.0);
        }
    }

    /// The listening and reading bars on a cover: each stands out from its track and the strip
    /// behind it (WCAG's 3:1 for graphics), in both schemes.
    #[test]
    fn progress_bars_are_legible() {
        for s in [&LIGHT, &DARK] {
            for bar in [s.primary, s.tertiary] {
                assert!(contrast(bar, s.surface_container_high) >= 3.0);
                assert!(contrast(bar, s.outline_variant) >= 3.0, "{bar:?}");
            }
        }
    }
}
