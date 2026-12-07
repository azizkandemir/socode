//! The bridge to Sparkle 2. Sparkle checks the
//! feed, downloads, verifies the EdDSA signature and installs; it shows
//! nothing itself. Our `SPUUserDriver` turns each of its calls into a
//! [`DriverEvent`] for the card, and keeps the reply blocks Sparkle hands it
//! until the user answers in the card ([`reply`], [`acknowledge`],
//! [`cancel`]).
//!
//! The framework is not linked: it is loaded at run time from
//! `Contents/Frameworks/Sparkle.framework`, which only release bundles carry
//! (scripts/bundle-macos.sh), so development builds start without it.
//! Sparkle calls the user driver and the delegate on the main thread, the
//! thread GPUI runs on, so all state here is thread-local and the replies are
//! sent from GPUI's own callbacks.
use super::{DriverEvent, Offer, Stage, appcast};
use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, ClassType, MainThreadMarker, Message, define_class, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, AnyProtocol, Bool, NSObject},
};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSError, NSString, NSURL};
use std::{cell::RefCell, ffi::CStr, path::PathBuf};

/// `SPUUserUpdateChoice`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Install = 1,
    Dismiss = 2,
}

#[derive(Default)]
struct Replies {
    /// For the update found, or ready to install and relaunch.
    choice: Option<RcBlock<dyn Fn(isize)>>,
    /// Stops a user-initiated check or a download.
    cancel: Option<RcBlock<dyn Fn()>>,
    /// Closes "no update" or an error.
    acknowledge: Option<RcBlock<dyn Fn()>>,
}

struct Bridge {
    updater: Retained<AnyObject>,
    _driver: Retained<Driver>,
    _delegate: Retained<UpdaterDelegate>,
}

