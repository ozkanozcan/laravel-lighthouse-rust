//! Validate information that map-based owned schema nodes cannot retain.
use std::collections::HashSet;

use crate::engine::Positioned;
use crate::engine::parser::types::{
    ConstDirective, FieldDefinition, InputValueDefinition, ServiceDocument, TypeKind, TypeSystemDefinition,
};

use crate::SchemaError;

pub(super) fn validate(document: &ServiceDocument) -> Result<(), SchemaError> {
    for definition in &document.definitions {
        match definition {
            TypeSystemDefinition::Schema(schema) => {
                if !schema.node.directives.is_empty() {
                    return Err(SchemaError::definition(
                        "Schema-definition annotations are not supported; they cannot be discarded as inert metadata.",
                    ));
                }
            }
            TypeSystemDefinition::Directive(definition) => {
                for argument in &definition.node.arguments {
                    input(&argument.node)?;
                }
            }
            TypeSystemDefinition::Type(ty) => {
                directives(&ty.node.directives)?;
                match &ty.node.kind {
                    TypeKind::Object(object) => fields(&object.fields)?,
                    TypeKind::Interface(interface) => fields(&interface.fields)?,
                    TypeKind::Enum(enumeration) => {
                        for value in &enumeration.values {
                            directives(&value.node.directives)?;
                        }
                    }
                    TypeKind::InputObject(object) => {
                        for field in &object.fields {
                            input(&field.node)?;
                        }
                    }
                    TypeKind::Scalar | TypeKind::Union(_) => {}
                }
            }
        }
    }
    Ok(())
}

fn fields(fields: &[Positioned<FieldDefinition>]) -> Result<(), SchemaError> {
    for field in fields {
        directives(&field.node.directives)?;
        for argument in &field.node.arguments {
            input(&argument.node)?;
        }
    }
    Ok(())
}

fn input(input: &InputValueDefinition) -> Result<(), SchemaError> {
    directives(&input.directives)
}

fn directives(directives: &[Positioned<ConstDirective>]) -> Result<(), SchemaError> {
    for directive in directives {
        let mut names = HashSet::new();
        for (name, _) in &directive.node.arguments {
            if !names.insert(name.node.as_str()) {
                return Err(SchemaError::definition(format!(
                    "Duplicate argument [{}] on @{}.",
                    name.node, directive.node.name.node
                )));
            }
        }
    }
    Ok(())
}
