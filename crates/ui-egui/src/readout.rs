//! Spoken musical readouts of cursors and items.

/// The spoken place of a cursor at `tick`, in bars and beats (`beat` ticks to a beat, `bar` to a bar).
#[allow(dead_code)] // P3(controls-w5): cw.A5
pub fn beat_place(tick: u32, beat: u32, bar: u32) -> String {
    let _ = (tick, beat, bar);
    todo!("cw.A5")
}

/// The spoken place of an item at `tick`, `len` ticks long.
#[allow(dead_code)] // P3(controls-w5): cw.A5
pub fn place(tick: u32, len: u32, bar: u32) -> String {
    let _ = (tick, len, bar);
    todo!("cw.A5")
}