thread_local! {
    static BRIDGE: RefCell<Option<Bridge>> = const { RefCell::new(None) };
    static REPLIES: RefCell<Replies> = RefCell::new(Replies::default());
    static EVENTS: RefCell<Option<async_channel::Sender<DriverEvent>>> = const { RefCell::new(None) };
    /// The data folder, for the install id the feed query carries.
    static DATA_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn send(event: DriverEvent) {
    EVENTS.with(|events| {
        if let Some(events) = events.borrow().as_ref() {
            let _ = events.try_send(event);
        }
    });
}

fn keep(update: impl FnOnce(&mut Replies)) {
    REPLIES.with(|replies| update(&mut replies.borrow_mut()));
}

define_class!(
    /// Sparkle's `SPUUserDriver`: every call becomes a card state.
    #[unsafe(super(NSObject))]
    #[name = "SOCodeUpdateUserDriver"]
    struct Driver;

    impl Driver {
        /// Not expected: Info.plist turns automatic checks on, so Sparkle
        /// does not ask. Answer as the plist does if it ever asks.
        #[unsafe(method(showUpdatePermissionRequest:reply:))]
        fn permission_request(&self, _request: &AnyObject, reply: &DynBlock<dyn Fn(*mut AnyObject)>) {
            if let Some(response) = permission_response() {
                reply.call((Retained::as_ptr(&response) as *mut AnyObject,));
            }
        }

        #[unsafe(method(showUserInitiatedUpdateCheckWithCancellation:))]
        fn user_check(&self, cancellation: &DynBlock<dyn Fn()>) {
            let cancellation = cancellation.copy();
            keep(|r| r.cancel = Some(cancellation));
            send(DriverEvent::Checking);
        }

        #[unsafe(method(showUpdateFoundWithAppcastItem:state:reply:))]
        fn update_found(&self, item: &AnyObject, state: &AnyObject, reply: &DynBlock<dyn Fn(isize)>) {
            let reply = reply.copy();
            keep(|r| {
                r.cancel = None;
                r.choice = Some(reply);
            });
            let stage: isize = unsafe { msg_send![state, stage] };
            let stage = match stage {
                1 => Stage::Downloaded,
                2 => Stage::Installing,
                _ => Stage::NotDownloaded,
            };
            send(DriverEvent::Found { offer: offer(item), stage });
        }

        #[unsafe(method(showUpdateReleaseNotesWithDownloadData:))]
        fn release_notes(&self, _data: &AnyObject) {}

        #[unsafe(method(showUpdateReleaseNotesFailedToDownloadWithError:))]
        fn release_notes_failed(&self, _error: &NSError) {}

        #[unsafe(method(showUpdateNotFoundWithError:acknowledgement:))]
        fn not_found(&self, _error: &NSError, acknowledgement: &DynBlock<dyn Fn()>) {
            let acknowledgement = acknowledgement.copy();
            keep(|r| {
                r.cancel = None;
                r.acknowledge = Some(acknowledgement);
            });
            send(DriverEvent::UpToDate);
        }

        #[unsafe(method(showUpdaterError:acknowledgement:))]
        fn updater_error(&self, error: &NSError, acknowledgement: &DynBlock<dyn Fn()>) {
            let acknowledgement = acknowledgement.copy();
            keep(|r| {
                r.cancel = None;
                r.choice = None;
                r.acknowledge = Some(acknowledgement);
            });
            let (chain, description) = error_chain(error);
            log::warn!("Update failed: {description} {chain:?}");
            send(DriverEvent::Failed(appcast::error_text(&chain, &description)));
        }

        #[unsafe(method(showDownloadInitiatedWithCancellation:))]
        fn download_started(&self, cancellation: &DynBlock<dyn Fn()>) {
            let cancellation = cancellation.copy();
            keep(|r| r.cancel = Some(cancellation));
            send(DriverEvent::DownloadStarted);
        }

        #[unsafe(method(showDownloadDidReceiveExpectedContentLength:))]
        fn expected_length(&self, length: u64) {
            send(DriverEvent::ExpectedLength(length));
        }

        #[unsafe(method(showDownloadDidReceiveDataOfLength:))]
        fn received(&self, length: u64) {
            send(DriverEvent::Received(length));
        }

        #[unsafe(method(showDownloadDidStartExtractingUpdate))]
        fn extracting(&self) {
            keep(|r| r.cancel = None);
            send(DriverEvent::Extracting);
        }

        #[unsafe(method(showExtractionReceivedProgress:))]
        fn extraction_progress(&self, progress: f64) {
            send(DriverEvent::ExtractProgress(progress));
        }

        #[unsafe(method(showReadyToInstallAndRelaunch:))]
        fn ready(&self, reply: &DynBlock<dyn Fn(isize)>) {
            let reply = reply.copy();
            keep(|r| r.choice = Some(reply));
            send(DriverEvent::ReadyToRestart);
        }

        #[unsafe(method(showInstallingUpdateWithApplicationTerminated:retryTerminatingApplication:))]
        fn installing(&self, _terminated: Bool, _retry: &DynBlock<dyn Fn()>) {
            send(DriverEvent::Installing);
        }

        #[unsafe(method(showUpdateInstalledAndRelaunched:acknowledgement:))]
        fn installed(&self, _relaunched: Bool, acknowledgement: &DynBlock<dyn Fn()>) {
            acknowledgement.call(());
        }

        #[unsafe(method(showUpdateInFocus))]
        fn focus(&self) {
            send(DriverEvent::Focus);
        }

        #[unsafe(method(dismissUpdateInstallation))]
        fn dismiss(&self) {
            REPLIES.with(|replies| replies.replace(Replies::default()));
            send(DriverEvent::Dismiss);
        }
    }
);

define_class!(
    /// Sparkle's `SPUUpdaterDelegate`: the feed's query and the test feed.
    #[unsafe(super(NSObject))]
    #[name = "SOCodeUpdaterDelegate"]
    struct UpdaterDelegate;

    impl UpdaterDelegate {
        /// `?id=…&v=…&os=…&arch=…` (the release contract), or nothing when
        /// the user turned the usage count off.
        #[unsafe(method(feedParametersForUpdater:sendingSystemProfile:))]
        fn feed_parameters(
            &self,
            _updater: &AnyObject,
            _sending_profile: Bool,
        ) -> *mut NSArray<NSDictionary<NSString, NSString>> {
            let parameters = DATA_DIR
                .with(|dir| dir.borrow().clone())
                .map(|dir| monocode_core::telemetry::feed_parameters(&dir))
                .unwrap_or_default();
            let keys = ["key", "value", "displayKey", "displayValue"].map(NSString::from_str);
            let rows: Vec<_> = parameters
                .iter()
                .map(|(key, value)| {
                    let key = NSString::from_str(key);
                    let value = NSString::from_str(value);
                    NSDictionary::from_slices(
                        &[&*keys[0], &*keys[1], &*keys[2], &*keys[3]],
                        &[&*key, &*value, &*key, &*value],
                    )
                })
                .collect();
            Retained::autorelease_return(NSArray::from_retained_slice(&rows))
        }

        /// A local feed for testing (`MONOCODE_TEST_UPDATE_FEED_URL`), else
        /// Info.plist's `SUFeedURL`.
        #[unsafe(method(feedURLStringForUpdater:))]
        fn feed_url(&self, _updater: &AnyObject) -> *mut NSString {
            test_feed_url().map_or(std::ptr::null_mut(), |url| {
                Retained::autorelease_return(NSString::from_str(&url))
            })
        }

        /// The card links to the release notes; it never shows their page.
        #[unsafe(method(updater:shouldDownloadReleaseNotesForUpdate:))]
        fn download_release_notes(&self, _updater: &AnyObject, _item: &AnyObject) -> Bool {
            Bool::NO
        }
    }
);

pub(crate) fn test_feed_url() -> Option<String> {
    let value = std::env::var("MONOCODE_TEST_UPDATE_FEED_URL").ok()?;
    let url = appcast::test_feed_url(&value);
    if url.is_none() {
        log::warn!("MONOCODE_TEST_UPDATE_FEED_URL must be a loopback http URL; ignored");
    }
    url
}

fn permission_response() -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"SUUpdatePermissionResponse")?;
    unsafe {
        let allocated: Allocated<AnyObject> = msg_send![class, alloc];
        msg_send![allocated, initWithAutomaticUpdateChecks: Bool::YES, sendSystemProfile: Bool::NO]
    }
}

