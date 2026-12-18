//! FileSet-wide transitive `LEGACY_REQUIRED` reachability analysis.

use crate::descriptor::ProtoFqn;
use crate::resolved::{FieldOccurrence, FileSet, Message, TypeRef};
use ::std::collections::{HashMap, HashSet, VecDeque};

/// Per-message `MAY_HAVE_REQUIRED` summary for a [`FileSet`].
#[derive(Debug, Default)]
pub struct RequiredFieldsPlan {
    may_have_required: HashSet<ProtoFqn>,
}

impl RequiredFieldsPlan {
    /// Whether `message` or any transitively nested message reachable from it
    /// declares a `LEGACY_REQUIRED` (`required`) field.
    pub fn may_have_required(&self, message: &Message<'_>) -> bool {
        self.may_have_required.contains(message.fqn())
    }
}

/// Compute transitive `LEGACY_REQUIRED` reachability across every message in `file_set`.
///
/// Seeds with messages that declare any direct `is_legacy_required()` field,
/// then propagates backward along `parent -> child` message references (singular,
/// oneof, repeated, and map value edges) using BFS so cyclic schemas terminate.
pub fn plan_may_have_required(file_set: &FileSet<'_>) -> RequiredFieldsPlan {
    let messages = collect_messages(file_set);
    let n = messages.len();
    let mut index_by_fqn = HashMap::with_capacity(n);
    for (i, msg) in messages.iter().enumerate() {
        index_by_fqn.insert(msg.fqn(), i);
    }

    let mut parents = vec![Vec::new(); n];
    let mut marked = vec![false; n];
    let mut queue = VecDeque::new();

    for (parent_idx, msg) in messages.iter().enumerate() {
        for field in msg.fields() {
            if field.is_legacy_required() && !marked[parent_idx] {
                marked[parent_idx] = true;
                queue.push_back(parent_idx);
            }
            let child_msg = match (field.occurrence(), field.type_ref()) {
                (FieldOccurrence::Map, TypeRef::Message(entry)) if entry.is_map_entry() => entry
                    .fields()
                    .find(|f| f.number() == 2)
                    .and_then(|val| val.type_ref().as_message())
                    .filter(|child| !child.is_map_entry()),
                (
                    FieldOccurrence::Singular(_) | FieldOccurrence::Repeated(_),
                    TypeRef::Message(child),
                ) if !child.is_map_entry() => Some(*child),
                _ => None,
            };
            if let Some(child) = child_msg
                && let Some(&child_idx) = index_by_fqn.get(child.fqn())
            {
                parents[child_idx].push(parent_idx);
            }
        }
    }

    while let Some(idx) = queue.pop_front() {
        for &parent_idx in &parents[idx] {
            if !marked[parent_idx] {
                marked[parent_idx] = true;
                queue.push_back(parent_idx);
            }
        }
    }

    let may_have_required = messages
        .into_iter()
        .enumerate()
        .filter(|&(i, _)| marked[i])
        .map(|(_, m)| m.fqn().clone())
        .collect();

    RequiredFieldsPlan { may_have_required }
}

