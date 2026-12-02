//! Arguments of `search`.

use clap::{
    Args,
    ValueEnum,
};
use context_api::types::{
    LabelWidth,
    SearchView,
};

use super::OutArgs;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ViewArg {
    /// Outcome only.
    #[default]
    Summary,
    /// The search path: coverage, span, start and end paths.
    Path,
    /// Direct parents of the matched vertex.
    Parents,
}

impl From<ViewArg> for SearchView {
    fn from(view: ViewArg) -> Self {
        match view {
            ViewArg::Summary => SearchView::Summary,
            ViewArg::Path => SearchView::Path,
            ViewArg::Parents => SearchView::Parents,
        }
    }
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Graph name in the store, or a path ending in .ctx.
    pub graph: String,
    /// The text to search.
    #[arg(allow_hyphen_values = true)]
    pub query: String,
    /// What to report.
    #[arg(long, value_enum, default_value = "summary")]
    pub view: ViewArg,
    /// Maximum number of parents.
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// Maximum label length: chars, or `full` for the whole text
    /// (default 80).
    #[arg(long, value_name = "N|full")]
    pub label_width: Option<LabelWidth>,
    /// Exit 1 when the query is not (fully) found.
    #[arg(long)]
    pub fail_if_missing: bool,
    #[command(flatten)]
    pub out: OutArgs,
}
