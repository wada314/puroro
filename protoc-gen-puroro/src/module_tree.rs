//! Logical Rust module forest produced by the core generator.
//!
//! This is **not** a physical file layout. [`ModuleNode::items`] may contain
//! nested `mod` blocks (e.g. tiny private helpers); those stay inline forever.
//! Only [`ModuleNode::children`] are layout-eligible units that a later pass may
//! turn into `mod name;` + separate files, or inline as `mod name { … }`.
//!
//! Origins are non-exclusive only for compatible pairs: a package segment and a
//! message companion may contribute to the same Rust path, and multiple `.proto`
//! files in the same package merge into one [`ServiceStubContainer`](ModuleOrigin::ServiceStubContainer)
//! (`tonic` / `rpc`). Incompatible origins (for example, a stub container vs a
//! package segment or message companion, or duplicate leaf service stub modules)
//! are rejected with [`Error::Codegen`]. Other item-level clashes are left to
//! `rustc`.

pub mod layout;

pub(crate) use self::layout::nested_root_alias;

use crate::descriptor::ProtoFqn;
use crate::error::{Error, Result};
use crate::proto_ident::{IdentKind, ProtoIdent, RustIdentKind};
use ::proc_macro2::{Ident, Span};
use ::syn::{Attribute, Item, parse_quote};

/// Kind of generated gRPC service stub container (`pub mod tonic` / `pub mod rpc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServiceStubKind {
    /// Tonic client/server stubs under `pub mod tonic`.
    Tonic,
    /// Allocator-aware `puroro-rpc` stubs under `pub mod rpc`.
    Rpc,
}

impl ServiceStubKind {
    /// Rust parent module name inside the package module.
    pub const fn module_name(self) -> &'static str {
        match self {
            Self::Tonic => "tonic",
            Self::Rpc => "rpc",
        }
    }

    /// Generated-crate Cargo feature name gating this stub family.
    pub const fn feature_name(self) -> &'static str {
        match self {
            Self::Tonic => "tonic",
            Self::Rpc => "rpc",
        }
    }

    /// Human-readable stub backend label for diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tonic => "tonic",
            Self::Rpc => "puroro-rpc",
        }
    }
}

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
    /// Outer attributes (`#[cfg(…)]`, `#[doc = …]`) emitted before `pub mod`.
    outer_attrs: Vec<Attribute>,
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
    /// Container module (`pub mod tonic` / `pub mod rpc`) holding leaf service stubs.
    ServiceStubContainer {
        /// Stub backend family owning this container.
        kind: ServiceStubKind,
        /// Protobuf package (`""` for the generated crate root).
        package: String,
    },
    /// Leaf service stub module (`{service}_client` / `{service}_server`).
    ServiceStub {
        /// Stub backend family owning this leaf module.
        kind: ServiceStubKind,
        /// Absolute protobuf FQN (e.g. `.example.Greeter`).
        service_fqn: ProtoFqn,
        /// Source `.proto` file path.
        proto_file: String,
    },
}

impl ModuleOrigin {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::GeneratedRoot => "generated crate root".to_owned(),
            Self::PackageSegment { package } => format!("protobuf package `{package}`"),
            Self::Message { proto_fqn } => format!("message `{proto_fqn}` companion module"),
            Self::ServiceStubContainer { kind, package } => {
                let label = kind.label();
                let mod_name = kind.module_name();
                if package.is_empty() {
                    format!("{label} stub container (`pub mod {mod_name}`) at the crate root")
                } else {
                    format!("{label} stub container (`pub mod {mod_name}`) for package `{package}`")
                }
            }
            Self::ServiceStub {
                kind,
                service_fqn,
                proto_file,
            } => format!(
                "{} service `{service_fqn}` (from `{proto_file}`)",
                kind.label()
            ),
        }
    }
}

