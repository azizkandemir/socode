//! The Dock icon's style. The bundle's icon is the dark one, so Finder,
//! Launchpad and the Dock before launch show it; "light" swaps the running
//! app's Dock icon for the light image and "dark" puts the dark one back.

/// The styles the Appearance page offers, as saved in `Preferences::app_icon`.
pub(crate) const STYLES: &[(&str, &str)] = &[("dark", "Dark"), ("light", "Light")];

#[cfg(all(target_os = "macos", not(test)))]
mod platform {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;
    use std::sync::Mutex;

    const LIGHT: &[u8] = include_bytes!("../assets/app-icon-light.png");
    const DARK: &[u8] = include_bytes!("../assets/app-icon-dark.png");

    /// Whether the Dock shows the light image. Until an image is set the Dock
    /// draws the bundle's dark icon itself, so dark at launch sets nothing;
    /// going back to dark sets the dark image instead of clearing it.
    static SHOWN_LIGHT: Mutex<bool> = Mutex::new(false);

    pub(super) fn apply(light: bool) {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let mut shown = SHOWN_LIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if *shown == light {
            return;
        }
        let data = NSData::with_bytes(if light { LIGHT } else { DARK });
        let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
            return;
        };
        unsafe { NSApplication::sharedApplication(main).setApplicationIconImage(Some(&image)) };
        *shown = light;
    }
}

/// Show `style` ("dark" or "light") in the Dock. Call on the main thread.
pub(crate) fn apply(style: &str) {
    #[cfg(all(target_os = "macos", not(test)))]
    platform::apply(style == "light");
    #[cfg(not(all(target_os = "macos", not(test))))]
    let _ = style;
}
