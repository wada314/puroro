//! Logical Rust module forest produced by the core generator.
//!
//! This is **not** a physical file layout. [`ModuleNode::items`] may contain
//! nested `mod` blocks (e.g. tiny private helpers); those stay inline forever.
//! Only [`ModuleNode::children`] are layout-eligible units that a later pass may
//! turn into `mod name;` + separate files, or inline as `mod name { … }`.
//!
//! Origins are non-exclusive: a package segment and a message may contribute to
//! the same Rust path. Nodes are merged by module name; item-level clashes are
//! left to `rustc`.

pub mod layout;

pub(crate) use layout::nested_root_alias;

use crate::case::to_snake_case;
use crate::descriptor::ProtoFqn;
use crate::error::{Error, Result};
use crate::rust_ident::try_escape_ident;
use ::proc_macro2::Ident;
use ::syn::{Attribute, Item};

/// One codegen invocation's logical module tree.
///
/// Always has a root: empty protobuf packages hang messages/enums there, and
/// crate/module inner attributes (`#![…]`) live on the root [`ModuleNode::inner_attrs`].
#[derive(Debug, Clone)]
pub struct ModuleForest {
    root: ModuleNode,
}

/// A layout-eligible module in the generated Rust namespace tree.
#[derive(Debug, Clone)]
pub struct ModuleNode {
    /// `None` for the forest root; `Some` for every nested module.
    name: Option<Ident>,
    /// Why this module exists. Multiple entries are allowed after merges.
    origins: Vec<ModuleOrigin>,
    /// Inner attributes (`#![…]`). On the forest root these become file attrs.
    inner_attrs: Vec<Attribute>,
    /// Items that belong directly in this module (may include private `mod`).
    items: Vec<Item>,
    /// Child modules that Layout may split into files.
    children: Vec<ModuleNode>,
}

/// Provenance of a generated module (diagnostic / layout hint — not exclusive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleOrigin {
    /// Synthetic root of the generated module forest.
    GeneratedRoot,
    /// One segment of a protobuf `package` (accumulated path, e.g. `example.v1`).
    PackageSegment { package: String },
    /// Message companion module (`FIELD_*`, nested types, oneofs).
    Message {
        /// Absolute protobuf FQN (e.g. `.example.Task`).
        proto_fqn: ProtoFqn,
    },
}

impl ModuleForest {
    /// Empty forest whose root is marked [`ModuleOrigin::GeneratedRoot`].
    pub fn new() -> Self {
        Self {
            root: ModuleNode {
                name: None,
                origins: vec![ModuleOrigin::GeneratedRoot],
                inner_attrs: Vec::new(),
                items: Vec::new(),
                children: Vec::new(),
            },
        }
    }

    pub fn root(&self) -> &ModuleNode {
        &self.root
    }

    pub fn root_mut(&mut self) -> &mut ModuleNode {
        &mut self.root
    }

    /// Walk / create package segment modules under the root.
    ///
    /// `package` is a dot-separated protobuf package; empty string returns the root.
    pub fn ensure_package(&mut self, package: &str) -> Result<&mut ModuleNode> {
        let mut node = &mut self.root;
        if package.is_empty() {
            return Ok(node);
        }

        let mut so_far = String::new();
        for segment in package.split('.') {
            if segment.is_empty() {
                continue;
            }
            if !so_far.is_empty() {
                so_far.push('.');
            }
            so_far.push_str(segment);
            let ident = try_escape_ident(segment).map_err(|reason| {
                Error::Codegen(format!(
                    "cannot use package segment `{segment}` in `{package}` as a Rust identifier: {reason}"
                ))
            })?;
            node = node.get_or_insert_child(ident);
            node.add_origin(ModuleOrigin::PackageSegment {
                package: so_far.clone(),
            });
        }
        Ok(node)
    }
}

