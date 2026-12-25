use cassie_binder::aliases::Namespace;

pub fn namespace(
    name: &str,
    carrier: &str,
    fields: &[(&str, &str)],
    reserved_identity: bool,
) -> Namespace {
    Namespace {
        name: name.to_owned(),
        qualifier: carrier.to_owned(),
        fields: fields
            .iter()
            .map(|&(visible, physical)| (visible.to_owned(), physical.to_owned()))
            .collect(),
        reserved_identity,
        identities: Vec::new(),
        hidden: Vec::new(),
        qualifier_only: false,
        function_value: false,
        nullable: false,
    }
}

pub fn wide_namespace(name: &str, carrier: &str, prefix: &str, width: usize) -> Namespace {
    Namespace {
        fields: (0..width)
            .map(|index| (format!("{prefix}_{index}"), format!("field_{index}")))
            .collect(),
        ..namespace(name, carrier, &[], false)
    }
}
