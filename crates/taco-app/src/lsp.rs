//! Language server hooks of the mediator. Filled in below the UI work; until then these are
//! the places the application calls.

use taco_ui::Cx;

use crate::app::App;

/// A language server running on this device.
pub struct LspHandle;

impl App {
    pub(crate) fn start_language_server(&mut self) {}

    pub(crate) fn lsp_did_open(&mut self, _cx: &mut Cx, _path: &str) {}

    pub(crate) fn lsp_did_close(&mut self, _path: &str) {}

    pub(crate) fn lsp_did_save(&mut self, _path: &str) {}

    pub(crate) fn poll_language_server(&mut self, _cx: &mut Cx) {}
}
