//! Session-scoped parsing: domain names resolve against the catalog (#828).

use std::rc::Rc;

use super::{Cassie, CassieSession};
use crate::sql::DomainResolver;
use crate::types::DomainRef;
use cassie_catalog::user_types::{resolve_user_type, UserType};

impl Cassie {
    /// Resolver mapping raw type text to a domain visible to `session`; a
    /// domain created inside its open transaction lives in the catalog overlay
    /// until commit.
    pub(crate) fn domain_type_resolver(&self, session: Option<&CassieSession>) -> DomainResolver {
        let context = self.binding_context_for_session(session);
        let catalog = self.type_catalog(session);
        let database = context.database.clone();
        let search_order = context
            .relation_search_order()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        Rc::new(move |raw: &str| -> Option<DomainRef> {
            let order = search_order.iter().map(String::as_str).collect::<Vec<_>>();
            match resolve_user_type(&catalog, &database, &order, raw)? {
                UserType::Domain(metadata) => Some(metadata.descriptor()),
                _ => None,
            }
        })
    }
}