fn origins_compatible(existing: &ModuleOrigin, incoming: &ModuleOrigin) -> bool {
    match (existing, incoming) {
        (
            ModuleOrigin::PackageSegment { .. } | ModuleOrigin::Message { .. },
            ModuleOrigin::PackageSegment { .. } | ModuleOrigin::Message { .. },
        ) => true,
        (
            ModuleOrigin::ServiceStubContainer {
                kind: k1,
                package: p1,
            },
            ModuleOrigin::ServiceStubContainer {
                kind: k2,
                package: p2,
            },
        ) => k1 == k2 && p1 == p2,
        (ModuleOrigin::GeneratedRoot, ModuleOrigin::GeneratedRoot) => true,
        _ => false,
    }
}

fn check_origin_conflict(
    mod_name: &str,
    existing_origins: &[ModuleOrigin],
    incoming: &ModuleOrigin,
) -> Result<()> {
    for existing in existing_origins {
        if !origins_compatible(existing, incoming) {
            return Err(Error::Codegen(format!(
                "module name collision on `{mod_name}`: {} conflicts with {}",
                existing.describe(),
                incoming.describe()
            )));
        }
    }
    Ok(())
}

/// Verify that no node in `node`'s subtree holds incompatible origins or invalid stub nesting.
pub(crate) fn validate_subtree(node: &ModuleNode) -> Result<()> {
    let mod_name = node
        .name
        .as_ref()
        .map_or_else(|| "<root>".to_owned(), ToString::to_string);
    for (i, a) in node.origins.iter().enumerate() {
        for b in &node.origins[i + 1..] {
            if !origins_compatible(a, b) {
                return Err(Error::Codegen(format!(
                    "module name collision on `{mod_name}`: {} conflicts with {}",
                    a.describe(),
                    b.describe()
                )));
            }
        }
    }
    if let Some(container_kind) = node.service_stub_container_kind() {
        let expected_name = container_kind.module_name();
        if !node.name.as_ref().is_some_and(|n| n == expected_name) {
            return Err(Error::Codegen(format!(
                "{} stub container must be named `{expected_name}`, found `{mod_name}`",
                container_kind.label()
            )));
        }
        for child in &node.children {
            let child_name = child
                .name
                .as_ref()
                .map_or_else(|| "<unnamed>".to_owned(), ToString::to_string);
            let valid_child = !child.origins.is_empty()
                && child.origins.iter().all(|origin| {
                    matches!(
                        origin,
                        ModuleOrigin::ServiceStub { kind, .. } if *kind == container_kind
                    )
                });
            if !valid_child {
                return Err(Error::Codegen(format!(
                    "child `{child_name}` of `{expected_name}` stub container must be a {} service stub",
                    container_kind.label()
                )));
            }
        }
    } else {
        for child in &node.children {
            if let Some(stub_origin) = child
                .origins
                .iter()
                .find(|origin| matches!(origin, ModuleOrigin::ServiceStub { .. }))
            {
                return Err(Error::Codegen(format!(
                    "{} must be installed inside a matching service stub container, not `{mod_name}`",
                    stub_origin.describe()
                )));
            }
        }
    }
    for child in &node.children {
        validate_subtree(child)?;
    }
    Ok(())
}