fn offer(item: &AnyObject) -> Offer {
    unsafe {
        let version: Option<Retained<NSString>> = msg_send![item, displayVersionString];
        let description: Option<Retained<NSString>> = msg_send![item, itemDescription];
        let critical: Bool = msg_send![item, isCriticalUpdate];
        let info_only: Bool = msg_send![item, isInformationOnlyUpdate];
        let size: u64 = msg_send![item, contentLength];
        let url = |url: Option<Retained<NSURL>>| {
            url.and_then(|url| url.absoluteString())
                .map(|url| url.to_string())
                .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        };
        let notes_url = url(msg_send![item, releaseNotesURL])
            .or_else(|| url(msg_send![item, fullReleaseNotesURL]))
            .or_else(|| url(msg_send![item, infoURL]));
        Offer {
            version: version.map(|v| v.to_string()).unwrap_or_default(),
            highlights: description
                .map(|d| appcast::highlights(&d.to_string()))
                .unwrap_or_default(),
            notes_url,
            critical: critical.as_bool(),
            info_only: info_only.as_bool(),
            size: (size > 0).then_some(size),
        }
    }
}

/// The error and its underlying errors (outermost first), and the outer
/// error's description.
fn error_chain(error: &NSError) -> (Vec<appcast::ErrorLink>, String) {
    let description = error.localizedDescription().to_string();
    let mut chain = Vec::new();
    let mut next = Some(error.retain());
    while let Some(error) = next.take() {
        chain.push(appcast::ErrorLink {
            domain: error.domain().to_string(),
            code: error.code() as i64,
        });
        if chain.len() >= 8 {
            break;
        }
        let info = error.userInfo();
        let key = NSString::from_str("NSUnderlyingError");
        let underlying: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*info, objectForKey: &*key] };
        next = underlying.and_then(|object| object.downcast::<NSError>().ok());
    }
    (chain, description)
}

/// Adds `protocol` to `class` when Sparkle defines it, as the class
/// implements its methods.
fn adopt(class: &AnyClass, protocol: &CStr) {
    if let Some(protocol) = AnyProtocol::get(protocol) {
        unsafe {
            objc2::ffi::class_addProtocol(class as *const AnyClass as *mut AnyClass, protocol);
        }
    }
}

fn info_string(bundle: &NSBundle, key: &str) -> Option<String> {
    let value = bundle.objectForInfoDictionaryKey(&NSString::from_str(key))?;
    let value = value.downcast::<NSString>().ok()?.to_string();
    (!value.trim().is_empty()).then_some(value)
}

