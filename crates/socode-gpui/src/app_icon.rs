//! The Dock icon's style. Production bundles carry the dark icon, so Finder,
//! Launchpad and the Dock before launch show it; "light" swaps the running
//! app's Dock icon for the light image and "dark" puts the dark one back.
//! Development bundles (`SOCodeDevelopmentBuild` in `Info.plist`) keep their
//! dedicated bundle icon regardless of the saved icon style.

/// The styles the Appearance page offers, as saved in `Preferences::app_icon`.
pub(crate) const STYLES: &[(&str, &str)] = &[("dark", "Dark"), ("light", "Light")];

#[cfg(any(target_os = "macos", test))]
fn plist_is_development_build(plist: &str) -> bool {
    let Some(rest) = plist.split("<key>SOCodeDevelopmentBuild</key>").nth(1) else {
        return false;
    };
    let value = rest.trim_start();
    value.starts_with("<true/>") || value.starts_with("<true />")
}

#[cfg(any(target_os = "macos", test))]
fn bundle_is_development_build(exe: &std::path::Path) -> Option<bool> {
    let plist_path = exe.parent()?.parent()?.join("Info.plist");
    let plist = std::fs::read_to_string(plist_path).ok()?;
    Some(plist_is_development_build(&plist))
}

#[cfg(any(target_os = "macos", test))]
fn next_dock_icon(development_build: bool, shown_light: bool, want_light: bool) -> Option<bool> {
    if development_build || shown_light == want_light {
        return None;
    }
    Some(want_light)
}

#[cfg(all(target_os = "macos", not(test)))]
mod platform {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;
    use std::sync::{Mutex, OnceLock};

    const LIGHT: &[u8] = include_bytes!("../assets/app-icon-light.png");
    const DARK: &[u8] = include_bytes!("../assets/app-icon-dark.png");

    /// Whether the Dock shows the light image. Until an image is set the Dock
    /// draws the bundle's dark icon itself, so dark at launch sets nothing;
    /// going back to dark sets the dark image instead of clearing it.
    static SHOWN_LIGHT: Mutex<bool> = Mutex::new(false);

    /// Whether this process is a development build whose bundle icon must not
    /// be replaced with the production light/dark assets.
    static IS_DEVELOPMENT_BUILD: OnceLock<bool> = OnceLock::new();

    fn is_development_build() -> bool {
        *IS_DEVELOPMENT_BUILD.get_or_init(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| super::bundle_is_development_build(&exe))
                .unwrap_or(cfg!(debug_assertions))
        })
    }

    pub(super) fn apply(light: bool) {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let mut shown = SHOWN_LIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let Some(next_light) = super::next_dock_icon(is_development_build(), *shown, light) else {
            return;
        };
        let data = NSData::with_bytes(if next_light { LIGHT } else { DARK });
        let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
            return;
        };
        unsafe { NSApplication::sharedApplication(main).setApplicationIconImage(Some(&image)) };
        *shown = next_light;
    }
}

/// Show `style` ("dark" or "light") in the Dock. Call on the main thread.
pub(crate) fn apply(style: &str) {
    #[cfg(all(target_os = "macos", not(test)))]
    platform::apply(style == "light");
    #[cfg(not(all(target_os = "macos", not(test))))]
    let _ = style;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_recognizes_development_build_key() {
        assert!(plist_is_development_build(
            "<dict>\n<key>SOCodeDevelopmentBuild</key><true/>\n</dict>"
        ));
        assert!(plist_is_development_build(
            "<dict>\n<key>SOCodeDevelopmentBuild</key>\n  <true />\n</dict>"
        ));
        assert!(!plist_is_development_build(
            "<dict>\n<key>SOCodeDevelopmentBuild</key><false/>\n</dict>"
        ));
        assert!(!plist_is_development_build(
            "<dict>\n<key>SOCodeDataMode</key><string>dev-data</string>\n<key>CFBundleIconName</key><string>AppIcon</string>\n</dict>"
        ));
        assert!(!plist_is_development_build("<dict></dict>"));
    }

    #[test]
    fn bundle_reads_development_flag_from_info_plist() {
        let dir = tempfile::tempdir().unwrap();

        let dev_macos = dir.path().join("SOCode Dev.app/Contents/MacOS");
        std::fs::create_dir_all(&dev_macos).unwrap();
        std::fs::write(
            dir.path().join("SOCode Dev.app/Contents/Info.plist"),
            "<plist><dict><key>SOCodeDevelopmentBuild</key><true/></dict></plist>",
        )
        .unwrap();
        assert_eq!(
            bundle_is_development_build(&dev_macos.join("socode-gpui")),
            Some(true)
        );

        let prod_macos = dir.path().join("SOCode.app/Contents/MacOS");
        std::fs::create_dir_all(&prod_macos).unwrap();
        std::fs::write(
            dir.path().join("SOCode.app/Contents/Info.plist"),
            "<plist><dict><key>CFBundleIconFile</key><string>socode.icns</string></dict></plist>",
        )
        .unwrap();
        assert_eq!(
            bundle_is_development_build(&prod_macos.join("socode-gpui")),
            Some(false)
        );

        let unbundled = dir.path().join("target/native-dev/socode-gpui");
        assert_eq!(bundle_is_development_build(&unbundled), None);
    }

    #[test]
    fn development_build_never_overrides_bundle_icon() {
        assert_eq!(next_dock_icon(true, false, false), None);
        assert_eq!(next_dock_icon(true, false, true), None);
        assert_eq!(next_dock_icon(true, true, false), None);
        assert_eq!(next_dock_icon(true, true, true), None);
    }

    #[test]
    fn release_build_switches_between_dark_and_light_icons() {
        assert_eq!(next_dock_icon(false, false, false), None);
        assert_eq!(next_dock_icon(false, false, true), Some(true));
        assert_eq!(next_dock_icon(false, true, true), None);
        assert_eq!(next_dock_icon(false, true, false), Some(false));
    }
}
