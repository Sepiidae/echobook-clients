//! Feature guards. **The only place** in EchoBook where features are gated.
//!
//! Only *nice-to-have*, top-level features are gated. What a reader or listener needs is always
//! free, and must never be added to [`Feature`]:
//!
//! - browse, search, stream, read (EPUB, PDF, comics), listen
//! - progress sync, bookmarks, playback speed, basic sleep timer
//! - downloading a single book for offline use
//! - read-along (pages turning in time with the audio)
//!
//! A supporter feature is unlocked by a [`License`] whose 128-bit mask has the feature's
//! [`Feature::bit`] set. Guards are checked before a feature *starts*. They never interrupt
//! reading or playback already in progress.

use crate::license::{License, LicenseError};

/// Where the "Support EchoBook" link goes.
pub const SPONSOR_URL: &str = "https://github.com/sponsors/Sepiidae";

/// Devices a free account can have signed in at once.
pub const FREE_DEVICE_LIMIT: usize = 2;

/// Supporter features. **Each bit number is permanent.** Keys already issued depend on it, so
/// never renumber or reuse a bit. To retire a feature, delete its variant and leave its bit unused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Feature {
    /// Download a whole series at once, and fetch the next book automatically.
    OfflineSeries = 0,
    /// More than [`FREE_DEVICE_LIMIT`] devices signed in at once.
    UnlimitedDevices = 1,
    /// Desktop app serves its offline cache to TVs and speakers over DLNA.
    DlnaCast = 2,
    /// Extra colour themes and app icons.
    Themes = 3,
    /// Reading and listening statistics.
    Stats = 4,
    /// Sleep timer extras: end of chapter, shake to extend, fade out.
    SleepTimerPlus = 5,
    /// Reader typography: custom fonts, margins, line spacing, hyphenation.
    ReaderTypography = 6,
    /// Audio enhancements: volume boost, skip silence, equaliser.
    AudioEnhancements = 7,
    /// Android Auto and CarPlay.
    CarMode = 8,
    /// Home-screen widgets and lock-screen controls beyond the system default.
    HomeWidgets = 9,
    /// Smart shelves: saved searches and automatic collections.
    SmartShelves = 10,
}

impl Feature {
    pub const ALL: &[Feature] = &[
        Feature::OfflineSeries,
        Feature::UnlimitedDevices,
        Feature::DlnaCast,
        Feature::Themes,
        Feature::Stats,
        Feature::SleepTimerPlus,
        Feature::ReaderTypography,
        Feature::AudioEnhancements,
        Feature::CarMode,
        Feature::HomeWidgets,
        Feature::SmartShelves,
    ];

    /// This feature's bit in a licence mask (0–127).
    pub const fn bit(self) -> u8 {
        self as u8
    }

    pub const fn mask(self) -> u128 {
        1u128 << self.bit()
    }

    /// Stable name used by the licence tool and in settings files.
    pub const fn id(self) -> &'static str {
        match self {
            Feature::OfflineSeries => "offline_series",
            Feature::UnlimitedDevices => "unlimited_devices",
            Feature::DlnaCast => "dlna_cast",
            Feature::Themes => "themes",
            Feature::Stats => "stats",
            Feature::SleepTimerPlus => "sleep_timer_plus",
            Feature::ReaderTypography => "reader_typography",
            Feature::AudioEnhancements => "audio_enhancements",
            Feature::CarMode => "car_mode",
            Feature::HomeWidgets => "home_widgets",
            Feature::SmartShelves => "smart_shelves",
        }
    }

    /// Name shown to the user.
    pub const fn title(self) -> &'static str {
        match self {
            Feature::OfflineSeries => "Download whole series",
            Feature::UnlimitedDevices => "Unlimited devices",
            Feature::DlnaCast => "Cast to TVs (DLNA)",
            Feature::Themes => "Themes",
            Feature::Stats => "Reading and listening stats",
            Feature::SleepTimerPlus => "Sleep timer extras",
            Feature::ReaderTypography => "Reader typography",
            Feature::AudioEnhancements => "Audio enhancements",
            Feature::CarMode => "Android Auto and CarPlay",
            Feature::HomeWidgets => "Widgets",
            Feature::SmartShelves => "Smart shelves",
        }
    }

    pub fn from_id(id: &str) -> Option<Feature> {
        Self::ALL.iter().copied().find(|f| f.id() == id)
    }

    /// Mask with every feature known to this build.
    pub fn all_known_mask() -> u128 {
        Self::ALL.iter().fold(0, |m, f| m | f.mask())
    }
}

/// A feature the user hasn't unlocked. Its `Display` text is ready to show in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{} is a supporter feature. Sponsor EchoBook to unlock it: {SPONSOR_URL}", .0.title())]
pub struct Locked(pub Feature);

/// What the signed-in user may use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entitlements {
    mask: u128,
    /// Last valid day of the licence (days since the epoch), if it expires.
    pub expires: Option<u32>,
}

impl Entitlements {
    /// The free tier.
    pub fn free() -> Self {
        Self::default()
    }

