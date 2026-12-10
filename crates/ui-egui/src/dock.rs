//! The workspace panels and floating groups, through the framework dock.

use craft::behavior::dock::Workspace;
use craft::ui::contract::BodyCx;
use craft::ui::docking::DockPanels;
use egui::Ui;

use crate::Panel;

/// Where the panels sit: the framework workspace over the app's panels.
#[derive(Default)]
#[allow(dead_code)] // P3(shell-w8): sh.A10
pub(crate) struct Desk {
    workspace: Workspace<Panel>,
}

#[allow(dead_code)] // P3(shell-w8): sh.A10
impl Desk {
    /// The desk of a saved view: the panels open and the windows floating in it.
    pub(crate) fn from_view(view: &loopcraft_engine::View) -> Desk {
        let _ = view;
        todo!("sh.A10")
    }

    /// Shows the dock: the panels, the floating windows (read from and written back to
    /// `view.floating`), front-window Escape and the closing of unfocused editors.
    pub(crate) fn show(app: &mut crate::LoopcraftApp, ui: &mut Ui) {
        let _ = (app, ui);
        todo!("sh.A10")
    }

    /// Whether `panel` is open, docked or floating.
    pub(crate) fn is_open(&self, panel: Panel) -> bool {
        let _ = panel;
        todo!("sh.A10")
    }

    /// Whether `panel` floats in a window of its own.
    pub(crate) fn is_floating(&self, panel: Panel) -> bool {
        let _ = panel;
        todo!("sh.A10")
    }

    /// The floating window in front, from the dock's floating windows front to back.
    pub(crate) fn front(&self) -> Option<Panel> {
        todo!("sh.A10")
    }

    /// Opens `panel` as a window, in front.
    pub(crate) fn show_window(&mut self, panel: Panel) {
        let _ = panel;
        todo!("sh.A10")
    }
}

/// What one pass of the dock holds: the app, because a panel body needs it.
#[allow(dead_code)] // P3(shell-w8): sh.A10
pub(crate) struct Pass<'a> {
    pub(crate) app: &'a mut crate::LoopcraftApp,
}

impl DockPanels<Panel> for Pass<'_> {
    fn body(&mut self, panel: &Panel, ui: &mut Ui, cx: &mut BodyCx<'_>) {
        let _ = (panel, ui, cx);
        todo!("sh.A10")
    }
}

impl DockPanels<Panel> for Desk {
    fn body(&mut self, panel: &Panel, ui: &mut Ui, cx: &mut BodyCx<'_>) {
        let _ = (panel, ui, cx);
        todo!("sh.A10")
    }
}
