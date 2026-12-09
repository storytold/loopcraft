//! The one map from framework gestures to the engine's undo merge.

use craft::behavior::{EditEvents, GestureId};

/// The engine's merge key of gesture `id` on `what`: `"{what}#{id}"`.
#[allow(dead_code)] // P3(rack-mixer-w6): rm.A1
pub(crate) fn drag_key(what: &str, id: GestureId) -> String {
    let _ = (what, id);
    todo!("rm.A1")
}

/// The values and merge keys of an edit's events: `Begin`, `Update` and `Commit` carry the key,
/// `Set` none, and a `Cancel` carrying its `before` yields it with the same key so the engine pops
/// the step.
#[allow(dead_code)] // P3(rack-mixer-w6): rm.A1
pub(crate) fn steps<T: Clone>(events: &EditEvents<T>, what: &str) -> Vec<(T, Option<String>)> {
    let _ = (events, what);
    todo!("rm.A1")
}