    /// Unlock features from a licence key, checked against the signed-in account's email.
    pub fn from_license(
        key: &str,
        email: &str,
        public_key: &[u8; 32],
        today: u32,
    ) -> Result<Self, LicenseError> {
        let license = License::parse(key)?;
        license.verify(email, public_key, today)?;
        Ok(Self {
            mask: license.mask,
            expires: license.expires,
        })
    }

    /// Like [`Entitlements::from_license`] with the built-in public key and today's date. Falls
    /// back to the free tier (with the reason) rather than failing.
    pub fn from_license_or_free(key: Option<&str>, email: &str) -> (Self, Option<LicenseError>) {
        match key.map(|k| {
            Self::from_license(k, email, &crate::license::PUBLIC_KEY, crate::date::today())
        }) {
            Some(Ok(e)) => (e, None),
            Some(Err(err)) => (Self::free(), Some(err)),
            None => (Self::free(), None),
        }
    }

    pub fn is_supporter(&self) -> bool {
        self.mask & Feature::all_known_mask() != 0
    }

    pub fn allows(&self, feature: Feature) -> bool {
        self.mask & feature.mask() != 0
    }

    /// The guard: call before starting a supporter feature.
    ///
    /// ```
    /// use echobook_core::features::{Entitlements, Feature};
    /// let err = Entitlements::free().guard(Feature::OfflineSeries).unwrap_err();
    /// assert!(err.to_string().contains("github.com/sponsors"));
    /// ```
    pub fn guard(&self, feature: Feature) -> Result<(), Locked> {
        if self.allows(feature) {
            Ok(())
        } else {
            Err(Locked(feature))
        }
    }

    /// `None` means no limit.
    pub fn device_limit(&self) -> Option<usize> {
        (!self.allows(Feature::UnlimitedDevices)).then_some(FREE_DEVICE_LIMIT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: [u8; 32] = [7; 32];

    #[test]
    fn bits_are_permanent() {
        // Issued keys depend on these numbers. This test must never be edited except to add
        // a new line for a new feature.
        let expected = [
            (Feature::OfflineSeries, 0),
            (Feature::UnlimitedDevices, 1),
            (Feature::DlnaCast, 2),
            (Feature::Themes, 3),
            (Feature::Stats, 4),
            (Feature::SleepTimerPlus, 5),
            (Feature::ReaderTypography, 6),
            (Feature::AudioEnhancements, 7),
            (Feature::CarMode, 8),
            (Feature::HomeWidgets, 9),
            (Feature::SmartShelves, 10),
        ];
        assert_eq!(
            expected.len(),
            Feature::ALL.len(),
            "add the new feature here and to ALL"
        );
        for (feature, bit) in expected {
            assert_eq!(feature.bit(), bit, "{feature:?} changed bit");
        }
    }

    #[test]
    fn all_lists_every_variant_once() {
        // A new variant without an ALL entry fails to compile here.
        let index = |f: Feature| match f {
            Feature::OfflineSeries
            | Feature::UnlimitedDevices
            | Feature::DlnaCast
            | Feature::Themes
            | Feature::Stats
            | Feature::SleepTimerPlus
            | Feature::ReaderTypography
            | Feature::AudioEnhancements
            | Feature::CarMode
            | Feature::HomeWidgets
            | Feature::SmartShelves => f.bit(),
        };
        let mut bits: Vec<u8> = Feature::ALL.iter().map(|f| index(*f)).collect();
        bits.sort_unstable();
        bits.dedup();
        assert_eq!(bits.len(), Feature::ALL.len());
        assert!(bits.iter().all(|b| *b < 128));
        for f in Feature::ALL {
            assert_eq!(Feature::from_id(f.id()), Some(*f));
        }
    }

    #[test]
    fn free_tier_is_guarded() {
        let free = Entitlements::free();
        assert!(!free.is_supporter());
        for f in Feature::ALL {
            assert_eq!(free.guard(*f), Err(Locked(*f)));
        }
        assert_eq!(free.device_limit(), Some(FREE_DEVICE_LIMIT));
    }

    #[test]
    fn licence_unlocks_only_its_bits() {
        let public = crate::license::public_key_for(&SECRET);
        let mask = Feature::OfflineSeries.mask() | Feature::UnlimitedDevices.mask();
        let key = License::issue(&SECRET, "s@example.com", mask, None).to_key_string();
        let e = Entitlements::from_license(&key, "S@example.com", &public, 0).unwrap();
        assert!(e.is_supporter());
        assert_eq!(e.guard(Feature::OfflineSeries), Ok(()));
        assert_eq!(e.guard(Feature::Themes), Err(Locked(Feature::Themes)));
        assert_eq!(e.device_limit(), None);
    }

    #[test]
    fn unknown_future_bits_are_ignored() {
        let public = crate::license::public_key_for(&SECRET);
        let key = License::issue(&SECRET, "s@example.com", 1 << 127, None).to_key_string();
        let e = Entitlements::from_license(&key, "s@example.com", &public, 0).unwrap();
        assert!(!e.is_supporter());
    }

    #[test]
    fn bad_key_falls_back_to_free() {
        let (e, err) = Entitlements::from_license_or_free(Some("nonsense"), "a@example.com");
        assert_eq!(e, Entitlements::free());
        assert_eq!(err, Some(LicenseError::Malformed));
    }
}