fn collect_messages<'a>(file_set: &FileSet<'a>) -> Vec<&'a Message<'a>> {
    let mut out = Vec::new();
    fn walk<'a>(m: &'a Message<'a>, out: &mut Vec<&'a Message<'a>>) {
        if !m.is_map_entry() {
            out.push(m);
        }
        for nested in m.nested_messages() {
            walk(nested, out);
        }
    }
    for file in file_set.files() {
        for m in file.messages() {
            walk(m, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::test_helpers as desc;
    use crate::descriptor::{
        Comments, FieldDesc, FieldLabel, FieldType, MessageDesc, OneofDesc, ProtoFile, ProtoFqn,
        Syntax,
    };
    use crate::resolved::{Arena, resolve};

    fn message<'a>(set: &'a FileSet<'a>, name: &str) -> &'a Message<'a> {
        set.files()
            .flat_map(|f| f.messages())
            .find(|m| m.name() == name)
            .unwrap_or_else(|| panic!("missing message {name}"))
    }

    fn msg_field(name: &str, number: i32, type_name: &str) -> FieldDesc {
        FieldDesc {
            type_name: Some(ProtoFqn::parse(type_name)),
            ..desc::field(name, number, FieldType::Message)
        }
    }

    #[test]
    fn no_required_and_self_cycle_stay_false() {
        let arena = Arena::new();
        let files = [ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![msg_field("next", 1, ".example.Node")],
                    ..desc::message("Node")
                },
                MessageDesc {
                    fields: vec![msg_field("node", 1, ".example.Node")],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("t.proto", "example")
        }];
        let set = resolve(&arena, &files).unwrap();
        let plan = plan_may_have_required(&set);
        assert!(!plan.may_have_required(message(&set, "Node")));
        assert!(!plan.may_have_required(message(&set, "Holder")));
    }

    #[test]
    fn propagates_through_chain_repeated_oneof_map_and_cycle() {
        let arena = Arena::new();
        let req_leaf_field = FieldDesc {
            label: FieldLabel::Required,
            ..desc::field("id", 1, FieldType::Int32)
        };
        let mut map_entry = desc::message("MapEntry");
        map_entry.map_entry = true;
        map_entry.fields = vec![
            desc::field("key", 1, FieldType::String),
            msg_field("value", 2, ".example.Mid"),
        ];
        let mut oneof_variant = msg_field("leaf", 1, ".example.Leaf");
        oneof_variant.oneof_index = Some(0);
        let mut rep_field = msg_field("items", 1, ".example.Mid");
        rep_field.label = FieldLabel::Repeated;
        let map_field = FieldDesc {
            label: FieldLabel::Repeated,
            type_name: Some(ProtoFqn::parse(".example.MapHolder.MapEntry")),
            ..desc::field("by_key", 1, FieldType::Message)
        };

        let files = [ProtoFile {
            syntax: Syntax::Proto2,
            messages: vec![
                MessageDesc {
                    fields: vec![req_leaf_field],
                    ..desc::message("Leaf")
                },
                MessageDesc {
                    fields: vec![msg_field("leaf", 1, ".example.Leaf")],
                    ..desc::message("Mid")
                },
                MessageDesc {
                    fields: vec![oneof_variant],
                    oneofs: vec![OneofDesc {
                        name: "choice".into(),
                        comments: Comments::default(),
                    }],
                    ..desc::message("OneofHolder")
                },
                MessageDesc {
                    fields: vec![rep_field],
                    ..desc::message("RepeatedHolder")
                },
                MessageDesc {
                    fields: vec![map_field],
                    nested_messages: vec![map_entry],
                    ..desc::message("MapHolder")
                },
                MessageDesc {
                    fields: vec![
                        msg_field("b", 1, ".example.CycleB"),
                        msg_field("mid", 2, ".example.Mid"),
                    ],
                    ..desc::message("CycleA")
                },
                MessageDesc {
                    fields: vec![msg_field("a", 1, ".example.CycleA")],
                    ..desc::message("CycleB")
                },
                desc::message("Unrelated"),
            ],
            ..desc::proto_file("r.proto", "example")
        }];

        let set = resolve(&arena, &files).unwrap();
        let plan = plan_may_have_required(&set);
        assert!(plan.may_have_required(message(&set, "Leaf")));
        assert!(plan.may_have_required(message(&set, "Mid")));
        assert!(plan.may_have_required(message(&set, "OneofHolder")));
        assert!(plan.may_have_required(message(&set, "RepeatedHolder")));
        assert!(plan.may_have_required(message(&set, "MapHolder")));
        assert!(plan.may_have_required(message(&set, "CycleA")));
        assert!(plan.may_have_required(message(&set, "CycleB")));
        assert!(!plan.may_have_required(message(&set, "Unrelated")));
    }

    #[test]
    fn cross_file_nested_and_delimited_group_reachability() {
        let arena = Arena::new();
        let req_field = FieldDesc {
            label: FieldLabel::Required,
            ..desc::field("id", 1, FieldType::Int32)
        };
        let grp_field = FieldDesc {
            type_name: Some(ProtoFqn::parse(".leaf.Req")),
            ..desc::field("grp", 1, FieldType::Group)
        };
        let files = [
            ProtoFile {
                syntax: Syntax::Proto2,
                messages: vec![MessageDesc {
                    fields: vec![req_field],
                    ..desc::message("Req")
                }],
                ..desc::proto_file("leaf.proto", "leaf")
            },
            ProtoFile {
                syntax: Syntax::Proto2,
                messages: vec![MessageDesc {
                    nested_messages: vec![MessageDesc {
                        fields: vec![grp_field],
                        ..desc::message("Inner")
                    }],
                    fields: vec![msg_field("inner", 1, ".outer.Outer.Inner")],
                    ..desc::message("Outer")
                }],
                ..desc::proto_file("outer.proto", "outer")
            },
        ];
        let set = resolve(&arena, &files).unwrap();
        let plan = plan_may_have_required(&set);
        let outer = set
            .files()
            .find(|f| f.name() == "outer.proto")
            .unwrap()
            .messages()
            .find(|m| m.name() == "Outer")
            .unwrap();
        let inner = outer
            .nested_messages()
            .find(|m| m.name() == "Inner")
            .unwrap();
        assert!(plan.may_have_required(inner));
        assert!(plan.may_have_required(outer));
    }
}
