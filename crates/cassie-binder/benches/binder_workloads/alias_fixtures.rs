use std::collections::HashSet;

use cassie_binder::aliases::{
    ordered_fields, qualifier, resolve_reference, resolve_reference_with_outer,
    AliasResolutionError, Namespace, NamespaceKind,
};

use super::namespace_fixtures::{namespace, wide_namespace};

pub const LOOKUP_SCALES: &[&str] = &[
    "qualified-narrow",
    "qualified-wide",
    "bare-wide",
    "ambiguous",
    "quoted",
    "hidden",
    "passthrough",
    "outer-local",
    "outer-correlated",
    "outer-shadowed",
];
pub const QUALIFIERS: [(&str, &str); 4] = [
    ("Metrics", "__cassie_relation_alias_6d657472696373"),
    ("\"Mi.x\"", "__cassie_relation_alias_4d692e78"),
    ("\"Grüße\"", "__cassie_relation_alias_4772c3bcc39f65"),
    ("", "__cassie_relation_alias_"),
];

enum Expected {
    Resolved(&'static str),
    Ambiguous,
    Undefined,
    Planner(&'static str),
    Invalid(&'static str),
}
use Expected::{Ambiguous, Invalid, Planner, Resolved, Undefined};
type ReferenceCase = (&'static str, bool, Expected);

pub struct LookupFixture {
    namespaces: Vec<Namespace>,
    outer: Option<HashSet<String>>,
    references: [ReferenceCase; 4],
}

impl LookupFixture {
    pub fn new(scale: &str) -> Self {
        let wide_spaces = || {
            vec![
                wide_namespace("item", "item_row", "visible", 256),
                wide_namespace("peer", "peer_row", "peer", 256),
            ]
        };
        let (namespaces, outer, references) = match scale {
            "qualified-narrow" => (
                vec![narrow_namespace()],
                None,
                [
                    ("ITEM.first", false, Resolved("item_row.actual_first")),
                    ("item.label", true, Resolved("actual_label")),
                    ("item._id", false, Resolved("item_row._id")),
                    ("item.missing", false, Undefined),
                ],
            ),
            "qualified-wide" => (
                wide_spaces(),
                None,
                [
                    ("item.visible_0", false, Resolved("item_row.field_0")),
                    ("item.visible_255", false, Resolved("item_row.field_255")),
                    ("peer.peer_255", true, Resolved("field_255")),
                    ("peer.missing", false, Undefined),
                ],
            ),
            "bare-wide" => (
                wide_spaces(),
                None,
                [
                    ("visible_0", false, Resolved("item_row.field_0")),
                    ("visible_255", true, Resolved("field_255")),
                    ("peer_255", false, Resolved("peer_row.field_255")),
                    ("unrelated", false, Resolved("unrelated")),
                ],
            ),
            "ambiguous" | "quoted" | "hidden" | "passthrough" => alias_boundary_fixture(scale),
            _ => outer_lookup_fixture(scale, wide_spaces),
        };
        let outer = outer.map(|fields| fields.iter().copied().map(str::to_owned).collect());
        Self {
            namespaces,
            outer,
            references,
        }
    }

    pub fn resolve(&self, name: &str, single: bool) -> Result<String, AliasResolutionError> {
        match &self.outer {
            Some(outer) => resolve_reference_with_outer(name, &self.namespaces, single, outer),
            None => resolve_reference(name, &self.namespaces, single),
        }
    }

    pub fn input(&self, index: usize) -> (&str, bool) {
        let (name, single, _) = self.references[index];
        (name, single)
    }

    pub fn should_resolve_only_the_expected_namespace(&self) {
        // Arrange
        for (name, single, expected) in &self.references {
            let expected = match expected {
                Resolved(physical) => Ok((*physical).to_owned()),
                Ambiguous => Err(AliasResolutionError::AmbiguousColumn((*name).to_owned())),
                Undefined => Err(AliasResolutionError::UndefinedColumn((*name).to_owned())),
                Planner(detail) => Err(AliasResolutionError::Planner((*detail).to_owned())),
                Invalid(detail) => {
                    Err(AliasResolutionError::InvalidReference((*detail).to_owned()))
                }
            };
            // Act
            let actual = self.resolve(name, *single);
            // Assert
            assert_eq!(actual, expected, "reference {name}");
        }
    }
}

type ReferenceFixture = (
    Vec<Namespace>,
    Option<&'static [&'static str]>,
    [ReferenceCase; 4],
);

fn alias_boundary_fixture(scale: &str) -> ReferenceFixture {
    match scale {
        "ambiguous" => (
            vec![
                namespace(
                    "item",
                    "item_row",
                    &[("shared", "one"), ("_id", "old"), ("_id", "new")],
                    true,
                ),
                namespace(
                    "peer",
                    "peer_row",
                    &[("same", "one"), ("shared", "two"), ("same", "three")],
                    false,
                ),
            ],
            None,
            [
                ("item._id", false, Ambiguous),
                ("_id", true, Ambiguous),
                ("peer.same", false, Ambiguous),
                ("shared", false, Ambiguous),
            ],
        ),
        "quoted" => (
            vec![namespace(
                "Mi.x",
                "quoted_row",
                &[
                    ("\"Camel\"", "\"Physical Camel\""),
                    ("camel", "folded"),
                    ("\"a.b\"", "\"x.y\""),
                ],
                false,
            )],
            None,
            [
                (
                    "\"Mi.x\".\"Camel\"",
                    false,
                    Resolved("quoted_row.\"Physical Camel\""),
                ),
                ("\"Mi.x\".Camel", true, Resolved("folded")),
                ("\"Mi.x\".\"a.b\"", false, Resolved("quoted_row.\"x.y\"")),
                ("\"mi.x\".\"Camel\"", false, Resolved("\"mi.x\".\"Camel\"")),
            ],
        ),
        "hidden" => (
            vec![narrow_namespace()],
            None,
            [
                ("actual_first", false, Undefined),
                ("item.actual_label", true, Undefined),
                (
                    "old.first",
                    true,
                    Planner("unknown relation qualifier 'old'"),
                ),
                ("item.", true, Invalid("invalid column reference 'item.'")),
            ],
        ),
        "passthrough" => {
            let mut generated = namespace("generator", "generated_row", &[], false);
            generated.kind = NamespaceKind::QualifierOnly;
            (
                vec![
                    narrow_namespace(),
                    namespace("item_row", "shadow_row", &[("x", "other_x")], false),
                    generated,
                ],
                None,
                [
                    ("item_row.x", false, Resolved("item_row.x")),
                    (
                        "catalog.source.field",
                        false,
                        Resolved("catalog.source.field"),
                    ),
                    (
                        "generator.anything",
                        true,
                        Resolved("generated_row.anything"),
                    ),
                    (
                        "catalog.source.field",
                        true,
                        Planner("unknown relation qualifier in 'catalog.source.field'"),
                    ),
                ],
            )
        }

        _ => unreachable!("lookup boundary scale {scale}"),
    }
}

fn outer_lookup_fixture(
    scale: &str,
    wide_spaces: impl FnOnce() -> Vec<Namespace>,
) -> ReferenceFixture {
    match scale {
        "outer-local" => (
            wide_spaces(),
            Some(&["remote.key", "remote.id"][..]),
            [
                ("item.visible_0", false, Resolved("item_row.field_0")),
                ("item.visible_255", false, Resolved("item_row.field_255")),
                ("peer.peer_255", true, Resolved("field_255")),
                ("visible_255", false, Resolved("item_row.field_255")),
            ],
        ),
        "outer-correlated" => (
            vec![narrow_namespace()],
            Some(&["remote.key", "old.first", "actual_first", "actual_label"][..]),
            [
                ("remote.key", true, Resolved("remote.key")),
                ("OLD.first", true, Resolved("OLD.first")),
                ("actual_first", true, Resolved("actual_first")),
                ("ACTUAL_LABEL", false, Resolved("ACTUAL_LABEL")),
            ],
        ),
        "outer-shadowed" => (
            vec![narrow_namespace()],
            Some(&["item.first", "item.missing", "item.actual_label", "first"][..]),
            [
                ("item.first", true, Resolved("actual_first")),
                ("item.missing", true, Undefined),
                ("item.actual_label", true, Undefined),
                ("first", false, Resolved("item_row.actual_first")),
            ],
        ),

        _ => panic!("unexpected lookup scale {scale}"),
    }
}

fn narrow_namespace() -> Namespace {
    let mut local = namespace(
        "item",
        "item_row",
        &[("first", "actual_first"), ("label", "actual_label")],
        true,
    );
    local.hidden = vec!["old".to_owned(), "public.old".to_owned()];
    local
}

pub fn should_encode_canonical_qualifiers() {
    // Arrange
    let cases = QUALIFIERS;
    // Act
    let actual = cases.map(|(alias, _)| qualifier(alias));
    // Assert
    assert_eq!(actual, cases.map(|(_, expected)| expected));
}

pub struct OrderedFieldsFixture {
    pub fields: [(&'static str, &'static str); 3],
    pub aliases: Vec<String>,
    expected: Result<[(&'static str, &'static str); 3], AliasResolutionError>,
}

impl OrderedFieldsFixture {
    pub fn new(overflows: bool, variant: usize) -> Self {
        let fields = [
            ("original", "base"),
            ("Next.Field", "Next Field"),
            ("tail", "tail"),
        ];
        let originals = ["original", "\"Next.Field\"", "tail"];
        let renamed = ["visible", "secondary", "trailing"];
        let physical = ["base", "\"Next Field\"", "tail"];
        let (aliases, expected) = if overflows {
            (
                &["a", "b", "c", "d", "e", "f", "g"][..4 + variant],
                Err(AliasResolutionError::TooManyColumnAliases),
            )
        } else {
            let expected = std::array::from_fn(|index| {
                let visible = if index < variant {
                    renamed[index]
                } else {
                    originals[index]
                };
                (visible, physical[index])
            });
            (&renamed[..variant], Ok(expected))
        };
        Self {
            fields,
            aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
            expected,
        }
    }

    pub fn should_preserve_source_order_and_physical_spelling(&self) {
        // Arrange
        let expected = self
            .expected
            .clone()
            .map(|fields| fields.map(|(a, b)| (a.to_owned(), b.to_owned())).to_vec());
        // Act
        let actual = ordered_fields(self.fields.into_iter(), &self.aliases);
        // Assert
        assert_eq!(actual, expected);
    }
}