impl Default for ModuleForest {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleNode {
    /// Create a named child module with no origins / items yet.
    pub fn new_child(name: Ident) -> Self {
        Self {
            name: Some(name),
            origins: Vec::new(),
            inner_attrs: Vec::new(),
            items: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn name(&self) -> Option<&Ident> {
        self.name.as_ref()
    }

    pub fn origins(&self) -> &[ModuleOrigin] {
        &self.origins
    }

    pub fn inner_attrs(&self) -> &[Attribute] {
        &self.inner_attrs
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn children(&self) -> &[ModuleNode] {
        &self.children
    }

    /// Record an origin unless an identical one is already present.
    pub fn add_origin(&mut self, origin: ModuleOrigin) {
        if !self.origins.contains(&origin) {
            self.origins.push(origin);
        }
    }

    /// Append inner attributes (`#![…]`) to this module.
    pub fn append_inner_attrs(&mut self, attrs: impl IntoIterator<Item = Attribute>) {
        self.inner_attrs.extend(attrs);
    }

    /// Append items to this module's item list.
    pub fn append_items(&mut self, items: impl IntoIterator<Item = Item>) {
        self.items.extend(items);
    }

    /// Get or create a layout-eligible child with the given Rust module name.
    ///
    /// If a child with the same ident already exists, that node is reused (origins
    /// and items from later contributors are merged into it by the caller).
    pub fn get_or_insert_child(&mut self, name: Ident) -> &mut ModuleNode {
        let key = name.to_string();
        if let Some(index) = self
            .children
            .iter()
            .position(|child| child.name.as_ref().is_some_and(|n| n == &*key))
        {
            return &mut self.children[index];
        }
        self.children.push(Self::new_child(name));
        self.children
            .last_mut()
            .expect("child just pushed must exist")
    }

    /// Find a direct child by Rust module name.
    pub fn get_child(&self, name: &str) -> Option<&ModuleNode> {
        self.children
            .iter()
            .find(|child| child.name.as_ref().is_some_and(|n| n == name))
    }

    pub fn get_child_mut(&mut self, name: &str) -> Option<&mut ModuleNode> {
        self.children
            .iter_mut()
            .find(|child| child.name.as_ref().is_some_and(|n| n == name))
    }
}

/// Convert a protobuf message/enum type name to a Rust module ident (snake_case).
///
/// This is a minimal converter for ASCII protobuf identifiers (`Task` → `task`,
/// `FooBar` → `foo_bar`). It is not a full unicode ident mapper. Returns
/// [`Error::Codegen`] when the snake_case result cannot be emitted as a Rust
/// identifier (e.g. `_`, `_2foo`, `Self`, `Super`, `Crate`).
pub fn type_name_to_module_ident(type_name: &str) -> Result<Ident> {
    // Snake_case can land on a Rust keyword (`Struct` → `struct`, `Match` →
    // `match`, …); escape those as raw idents so companion module paths compile.
    let snake = to_snake_case(type_name);
    try_escape_ident(&snake).map_err(|reason| {
        if snake == type_name {
            Error::Codegen(format!(
                "cannot use message name `{type_name}` as a Rust module identifier: {reason}"
            ))
        } else {
            Error::Codegen(format!(
                "cannot use message name `{type_name}` as a Rust module identifier (derived `{snake}`: {reason})"
            ))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::ProtoFqn;
    use ::quote::format_ident;
    use ::syn::parse_quote;

    #[test]
    fn ensure_package_builds_segments() {
        let mut forest = ModuleForest::new();
        forest.ensure_package("example.v1").unwrap();

        let example = forest.root().get_child("example").expect("example");
        assert!(example.origins().contains(&ModuleOrigin::PackageSegment {
            package: "example".into(),
        }));
        let v1 = example.get_child("v1").expect("v1");
        assert!(v1.origins().contains(&ModuleOrigin::PackageSegment {
            package: "example.v1".into(),
        }));
    }

    #[test]
    fn ensure_package_escapes_keywords_and_rejects_unusable_segments() {
        let mut forest = ModuleForest::new();
        forest.ensure_package("match.type").unwrap();
        let m = forest.root().get_child("r#match").expect("r#match");
        assert!(m.get_child("r#type").is_some());

        for bad in ["self", "super", "crate", "Self", "_", "bad-pkg", "a.self"] {
            assert!(
                forest.ensure_package(bad).is_err(),
                "expected error for `{bad}`"
            );
        }
    }

    #[test]
    fn merge_package_and_message_same_path() {
        let mut forest = ModuleForest::new();
        // package example.task
        forest.ensure_package("example.task").unwrap();
        // message Task in package example → also wants example::task
        let example = forest
            .root_mut()
            .get_or_insert_child(format_ident!("example"));
        example.add_origin(ModuleOrigin::PackageSegment {
            package: "example".into(),
        });
        let task = example.get_or_insert_child(format_ident!("task"));
        task.add_origin(ModuleOrigin::Message {
            proto_fqn: ProtoFqn::parse(".example.Task"),
        });
        task.append_items([parse_quote! { pub struct Task; }]);

        let task = forest
            .root()
            .get_child("example")
            .unwrap()
            .get_child("task")
            .unwrap();
        assert!(task.origins().contains(&ModuleOrigin::PackageSegment {
            package: "example.task".into(),
        }));
        assert!(task.origins().contains(&ModuleOrigin::Message {
            proto_fqn: ProtoFqn::parse(".example.Task"),
        }));
        assert!(!task.items().is_empty());
    }

    #[test]
    fn empty_package_is_root() {
        let mut forest = ModuleForest::new();
        let parent = forest.ensure_package("").unwrap();
        let file: ::syn::File = parse_quote! {
            #![allow(dead_code)]
        };
        parent.append_inner_attrs(file.attrs);
        assert!(forest.root().name().is_none());
        assert!(
            forest
                .root()
                .origins()
                .contains(&ModuleOrigin::GeneratedRoot)
        );
        assert!(!forest.root().inner_attrs().is_empty());
    }

    #[test]
    fn type_name_to_module_uses_snake_case() {
        assert_eq!(
            type_name_to_module_ident("Task").unwrap().to_string(),
            "task"
        );
        assert_eq!(
            type_name_to_module_ident("FooBar").unwrap().to_string(),
            "foo_bar"
        );
        // `Struct` → `struct` (keyword) → raw ident for the companion module.
        assert_eq!(
            type_name_to_module_ident("Struct").unwrap().to_string(),
            "r#struct"
        );
        assert_eq!(
            type_name_to_module_ident("Match").unwrap().to_string(),
            "r#match"
        );
        assert_eq!(
            type_name_to_module_ident("Type").unwrap().to_string(),
            "r#type"
        );
        for bad in ["_", "_2foo", "Self", "Super", "Crate"] {
            assert!(
                type_name_to_module_ident(bad).is_err(),
                "expected error for `{bad}`"
            );
        }
    }
}