/// Loads Sparkle from the app's bundle and starts the updater. Fails, and
/// the app runs without updates, outside a bundle that carries the
/// framework, a feed and a public key.
pub(crate) fn start(
    events: async_channel::Sender<DriverEvent>,
    data_dir: PathBuf,
) -> Result<(), String> {
    MainThreadMarker::new().ok_or("not on the main thread")?;
    let main = NSBundle::mainBundle();
    info_string(&main, "SUFeedURL").ok_or("this build has no update feed (SUFeedURL)")?;
    info_string(&main, "SUPublicEDKey").ok_or("this build has no update key (SUPublicEDKey)")?;
    let frameworks = main
        .privateFrameworksPath()
        .ok_or("this build is not an app bundle")?
        .to_string();
    let path = NSString::from_str(&format!("{frameworks}/Sparkle.framework"));
    let sparkle = NSBundle::bundleWithPath(&path).ok_or("this build has no Sparkle.framework")?;
    unsafe { sparkle.loadAndReturnError() }
        .map_err(|error| format!("cannot load Sparkle: {}", error.localizedDescription()))?;
    let updater_class = AnyClass::get(c"SPUUpdater").ok_or("Sparkle has no SPUUpdater")?;
    adopt(Driver::class(), c"SPUUserDriver");
    adopt(UpdaterDelegate::class(), c"SPUUpdaterDelegate");
    EVENTS.with(|slot| *slot.borrow_mut() = Some(events));
    DATA_DIR.with(|slot| *slot.borrow_mut() = Some(data_dir));
    let driver: Retained<Driver> = unsafe { msg_send![Driver::alloc(), init] };
    let delegate: Retained<UpdaterDelegate> = unsafe { msg_send![UpdaterDelegate::alloc(), init] };
    let updater: Option<Retained<AnyObject>> = unsafe {
        let allocated: Allocated<AnyObject> = msg_send![updater_class, alloc];
        msg_send![
            allocated,
            initWithHostBundle: &*main,
            applicationBundle: &*main,
            userDriver: &*driver,
            delegate: &*delegate
        ]
    };
    let updater = updater.ok_or("Sparkle did not create its updater")?;
    let started: Result<(), Retained<NSError>> = unsafe { msg_send![&*updater, startUpdater: _] };
    started.map_err(|error| format!("cannot start Sparkle: {}", error.localizedDescription()))?;
    BRIDGE.with(|slot| {
        *slot.borrow_mut() = Some(Bridge {
            updater,
            _driver: driver,
            _delegate: delegate,
        })
    });
    Ok(())
}

fn with_updater(f: impl FnOnce(&AnyObject)) {
    let updater = BRIDGE.with(|slot| slot.borrow().as_ref().map(|bridge| bridge.updater.clone()));
    if let Some(updater) = updater {
        f(&updater);
    }
}

/// "Check for Updates…": Sparkle shows its progress through the driver.
pub(crate) fn check_now() {
    with_updater(|updater| unsafe {
        let can: Bool = msg_send![updater, canCheckForUpdates];
        if can.as_bool() {
            let () = msg_send![updater, checkForUpdates];
        }
    });
}

/// The launch check, quiet unless there is an update.
pub(crate) fn check_in_background() {
    with_updater(|updater| unsafe {
        let busy: Bool = msg_send![updater, sessionInProgress];
        if !busy.as_bool() {
            let () = msg_send![updater, checkForUpdatesInBackground];
        }
    });
}

/// Answers the update found, or ready to install.
pub(crate) fn reply(choice: Choice) {
    let block = REPLIES.with(|replies| replies.borrow_mut().choice.take());
    if let Some(block) = block {
        block.call((choice as isize,));
    }
}

/// Closes "no update" or an error.
pub(crate) fn acknowledge() {
    let block = REPLIES.with(|replies| replies.borrow_mut().acknowledge.take());
    if let Some(block) = block {
        block.call(());
    }
}

/// Stops a user-initiated check or a download.
pub(crate) fn cancel() {
    let block = REPLIES.with(|replies| replies.borrow_mut().cancel.take());
    if let Some(block) = block {
        block.call(());
    }
}
