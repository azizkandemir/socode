//! Debugging over the Debug Adapter Protocol: the client that talks to an
//! adapter process, the session that models one debuggee, the breakpoint
//! store and the manager that owns the app's sessions. Headless; the debug
//! pane and the agents' tools are both callers of `Manager` and `Session`.
pub mod adapter;
pub mod breakpoints;
pub mod client;
mod delve;
mod js_debug;
mod json;
mod manager;
mod session;
mod types;

/// The scripted adapter the tests of this module and of its callers use.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod fake;
#[cfg(test)]
mod real_other_tests;
#[cfg(test)]
mod real_tests;
#[cfg(test)]
mod session_tests;

pub use adapter::{
    attach_to_process, debugs, derive, Adapter, Console, DebugRequest, LaunchOptions, RequestKind,
    DEBUGGABLE,
};
pub use breakpoints::{
    Breakpoint, BreakpointChange, BreakpointStatus, BreakpointStore, ExceptionFilters,
};
pub use js_debug::find as find_js_debug;
pub use json::{
    evaluation_to_json, evaluation_to_json_at_epoch, json_preview_availability, looks_truncated,
    JsonAvailability, JsonRepresentation,
};
pub use manager::{Manager, ManagerEvent};
pub use session::{Refresh, Session, SessionEvent, SessionId, TerminalRequest};
pub use types::{
    Actor, DapError, EvaluateContext, Evaluation, Frame, FrameLocals, Output, OutputCategory, Page,
    PresentationHint, Scope, SessionState, StepKind, Stop, Thread, Variable,
};
