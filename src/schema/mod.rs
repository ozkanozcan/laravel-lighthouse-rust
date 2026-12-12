//! Loading, checking and transforming the SDL schema.

pub mod directives;
pub mod document;
pub mod extensions;
pub(crate) mod input_defaults;
pub mod manipulate;
mod parser_checks;
pub mod source;

pub use document::{
    Directive, DirectiveDefinition, Document, FieldDef, HasDirectives, InputValueDef, Kind, Ty, TypeDef,
};
pub use manipulate::{Pagination, PaginationKind};
pub use source::load_schema_file;
