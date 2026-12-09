//! The browser's keyed projection over the shown nodes, rebuilt each pass.

use std::collections::HashMap;

use craft::behavior::{DisplayOrder, ItemSource};

use super::Browser;
use crate::LoopcraftApp;

/// A folder entry: name, path and kind ("folder", "audio", "midi", "soundfont" or "project").
pub(crate) type Entry = (String, String, String);

/// The browser's tabs: All, Project, Plugins, Files and Favourites.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) enum Tab {
    #[default]
    All,
    Project,
    Plugins,
    Files,
    Favorites,
}

impl Tab {
    /// Every tab, in the order the tab row shows them.
    #[allow(dead_code)] // P3(browser-w4): br.A6
    pub const ALL: [Tab; 5] = [Tab::All, Tab::Project, Tab::Plugins, Tab::Files, Tab::Favorites];
}

/// What a row is. Variants are the writer's (chosen in stage app; browser-w4 confirms).
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) enum Kind {}

/// A row of the tree. Fields are the writer's (chosen in stage app; browser-w4 confirms).
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) struct Node {}

/// What a row does when it is used. Variants are the writer's (chosen in stage app; browser-w4 confirms).
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) enum Act {}

/// The rows of the tree, top to bottom, as this pass shows them.
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) struct Tree {
    nodes: Vec<Node>,
}

/// The folders on disk that are open, by path, with what was listed in each.
#[derive(Default)]
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) struct Listing {
    dirs: HashMap<String, Vec<Entry>>,
}

/// The files one search found. The walk through the folders is made once, when the query or the
/// folders change, never per pass.
#[derive(Clone, Default)]
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) struct Found {
    query: String,
    roots: Vec<String>,
    files: Vec<Entry>,
    truncated: bool,
}

/// The tree of this pass, built from the app and the browser's state.
#[allow(dead_code)] // P3(browser-w4): br.A6
pub(crate) fn build(app: &LoopcraftApp, browser: &Browser) -> Tree {
    let _ = (app, browser);
    todo!("br.A6")
}

impl DisplayOrder<String> for Tree {
    fn len(&self) -> usize {
        todo!("br.A6")
    }

    fn key(&self, at: usize) -> String {
        let _ = at;
        todo!("br.A6")
    }
}

impl ItemSource<String> for Tree {}