impl ModuleForest {
    /// Empty forest whose root is marked [`ModuleOrigin::GeneratedRoot`].
    pub fn new() -> Self {
        Self {
            root: ModuleNode {
                name: None,
                origins: vec![ModuleOrigin::GeneratedRoot],
                outer_attrs: Vec::new(),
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
            let ident = ProtoIdent::new(IdentKind::PackageSegment, segment)
                .to_ident(RustIdentKind::Module)?;
            node = node.ensure_child_with_origin(
                ident,
                ModuleOrigin::PackageSegment {
                    package: so_far.clone(),
                },
            )?;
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
            outer_attrs: Vec::new(),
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

    pub fn outer_attrs(&self) -> &[Attribute] {
        &self.outer_attrs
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

    /// Return the [`ServiceStubKind`] if this node is a service stub container.
    pub fn service_stub_container_kind(&self) -> Option<ServiceStubKind> {
        self.origins.iter().find_map(|origin| match origin {
            ModuleOrigin::ServiceStubContainer { kind, .. } => Some(*kind),
            _ => None,
        })
    }

    /// Record an origin unless an identical one is already present.
    pub fn add_origin(&mut self, origin: ModuleOrigin) {
        if !self.origins.contains(&origin) {
            self.origins.push(origin);
        }
    }

    /// Append outer attributes (`#[…]`) emitted before this module definition.
    ///
    /// Callers must pass only [`::syn::AttrStyle::Outer`] attributes; inner
    /// attributes belong in [`Self::append_inner_attrs`].
    pub fn append_outer_attrs(&mut self, attrs: impl IntoIterator<Item = Attribute>) {
        self.outer_attrs.extend(attrs);
    }

    /// Append inner attributes (`#![…]`) to this module.
    ///
    /// Callers must pass only [`::syn::AttrStyle::Inner`] attributes; outer
    /// attributes belong in [`Self::append_outer_attrs`].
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

    /// Get or create a child module and verify `origin` is compatible with any existing origins.
    pub fn ensure_child_with_origin(
        &mut self,
        name: Ident,
        origin: ModuleOrigin,
    ) -> Result<&mut ModuleNode> {
        let key = name.to_string();
        if let Some(index) = self
            .children
            .iter()
            .position(|child| child.name.as_ref().is_some_and(|n| n == &*key))
        {
            check_origin_conflict(&key, self.children[index].origins(), &origin)?;
            let child = &mut self.children[index];
            child.add_origin(origin);
            return Ok(child);
        }
        let mut child = Self::new_child(name);
        child.add_origin(origin);
        self.children.push(child);
        Ok(self
            .children
            .last_mut()
            .expect("child just pushed must exist"))
    }

    /// Get or create the `cfg`-gated `tonic` or `rpc` service stub container module.
    ///
    /// Reuses an existing container of the same `kind` and `package` without
    /// duplicating its `#[cfg(feature = "...")]` attribute, and returns
    /// [`Error::Codegen`] if an untagged module, package segment, message
    /// companion, or other incompatible module already occupies that name.
    pub fn ensure_service_stub_container(
        &mut self,
        kind: ServiceStubKind,
        package: &str,
    ) -> Result<&mut ModuleNode> {
        self.ensure_service_stub_container_with_feature(kind, package, kind.feature_name())
    }

    /// Get or create the `cfg`-gated `tonic` or `rpc` service stub container module
    /// using an explicit Cargo feature name (e.g. `"rpc"` or `"rpc-h2"`).
    ///
    /// Reuses an existing container of the same `kind`, `package`, and `feature`
    /// without duplicating its `#[cfg(feature = "...")]` attribute. Returns
    /// [`Error::internal`] if an existing container of the same `kind` and `package`
    /// was created with a different feature gate, and [`Error::Codegen`] if an
    /// untagged module, package segment, message companion, or other incompatible
    /// module already occupies that name.
    pub fn ensure_service_stub_container_with_feature(
        &mut self,
        kind: ServiceStubKind,
        package: &str,
        feature: &str,
    ) -> Result<&mut ModuleNode> {
        let mod_name = kind.module_name();
        let expected_cfg: Attribute = parse_quote!(#[cfg(feature = #feature)]);
        let origin = ModuleOrigin::ServiceStubContainer {
            kind,
            package: package.to_owned(),
        };
        if let Some(index) = self
            .children
            .iter()
            .position(|child| child.name.as_ref().is_some_and(|n| n == mod_name))
        {
            let existing = &self.children[index];
            if existing.origins().is_empty() {
                return Err(Error::Codegen(format!(
                    "module name collision on `{mod_name}`: existing module `{mod_name}` conflicts with {}",
                    origin.describe()
                )));
            }
            check_origin_conflict(mod_name, existing.origins(), &origin)?;
            let existing_cfgs: Vec<_> = existing
                .outer_attrs()
                .iter()
                .filter(|attr| attr.path().is_ident("cfg"))
                .collect();
            if existing_cfgs.as_slice() != [&expected_cfg] {
                return Err(Error::internal(format!(
                    "service stub container `{mod_name}` for package `{package}` already exists \
                     with a different `#[cfg(feature = ...)]` than `{feature}`"
                )));
            }
            let child = &mut self.children[index];
            child.add_origin(origin);
            return Ok(child);
        }
        let mut child = Self::new_child(Ident::new(mod_name, Span::call_site()));
        child.append_outer_attrs([expected_cfg]);
        child.add_origin(origin);
        self.children.push(child);
        Ok(self
            .children
            .last_mut()
            .expect("child just pushed must exist"))
    }

    /// Install a leaf service stub module (`{service}_client` / `{service}_server`).
    ///
    /// Requires `origin` to be [`ModuleOrigin::ServiceStub`] matching `self`'s
    /// [`ServiceStubKind`]. Leaf stub modules never merge: any pre-existing
    /// child with the same Rust module name returns [`Error::Codegen`].
    pub fn install_service_stub(
        &mut self,
        name: Ident,
        origin: ModuleOrigin,
        outer_attrs: impl IntoIterator<Item = Attribute>,
        inner_attrs: impl IntoIterator<Item = Attribute>,
        items: impl IntoIterator<Item = Item>,
    ) -> Result<&mut ModuleNode> {
        let ModuleOrigin::ServiceStub { kind, .. } = &origin else {
            return Err(Error::Codegen(format!(
                "cannot install `{name}` as a service stub: expected `ModuleOrigin::ServiceStub`, got {}",
                origin.describe()
            )));
        };
        if self.service_stub_container_kind() != Some(*kind) {
            let parent_name = self
                .name
                .as_ref()
                .map_or_else(|| "<root>".to_owned(), ToString::to_string);
            return Err(Error::Codegen(format!(
                "cannot install {} on `{parent_name}`: parent must be a `{}` service stub container",
                origin.describe(),
                kind.module_name()
            )));
        }
        let key = name.to_string();
        if let Some(existing) = self
            .children
            .iter()
            .find(|child| child.name.as_ref().is_some_and(|n| n == &*key))
        {
            check_origin_conflict(&key, existing.origins(), &origin)?;
            return Err(Error::Codegen(format!(
                "module name collision on `{key}`: existing module `{key}` conflicts with {}",
                origin.describe()
            )));
        }
        let mut child = Self::new_child(name);
        child.add_origin(origin);
        child.append_outer_attrs(outer_attrs);
        child.append_inner_attrs(inner_attrs);
        child.append_items(items);
        self.children.push(child);
        Ok(self
            .children
            .last_mut()
            .expect("child just pushed must exist"))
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
/// [`crate::error::Error::Codegen`] when the snake_case result cannot be emitted
/// as a Rust identifier (e.g. `_`, `_2foo`, `Self`, `Super`, `Crate`).
pub fn type_name_to_module_ident(type_name: &ProtoIdent) -> Result<Ident> {
    // Snake_case can land on a Rust keyword (`Struct` → `struct`, `Match` →
    // `match`, …); `ProtoIdent` escapes those as raw idents so companion module
    // paths compile.
    type_name.to_ident(RustIdentKind::Module)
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
        let msg = |name: &str| ProtoIdent::new(IdentKind::Message, name);
        assert_eq!(
            type_name_to_module_ident(&msg("Task")).unwrap().to_string(),
            "task"
        );
        assert_eq!(
            type_name_to_module_ident(&msg("FooBar"))
                .unwrap()
                .to_string(),
            "foo_bar"
        );
        // `Struct` → `struct` (keyword) → raw ident for the companion module.
        assert_eq!(
            type_name_to_module_ident(&msg("Struct"))
                .unwrap()
                .to_string(),
            "r#struct"
        );
        assert_eq!(
            type_name_to_module_ident(&msg("Match"))
                .unwrap()
                .to_string(),
            "r#match"
        );
        assert_eq!(
            type_name_to_module_ident(&msg("Type")).unwrap().to_string(),
            "r#type"
        );
        for bad in ["_", "_2foo", "Self", "Super", "Crate"] {
            assert!(
                type_name_to_module_ident(&msg(bad)).is_err(),
                "expected error for `{bad}`"
            );
        }
    }

    #[test]
    fn service_stub_container_merges_across_calls_without_duplicating_cfg() {
        for kind in [ServiceStubKind::Tonic, ServiceStubKind::Rpc] {
            let mut forest = ModuleForest::new();
            let pkg = forest.ensure_package("example").unwrap();
            let first = pkg.ensure_service_stub_container(kind, "example").unwrap();
            first
                .install_service_stub(
                    format_ident!("alpha_server"),
                    ModuleOrigin::ServiceStub {
                        kind,
                        service_fqn: ProtoFqn::parse(".example.Alpha"),
                        proto_file: "alpha.proto".into(),
                    },
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )
                .unwrap();

            let second = pkg.ensure_service_stub_container(kind, "example").unwrap();
            second
                .install_service_stub(
                    format_ident!("beta_server"),
                    ModuleOrigin::ServiceStub {
                        kind,
                        service_fqn: ProtoFqn::parse(".example.Beta"),
                        proto_file: "beta.proto".into(),
                    },
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )
                .unwrap();

            let container = pkg.get_child(kind.module_name()).expect("stub container");
            assert_eq!(container.outer_attrs().len(), 1);
            assert_eq!(container.origins().len(), 1);
            assert_eq!(container.children().len(), 2);
            assert_eq!(container.service_stub_container_kind(), Some(kind));
        }
    }

    #[test]
    fn service_stub_container_collides_with_package_segment_in_both_orders() {
        for kind in [ServiceStubKind::Tonic, ServiceStubKind::Rpc] {
            let mod_name = kind.module_name();
            for package in ["", "foo"] {
                let subpkg = if package.is_empty() {
                    mod_name.to_owned()
                } else {
                    format!("{package}.{mod_name}")
                };

                // Subpackage first, then stub container.
                let mut forest = ModuleForest::new();
                forest.ensure_package(&subpkg).unwrap();
                let parent = forest.ensure_package(package).unwrap();
                let err = parent
                    .ensure_service_stub_container(kind, package)
                    .unwrap_err();
                let msg = err.to_string();
                assert!(msg.contains(mod_name), "missing module name: {msg}");
                assert!(msg.contains(&subpkg), "missing package: {msg}");
                assert!(msg.contains(kind.label()), "missing stub label: {msg}");

                // Stub container first, then subpackage.
                let mut forest = ModuleForest::new();
                let parent = forest.ensure_package(package).unwrap();
                parent.ensure_service_stub_container(kind, package).unwrap();
                let err = forest.ensure_package(&subpkg).unwrap_err();
                let msg = err.to_string();
                assert!(msg.contains(mod_name), "missing module name: {msg}");
                assert!(msg.contains(&subpkg), "missing package: {msg}");
                assert!(msg.contains(kind.label()), "missing stub label: {msg}");
            }
        }
    }

    #[test]
    fn service_stub_container_collides_with_message_companion_in_both_orders() {
        for kind in [ServiceStubKind::Tonic, ServiceStubKind::Rpc] {
            let mod_name = kind.module_name();
            let msg_type = if mod_name == "tonic" { "Tonic" } else { "Rpc" };
            for package in ["", "foo"] {
                let msg_fqn = ProtoFqn::from_package_path(package, &[msg_type]);
                let msg_origin = ModuleOrigin::Message {
                    proto_fqn: msg_fqn.clone(),
                };

                // Message companion first, then stub container.
                let mut forest = ModuleForest::new();
                let parent = forest.ensure_package(package).unwrap();
                parent
                    .ensure_child_with_origin(format_ident!("{mod_name}"), msg_origin.clone())
                    .unwrap();
                let err = parent
                    .ensure_service_stub_container(kind, package)
                    .unwrap_err();
                let msg = err.to_string();
                assert!(msg.contains(mod_name), "missing module name: {msg}");
                assert!(
                    msg.contains(&msg_fqn.to_string()),
                    "missing message fqn: {msg}"
                );
                assert!(msg.contains(kind.label()), "missing stub label: {msg}");

                // Stub container first, then message companion.
                let mut forest = ModuleForest::new();
                let parent = forest.ensure_package(package).unwrap();
                parent.ensure_service_stub_container(kind, package).unwrap();
                let err = parent
                    .ensure_child_with_origin(format_ident!("{mod_name}"), msg_origin)
                    .unwrap_err();
                let msg = err.to_string();
                assert!(msg.contains(mod_name), "missing module name: {msg}");
                assert!(
                    msg.contains(&msg_fqn.to_string()),
                    "missing message fqn: {msg}"
                );
                assert!(msg.contains(kind.label()), "missing stub label: {msg}");
            }
        }
    }

    #[test]
    fn duplicate_leaf_service_stub_is_rejected() {
        for kind in [ServiceStubKind::Tonic, ServiceStubKind::Rpc] {
            let mut forest = ModuleForest::new();
            let pkg = forest.ensure_package("example").unwrap();
            let container = pkg.ensure_service_stub_container(kind, "example").unwrap();
            container
                .install_service_stub(
                    format_ident!("foo_bar_server"),
                    ModuleOrigin::ServiceStub {
                        kind,
                        service_fqn: ProtoFqn::parse(".example.FooBar"),
                        proto_file: "a.proto".into(),
                    },
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )
                .unwrap();

            let err = container
                .install_service_stub(
                    format_ident!("foo_bar_server"),
                    ModuleOrigin::ServiceStub {
                        kind,
                        service_fqn: ProtoFqn::parse(".example.foo_bar"),
                        proto_file: "b.proto".into(),
                    },
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )
                .unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("foo_bar_server"), "missing leaf mod: {msg}");
            assert!(msg.contains(".example.FooBar"), "missing first fqn: {msg}");
            assert!(
                msg.contains(".example.foo_bar"),
                "missing second fqn: {msg}"
            );
            assert!(msg.contains("a.proto"), "missing first file: {msg}");
            assert!(msg.contains("b.proto"), "missing second file: {msg}");

            // Identical origin (e.g. same service name & file) must also be rejected.
            let dup_err = container
                .install_service_stub(
                    format_ident!("foo_bar_server"),
                    ModuleOrigin::ServiceStub {
                        kind,
                        service_fqn: ProtoFqn::parse(".example.FooBar"),
                        proto_file: "a.proto".into(),
                    },
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )
                .unwrap_err();
            assert!(dup_err.to_string().contains("foo_bar_server"));
        }
    }

    #[test]
    fn service_stub_container_rejects_untagged_and_mismatched_package() {
        for kind in [ServiceStubKind::Tonic, ServiceStubKind::Rpc] {
            let mod_name = kind.module_name();

            // Pre-existing untagged child created via get_or_insert_child must not be hijacked.
            let mut forest = ModuleForest::new();
            let pkg = forest.ensure_package("example").unwrap();
            let untagged = pkg.get_or_insert_child(format_ident!("{mod_name}"));
            untagged.append_items([parse_quote! { pub struct Existing; }]);
            let err = pkg
                .ensure_service_stub_container(kind, "example")
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(mod_name) && err.contains("existing module"),
                "{err}"
            );

            // Merging containers for different package names must fail.
            let mut forest = ModuleForest::new();
            let pkg = forest.ensure_package("alpha").unwrap();
            pkg.ensure_service_stub_container(kind, "alpha").unwrap();
            let err = pkg
                .ensure_service_stub_container(kind, "beta")
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("alpha") && err.contains("beta") && err.contains(mod_name),
                "{err}"
            );
        }
    }

    #[test]
    fn install_service_stub_validates_origin_and_parent() {
        let mut forest = ModuleForest::new();
        let pkg = forest.ensure_package("example").unwrap();

        // Non-ServiceStub origin rejected.
        let err = pkg
            .install_service_stub(
                format_ident!("bad_stub"),
                ModuleOrigin::Message {
                    proto_fqn: ProtoFqn::parse(".example.BadStub"),
                },
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("expected `ModuleOrigin::ServiceStub`"),
            "{err}"
        );

        // Installing directly on a package node (not a container) rejected.
        let err = pkg
            .install_service_stub(
                format_ident!("alpha_server"),
                ModuleOrigin::ServiceStub {
                    kind: ServiceStubKind::Tonic,
                    service_fqn: ProtoFqn::parse(".example.Alpha"),
                    proto_file: "alpha.proto".into(),
                },
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("service stub container") && err.contains("example"),
            "{err}"
        );

        // Installing an Rpc leaf inside a Tonic container rejected.
        let tonic_container = pkg
            .ensure_service_stub_container(ServiceStubKind::Tonic, "example")
            .unwrap();
        let err = tonic_container
            .install_service_stub(
                format_ident!("alpha_server"),
                ModuleOrigin::ServiceStub {
                    kind: ServiceStubKind::Rpc,
                    service_fqn: ProtoFqn::parse(".example.Alpha"),
                    proto_file: "alpha.proto".into(),
                },
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("service stub container") && err.contains("`rpc`"),
            "{err}"
        );
    }

    #[test]
    fn service_stub_container_with_feature_merges_and_rejects_mismatch() {
        let mut forest = ModuleForest::new();
        let pkg = forest.ensure_package("example").unwrap();
        let first = pkg
            .ensure_service_stub_container_with_feature(ServiceStubKind::Rpc, "example", "rpc-h2")
            .unwrap();
        first
            .install_service_stub(
                format_ident!("alpha_client"),
                ModuleOrigin::ServiceStub {
                    kind: ServiceStubKind::Rpc,
                    service_fqn: ProtoFqn::parse(".example.Alpha"),
                    proto_file: "alpha.proto".into(),
                },
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
            .unwrap();

        // Reusing with the same explicit feature succeeds without duplicating #[cfg].
        let second = pkg
            .ensure_service_stub_container_with_feature(ServiceStubKind::Rpc, "example", "rpc-h2")
            .unwrap();
        second
            .install_service_stub(
                format_ident!("beta_client"),
                ModuleOrigin::ServiceStub {
                    kind: ServiceStubKind::Rpc,
                    service_fqn: ProtoFqn::parse(".example.Beta"),
                    proto_file: "beta.proto".into(),
                },
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
            .unwrap();

        let container = pkg.get_child("rpc").expect("rpc container");
        assert_eq!(container.outer_attrs().len(), 1);
        assert!(
            container
                .outer_attrs()
                .contains(&parse_quote!(#[cfg(feature = "rpc-h2")]))
        );
        assert_eq!(container.children().len(), 2);

        // Reusing with a different feature gate returns an internal error.
        let err = pkg
            .ensure_service_stub_container_with_feature(ServiceStubKind::Rpc, "example", "rpc")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("rpc") && err.contains("example") && err.contains("different"),
            "{err}"
        );
    }
}
