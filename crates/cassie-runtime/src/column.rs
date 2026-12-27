use cassie_core::types::DataType;

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct ColumnMeta {
    pub name: String,
    pub data_type: String,
    pub type_oid: i64,
    pub typlen: i16,
    pub atttypmod: i32,
    pub format_code: i16,
    pub nullable: bool,
    /// Whether the column carries a record (named composite or anonymous
    /// `ROW(...)`), which is the only family with a user-range binary codec.
    pub is_record: bool,
    /// The descriptor behind a named record column, which pgwire needs to
    /// send the rendered record text in binary `record_send` layout. For an
    /// array of a named composite type (`is_record` is false) it is the
    /// element descriptor; see [`Self::record_array`].
    #[serde(skip)]
    pub record_type: Option<cassie_core::types::CompositeRef>,
    /// The enum type's OID for a named enum column (`t`) or an enum array
    /// column (`t[]`; then `type_oid` is the array OID). User-range type OIDs
    /// have no builtin codec, so pgwire sends the label (`enum_send`) and
    /// `array_send` over labels; see [`Self::enum_column`]. A bare OID keeps
    /// the field inside the struct's existing padding.
    #[serde(skip)]
    pub enum_element_oid: Option<std::num::NonZeroU32>,
    /// The table column whose values this column shows unchanged.
    #[serde(skip)]
    pub origin: Option<ColumnOrigin>,
}

/// A column of a table: `pg_class.oid` and `pg_attribute.attnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnOrigin {
    pub table: u32,
    pub number: i16,
}

/// The wire identity of an enum or enum-array result column (#827).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnumColumn {
    /// `pg_type.oid` of the enum type itself (the array element type).
    pub element_oid: u32,
    pub is_array: bool,
}

impl EnumColumn {
    /// The enum description of `data_type`, if it is an enum or enum array.
    #[must_use]
    pub fn of(data_type: &DataType) -> Option<Self> {
        match data_type {
            DataType::Enum(descriptor) => Some(Self {
                element_oid: descriptor.oid,
                is_array: false,
            }),
            DataType::Array(inner) => match inner.as_ref() {
                DataType::Enum(descriptor) => Some(Self {
                    element_oid: descriptor.oid,
                    is_array: true,
                }),
                _ => None,
            },
            _ => None,
        }
    }

    /// The `pg_type.oid` the column reports in `RowDescription`.
    #[must_use]
    pub fn wire_oid(data_type: &DataType) -> Option<i64> {
        match data_type {
            DataType::Enum(descriptor) => Some(i64::from(descriptor.oid)),
            DataType::Array(inner) => match inner.as_ref() {
                DataType::Enum(descriptor) => Some(i64::from(descriptor.array_oid)),
                _ => None,
            },
            _ => None,
        }
    }
}

/// The record descriptor of an array of a named composite type, at any depth.
fn record_array_element(data_type: &DataType) -> Option<&cassie_core::types::CompositeRef> {
    match data_type {
        DataType::Array(inner) => match inner.as_ref() {
            DataType::Composite(descriptor) => Some(descriptor),
            nested @ DataType::Array(_) => record_array_element(nested),
            _ => None,
        },
        _ => None,
    }
}

impl ColumnMeta {
    pub fn text(name: impl Into<String>) -> Self {
        Self::from_data_type(name, &DataType::Text)
    }

    pub fn from_data_type(name: impl Into<String>, data_type: &DataType) -> Self {
        let data_type_name = data_type.type_name();
        let enum_column = EnumColumn::of(data_type);
        let enum_element_oid =
            enum_column.and_then(|column| std::num::NonZeroU32::new(column.element_oid));
        Self {
            name: name.into(),
            data_type: data_type_name,
            // An enum column reports the enum's own OID (its array OID for an
            // array), never `text`.
            type_oid: EnumColumn::wire_oid(data_type).unwrap_or_else(|| data_type.type_oid()),
            typlen: match data_type {
                DataType::Enum(_) => 4,
                _ if enum_column.is_some() => -1,
                _ => data_type.typlen(),
            },
            atttypmod: data_type.atttypmod(),
            format_code: 0,
            nullable: true,
            is_record: matches!(data_type, DataType::Composite(_)),
            record_type: match data_type {
                DataType::Composite(descriptor) => Some(descriptor.clone()),
                DataType::Array(_) => record_array_element(data_type).cloned(),
                _ => None,
            },
            enum_element_oid,
            origin: None,
        }
    }

    /// The enum wire description of this column, if it is an enum or enum
    /// array column: an array column reports the array OID, not the enum's.
    #[must_use]
    pub fn enum_column(&self) -> Option<EnumColumn> {
        let element_oid = self.enum_element_oid?.get();
        Some(EnumColumn {
            element_oid,
            is_array: self.type_oid != i64::from(element_oid),
        })
    }

    /// Whether the column's user-range type OID has a pgwire codec of its own
    /// (a record, enum or enum array) rather than a builtin one.
    #[must_use]
    pub fn user_codec(&self) -> bool {
        self.is_record || self.record_type.is_some() || self.enum_element_oid.is_some()
    }

    /// The element descriptor of an array-of-composite column, which reports
    /// the composite's array OID and is sent as `array_send` over records.
    #[must_use]
    pub fn record_array(&self) -> Option<&cassie_core::types::CompositeRef> {
        if self.is_record {
            return None;
        }
        self.record_type.as_ref()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_vector(&self) -> bool {
        self.data_type.eq_ignore_ascii_case("vector")
            || self
                .data_type
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("vector("))
    }
}
