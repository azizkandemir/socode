//! How run hands a process to the debugger without either feature knowing
//! the other: debug installs a launcher, run asks for one.
use super::context::Checkout;
use gpui::{App, Global, Window};
use socode_core::code::{
    dap::{SessionId, SessionState},
    services::services,
    spawn::Spawn,
};
use std::{rc::Rc, time::Duration};

/// How a debug start ended: the session's id in the debug manager, or the
/// sentence saying why it could not start.
pub(crate) type DebugOutcome = async_channel::Receiver<Result<SessionId, String>>;

pub(crate) type Launcher = Rc<dyn Fn(Spawn, Checkout, &mut Window, &mut App) -> DebugOutcome>;
pub(crate) type Revealer = Rc<dyn Fn(SessionId, &mut App)>;

struct Debugger(Launcher);
impl Global for Debugger {}

struct DebugRevealer(Revealer);
impl Global for DebugRevealer {}

/// A `DebugOutcome` that already holds `result`.
pub(crate) fn resolved(result: Result<SessionId, String>) -> DebugOutcome {
    let (report, outcome) = async_channel::bounded(1);
    let _ = report.try_send(result);
    outcome
}

pub(crate) fn set_debugger(launcher: Launcher, cx: &mut App) {
    cx.set_global(Debugger(launcher));
}

pub(crate) fn set_debug_revealer(revealer: Revealer, cx: &mut App) {
    cx.set_global(DebugRevealer(revealer));
}

#[cfg(test)]
pub(crate) fn clear_debugger(cx: &mut App) {
    if cx.has_global::<Debugger>() {
        cx.remove_global::<Debugger>();
    }
    if cx.has_global::<DebugRevealer>() {
        cx.remove_global::<DebugRevealer>();
    }
}

pub(crate) fn can_debug(cx: &App) -> bool {
    cx.try_global::<Debugger>().is_some()
}

/// Starts `spawn` under the debugger. `None` when no debugger is installed.
pub(crate) fn debug(
    spawn: Spawn,
    checkout: Checkout,
    window: &mut Window,
    cx: &mut App,
) -> Option<DebugOutcome> {
    let launcher = cx
        .try_global::<Debugger>()
        .map(|debugger| debugger.0.clone())?;
    Some(launcher(spawn, checkout, window, cx))
}

/// Brings a debug session's tab forward, when the debug interface is installed.
pub(crate) fn reveal(id: SessionId, cx: &mut App) {
    if let Some(revealer) = cx
        .try_global::<DebugRevealer>()
        .map(|revealer| revealer.0.clone())
    {
        revealer(id, cx);
    }
}

/// Ends a debug session: asks the debuggee to end, and cuts the session
/// off when it has not within a few seconds (a program that ignores the
/// request, an adapter that hangs).
pub(crate) fn stop_debug(id: SessionId) {
    let Some(session) = services().dap().get(id) else {
        return;
    };
    if session.state() == SessionState::Starting {
        session.disconnect();
        return;
    }
    session.terminate();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        if !session.state().is_terminated() {
            session.disconnect();
        }
    });
}
