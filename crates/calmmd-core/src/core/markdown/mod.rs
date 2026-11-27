mod extensions;
pub mod marks;
mod parse;
mod render;
mod sourcemap;

pub use parse::parse_document;
pub use render::{highlight_code_block, render_html};
