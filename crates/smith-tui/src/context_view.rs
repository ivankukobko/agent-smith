//! The `/context` page in the viewer: the text the core makes (shared with editors).

use smith_core::ContextBreakdown;

use crate::viewer::Viewer;

pub(crate) fn page(b: &ContextBreakdown, all: bool) -> Viewer {
    Viewer::new("Context").text(&smith_core::context_report(b, all))
}
