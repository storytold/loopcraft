//! The app's own icon set: one SVG document per glyph, registered with the framework before the
//! first pass.

use craft::behavior::{IconId, PaintedCursor};
use loopcraft_engine::views::Tool;

/// The app's glyphs: the production glyphs plus the six browser tree glyphs.
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // P3(controls-w5): cw.A2
pub enum Icon {
    Play,
    Stop,
    Record,
    Playlist,
    PianoRoll,
    Rack,
    Mixer,
    Browser,
    Plus,
    Left,
    Right,
    Metronome,
    Undo,
    Redo,
    Panic,
    Draw,
    Paint,
    Delete,
    Mute,
    Slice,
    Select,
    Follow,
    Keyboard,
    StepEdit,
    Cut,
    Mic,
    Help,
    Save,
    Export,
    Info,
    Hourglass,
    Stopwatch,
    Blend,
    Loop,
    Magnet,
    Settings,
    Wave,
    File,
    Speaker,
    Folder,
    Plug,
    Up,
    Down,
    Star,
    Search,
    Pattern,
    Channel,
    Generator,
    Effect,
    History,
    Audio,
}

#[allow(dead_code)] // P3(controls-w5): cw.A2
impl Icon {
    /// The id the framework knows this glyph by.
    pub fn id(self) -> IconId {
        let _ = self;
        todo!("cw.A2")
    }
}

/// Registers the app's glyphs with the framework, before the first pass.
#[allow(dead_code)] // P3(controls-w5): cw.A2
pub fn register() {
    todo!("cw.A2")
}

/// The glyph of an editor's tool.
#[allow(dead_code)] // P3(controls-w5): cw.A2
pub fn tool_icon(tool: Tool) -> Icon {
    let _ = tool;
    todo!("cw.A2")
}

/// The cursor of an editor's tool, with its hotspot.
#[allow(dead_code)] // P3(controls-w5): cw.A2
pub fn tool_cursor(tool: Tool) -> PaintedCursor {
    let _ = tool;
    todo!("cw.A2")
}
